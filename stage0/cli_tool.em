// cli_tool.em
//
// Stage-0 paper program: a markdown link checker.
//
//   $ linkcheck ./docs --concurrency 16 --timeout 10s --ignore-hosts example.com
//
// Walks a directory tree, extracts HTTP links from every .md file,
// checks each link (HEAD, fall back to GET), prints a progress line,
// and exits nonzero if anything is broken.
//
// Exercises: arg parsing, file walking, channels, bounded concurrency,
// progress UI, exit codes, pipe chains, generics.

import std.async.{nursery, channel, sleep, Sender, Receiver}
import std.http.{Client, Method, Status}
import std.fs
import std.io.{stderr, stdout, Writer}
import std.os.{args, exit, env}
import std.regex.{Regex}
import std.time.{Duration, seconds, Instant}
import std.collections.{Set, Dict}
import std.fmt


// ─── CLI parsing ────────────────────────────────────────────

type Args {
    root:           String
    concurrency:    Int
    timeout:        Duration
    ignore_hosts:   Set<String>
    fail_fast:      Bool
}

type ArgError {
    case Missing(flag: String)
    case Invalid(flag: String, value: String)
    case Help
}

fn parse_args(argv: [String]) throws ArgError -> Args {
    // ISSUE 1 (stdlib CLI parsing story):
    // Every language re-litigates this. Options:
    //   (a) hand-rolled per-tool (what I'm doing here) — bad for ecosystem consistency
    //   (b) declarative via attributes on a struct (Rust's clap) — needs attributes/macros
    //   (c) procedural builder in stdlib (Go's flag) — boring and works
    // We said "no macros in v1." That rules out (b) without a different metaprogramming
    // mechanism. I'd ship stdlib `args.Parser` (c-style) as the blessed answer.
    // For this file I'll hand-roll to expose the pain.
    var root: Option<String> = None
    var concurrency = 8
    var timeout = 10.seconds
    var ignore: Set<String> = {}
    var fail_fast = false

    var i = 0
    while i < argv.length {
        let arg = argv[i]
        match arg {
            "--help" | "-h" => throw .Help
            "--concurrency" | "-c" => {
                i += 1
                concurrency = try parse_int(argv.get(i) ?? throw .Missing("--concurrency"))
                    .map_err { _ => ArgError.Invalid("--concurrency", argv[i]) }
                    .unwrap_or_throw()
                // ISSUE 2 (Result combinators + throw in closures):
                // This is hideous. `.map_err { ... }` returning an ArgError, then
                // `.unwrap_or_throw()` to re-throw. Swift's `try` + typed throws
                // handles this with `try expr as? SomeError`. Rust uses `?`. We
                // need a clean way to say "if this fails, throw *this* error".
                // Proposal: `try parse_int(x) or throw .Invalid(...)` — a keyword
                // chain, not method calls. Cheap to add to the grammar.
            }
            "--timeout" | "-t" => {
                i += 1
                timeout = try Duration.parse(argv.get(i) ?? throw .Missing("--timeout"))
                    or throw .Invalid("--timeout", argv[i])
            }
            "--ignore-hosts" => {
                i += 1
                let csv = argv.get(i) ?? throw .Missing("--ignore-hosts")
                ignore = csv.split(",") |> map { it.trim() } |> to_set()
            }
            "--fail-fast" => { fail_fast = true }
            _ if !arg.starts_with("-") => { root = Some(arg) }
            _ => throw .Invalid("argument", arg)
        }
        i += 1
    }

    Args(
        root:         root ?? throw .Missing("<root-dir>"),
        concurrency:  concurrency,
        timeout:      timeout,
        ignore_hosts: ignore,
        fail_fast:    fail_fast,
    )
}

fn parse_int(s: String) -> Result<Int, String> {
    Int.parse(s)  // ISSUE 3: does Int have a .parse that returns Result? And what's its error type?
                  // stdlib API surface questions multiply fast in real code.
}


// ─── Link extraction ────────────────────────────────────────

