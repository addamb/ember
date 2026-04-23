//! `ember-build` — native-code compiler for Ember, via cranelift.
//!
//! First milestone: compile an Ember source file whose `main` is
//! a single Int-literal expression to a native executable whose
//! exit code is that Int. Eventually grows to real codegen.
//!
//! Pipeline:
//!   1. Read the .em file.
//!   2. Lex + parse + type-check (reuses ember_checker).
//!   3. Extract the single-IntLit value from `main`'s body.
//!      (v0 doesn't support anything else — pragmatic scope.)
//!   4. Use cranelift to emit an `.o` file exporting `main` as a
//!      C-ABI function returning int32.
//!   5. Shell out to `cc` to link the `.o` into an executable.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use cranelift_codegen::ir::InstBuilder;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::{Context, ir};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};
use target_lexicon::Triple;

use ember_checker::ast::{BinOp, Expr, Program};
use ember_checker::{check::Checker, env::error_category, lexer, parser, stdlib};

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: ember-build <file.em> [-o out]");
        return std::process::ExitCode::from(64);
    }

    let in_path = PathBuf::from(&args[1]);
    let out_path = parse_out_arg(&args).unwrap_or_else(|| {
        // Default output: same directory as input, stem without ext.
        let stem = in_path.file_stem().unwrap_or_default().to_string_lossy();
        in_path.with_file_name(stem.to_string())
    });

    let src = match std::fs::read_to_string(&in_path) {
        Ok(s) => s,
        Err(e) => { eprintln!("read {}: {}", in_path.display(), e); return std::process::ExitCode::from(2); }
    };

    let program = match lex_parse_check(&src) {
        Ok(p) => p,
        Err(code) => return std::process::ExitCode::from(code as u8),
    };

    let main_body = match program.fn_bodies.get("main") {
        Some(e) => e.clone(),
        None => { eprintln!("no `fn main` defined"); return std::process::ExitCode::from(5); }
    };

    // Emit the object file.
    let obj_path = out_path.with_extension("o");
    match emit_main(&main_body, &obj_path) {
        Ok(()) => {}
        Err(e) => { eprintln!("cranelift: {}", e); return std::process::ExitCode::from(8); }
    }

    // Link.
    match link(&obj_path, &out_path) {
        Ok(()) => {}
        Err(e) => { eprintln!("link: {}", e); return std::process::ExitCode::from(9); }
    }

    println!("wrote {}", out_path.display());
    std::process::ExitCode::SUCCESS
}

fn parse_out_arg(args: &[String]) -> Option<PathBuf> {
    let mut i = 2;
    while i < args.len() {
        if args[i] == "-o" && i + 1 < args.len() {
            return Some(PathBuf::from(&args[i + 1]));
        }
        i += 1;
    }
    None
}

fn lex_parse_check(src: &str) -> Result<Program, i32> {
    let tokens = lexer::tokenize(src).map_err(|e| {
        eprintln!("lex error: {}", e); 3
    })?;
    let mut p = parser::Parser::new(tokens);
    let mut program = p.parse_program().map_err(|e| {
        eprintln!("parse error: {}", e); 4
    })?;
    stdlib::register(&mut program);
    let mut checker = Checker::new(program.clone());
    checker.check_program().map_err(|e| {
        eprintln!("type-check rejected ({}): {}", error_category(&e), e); 5
    })?;
    Ok(program)
}

