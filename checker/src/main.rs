//! Ember type-checker prototype.
//!
//! Two modes:
//!   * No args         — run the hand-built test suite (RIGHTNESS / CLARITY).
//!   * `<file.em>` arg — lex + parse + type-check that file.

use ember_checker::{check, env, lexer, parser, stdlib, tests};
use check::Checker;
use env::error_category;
use tests::{all, Expected};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        run_file(&args[1]);
        return;
    }
    run_tests();
}

fn run_file(path: &str) {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("read {}: {}", path, e);
            std::process::exit(2);
        }
    };

    let (tokens, lines) = match lexer::tokenize(&src) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{}: lex error: {}", path, e);
            std::process::exit(3);
        }
    };

    let mut p = parser::Parser::with_lines(tokens, lines);
    let mut program = match p.parse_program() {
        Ok(pr) => pr,
        Err(e) => {
            eprintln!("{}: parse error at {}", path, e);
            std::process::exit(4);
        }
    };

    // Register stdlib stubs before checking. The tests in `run_tests`
    // construct Programs manually and deliberately skip this — the three
    // inout typing rules don't depend on stdlib.
    stdlib::register(&mut program);

    println!("parsed {}: {} type(s), {} fn(s)",
        path, program.types.len(), program.fns.len());

    let mut checker = Checker::new(program);
    match checker.check_program() {
        Ok(()) => {
            println!("type-check OK");
        }
        Err(e) => {
            println!("type-check rejected ({}): {}", error_category(&e), e);
            std::process::exit(5);
        }
    }
}

fn run_tests() {
    let tests = all();
    let total = tests.len();
    let mut passes = 0;
    let mut clarity_tracked = 0;
    let mut clarity_yes = 0;

    println!("ember_checker — {} tests\n", total);

    for test in &tests {
        let mut checker = Checker::new(test.program.clone());
        // First type-check any function bodies in the program, then the
        // entry expression. Either can produce the test's outcome.
        let result = checker
            .check_program()
            .and_then(|_| checker.check(&test.entry));

        let (pass, detail) = match (&result, &test.expected) {
            (Ok(_), Expected::Accept) => (true, "accepted".to_string()),
            (Err(e), Expected::Reject(wanted)) => {
                let cat = error_category(e);
                clarity_tracked += 1;
                if cat == *wanted {
                    clarity_yes += 1;
                    (true, format!("rejected ({}): {}", cat, e))
                } else {
                    (false, format!("rejected (wanted {}, got {}): {}", wanted, cat, e))
                }
            }
            (Ok(_), Expected::Reject(cat)) => {
                (false, format!("ACCEPTED but should have been rejected as `{}`", cat))
            }
            (Err(e), Expected::Accept) => {
                (false, format!("REJECTED but should have been accepted: {}", e))
            }
        };

        if pass { passes += 1; }
        let tag = if pass { "PASS" } else { "FAIL" };
        println!("  {}  {}  — {}", tag, test.name, detail);
    }

    println!();
    println!("RIGHTNESS: {}/{} ({:.0}%)",
        passes, total, 100.0 * passes as f64 / total as f64);
    if clarity_tracked > 0 {
        println!("CLARITY:   {}/{} ({:.0}%)",
            clarity_yes, clarity_tracked,
            100.0 * clarity_yes as f64 / clarity_tracked as f64);
    }

    if passes != total {
        std::process::exit(1);
    }
}
