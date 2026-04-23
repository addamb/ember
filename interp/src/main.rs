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

    let (tokens, lines) = match lexer::tokenize(&src) {
        Ok(t) => t,
        Err(e) => { eprintln!("{}: lex error: {}", path, e); std::process::exit(3); }
    };

    let mut p = parser::Parser::with_lines(tokens, lines);
    let mut program = match p.parse_program() {
        Ok(pr) => pr,
        Err(e) => { eprintln!("{}: parse error at {}", path, e); std::process::exit(4); }
    };

    stdlib::register(&mut program);
    ffi::register_sigs(&mut program);

    let mut checker = Checker::new(program.clone());
    if let Err(e) = checker.check_program() {
        let line = checker.current_line();
        if line > 0 {
            eprintln!("{}: line {}: type-check rejected ({}): {}",
                path, line, error_category(&e), e);
        } else {
            eprintln!("{}: type-check rejected ({}): {}",
                path, error_category(&e), e);
        }
        std::process::exit(5);
    }

    // Run the evaluator on a thread with a generous stack. The tree-
    // walker recurses through Rust's stack for every Ember call and
    // every interior match arm; deeply-nested Ember programs (like
    // the parser-in-Ember parsing a real source file) blow past the
    // default ~8 MB main-thread stack. Printing the result happens
    // inside the thread because Value contains Rc<RefCell<_>> and
    // isn't Send across the thread boundary.
    let handle = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            let mut ev = Evaluator::new(program).with_builtins(ffi::builtins());
            match ev.call_main() {
                Ok(v) => {
                    if !matches!(v, Value::Unit) {
                        println!("{}", v);
                    }
                    Ok(())
                }
                Err(e) => Err(format!("runtime error: {}", e)),
            }
        })
        .expect("spawn evaluator thread");
    match handle.join().expect("evaluator thread panicked") {
        Ok(()) => std::process::exit(0),
        Err(msg) => { eprintln!("{}", msg); std::process::exit(6); }
    }
}
