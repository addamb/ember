// url_shortener.em
//
// Two-endpoint backend service:
//   POST /shorten    — body: { "url": "https://..." }
//                      returns { "code": "xyz123", "short_url": "..." }
//   GET  /s/<code>   — 302 redirect to the original URL, or 404.
//
// Illustrates the defaults: actor for state, channels-would-go-here-if-needed,
// typed throws with From-coercion, structured concurrency, graceful shutdown.

import std.async.{nursery}
import std.http.{Server, Request, Response, Status, Connection}
import std.json
import std.log
import std.os.{signal, SigTerm, SigInt}
import std.collections.{Dict}
import std.random


// ─── Request / response shapes ─────────────────────────────

type ShortenRequest  = { url: String }
type ShortenResponse = { code: String, short_url: String }


// ─── Errors (typed, with From for decode failures) ────────

type ApiError {
    case BadRequest(msg: String)
    case NotFound
    case Internal(cause: String)
}

impl ApiError {
    fn status(self) -> Status {
        match self {
            BadRequest(_) => .BadRequest
            NotFound      => .NotFound
            Internal(_)   => .InternalServerError
        }
    }

    fn message(self) -> String {
        match self {
            BadRequest(m) => m
            NotFound      => "not found"
            Internal(_)   => "internal server error"
        }
    }

    fn to_response(self) -> Response {
        Response(
            status: self.status(),
            body:   json.encode({ "error": self.message() }),
        )
    }
}

impl From<json.DecodeError> for ApiError {
    fn from(e: json.DecodeError) -> ApiError {
        .BadRequest("invalid json: \(e.message)")
    }
}


// ─── Store: actor owns the code→url map ───────────────────

actor LinkStore {
    var links: Dict<String, String>

    pub async fn create(url: String) -> String {
        let code = random.base62(length: 7)
        links[code] = url
        code
    }

    pub async fn lookup(code: String) -> Option<String> {
        links.get(code)
    }
}


// ─── Handlers ─────────────────────────────────────────────

async fn handle_shorten(
    store: LinkStore,
    base_url: String,
    body: Bytes,
) throws ApiError -> Response {
    let req: ShortenRequest = try json.decode(body)

    if !is_http_url(req.url) {
        throw .BadRequest("url must start with http:// or https://")
    }

    let code = await store.create(req.url)
    let resp = ShortenResponse(
        code:      code,
        short_url: "\(base_url)/s/\(code)",
    )
    Response(status: .Created, body: json.encode(resp))
}

async fn handle_lookup(store: LinkStore, code: String)
    throws ApiError -> Response
{
    match await store.lookup(code) {
        None      => throw .NotFound
        Some(url) => Response.redirect(.Found, location: url)
    }
}

fn is_http_url(s: String) -> Bool {
    s.starts_with("http://") || s.starts_with("https://")
}


// ─── Routing ──────────────────────────────────────────────

async fn route(store: LinkStore, base_url: String, req: Request)
    throws ApiError -> Response
{
    match (req.method, req.path.segments()) {
        (.Post, ["shorten"])   => try handle_shorten(store, base_url, req.body)
        (.Get,  ["s", code])   => try handle_lookup(store, code)
        _                      => throw .NotFound
    }
}


// ─── Entry point ──────────────────────────────────────────

pub async fn main() throws {
    let port = 8080
    let base_url = "http://localhost:\(port)"

    let store = LinkStore(links: {})
    let server = try Server.bind("0.0.0.0:\(port)")

    log.info("url_shortener listening on \(base_url)")

    nursery { group in
        // Graceful shutdown on SIGTERM/SIGINT.
        group.spawn {
            let sig = await signal.wait([SigTerm, SigInt])
            log.info("received \(sig), draining")
            server.close()
        }

        // Accept loop. Per-connection tasks join the outer nursery,
        // so shutdown waits for in-flight requests to finish.
        group.spawn {
            for await conn in server.accept() {
                group.spawn { serve(conn, store, base_url) }
            }
        }
    }

    log.info("bye")
}

async fn serve(conn: Connection, store: LinkStore, base_url: String) {
    for await req in conn.requests() {
        let resp = match try { route(store, base_url, req) } {
            Ok(r)  => r
            Err(e) => {
                log.warn("\(req.method) \(req.path): \(e.message())")
                e.to_response()
            }
        }
        await conn.send(resp)
    }
}


// ─── Tests (in-file; see module-private items) ────────────

test "is_http_url accepts http and https" {
    assert is_http_url("https://example.com")
    assert is_http_url("http://example.com")
    assert !is_http_url("ftp://example.com")
    assert !is_http_url("example.com")
}

test "lookup returns None for unknown code" {
    let store = LinkStore(links: {})
    assert await store.lookup("missing") == None
}

test "create then lookup round-trips" {
    let store = LinkStore(links: {})
    let code = await store.create("https://example.com")
    assert await store.lookup(code) == Some("https://example.com")
}
