//! `ember-run` — tree-walking interpreter CLI.
//!
//! Pipeline: read file → lex → parse → register stdlib →
//! type-check → evaluate `main`. The result of `main` is printed
//! and (if it's an `Int`) used as the process exit code.

use ember_checker::{check::Checker, env::error_category, lexer, parser, stdlib};
use ember_interp::eval::Evaluator;
use ember_interp::ffi;
use ember_interp::value::Value;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: ember-run <file.em> [args...]");
        std::process::exit(64);
    }

    let path = &args[1];
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => { eprintln!("read {}: {}", path, e); std::process::exit(2); }
    };

    let tokens = match lexer::tokenize(&src) {
        Ok(t) => t,
        Err(e) => { eprintln!("lex error: {}", e); std::process::exit(3); }
    };

    let mut p = parser::Parser::new(tokens);
    let mut program = match p.parse_program() {
        Ok(pr) => pr,
        Err(e) => { eprintln!("parse error: {}", e); std::process::exit(4); }
    };

    stdlib::register(&mut program);
    ffi::register_sigs(&mut program);

    let mut checker = Checker::new(program.clone());
    if let Err(e) = checker.check_program() {
        eprintln!("type-check rejected ({}): {}", error_category(&e), e);
        std::process::exit(5);
    }

    let mut ev = Evaluator::new(program).with_builtins(ffi::builtins());
    let result = match ev.call_main() {
        Ok(v) => v,
        Err(e) => { eprintln!("runtime error: {}", e); std::process::exit(6); }
    };

    // Print main's return value (useful while there's no println
    // builtin). Always exit 0 on success — if main returned an Int
    // it's the value, not an exit code. An explicit `exit` builtin
    // lands when the FFI layer does.
    if !matches!(result, Value::Unit) {
        println!("{}", result);
    }
    std::process::exit(0);
}