fn emit_main(body: &Expr, out_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    // ISA setup — compile for the host target.
    let triple = Triple::host();
    let isa_builder = cranelift_codegen::isa::lookup(triple)?;
    let mut flag_builder = settings::builder();
    // PIC is required for shared code; we're building an executable but
    // macOS insists on PIC for its linker.
    flag_builder.set("is_pic", "true")?;
    let flags = settings::Flags::new(flag_builder);
    let isa = isa_builder.finish(flags)?;

    // Build an ObjectModule that will emit a .o file.
    let builder = ObjectBuilder::new(
        isa,
        "ember_main",
        cranelift_module::default_libcall_names(),
    )?;
    let mut module = ObjectModule::new(builder);

    // Declare `main() -> i32` with C ABI so the system linker finds it.
    let mut sig = module.make_signature();
    sig.returns.push(ir::AbiParam::new(ir::types::I32));
    let main_id = module.declare_function("main", Linkage::Export, &sig)?;

    let mut ctx = Context::new();
    ctx.func.signature = sig;

    {
        let mut fb_ctx = FunctionBuilderContext::new();
        let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
        let entry = fb.create_block();
        fb.append_block_params_for_function_params(entry);
        fb.switch_to_block(entry);
        fb.seal_block(entry);

        let mut ctx_v = LowerCtx::default();
        let result = lower_expr(&mut fb, &mut ctx_v, body)
            .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;

        // Ember's `main() -> Int` returns an i64 at the value level.
        // Narrow to i32 for the C ABI. Two's-complement truncation;
        // exit codes are typically 0-255 anyway.
        let narrowed = fb.ins().ireduce(ir::types::I32, result);
        fb.ins().return_(&[narrowed]);
        fb.finalize();
    }

    module.define_function(main_id, &mut ctx)?;

    let product = module.finish();
    let bytes = product.emit()?;
    std::fs::write(out_path, bytes)?;
    Ok(())
}

/// Per-function codegen state. Tracks the stack-slot Variables that
/// correspond to each source-level binding in scope, plus a counter
/// to mint fresh Variable indices.
#[derive(Default)]
struct LowerCtx {
    env: HashMap<String, Variable>,
    next_var: u32,
}

impl LowerCtx {
    fn fresh_var(&mut self) -> Variable {
        let v = Variable::from_u32(self.next_var);
        self.next_var += 1;
        v
    }
}

/// Lower an expression to cranelift IR. Returns the i64 value the
/// expression evaluates to. Only the subset the Ember checker's AST
/// uses for an Int-typed arithmetic program is supported for now:
/// IntLit, BinOp (Int arithmetic only), Let (Int values only), Var,
/// Seq. Everything else errors — the lowering grows as the compiler
/// grows.
fn lower_expr(
    fb: &mut FunctionBuilder,
    ctx: &mut LowerCtx,
    expr: &Expr,
) -> Result<ir::Value, String> {
    match expr {
        Expr::IntLit(n) => Ok(fb.ins().iconst(ir::types::I64, *n)),

        Expr::BinOp { op, lhs, rhs } => {
            let l = lower_expr(fb, ctx, lhs)?;
            let r = lower_expr(fb, ctx, rhs)?;
            Ok(match op {
                BinOp::Add => fb.ins().iadd(l, r),
                BinOp::Sub => fb.ins().isub(l, r),
                BinOp::Mul => fb.ins().imul(l, r),
                BinOp::Div => fb.ins().sdiv(l, r),
                _ => return Err(format!(
                    "unsupported BinOp in compiler v0: {:?}", op)),
            })
        }

        Expr::Let { name, ann: _, value, body, mutable: _ } => {
            let val = lower_expr(fb, ctx, value)?;
            let var = ctx.fresh_var();
            fb.declare_var(var, ir::types::I64);
            fb.def_var(var, val);
            let prev = ctx.env.insert(name.clone(), var);
            let body_val = lower_expr(fb, ctx, body)?;
            match prev {
                Some(old) => { ctx.env.insert(name.clone(), old); }
                None      => { ctx.env.remove(name); }
            }
            Ok(body_val)
        }

        Expr::Var(name) => {
            let var = ctx.env.get(name).copied()
                .ok_or_else(|| format!("undefined binding: {}", name))?;
            Ok(fb.use_var(var))
        }

        Expr::Seq(items) => {
            if items.is_empty() {
                return Err("empty Seq (checker should have caught)".into());
            }
            let mut last = None;
            for e in items {
                last = Some(lower_expr(fb, ctx, e)?);
            }
            Ok(last.unwrap())
        }

        other => Err(format!(
            "unsupported expr in compiler v0: {:?}", other)),
    }
}

fn link(obj: &Path, out: &Path) -> Result<(), String> {
    let status = Command::new("cc")
        .arg(obj)
        .arg("-o")
        .arg(out)
        .status()
        .map_err(|e| format!("spawn cc: {}", e))?;
    if !status.success() {
        return Err(format!("cc exited with {}", status));
    }
    Ok(())
}
