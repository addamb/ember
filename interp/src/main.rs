//! `ember-run` — tree-walking interpreter CLI.
//!
//! Scaffold only. Parses and type-checks a file using
//! `ember_checker`; evaluator modules are added in Week 2 per
//! stage0/interp_design.md.

use ember_checker::{check::Checker, env::error_category, lexer, parser, stdlib};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: ember-run <file.em> [args...]");
        std::process::exit(64);
    }

    let path = &args[1];
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("read {}: {}", path, e);
            std::process::exit(2);
        }
    };

    let tokens = match lexer::tokenize(&src) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("lex error: {}", e);
            std::process::exit(3);
        }
    };

    let mut p = parser::Parser::new(tokens);
    let mut program = match p.parse_program() {
        Ok(pr) => pr,
        Err(e) => {
            eprintln!("parse error: {}", e);
            std::process::exit(4);
        }
    };

    stdlib::register(&mut program);

    let mut checker = Checker::new(program.clone());
    if let Err(e) = checker.check_program() {
        eprintln!("type-check rejected ({}): {}", error_category(&e), e);
        std::process::exit(5);
    }

    eprintln!("scaffold: type-check OK for {}. Evaluator not yet implemented.", path);
    std::process::exit(0);
}