// Matches [label](https://...) or <https://...> in markdown.
let LINK_RE: Regex = regex`\[[^\]]*\]\((https?://[^\s)]+)\)|<(https?://[^>\s]+)>`
// ISSUE 4 (regex literal):
// Using a backtick-prefixed literal `regex\`...\`` — needs real grammar support.
// Alternatives: `Regex.compile("...")` at runtime, or a `raw"..."` string.
// Compile-time compilation is valuable (catches regex syntax errors at build).
// If we want this, it's a special form, not a macro. Either commit to it or drop.


type Link {
    file: String
    line: Int
    url:  String
}

fn extract_links(path: String, contents: String) -> [Link] {
    var out: [Link] = []
    for (lineno, line) in contents.lines().enumerate() {
        for cap in LINK_RE.captures_iter(line) {
            // ISSUE 5 (capture-group ergonomics):
            // Regex returns named/positional captures. Accessing them as
            // `cap[1] ?? cap[2]` requires Option support in indexing.
            // stdlib design question: does `cap[N]` return `Option<String>`
            // or panic on out-of-range? Proposal: indexing a capture returns
            // `Option<String>` since missing groups are legitimate.
            let url = cap[1] ?? cap[2] ?? continue
            out.push(Link(file: path, line: lineno + 1, url: url))
        }
    }
    out
}
// ISSUE 6 (`continue` as an expression):
// Used `cap[1] ?? cap[2] ?? continue` — `continue` in an expression position.
// Rust lets you do this because `continue` has type `!` (never). We haven't
// committed to a bottom type yet. If we want this pattern, we need one.
// Proposal: add `Never` type, make `throw`, `continue`, `break`, `return`
// expression-position-compatible.


// ─── Checking ───────────────────────────────────────────────

type CheckResult {
    link:     Link
    outcome:  Outcome
    elapsed:  Duration
}

type Outcome {
    case Ok(status: Int)
    case Redirect(status: Int, location: String)
    case Broken(status: Int)
    case Error(msg: String)
    case Skipped(reason: String)
}

async fn check(client: Client, link: Link, timeout: Duration, ignore: Set<String>)
    -> CheckResult
{
    let start = Instant.now()

    let host = link.url.parse_url()?.host ?? ""
    if ignore.contains(host) {
        return CheckResult(link: link, outcome: .Skipped("ignored host"), elapsed: 0.seconds)
    }

    // Try HEAD, fall back to GET (many sites 405 on HEAD).
    let outcome = match await client.request(.Head, link.url, timeout: timeout) {
        Ok(r) if r.status.is_success()  => .Ok(r.status.code)
        Ok(r) if r.status.is_redirect() => .Redirect(r.status.code, r.headers["location"] ?? "")
        Ok(r) if r.status.code == 405   => await try_get(client, link.url, timeout)
        Ok(r)                           => .Broken(r.status.code)
        Err(e)                          => .Error(e.to_string())
    }
    // ISSUE 7 (guard clauses on match arms reading fields):
    // `Ok(r) if r.status.is_success()` — nice. But I'm binding `r` across
    // multiple arms and doing different things. This would be cleaner if we
    // had `match-in-if-let` or `let else` or something. Not a design blocker,
    // but flagging: real code asks for more control flow than pure match.

    CheckResult(link: link, outcome: outcome, elapsed: Instant.now() - start)
}

async fn try_get(client: Client, url: String, timeout: Duration) -> Outcome {
    match await client.request(.Get, url, timeout: timeout) {
        Ok(r) if r.status.is_success() => .Ok(r.status.code)
        Ok(r)                          => .Broken(r.status.code)
        Err(e)                         => .Error(e.to_string())
    }
}


// ─── Pipeline ───────────────────────────────────────────────

pub async fn main() throws {
    let argv = args().drop(1)
    let cfg = match try? parse_args(argv) {
        Ok(a)               => a
        Err(.Help)          => { print_help(); exit(0) }
        Err(e)              => { stderr.writeln("error: \(e)"); exit(2) }
    }
    // ISSUE 8 (exit() in match arm returning different types):
    // `exit(0)` is `Never`; `a` is `Args`. Bottom type unifies — same as ISSUE 6.
    // This is the second place I've reached for it. Decision: we need `Never`.

    let (files_tx, files_rx)   = channel<String>(capacity: 64)
    let (links_tx, links_rx)   = channel<Link>(capacity: 256)
    let (results_tx, results_rx) = channel<CheckResult>(capacity: 256)

    let client = Client(timeout: cfg.timeout, max_redirects: 5)
    var broken = 0

    nursery { group in
        // Stage 1: walk filesystem → files_tx
        group.spawn {
            for entry in fs.walk(cfg.root) {
                if entry.path.ends_with(".md") {
                    files_tx.send(entry.path)
                }
            }
            // dropping files_tx closes the channel; downstream loop exits
        }

        // Stage 2: read + extract → links_tx  (single reader, CPU-bound = fine)
        group.spawn {
            for await path in files_rx {
                let contents = match try? fs.read_text(path) {
                    Ok(s)  => s
                    Err(e) => { log.warn("skip \(path): \(e)"); continue }
                }
                for link in extract_links(path, contents) {
                    links_tx.send(link)
                }
            }
        }

        // Stage 3: parallel fetch workers → results_tx
        // ISSUE 9 (fan-out over a channel):
        // Spawning N workers that all read from links_rx. The receiver
        // must be *cloneable* — i.e., we need MPMC semantics for this
        // pattern. Proposed API: `Receiver<T>.clone()` exists for channels
        // created with `channel.mpmc<T>(...)`. Default channel is MPSC.
        // Need to commit in stdlib design.
        for _ in 0..cfg.concurrency {
            let rx = links_rx.clone()
            let tx = results_tx.clone()
            group.spawn {
                for await link in rx {
                    let r = await check(client, link, cfg.timeout, cfg.ignore_hosts)
                    tx.send(r)
                }
            }
        }

        // Stage 4: report + count
        group.spawn {
            var count = 0
            for await r in results_rx {
                count += 1
                match r.outcome {
                    .Ok(_) | .Redirect(_, _) | .Skipped(_) => {
                        stderr.write("\r checked \(count)  last: \(r.link.url)  ")
                    }
                    .Broken(s) => {
                        stdout.writeln("BROKEN [\(s)] \(r.link.file):\(r.link.line) \(r.link.url)")
                        broken += 1
                        if cfg.fail_fast { group.cancel(); return }
                    }
                    .Error(msg) => {
                        stdout.writeln("ERROR  \(r.link.file):\(r.link.line) \(r.link.url) -- \(msg)")
                        broken += 1
                        if cfg.fail_fast { group.cancel(); return }
                    }
                }
            }
            stderr.writeln("")
            stdout.writeln("done: \(count) links, \(broken) broken")
        }
    }

    exit(if broken > 0 { 1 } else { 0 })
    // ISSUE 10 (shared mutable across nursery children):
    // `broken` is a local `var` captured by one child. Fine. But if two
    // children wanted to increment it, we'd need a Mutex or an actor.
    // The region/borrow inference must detect that only ONE child closes
    // over `broken` mutably and permit it. If we required every shared
    // mutable to be an actor, this would triple the line count.
    // Question: how permissive IS the region inference for closures?
    // Needs a concrete rule.
}

fn print_help() {
    stdout.writeln("""
        linkcheck <root-dir> [options]
          -c, --concurrency N       parallel HTTP checks (default 8)
          -t, --timeout D           per-request timeout (default 10s)
              --ignore-hosts H,H    skip these hosts
              --fail-fast           exit on first broken link
          -h, --help
    """)
    // ISSUE 11 (multiline string literals):
    // Used triple-quoted """ strings with leading-whitespace stripping.
    // Haven't specified this yet. Kotlin/Python/Swift all do it slightly
    // differently (trim to min-indent? explicit marker? raw?). Pick one.
}


// ─── Tests ──────────────────────────────────────────────────

test "extract_links finds markdown and autolinks" {
    let sample = "Check [docs](https://ex.com/a) and <https://ex.com/b>."
    let links = extract_links("test.md", sample)
    assert links.length == 2
    assert links[0].url == "https://ex.com/a"
    assert links[1].url == "https://ex.com/b"
}

test "parse_args rejects missing root" {
    match try? parse_args(["--concurrency", "4"]) {
        Err(.Missing(_)) => assert true
        _                => assert false
    }
}
