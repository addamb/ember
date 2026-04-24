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

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use cranelift_codegen::ir::{Block, InstBuilder, StackSlotData, StackSlotKind};
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::{Context, ir};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{DataDescription, Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};
use target_lexicon::Triple;

use ember_checker::ast::{Arm, BinOp, Expr, FnSig, Pattern, Program, RecordDef, Ty, TypeDef};
use ember_checker::{check::Checker, env::error_category, lexer, parser, stdlib};

mod lift;
mod accum;
mod inline_let;
mod inline_fn;
mod dead_let;
mod dwarf;
mod llvm;

#[derive(Copy, Clone, PartialEq, Eq)]
enum Backend { Cranelift, Llvm }

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: ember-build <file.em> [-o out] [--backend=cranelift|llvm]");
        return std::process::ExitCode::from(64);
    }

    let in_path = PathBuf::from(&args[1]);
    let out_path = parse_out_arg(&args).unwrap_or_else(|| {
        // Default output: same directory as input, stem without ext.
        let stem = in_path.file_stem().unwrap_or_default().to_string_lossy();
        in_path.with_file_name(stem.to_string())
    });
    let backend = parse_backend_arg(&args).unwrap_or(Backend::Cranelift);

    let file_label = in_path.display().to_string();
    let program = match lex_parse_check("", &file_label) {
        Ok(p) => p,
        Err(code) => return std::process::ExitCode::from(code as u8),
    };

    if !program.fn_bodies.contains_key("main") {
        eprintln!("no `fn main` defined");
        return std::process::ExitCode::from(5);
    }

    match backend {
        Backend::Cranelift => {
            // Emit the object file.
            let obj_path = out_path.with_extension("o");
            match emit_program(&program, &obj_path, &in_path) {
                Ok(()) => {}
                Err(e) => { eprintln!("cranelift: {}", e); return std::process::ExitCode::from(8); }
            }

            // Link.
            match link(&obj_path, &out_path) {
                Ok(()) => {}
                Err(e) => { eprintln!("link: {}", e); return std::process::ExitCode::from(9); }
            }

            println!("wrote {}", out_path.display());
        }
        Backend::Llvm => {
            match llvm::emit_program_llvm(&program, &out_path, &in_path) {
                Ok(()) => {}
                Err(e) => { eprintln!("llvm: {}", e); return std::process::ExitCode::from(8); }
            }
        }
    }

    std::process::ExitCode::SUCCESS
}

fn parse_backend_arg(args: &[String]) -> Option<Backend> {
    for a in args.iter().skip(2) {
        if let Some(v) = a.strip_prefix("--backend=") {
            return match v {
                "cranelift" => Some(Backend::Cranelift),
                "llvm"      => Some(Backend::Llvm),
                _ => None,
            };
        }
    }
    None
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

fn lex_parse_check(src: &str, file: &str) -> Result<Program, i32> {
    let start_path = PathBuf::from(file);
    // Parse the entry file + all (transitively) imported modules,
    // merging their fn/type/record definitions into one Program.
    // Running the checker on a pre-merged program keeps the type
    // environment simple — a flat global namespace across
    // modules. Name collisions are reported by the checker /
    // add_fn_def overwrite at merge time.
    let mut loaded: HashSet<PathBuf> = HashSet::new();
    let mut program = Program::default();
    load_module(&start_path, &mut program, &mut loaded, None)?;
    stdlib::register(&mut program);
    register_runtime_fns(&mut program);
    let mut checker = Checker::new(program.clone());
    checker.check_program().map_err(|e| {
        let line = checker.current_line();
        if line > 0 {
            eprintln!("{}: line {}: type-check rejected ({}): {}",
                file, line, error_category(&e), e);
        } else {
            eprintln!("{}: type-check rejected ({}): {}",
                file, error_category(&e), e);
        }
        5
    })?;
    // Closure-lifting: rewrite every Expr::Lambda into a top-level
    // fn + Expr::MakeClosure. Captures become EnvLoad inside the
    // lifted fn body and are stored into a heap env block at
    // MakeClosure evaluation time.
    lift::lift_closures(&mut program).map_err(|e| {
        eprintln!("{}: closure-lift rejected: {}", file, e); 6
    })?;
    // Accumulator-passing: rewrite `fn F(n)=if c then b else F(e1)+F(e2)`
    // into a tail-recursive helper so one of the two recursive calls
    // becomes iterative via TCO. Infallible; non-matching fns
    // untouched.
    accum::transform(&mut program);
    // Let-match inlining (escape-analysis starter): collapses
    // `let x = Variant(...); match x { ... }` into a direct match
    // so the Phase 6 stack-variant peephole can skip the heap
    // alloc. Narrow shape; safer and simpler than a full escape
    // analysis.
    inline_let::transform(&mut program);
    // Small-fn inlining: trivial single-expression bodies get
    // substituted at call sites with pure args. Mainly kills the
    // `fn F(n) { F__acc(n, 0) }` trampoline that accum::transform
    // emits, plus any user-defined single-line helpers.
    inline_fn::transform(&mut program);
    // Dead Let elimination: cleans up bindings whose values were
    // fully inlined away by the above passes. Only drops Lets
    // with side-effect-free values — Calls / RecordLits / etc.
    // are preserved in case a user depends on their allocations.
    dead_let::transform(&mut program);
    Ok(program)
}

/// Recursively parse a source file and fold its contents into
/// `program`. Each file is loaded at most once — cycles are
/// silently cut. `import foo` inside a file resolves to
/// `<same-dir>/foo.em`; the first call (the entry file) passes
/// `None` as module_name so its fns stay unqualified, while
/// every imported file passes `Some(module_name)` so its
/// fns/types get namespaced via `<module>__<name>` before
/// merging into the global program. Call sites in the importer
/// write `mod::fn(...)`, which the parser already rewrites to
/// `Call { f: "mod__fn", ... }`.
fn load_module(
    path: &std::path::Path,
    program: &mut Program,
    loaded: &mut HashSet<PathBuf>,
    module_name: Option<&str>,
) -> Result<(), i32> {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !loaded.insert(canon.clone()) {
        return Ok(());
    }
    let src = std::fs::read_to_string(&canon).map_err(|e| {
        eprintln!("read {}: {}", canon.display(), e); 2
    })?;
    let file_label = canon.display().to_string();
    let (tokens, lines) = lexer::tokenize(&src).map_err(|e| {
        eprintln!("{}: lex error: {}", file_label, e); 3
    })?;
    let mut p = parser::Parser::with_lines(tokens, lines);
    let mut module_prog = p.parse_program().map_err(|e| {
        eprintln!("{}: parse error at {}", file_label, e); 4
    })?;
    // Recurse into this module's own imports FIRST so transitive
    // dependencies land in the global program under their mangled
    // names before we walk / rename this module's bodies.
    let dir = canon.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    for m in &module_prog.imports.clone() {
        let child = dir.join(format!("{}.em", m));
        load_module(&child, program, loaded, Some(m))?;
    }
    if let Some(mname) = module_name {
        namespace_module(&mut module_prog, mname);
    }
    merge_program(program, module_prog);
    Ok(())
}

/// Prefix every top-level fn/type/record defined in `prog` with
/// `<module>__` and rewrite every Call / Variant / Ty::Named to
/// match. Bare names inside the module resolve to the renamed
/// version so an intra-module call to `helper` becomes
/// `foo__helper` post-prefix, aligning with the parser's
/// mangling of `foo::helper` call sites in importers.
fn namespace_module(prog: &mut Program, module: &str) {
    let prefix = format!("{}__", module);
    // Build the rename set BEFORE mutating so later-renamed keys
    // don't accidentally match as originals.
    let fn_names: Vec<String> = prog.fn_bodies.keys().cloned().collect();
    let type_names: Vec<String> = prog.types.keys().cloned().collect();
    let record_names: Vec<String> = prog.records.keys().cloned().collect();

    // Rename fn signatures + bodies; rewrite body call-graph. Also
    // rewrite every Ty::Named reference in param/return types so
    // imported fns that take/return the module's own types point at
    // the mangled names the checker will find post-merge.
    let old_fns = std::mem::take(&mut prog.fns);
    for (k, mut v) in old_fns {
        for (_, pty) in &mut v.params {
            rewrite_ty(pty, &type_names, &record_names, &prefix);
        }
        rewrite_ty(&mut v.ret, &type_names, &record_names, &prefix);
        let new_k = if fn_names.contains(&k) { format!("{}{}", prefix, k) } else { k };
        prog.fns.insert(new_k, v);
    }
    let old_bodies = std::mem::take(&mut prog.fn_bodies);
    for (k, mut body) in old_bodies {
        rewrite_call_graph(&mut body, &fn_names, &type_names, &record_names, &prefix);
        let new_k = if fn_names.contains(&k) {
            format!("{}{}", prefix, k)
        } else { k };
        prog.fn_bodies.insert(new_k, body);
    }
    // Rename declared types + records. Variant arg types and record
    // field types also need rewriting — they can reference other
    // types in the same module (e.g. `case Node(Tree, Int)`).
    let old_types = std::mem::take(&mut prog.types);
    for (k, mut def) in old_types {
        def.name = format!("{}{}", prefix, def.name);
        for (_, args) in &mut def.variants {
            for t in args {
                rewrite_ty(t, &type_names, &record_names, &prefix);
            }
        }
        let new_k = if type_names.contains(&k) { format!("{}{}", prefix, k) } else { k };
        prog.types.insert(new_k, def);
    }
    let old_records = std::mem::take(&mut prog.records);
    for (k, mut def) in old_records {
        def.name = format!("{}{}", prefix, def.name);
        for (_, fty) in &mut def.fields {
            rewrite_ty(fty, &type_names, &record_names, &prefix);
        }
        let new_k = if record_names.contains(&k) { format!("{}{}", prefix, k) } else { k };
        prog.records.insert(new_k, def);
    }
}

/// Rewrite `Ty::Named(n)` where `n` appears in the module's type or
/// record set to `{prefix}{n}`, recursing through composite types.
fn rewrite_ty(
    t: &mut Ty,
    type_names: &[String],
    record_names: &[String],
    prefix: &str,
) {
    match t {
        Ty::Named(n) => {
            if type_names.iter().any(|x| x == n) || record_names.iter().any(|x| x == n) {
                *n = format!("{}{}", prefix, n);
            }
        }
        Ty::Dict(k, v) => {
            rewrite_ty(k, type_names, record_names, prefix);
            rewrite_ty(v, type_names, record_names, prefix);
        }
        Ty::Array(inner)
        | Ty::Inout(_, inner)
        | Ty::Entry(_, inner)
        | Ty::Slot(_, inner) => {
            rewrite_ty(inner, type_names, record_names, prefix);
        }
        Ty::Fn(ps, r) => {
            for p in ps { rewrite_ty(p, type_names, record_names, prefix); }
            rewrite_ty(r, type_names, record_names, prefix);
        }
        Ty::Int | Ty::Bool | Ty::Str | Ty::Unit | Ty::Never => {}
    }
}

/// Rewrite any type-name references embedded in a pattern (e.g. the
/// `ty` field of a record-destructure pattern) so that post-merge
/// the pattern's type binding matches the mangled record/type name.
fn rewrite_pattern(
    p: &mut Pattern,
    type_names: &[String],
    record_names: &[String],
    prefix: &str,
) {
    match p {
        Pattern::Record { ty, fields } => {
            if record_names.iter().any(|x| x == ty) || type_names.iter().any(|x| x == ty) {
                *ty = format!("{}{}", prefix, ty);
            }
            for (_, sub) in fields {
                rewrite_pattern(sub, type_names, record_names, prefix);
            }
        }
        Pattern::Variant { sub, .. } => {
            for s in sub { rewrite_pattern(s, type_names, record_names, prefix); }
        }
        Pattern::Tuple(items) | Pattern::List(items) => {
            for i in items { rewrite_pattern(i, type_names, record_names, prefix); }
        }
        Pattern::Wild
        | Pattern::Bind(_)
        | Pattern::StringLit(_)
        | Pattern::IntLit(_) => {}
    }
}

/// Walk an expression and rewrite any Call / Variant / RecordLit
/// / Ty::Named whose name appears in this module's internal
/// fn/type/record set. Out-of-scope names (e.g. stdlib, other
/// modules' qualified calls) are left alone — those already
/// resolve globally.
fn rewrite_call_graph(
    e: &mut Expr,
    fn_names: &[String],
    type_names: &[String],
    record_names: &[String],
    prefix: &str,
) {
    match e {
        Expr::Call { f, args } => {
            if fn_names.contains(f) {
                *f = format!("{}{}", prefix, f);
            }
            for a in args {
                rewrite_call_graph(a, fn_names, type_names, record_names, prefix);
            }
        }
        Expr::Variant { ty, args, .. } => {
            if type_names.contains(ty) {
                *ty = format!("{}{}", prefix, ty);
            }
            for a in args {
                rewrite_call_graph(a, fn_names, type_names, record_names, prefix);
            }
        }
        Expr::RecordLit { ty, fields } => {
            if record_names.contains(ty) {
                *ty = format!("{}{}", prefix, ty);
            }
            for (_, v) in fields {
                rewrite_call_graph(v, fn_names, type_names, record_names, prefix);
            }
        }
        Expr::If { cond, then, else_ } => {
            rewrite_call_graph(cond, fn_names, type_names, record_names, prefix);
            rewrite_call_graph(then, fn_names, type_names, record_names, prefix);
            rewrite_call_graph(else_, fn_names, type_names, record_names, prefix);
        }
        Expr::BinOp { lhs, rhs, .. } => {
            rewrite_call_graph(lhs, fn_names, type_names, record_names, prefix);
            rewrite_call_graph(rhs, fn_names, type_names, record_names, prefix);
        }
        Expr::Let { ann, value, body, .. } => {
            if let Some(ty) = ann {
                rewrite_ty(ty, type_names, record_names, prefix);
            }
            rewrite_call_graph(value, fn_names, type_names, record_names, prefix);
            rewrite_call_graph(body, fn_names, type_names, record_names, prefix);
        }
        Expr::Assign { value, .. } => {
            rewrite_call_graph(value, fn_names, type_names, record_names, prefix);
        }
        Expr::Apply(callee, args) => {
            rewrite_call_graph(callee, fn_names, type_names, record_names, prefix);
            for a in args {
                rewrite_call_graph(a, fn_names, type_names, record_names, prefix);
            }
        }
        Expr::Match { scrutinee, arms } => {
            rewrite_call_graph(scrutinee, fn_names, type_names, record_names, prefix);
            for arm in arms {
                rewrite_pattern(&mut arm.pat, type_names, record_names, prefix);
                rewrite_call_graph(&mut arm.body, fn_names, type_names, record_names, prefix);
            }
        }
        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) => {
            for i in items {
                rewrite_call_graph(i, fn_names, type_names, record_names, prefix);
            }
        }
        Expr::Field(recv, _)
        | Expr::Not(recv)
        | Expr::Deref(recv)
        | Expr::Throw(recv) => {
            rewrite_call_graph(recv, fn_names, type_names, record_names, prefix);
        }
        Expr::Spanned(_, inner) => {
            rewrite_call_graph(inner, fn_names, type_names, record_names, prefix);
        }
        Expr::Spawn(_, args) => {
            for a in args {
                rewrite_call_graph(a, fn_names, type_names, record_names, prefix);
            }
        }
        Expr::Lambda(params, body) => {
            for (_, pty) in params {
                rewrite_ty(pty, type_names, record_names, prefix);
            }
            rewrite_call_graph(body, fn_names, type_names, record_names, prefix);
        }
        Expr::DictEntry { key, .. } => {
            rewrite_call_graph(key, fn_names, type_names, record_names, prefix);
        }
        Expr::SlotInsert { value, .. } => {
            rewrite_call_graph(value, fn_names, type_names, record_names, prefix);
        }
        Expr::MakeClosure { captures, .. } => {
            for c in captures {
                rewrite_call_graph(c, fn_names, type_names, record_names, prefix);
            }
        }
        Expr::For { var_ty, iter, body, .. } => {
            if let Some(ty) = var_ty {
                rewrite_ty(ty, type_names, record_names, prefix);
            }
            rewrite_call_graph(iter, fn_names, type_names, record_names, prefix);
            rewrite_call_graph(body, fn_names, type_names, record_names, prefix);
        }
        Expr::DictEmpty(k, v) => {
            rewrite_ty(k, type_names, record_names, prefix);
            rewrite_ty(v, type_names, record_names, prefix);
        }
        // Leaf nodes with no sub-expressions.
        Expr::IntLit(_) | Expr::BoolLit(_) | Expr::StringLit(_) | Expr::UnitLit
        | Expr::Panic | Expr::Var(_) | Expr::Borrow(_) | Expr::EnvLoad(_) => {}
    }
}

/// Fold `src` into `dst` by overwriting same-named entries. A
/// user-written `foo` in the entry file shadows an imported `foo`
/// because the entry is parsed last; imports come first by virtue
/// of the recursion order in `load_module`. Checker + codegen see
/// only the final merged program, so there's no multi-module
/// resolution step downstream.
fn merge_program(dst: &mut Program, src: Program) {
    for (k, v) in src.types      { dst.types.insert(k, v); }
    for (k, v) in src.records    { dst.records.insert(k, v); }
    for (k, v) in src.fns        { dst.fns.insert(k, v); }
    for (k, v) in src.fn_bodies  { dst.fn_bodies.insert(k, v); }
    dst.globals.extend(src.globals);
}

/// Register signatures for runtime-library fns so the checker
/// accepts calls to them. These don't have bodies in `fn_bodies`;
/// the compiler declares each as an extern and links the runtime
/// staticlib (libember_runtime.a).
fn register_runtime_fns(prog: &mut Program) {
    prog.add_fn("println_int", FnSig {
        params: vec![("n".into(), Ty::Int)],
        ret: Ty::Unit,
    });
    prog.add_fn("println_str", FnSig {
        params: vec![("s".into(), Ty::Str)],
        ret: Ty::Unit,
    });
    // `println(s)` — alias for println_str so self-hosted code
    // ported from the interp doesn't have to rename.
    prog.add_fn("println", FnSig {
        params: vec![("s".into(), Ty::Str)],
        ret: Ty::Unit,
    });
    // Concurrency — `spawn` is Expr::Spawn (language construct),
    // but `join` and the channel primitives are plain runtime fns.
    prog.add_fn("join", FnSig {
        params: vec![("task".into(), Ty::named("Task"))],
        ret: Ty::Unit,
    });
    prog.add_fn("channel", FnSig {
        params: vec![],
        ret: Ty::named("Channel"),
    });
    prog.add_fn("send", FnSig {
        params: vec![("c".into(), Ty::named("Channel")), ("v".into(), Ty::Int)],
        ret: Ty::Unit,
    });
    prog.add_fn("recv", FnSig {
        params: vec![("c".into(), Ty::named("Channel"))],
        ret: Ty::Int,
    });
    prog.add_fn("close", FnSig {
        params: vec![("c".into(), Ty::named("Channel"))],
        ret: Ty::Unit,
    });
    // Nurseries — structured concurrency; all tasks added to the
    // nursery are joined together at nursery_join. Explicit
    // (non-sugared) form; the `nursery { ... }` block syntax is
    // future work gated on compiled closures.
    prog.add_fn("nursery_new", FnSig {
        params: vec![],
        ret: Ty::named("Nursery"),
    });
    prog.add_fn("nursery_add", FnSig {
        params: vec![
            ("n".into(), Ty::named("Nursery")),
            ("t".into(), Ty::named("Task")),
        ],
        ret: Ty::Unit,
    });
    prog.add_fn("nursery_join", FnSig {
        params: vec![("n".into(), Ty::named("Nursery"))],
        ret: Ty::Unit,
    });
    // Compiler-internal: used by the hoist-rewrite pass to move
    // ref-captured vars to the heap. User code can technically call
    // it too, but it's reserved by the compiler.
    prog.add_fn("__var_box_new", FnSig {
        params: vec![("v".into(), Ty::Int)],
        ret: Ty::Int,
    });
    // `atomic_add(&counter, delta)` — race-free increment of an
    // `inout Int` pointer. Used when a `var` is ref-captured by
    // closures running on multiple threads. Returns the post-add
    // value.
    prog.add_fn("atomic_add", FnSig {
        params: vec![
            ("ptr".into(), Ty::inout(0, Ty::Int)),
            ("delta".into(), Ty::Int),
        ],
        ret: Ty::Int,
    });
    // I/O primitives.
    prog.add_fn("read_file", FnSig {
        params: vec![("path".into(), Ty::Str)],
        ret: Ty::Str,
    });
    prog.add_fn("write_file", FnSig {
        params: vec![
            ("path".into(), Ty::Str),
            ("content".into(), Ty::Str),
        ],
        ret: Ty::Int,
    });
    prog.add_fn("file_exists", FnSig {
        params: vec![("path".into(), Ty::Str)],
        ret: Ty::Bool,
    });
    prog.add_fn("env_get", FnSig {
        params: vec![("name".into(), Ty::Str)],
        ret: Ty::Str,
    });
    prog.add_fn("now_ms", FnSig {
        params: vec![],
        ret: Ty::Int,
    });
    prog.add_fn("sleep_ms", FnSig {
        params: vec![("ms".into(), Ty::Int)],
        ret: Ty::Unit,
    });
    prog.add_fn("read_line", FnSig {
        params: vec![],
        ret: Ty::Str,
    });
    // TCP primitives. Listener/socket ids are plain ints; -1 on
    // error. Pair with spawn + nursery for the one-thread-per-
    // connection accept loop pattern.
    prog.add_fn("tcp_listen", FnSig {
        params: vec![("port".into(), Ty::Int)],
        ret: Ty::Int,
    });
    prog.add_fn("tcp_accept", FnSig {
        params: vec![("listener".into(), Ty::Int)],
        ret: Ty::Int,
    });
    prog.add_fn("tcp_connect", FnSig {
        params: vec![
            ("host".into(), Ty::Str),
            ("port".into(), Ty::Int),
        ],
        ret: Ty::Int,
    });
    prog.add_fn("tcp_read", FnSig {
        params: vec![
            ("sock".into(), Ty::Int),
            ("max".into(), Ty::Int),
        ],
        ret: Ty::Str,
    });
    prog.add_fn("tcp_write", FnSig {
        params: vec![
            ("sock".into(), Ty::Int),
            ("data".into(), Ty::Str),
        ],
        ret: Ty::Int,
    });
    prog.add_fn("tcp_close", FnSig {
        params: vec![("id".into(), Ty::Int)],
        ret: Ty::Int,
    });
    // CLI args + string utilities.
    prog.add_fn("args_count", FnSig {
        params: vec![],
        ret: Ty::Int,
    });
    prog.add_fn("args_get", FnSig {
        params: vec![("i".into(), Ty::Int)],
        ret: Ty::Str,
    });
    prog.add_fn("str_len", FnSig {
        params: vec![("s".into(), Ty::Str)],
        ret: Ty::Int,
    });
    prog.add_fn("str_to_int", FnSig {
        params: vec![("s".into(), Ty::Str)],
        ret: Ty::Int,
    });
    prog.add_fn("int_to_str", FnSig {
        params: vec![("n".into(), Ty::Int)],
        ret: Ty::Str,
    });
    // Character-level helpers used by the self-hosted lexer.
    prog.add_fn("str_at", FnSig {
        params: vec![("s".into(), Ty::Str), ("i".into(), Ty::Int)],
        ret: Ty::Str,
    });
    prog.add_fn("str_sub", FnSig {
        params: vec![
            ("s".into(), Ty::Str),
            ("start".into(), Ty::Int),
            ("end".into(), Ty::Int),
        ],
        ret: Ty::Str,
    });
    prog.add_fn("is_alpha", FnSig {
        params: vec![("c".into(), Ty::Str)], ret: Ty::Bool,
    });
    prog.add_fn("is_digit", FnSig {
        params: vec![("c".into(), Ty::Str)], ret: Ty::Bool,
    });
    prog.add_fn("is_alnum", FnSig {
        params: vec![("c".into(), Ty::Str)], ret: Ty::Bool,
    });
    prog.add_fn("int_geq", FnSig {
        params: vec![("a".into(), Ty::Int), ("b".into(), Ty::Int)],
        ret: Ty::Bool,
    });
    prog.add_fn("is_space", FnSig {
        params: vec![("c".into(), Ty::Str)], ret: Ty::Bool,
    });
    // Read-only arrays: args() + str_split produce an Array; user
    // code reads via array_get_{int,str} + array_len.
    prog.add_fn("args", FnSig {
        params: vec![], ret: Ty::named("Array"),
    });
    prog.add_fn("array_len", FnSig {
        params: vec![("a".into(), Ty::named("Array"))],
        ret: Ty::Int,
    });
    prog.add_fn("array_get_int", FnSig {
        params: vec![("a".into(), Ty::named("Array")), ("i".into(), Ty::Int)],
        ret: Ty::Int,
    });
    prog.add_fn("array_get_str", FnSig {
        params: vec![("a".into(), Ty::named("Array")), ("i".into(), Ty::Int)],
        ret: Ty::Str,
    });
    // Mutable Array<T> operations. Caller creates the array with
    // array_new(kind) where kind encodes the value resource type
    // (0=value, 1=box, 2=closure, 3=str, 4=dict, 5=array, 6=sum,
    // 7=record). Push/set retain resource values; pop transfers
    // the array's reference count to the caller.
    prog.add_fn("array_new", FnSig {
        params: vec![("value_kind".into(), Ty::Int)],
        ret: Ty::named("Array"),
    });
    prog.add_fn("array_push", FnSig {
        params: vec![
            ("a".into(), Ty::inout(0, Ty::named("Array"))),
            ("v".into(), Ty::Never),
        ],
        ret: Ty::Unit,
    });
    prog.add_fn("array_set", FnSig {
        params: vec![
            ("a".into(), Ty::inout(0, Ty::named("Array"))),
            ("i".into(), Ty::Int),
            ("v".into(), Ty::Never),
        ],
        ret: Ty::Unit,
    });
    prog.add_fn("array_pop", FnSig {
        params: vec![("a".into(), Ty::inout(0, Ty::named("Array")))],
        ret: Ty::Never,
    });
    // Polymorphic getter. Runtime retains by the array's stored
    // value_kind; the caller's Let annotation (if present and a
    // resource type) drives the compile-time tracking so the
    // binding is released at scope exit.
    prog.add_fn("array_get", FnSig {
        params: vec![
            ("a".into(), Ty::named("Array")),
            ("i".into(), Ty::Int),
        ],
        ret: Ty::Never,
    });
    // String parsing helpers.
    prog.add_fn("str_index_of", FnSig {
        params: vec![("s".into(), Ty::Str), ("sub".into(), Ty::Str)],
        ret: Ty::Int,
    });
    prog.add_fn("str_contains", FnSig {
        params: vec![("s".into(), Ty::Str), ("sub".into(), Ty::Str)],
        ret: Ty::Bool,
    });
    prog.add_fn("str_starts_with", FnSig {
        params: vec![("s".into(), Ty::Str), ("prefix".into(), Ty::Str)],
        ret: Ty::Bool,
    });
    prog.add_fn("str_substr", FnSig {
        params: vec![
            ("s".into(), Ty::Str),
            ("start".into(), Ty::Int),
            ("len".into(), Ty::Int),
        ],
        ret: Ty::Str,
    });
    prog.add_fn("str_trim", FnSig {
        params: vec![("s".into(), Ty::Str)],
        ret: Ty::Str,
    });
    prog.add_fn("str_split", FnSig {
        params: vec![("s".into(), Ty::Str), ("delim".into(), Ty::Str)],
        ret: Ty::named("Array"),
    });
    // Logging.
    prog.add_fn("log_info", FnSig {
        params: vec![("msg".into(), Ty::Str)], ret: Ty::Unit,
    });
    prog.add_fn("log_warn", FnSig {
        params: vec![("msg".into(), Ty::Str)], ret: Ty::Unit,
    });
    prog.add_fn("log_error", FnSig {
        params: vec![("msg".into(), Ty::Str)], ret: Ty::Unit,
    });
    // Graceful-shutdown accept with timeout. Returns -1 on error,
    // -2 on timeout, socket id otherwise.
    prog.add_fn("tcp_accept_timeout", FnSig {
        params: vec![
            ("listener".into(), Ty::Int),
            ("ms".into(), Ty::Int),
        ],
        ret: Ty::Int,
    });
    // Dict operations. Use Ty::Never for K / V so the checker's
    // structural_eq treats any Dict<K,V> as matching — poor-man's
    // polymorphism until generics exist.
    prog.add_fn("dict_insert", FnSig {
        params: vec![
            ("d".into(), Ty::inout(0, Ty::dict(Ty::Never, Ty::Never))),
            ("k".into(), Ty::Never),
            ("v".into(), Ty::Never),
        ],
        ret: Ty::Unit,
    });
    prog.add_fn("dict_get", FnSig {
        params: vec![
            ("d".into(), Ty::dict(Ty::Never, Ty::Never)),
            ("k".into(), Ty::Never),
        ],
        ret: Ty::Never,
    });
    prog.add_fn("dict_has", FnSig {
        params: vec![
            ("d".into(), Ty::dict(Ty::Never, Ty::Never)),
            ("k".into(), Ty::Never),
        ],
        ret: Ty::Bool,
    });
    // Entry sum: produced by `dict.entry(k)`. Tag 0 = Occupied
    // (payload: inout V, represented as an i64 box pointer);
    // tag 1 = Vacant (payload: SlotHandle pointer). Registering
    // as a user-style sum means build_sum_layouts picks up the
    // variant tags so `match` compiles normally.
    prog.add_type(TypeDef {
        name: "Entry".to_string(),
        variants: vec![
            ("Occupied".to_string(), vec![Ty::Never]),
            ("Vacant".to_string(),   vec![Ty::Never]),
        ],
    });
}

/// Map from source-level runtime-fn name → the symbol the
/// runtime staticlib exports.
const RUNTIME_FNS: &[(&str, &str)] = &[
    ("println_int",  "ember_println_int"),
    ("println_str",  "ember_println_str"),
    ("println",      "ember_println_str"),
    ("join",         "ember_join"),
    ("channel",      "ember_channel_new"),
    ("send",         "ember_channel_send"),
    ("recv",         "ember_channel_recv"),
    ("close",        "ember_channel_close"),
    ("nursery_new",  "ember_nursery_new"),
    ("nursery_add",  "ember_nursery_add"),
    ("nursery_join", "ember_nursery_join"),
    ("__var_box_new", "ember_var_box_new"),
    ("atomic_add",    "ember_atomic_add_i64"),
    ("read_file",     "ember_read_file"),
    ("write_file",    "ember_write_file"),
    ("file_exists",   "ember_file_exists"),
    ("env_get",       "ember_env_get"),
    ("now_ms",        "ember_now_ms"),
    ("sleep_ms",      "ember_sleep_ms"),
    ("read_line",     "ember_read_line"),
    ("tcp_listen",    "ember_tcp_listen"),
    ("tcp_accept",    "ember_tcp_accept"),
    ("tcp_connect",   "ember_tcp_connect"),
    ("tcp_read",      "ember_tcp_read"),
    ("tcp_write",     "ember_tcp_write"),
    ("tcp_close",     "ember_tcp_close"),
    ("args_count",    "ember_args_count"),
    ("args_get",      "ember_args_get"),
    ("str_len",       "ember_str_len"),
    ("str_to_int",    "ember_str_to_int"),
    ("int_to_str",    "ember_int_to_str"),
    ("str_at",        "ember_str_at"),
    ("str_sub",       "ember_str_sub"),
    ("is_alpha",      "ember_is_alpha"),
    ("is_digit",      "ember_is_digit"),
    ("is_alnum",      "ember_is_alnum"),
    ("int_geq",       "ember_int_geq"),
    ("is_space",      "ember_is_space"),
    ("args",          "ember_args"),
    ("array_len",     "ember_array_len"),
    ("array_get_int", "ember_array_get_int"),
    ("array_get_str", "ember_array_get_str"),
    ("array_new",     "ember_array_new"),
    ("array_push",    "ember_array_push"),
    ("array_set",     "ember_array_set"),
    ("array_pop",     "ember_array_pop"),
    ("array_get",     "ember_array_get"),
    ("str_index_of",  "ember_str_index_of"),
    ("str_contains",  "ember_str_contains"),
    ("str_starts_with","ember_str_starts_with"),
    ("str_substr",    "ember_str_substr"),
    ("str_trim",      "ember_str_trim"),
    ("str_split",     "ember_str_split"),
    ("log_info",      "ember_log_info"),
    ("log_warn",      "ember_log_warn"),
    ("log_error",     "ember_log_error"),
    ("tcp_accept_timeout", "ember_tcp_accept_timeout"),
    ("dict_insert",   "ember_dict_insert"),
    ("dict_get",      "ember_dict_get"),
    ("dict_has",      "ember_dict_has"),
];

/// Runtime primitives for the `spawn` language construct.
/// Separate from RUNTIME_FNS because spawn isn't source-level
/// callable — the compiler picks which arity variant to emit.
const EMBER_SPAWN_0: &str = "ember_spawn_0";
const EMBER_SPAWN_1: &str = "ember_spawn_1";
const EMBER_SPAWN_2: &str = "ember_spawn_2";
const EMBER_SPAWN_3: &str = "ember_spawn_3";

/// Closure-env / fat-pointer heap allocator. Called from
/// MakeClosure lowering; leaks.
const EMBER_CLOSURE_ALLOC: &str = "ember_closure_alloc";

/// Compile-time layout for a record type. v1 simplification: every
/// field is stored as a full 64-bit slot regardless of its declared
/// type (Int, Bool, inout-address, and nested-record pointers all
/// fit). Field offsets are assigned in declaration order. Size is
/// fields.len() * 8 bytes.
#[derive(Clone)]
struct RecordLayout {
    size: u32,
    fields: HashMap<String, u32>,  // field name → byte offset
}

fn build_record_layouts(program: &Program) -> HashMap<String, RecordLayout> {
    let mut layouts = HashMap::new();
    for (name, def) in &program.records {
        layouts.insert(name.clone(), layout_for(def));
    }
    layouts
}

fn layout_for(def: &RecordDef) -> RecordLayout {
    let mut fields = HashMap::new();
    let mut offset: u32 = 0;
    for (fname, _fty) in &def.fields {
        fields.insert(fname.clone(), offset);
        offset += 8;
    }
    RecordLayout { size: offset, fields }
}

/// Layout for a sum type. v1 simplification: fixed 16-byte
/// representation regardless of variant, with the discriminant
/// tag at offset 0 and an optional 8-byte payload at offset 8.
/// Non-recursive sums only — a payload that's itself a sum of
/// the same type would need heap allocation (v2 territory).
#[derive(Clone)]
struct SumLayout {
    /// variant name → tag number. Assigned by declaration order.
    tags: HashMap<String, i64>,
}

fn build_sum_layouts(program: &Program) -> HashMap<String, SumLayout> {
    let mut layouts = HashMap::new();
    for (name, def) in &program.types {
        let mut tags = HashMap::new();
        for (i, (vname, _payload_tys)) in def.variants.iter().enumerate() {
            tags.insert(vname.clone(), i as i64);
        }
        layouts.insert(name.clone(), SumLayout { tags });
    }
    layouts
}

fn emit_program(
    program: &Program,
    out_path: &Path,
    source_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    // ISA setup — compile for the host target.
    let triple = Triple::host();
    let isa_builder = cranelift_codegen::isa::lookup(triple)?;
    let mut flag_builder = settings::builder();
    flag_builder.set("is_pic", "true")?;
    flag_builder.set("opt_level", "speed")?;
    flag_builder.set("enable_alias_analysis", "true")?;
    let flags = settings::Flags::new(flag_builder);
    let isa = isa_builder.finish(flags)?;

    let builder = ObjectBuilder::new(
        isa,
        "ember_main",
        cranelift_module::default_libcall_names(),
    )?;
    let mut module = ObjectModule::new(builder);

    // Compile-time record layouts — computed once, shared across
    // every fn body through CgInfo.
    let record_layouts = build_record_layouts(program);
    let sum_layouts = build_sum_layouts(program);

    // Pass 1: declare every user fn in the module. This has to come
    // before definition so calls can forward-reference. Ember fns use
    // i64 for everything (Int + Bool + Unit-as-0). `main` is special —
    // it's exported as the C-ABI entry point with i32 return, and we
    // synthesize a wrapper that calls the Ember-level main.
    let mut fn_ids: HashMap<String, cranelift_module::FuncId> = HashMap::new();

    // Runtime externs — declared up front so Call lowering finds them
    // in fn_ids alongside user-defined fns. Each source-level name
    // (e.g. println_int) maps to the staticlib symbol (ember_println_int).
    for (src_name, sym_name) in RUNTIME_FNS {
        if let Some(src_sig) = program.fns.get(*src_name) {
            let mut s = module.make_signature();
            for _ in &src_sig.params {
                s.params.push(ir::AbiParam::new(ir::types::I64));
            }
            s.returns.push(ir::AbiParam::new(ir::types::I64));
            let id = module.declare_function(sym_name, Linkage::Import, &s)?;
            fn_ids.insert((*src_name).to_string(), id);
        }
    }

    // ember_spawn_N variants — not in fn_ids since Expr::Spawn
    // lowering emits the call directly, picking the right arity.
    let spawn_0 = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));  // fn ptr
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function(EMBER_SPAWN_0, Linkage::Import, &s)?
    };
    let spawn_1 = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));  // fn ptr
        s.params.push(ir::AbiParam::new(ir::types::I64));  // arg0
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function(EMBER_SPAWN_1, Linkage::Import, &s)?
    };
    let spawn_2 = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));  // fn ptr
        s.params.push(ir::AbiParam::new(ir::types::I64));  // arg0
        s.params.push(ir::AbiParam::new(ir::types::I64));  // arg1
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function(EMBER_SPAWN_2, Linkage::Import, &s)?
    };
    let spawn_3 = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));  // fn ptr
        s.params.push(ir::AbiParam::new(ir::types::I64));  // arg0
        s.params.push(ir::AbiParam::new(ir::types::I64));  // arg1
        s.params.push(ir::AbiParam::new(ir::types::I64));  // arg2
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function(EMBER_SPAWN_3, Linkage::Import, &s)?
    };
    let spawn_ids = [spawn_0, spawn_1, spawn_2, spawn_3];

    // ember_spawn_closure_N(fat, args...) — N matches the closure's
    // user-facing arity. Indexed by args.len() at lowering time.
    let mut spawn_closure_ids = [
        cranelift_module::FuncId::from_u32(0),
        cranelift_module::FuncId::from_u32(0),
        cranelift_module::FuncId::from_u32(0),
        cranelift_module::FuncId::from_u32(0),
    ];
    for n in 0..=3usize {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64)); // fat
        for _ in 0..n {
            s.params.push(ir::AbiParam::new(ir::types::I64));
        }
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        let name = format!("ember_spawn_closure_{}", n);
        spawn_closure_ids[n] =
            module.declare_function(&name, Linkage::Import, &s)?;
    }

    // ember_closure_alloc(size: i64) -> i64 — raw heap alloc.
    let closure_alloc_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function(EMBER_CLOSURE_ALLOC, Linkage::Import, &s)?
    };
    // ember_closure_new(n_slots, bitmap) -> fat
    let closure_new_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_closure_new", Linkage::Import, &s)?
    };
    // ember_closure_retain(fat) -> fat
    let closure_retain_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_closure_retain", Linkage::Import, &s)?
    };
    // ember_closure_release(fat)
    let closure_release_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_closure_release", Linkage::Import, &s)?
    };
    // ember_box_retain(box) -> box
    let box_retain_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_box_retain", Linkage::Import, &s)?
    };
    // ember_box_release(box)
    let box_release_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_box_release", Linkage::Import, &s)?
    };
    // ember_str_new(ptr, len) -> str
    let str_new_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_str_new", Linkage::Import, &s)?
    };
    // ember_str_retain(s) -> s
    let str_retain_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_str_retain", Linkage::Import, &s)?
    };
    // ember_str_release(s)
    let str_release_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_str_release", Linkage::Import, &s)?
    };
    // ember_str_concat(a, b) -> new
    let str_concat_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_str_concat", Linkage::Import, &s)?
    };
    // ember_str_eq(a, b) -> bool
    let str_eq_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_str_eq", Linkage::Import, &s)?
    };
    // ember_dict_new(key_is_str, value_kind) -> dict
    let dict_new_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_dict_new", Linkage::Import, &s)?
    };
    // ember_dict_retain(d) -> d
    let dict_retain_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_dict_retain", Linkage::Import, &s)?
    };
    // ember_dict_release(d)
    let dict_release_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_dict_release", Linkage::Import, &s)?
    };
    // ember_array_retain / release
    let array_retain_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_array_retain", Linkage::Import, &s)?
    };
    let array_release_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_array_release", Linkage::Import, &s)?
    };
    // ember_sum_new(n_slots, bitmap, tag, p0..p7) / retain / release
    let sum_new_id = {
        let mut s = module.make_signature();
        for _ in 0..11 {
            s.params.push(ir::AbiParam::new(ir::types::I64));
        }
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_sum_new", Linkage::Import, &s)?
    };
    let sum_retain_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_sum_retain", Linkage::Import, &s)?
    };
    let sum_release_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_sum_release", Linkage::Import, &s)?
    };
    // ember_record_new(n, bitmap) / retain / release
    let record_new_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_record_new", Linkage::Import, &s)?
    };
    let record_retain_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_record_retain", Linkage::Import, &s)?
    };
    let record_release_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_record_release", Linkage::Import, &s)?
    };
    let record_clone_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_record_clone", Linkage::Import, &s)?
    };
    // ember_dict_entry_fill(slot_addr, key, out_addr)
    let dict_entry_fill_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_dict_entry_fill", Linkage::Import, &s)?
    };
    // ember_slot_insert(slot_ptr, v) -> inout (box ptr)
    let slot_insert_id = {
        let mut s = module.make_signature();
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.params.push(ir::AbiParam::new(ir::types::I64));
        s.returns.push(ir::AbiParam::new(ir::types::I64));
        module.declare_function("ember_slot_insert", Linkage::Import, &s)?
    };

    for (name, sig) in &program.fns {
        if fn_ids.contains_key(name) {
            // Already declared as a runtime extern.
            continue;
        }
        if !program.fn_bodies.contains_key(name) {
            // No body — stdlib stub or forward decl. Skip at codegen
            // level; calls into these would fail at link time.
            continue;
        }
        if name == "main" {
            // Save the Ember-level main under a mangled name; the
            // C-ABI `main` is a separate wrapper generated at the end.
            let mut s = module.make_signature();
            s.returns.push(ir::AbiParam::new(ir::types::I64));
            let id = module.declare_function(
                "__ember_main",
                Linkage::Export,
                &s,
            )?;
            fn_ids.insert("main".into(), id);
        } else {
            let mut s = module.make_signature();
            for _ in &sig.params {
                s.params.push(ir::AbiParam::new(ir::types::I64));
            }
            s.returns.push(ir::AbiParam::new(ir::types::I64));
            // Export (not Local) so fn names survive the final link.
            // Stripped locals make lldb backtraces useless — you see
            // `???` for every frame. As Export they land in the
            // global symbol table and show up in `nm`, in backtraces,
            // and anywhere `lldb` resolves pc → symbol.
            let id = module.declare_function(name, Linkage::Export, &s)?;
            fn_ids.insert(name.clone(), id);
        }
    }

    // Pass 2: define each fn's body. Collect DWARF metadata as we
    // go — SourceLoc info is on each fn's compiled_code and the
    // buffer length gives us the fn's code size for high_pc.
    let mut dbg_fns: Vec<dwarf::DbgFn> = Vec::new();
    for (name, body) in &program.fn_bodies {
        let sig_info = program.fns.get(name).expect("fn sig missing");
        let fn_id = fn_ids[name];

        let mut s = module.make_signature();
        for _ in &sig_info.params {
            s.params.push(ir::AbiParam::new(ir::types::I64));
        }
        s.returns.push(ir::AbiParam::new(ir::types::I64));

        let mut ctx = Context::new();
        ctx.func.signature = s;

        {
            let mut fb_ctx = FunctionBuilderContext::new();
            let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);

            // Two-block structure so tail calls can jump back to the
            // function's start with new params (TCO). `entry` is the
            // real fn entry per cranelift (takes fn signature params).
            // `loop_header` has its own block params — the fn's source-
            // level params — and is the target of tail-call jumps.
            // Entry just trampolines into loop_header with initial
            // param values; loop_header is where the body lives.
            let entry = fb.create_block();
            fb.append_block_params_for_function_params(entry);
            fb.switch_to_block(entry);

            // Pre-walk the body to count tracked-resource sites
            // so the stack slot is sized exactly. Fns with no
            // tracked sites (e.g. the fib recursive hot path)
            // skip both the slot allocation and the zero-init —
            // avoids multiplying slot-init work by the call count.
            // Seed env with fn params so BinOp::Add on a Var can
            // be typed precisely (Str concat vs Int add).
            let mut count_env: HashMap<String, Ty> = HashMap::new();
            for (pname, pty) in &sig_info.params {
                count_env.insert(pname.clone(), pty.clone());
            }
            let tracked_count = count_tracked(body, program, &count_env);
            let tslot_opt = if tracked_count > 0 {
                let size = (tracked_count as u32) * 8;
                let ts = fb.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    size,
                    3,
                ));
                let zero = fb.ins().iconst(ir::types::I64, 0);
                for i in 0..tracked_count {
                    fb.ins().stack_store(zero, ts, (i * 8) as i32);
                }
                Some(ts)
            } else { None };

            let loop_header = fb.create_block();
            for _ in &sig_info.params {
                fb.append_block_param(loop_header, ir::types::I64);
            }
            let entry_args: Vec<ir::BlockArg> = fb.block_params(entry)
                .iter().map(|v| (*v).into()).collect();
            fb.ins().jump(loop_header, &entry_args);
            fb.seal_block(entry);

            fb.switch_to_block(loop_header);
            // Don't seal loop_header yet — tail-call jumps inside the
            // body will add predecessors. Seal after body is done.

            let mut lctx = LowerCtx::default();
            lctx.tracked_slot = tslot_opt;
            lctx.tracked_slot_cap = tracked_count;
            lctx.fn_name = name.clone();
            for (i, (pname, pty)) in sig_info.params.iter().enumerate() {
                let bp = fb.block_params(loop_header)[i];
                let var = lctx.fresh_var();
                fb.declare_var(var, ir::types::I64);
                fb.def_var(var, bp);
                lctx.env.insert(pname.clone(), Binding::Reg(var));
                lctx.env_ty.insert(pname.clone(), pty.clone());
            }

            let info = CgInfo {
                program,
                fn_ids: &fn_ids,
                record_layouts: &record_layouts,
                sum_layouts: &sum_layouts,
                spawn_ids,
                spawn_closure_ids,
                closure_alloc_id,
                closure_new_id,
                closure_retain_id,
                closure_release_id,
                box_retain_id,
                box_release_id,
                str_new_id,
                str_retain_id,
                str_release_id,
                str_concat_id,
                str_eq_id,
                dict_new_id,
                dict_retain_id,
                dict_release_id,
                dict_entry_fill_id,
                slot_insert_id,
                array_retain_id,
                array_release_id,
                sum_new_id,
                sum_retain_id,
                sum_release_id,
                record_new_id,
                record_retain_id,
                record_release_id,
                record_clone_id,
            };
            lower_expr_tail(
                &mut fb, &mut lctx, &mut module, &info,
                name, loop_header, body,
            ).map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;

            fb.seal_block(loop_header);
            fb.finalize();
        }

        if std::env::var("EMBER_DUMP_IR").is_ok() {
            eprintln!("=== {} ===\n{}", name, ctx.func.display());
        }
        module.define_function(fn_id, &mut ctx)?;
        // After the fn is emitted, cranelift's compiled_code still
        // carries the (pc_offset, source_line) map from Phase 8's
        // set_srcloc wiring. We harvest that here so Phase 24's
        // DWARF emitter downstream can build a .debug_line table.
        if let Some(cc) = ctx.compiled_code() {
            let mut rows: Vec<(u32, u32, u32)> = Vec::new();
            for sl in cc.buffer.get_srclocs_sorted() {
                let line = sl.loc.bits();
                if line != u32::MAX && line != 0 {
                    rows.push((sl.start, sl.end, line));
                }
            }
            let size = cc.code_buffer().len() as u64;
            dbg_fns.push(dwarf::DbgFn {
                name: name.clone(),
                fn_id,
                size,
                srclocs: rows,
            });
        }
        if std::env::var("EMBER_DUMP_LINES").is_ok() {
            if let Some(f) = dbg_fns.last() {
                if !f.srclocs.is_empty() {
                    eprintln!("--- line table: {} ---", f.name);
                    for (start, end, line) in &f.srclocs {
                        eprintln!("  pc 0x{:x}..0x{:x}  line {}", start, end, line);
                    }
                }
            }
        }
    }

    // Emit the C-ABI `main` wrapper: calls __ember_main and narrows
    // the i64 result to i32 for the process exit code.
    {
        let mut wrapper_sig = module.make_signature();
        wrapper_sig.returns.push(ir::AbiParam::new(ir::types::I32));
        let wrapper_id = module.declare_function(
            "main",
            Linkage::Export,
            &wrapper_sig,
        )?;

        let mut ctx = Context::new();
        ctx.func.signature = wrapper_sig;
        {
            let mut fb_ctx = FunctionBuilderContext::new();
            let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry = fb.create_block();
            fb.switch_to_block(entry);
            fb.seal_block(entry);

            let ember_main_id = fn_ids["main"];
            let callee = module.declare_func_in_func(ember_main_id, fb.func);
            let call = fb.ins().call(callee, &[]);
            let result = fb.inst_results(call)[0];
            let narrowed = fb.ins().ireduce(ir::types::I32, result);
            fb.ins().return_(&[narrowed]);
            fb.finalize();
        }
        module.define_function(wrapper_id, &mut ctx)?;
    }

    let mut product = module.finish();

    // Set the Mach-O build-version command so the linker stops
    // warning about "no platform load command" and downstream
    // dsymutil can attribute DWARF correctly. Only needed on
    // macOS; a no-op elsewhere since object gates this on the
    // `macho` feature and we're conditional on target_os anyway.
    #[cfg(target_os = "macos")]
    {
        use object::write::MachOBuildVersion;
        let mut bv = MachOBuildVersion::default();
        bv.platform = object::macho::PLATFORM_MACOS;
        bv.minos = 14 << 16;   // 14.0
        bv.sdk   = 14 << 16;
        product.object.set_macho_build_version(bv);
    }

    // Build the fn → object-symbol pairing gimli needs for DWARF
    // relocations. ObjectProduct.functions maps FuncId → SymbolId
    // for every defined fn; fns that compiled through
    // `module.define_function` show up here. Collect them in a
    // flat Vec so the dwarf module can index by our internal
    // position (same order we pushed onto dbg_fns).
    let mut dbg_with_syms: Vec<(dwarf::DbgFn, object::write::SymbolId)> =
        Vec::with_capacity(dbg_fns.len());
    for f in dbg_fns {
        let sym = product.function_symbol(f.fn_id);
        dbg_with_syms.push((f, sym));
    }
    if let Err(e) = dwarf::emit(&mut product.object, source_path, &dbg_with_syms) {
        eprintln!("ember-build: DWARF emit failed ({}); continuing without debug info", e);
    }

    let bytes = product.emit()?;
    std::fs::write(out_path, bytes)?;
    Ok(())
}

/// Per-function codegen state.
///
/// Bindings come in two flavors:
///  - `Reg(Variable)` for `let` bindings and inout params. The value
///    is an SSA Variable; reads use `use_var`, no address available.
///  - `Slot(StackSlot)` for `var` bindings. The value lives on the
///    stack so `&x` (Borrow) can take its address and `x = v`
///    (Assign) can write through it.
#[derive(Clone, Copy)]
enum Binding {
    Reg(Variable),
    Slot(ir::StackSlot),
}

/// Kind of a ref-counted resource tracked for scope-exit release.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ResourceKind { Closure, Box, Str, Dict, Array, Sum, Record }

#[derive(Default)]
struct LowerCtx {
    env: HashMap<String, Binding>,
    /// Ember source-level type per binding. Needed because Field
    /// access has to know the receiver's record type to find the
    /// field's offset, and cranelift's i64 values carry no such
    /// information. Populated alongside every env insert.
    env_ty: HashMap<String, Ty>,
    next_var: u32,
    /// Stack slot holding one 8-byte address per tracked resource.
    /// Allocated once at fn entry, zero-initialized. Each
    /// MakeClosure or Call-returning-Fn writes its result into
    /// the next free entry (releasing the prior entry first so
    /// TCO loops don't accumulate refs). The fn-return path
    /// iterates every entry and releases each non-zero address.
    tracked_slot: Option<ir::StackSlot>,
    /// Exact size of `tracked_slot` in slot count (not bytes).
    /// track_resource refuses to write beyond this — if a pattern
    /// hits it, count_tracked missed a case.
    tracked_slot_cap: usize,
    tracked_kinds: Vec<ResourceKind>,
    /// Current fn name + per-fn counter used to mint unique data
    /// symbols for string literals.
    fn_name: String,
    str_counter: u32,
}

impl LowerCtx {
    fn fresh_var(&mut self) -> Variable {
        let v = Variable::from_u32(self.next_var);
        self.next_var += 1;
        v
    }
}

/// Walk an expression and infer its Ember type. Used by Field to
/// find the record type of the receiver. Not a full type-checker
/// — the real checker has already accepted the program; this is
/// just a lookup pass that mirrors the shapes lower_expr handles.
fn infer_type(
    expr: &Expr,
    program: &Program,
    env_ty: &HashMap<String, Ty>,
) -> Ty {
    let expr = expr.peel();
    match expr {
        Expr::IntLit(_)  => Ty::Int,
        Expr::BoolLit(_) => Ty::Bool,
        Expr::StringLit(_) => Ty::Str,
        Expr::UnitLit    => Ty::Unit,
        Expr::Var(name)  => env_ty.get(name).cloned().unwrap_or(Ty::Never),
        Expr::Not(_)     => Ty::Bool,
        Expr::Deref(inner) => match infer_type(inner, program, env_ty) {
            Ty::Inout(_, t) => *t,
            _ => Ty::Never,
        },
        Expr::BinOp { op, lhs, .. } => match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div =>
                infer_type(lhs, program, env_ty),  // Int or String
            BinOp::Eq | BinOp::Neq | BinOp::Lt | BinOp::Leq
                | BinOp::Gt | BinOp::Geq | BinOp::And | BinOp::Or => Ty::Bool,
        },
        Expr::If { then, .. } => infer_type(then, program, env_ty),
        Expr::Let { body, .. } => infer_type(body, program, env_ty),
        Expr::Seq(items) => items.last()
            .map(|e| infer_type(e, program, env_ty))
            .unwrap_or(Ty::Unit),
        Expr::RecordLit { ty, .. } => Ty::named(ty),
        Expr::Field(recv, fname) => {
            let rty = infer_type(recv, program, env_ty);
            let rname = match &rty {
                Ty::Named(n) => n.clone(),
                Ty::Inout(_, inner) => match inner.as_ref() {
                    Ty::Named(n) => n.clone(),
                    _ => return Ty::Never,
                },
                _ => return Ty::Never,
            };
            if let Some(def) = program.records.get(&rname) {
                if let Some((_, fty)) = def.fields.iter().find(|(n, _)| n == fname) {
                    return fty.clone();
                }
            }
            Ty::Never
        }
        Expr::Call { f, .. } => program.fns.get(f)
            .map(|sig| sig.ret.clone())
            .unwrap_or(Ty::Never),
        Expr::Borrow(name) => {
            let inner = env_ty.get(name).cloned().unwrap_or(Ty::Never);
            Ty::inout(0, inner)
        }
        // `dict.entry(k)` yields an Entry<V> sum — name it so the
        // match machinery's sum-layout lookup succeeds.
        Expr::DictEntry { .. } => Ty::named("Entry"),
        // A Variant expression produces a value of its declaring
        // sum type. Good enough for propagating Ty::Named(ty) through
        // subsequent Field/Match lookups.
        Expr::Variant { ty, .. } => Ty::named(ty),
        // Match result = first arm's body type that isn't Never.
        // Checker already ensured all arms agree, so the first
        // concrete result is correct.
        Expr::Match { arms, .. } => {
            for arm in arms {
                let t = infer_type(&arm.body, program, env_ty);
                if !matches!(t, Ty::Never) { return t; }
            }
            Ty::Never
        }
        // `Apply(callee, _)` — get the callee's Fn(...) -> R return.
        Expr::Apply(callee, _) => {
            match infer_type(callee, program, env_ty) {
                Ty::Fn(_, ret) => *ret,
                _ => Ty::Never,
            }
        }
        Expr::Assign { .. } => Ty::Unit,
        Expr::For { .. } => Ty::Unit,
        Expr::Spawn(..) => Ty::named("Task"),
        Expr::SlotInsert { .. } => Ty::inout(0, Ty::Never),
        Expr::Array(items) => {
            // Mirror the checker: infer the element type from the
            // first non-Never item. Downstream For / let-bindings
            // consume this to pick the right array_get_* getter.
            let mut elem_ty: Option<Ty> = None;
            for e in items {
                let t = infer_type(e, program, env_ty);
                if elem_ty.is_none() && !matches!(t, Ty::Never) {
                    elem_ty = Some(t);
                }
            }
            Ty::array(elem_ty.unwrap_or(Ty::Never))
        }
        _ => Ty::Never,  // leftover: DictEmpty, Lambda, etc.
    }
}

/// Conservative upper bound on how many resource-tracking slots
/// a fn body needs. Walked once per fn at the top of codegen so
/// the tracked-slot stack array can be sized exactly — critical
/// for tight recursive fns like `fib` where a blanket 512-slot
/// zero-init at entry would multiply into catastrophic per-call
/// overhead.
fn count_tracked(
    expr: &Expr,
    program: &Program,
    env: &HashMap<String, Ty>,
) -> usize {
    let expr = expr.peel();
    let self_c: usize = match expr {
        Expr::StringLit(_)     => 0,  // interned; no heap alloc, no track
        Expr::RecordLit { .. } => 1,
        Expr::Variant { .. }   => 1,
        Expr::MakeClosure { .. } => 1,
        Expr::DictEmpty(_, _)  => 1,
        Expr::Array(_)         => 1,
        Expr::DictEntry { .. } => 0,
        Expr::BinOp { op, lhs, .. } if matches!(op, BinOp::Add) => {
            // Only Str `+` produces a tracked str_concat result.
            // With env threaded we can distinguish int + from str +
            // precisely; pure-int Adds (e.g. `fib(n-1)+fib(n-2)`)
            // no longer inflate the slot count. LHS type is enough —
            // the checker enforced matching operand types.
            if matches!(infer_type(lhs, program, env), Ty::Str) { 1 } else { 0 }
        }
        Expr::Call { f, .. } => {
            if f == "__var_box_new" { 1 }
            else if let Some(sig) = program.fns.get(f) {
                if return_resource_kind(&sig.ret, program).is_some() { 1 } else { 0 }
            } else { 0 }
        }
        _ => 0,
    };
    let children: usize = match expr {
        Expr::Let { name, ann, value, body, .. } => {
            // Mirror the Let special case in lower_expr: a
            // resource-ann'd Call-to-Never-returning fn adds one
            // track site at the Let boundary.
            let bound_ty = ann.clone()
                .unwrap_or_else(|| infer_type(value, program, env));
            let mut body_env = env.clone();
            body_env.insert(name.clone(), bound_ty.clone());
            let mut n = count_tracked(value, program, env)
                + count_tracked(body, program, &body_env);
            if let Some(ann_ty) = ann {
                if return_resource_kind(ann_ty, program).is_some() {
                    if let Expr::Call { f, .. } = value.peel() {
                        if let Some(sig) = program.fns.get(f) {
                            if matches!(sig.ret, Ty::Never) { n += 1; }
                        }
                    }
                }
            }
            // MVS clone slot: a record-typed Let whose rhs reads
            // from an existing binding (Var, Field, etc.) emits
            // ember_record_clone + track_resource. Mirror it here.
            if is_record_type(&bound_ty, program) && needs_record_clone(value) {
                n += 1;
            }
            n
        }
        Expr::If { cond, then, else_ } =>
            count_tracked(cond, program, env)
                + count_tracked(then, program, env)
                + count_tracked(else_, program, env),
        Expr::BinOp { lhs, rhs, .. } =>
            count_tracked(lhs, program, env) + count_tracked(rhs, program, env),
        Expr::Call { args, .. } =>
            args.iter().map(|a| count_tracked(a, program, env)).sum(),
        Expr::Apply(callee, args) =>
            count_tracked(callee, program, env)
                + args.iter().map(|a| count_tracked(a, program, env)).sum::<usize>(),
        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) =>
            items.iter().map(|e| count_tracked(e, program, env)).sum(),
        Expr::Match { scrutinee, arms } => {
            let mut n = count_tracked(scrutinee, program, env);
            // Type the scrutinee so variant-pattern binds can seed
            // the arm's env. Without this, `BinOp::Add` on a
            // pattern-bound String var falls through to Int and
            // underflows count_tracked vs. lower_expr, tripping
            // the `tracked-slot overflow` guard.
            let scrut_ty = infer_type(scrutinee, program, env);
            let sum_name = match &scrut_ty {
                Ty::Named(n) => Some(n.clone()),
                Ty::Inout(_, inner) => match inner.as_ref() {
                    Ty::Named(n) => Some(n.clone()),
                    _ => None,
                },
                _ => None,
            };
            for arm in arms {
                let mut body_env = env.clone();
                if let (Some(tname), Pattern::Variant { variant, sub }) =
                    (&sum_name, &arm.pat)
                {
                    if let Some(def) = program.types.get(tname) {
                        if let Some((_, arg_tys)) = def.variants.iter()
                            .find(|(v, _)| v == variant)
                        {
                            for (pat, aty) in sub.iter().zip(arg_tys.iter()) {
                                if let Pattern::Bind(bname) = pat {
                                    body_env.insert(bname.clone(), aty.clone());
                                }
                            }
                        }
                    }
                }
                n += count_tracked(&arm.body, program, &body_env);
                if let Pattern::Variant { sub, .. } = &arm.pat {
                    for sp in sub {
                        if matches!(sp, Pattern::StringLit(_)) { n += 1; }
                    }
                }
            }
            n
        }
        Expr::Field(recv, _) => count_tracked(recv, program, env),
        Expr::Not(e) | Expr::Deref(e) | Expr::Throw(e) =>
            count_tracked(e, program, env),
        Expr::Assign { target, value } => {
            let mut n = count_tracked(value, program, env);
            // Mirror the lower_expr Assign branch's MVS clone gate.
            let eff_ty = match env.get(target) {
                Some(Ty::Inout(_, inner)) => Some((**inner).clone()),
                other => other.cloned(),
            };
            if let Some(t) = eff_ty {
                if is_record_type(&t, program) && needs_record_clone(value) {
                    n += 1;
                }
            }
            n
        }
        Expr::Variant { args, .. } | Expr::Spawn(_, args) =>
            args.iter().map(|a| count_tracked(a, program, env)).sum(),
        Expr::RecordLit { fields, .. } =>
            fields.iter().map(|(_, v)| count_tracked(v, program, env)).sum(),
        Expr::MakeClosure { captures, .. } =>
            captures.iter().map(|c| count_tracked(c, program, env)).sum(),
        Expr::DictEntry { key, .. } => count_tracked(key, program, env),
        Expr::SlotInsert { value, .. } => count_tracked(value, program, env),
        Expr::For { var, var_ty, iter, body } => {
            let elem_ty = if let Some(t) = var_ty {
                t.clone()
            } else {
                let iter_ty = infer_type(iter, program, env);
                match iter_ty.array_elem() {
                    Some(Ty::Never) => Ty::Int,
                    Some(other) => other,
                    None => Ty::Int,
                }
            };
            let mut body_env = env.clone();
            body_env.insert(var.clone(), elem_ty.clone());
            let self_slot = if matches!(&elem_ty,
                Ty::Str
                | Ty::Dict(..))
                || matches!(&elem_ty, Ty::Named(n) if
                    program.records.contains_key(n) || program.types.contains_key(n))
            { 1 } else { 0 };
            count_tracked(iter, program, env)
                + count_tracked(body, program, &body_env)
                + self_slot
        }
        _ => 0,
    };
    self_c + children
}

/// Read-only codegen context bundled for threading through
/// lower_expr. Avoids blowing up the fn signature with every new
/// piece of info we need.
struct CgInfo<'a> {
    program: &'a Program,
    fn_ids: &'a HashMap<String, cranelift_module::FuncId>,
    record_layouts: &'a HashMap<String, RecordLayout>,
    sum_layouts: &'a HashMap<String, SumLayout>,
    /// FuncIds for ember_spawn_N variants. Indexed by arity.
    /// Used by Expr::Spawn lowering specifically — spawn isn't a
    /// callable fn at the source level, so it's not in fn_ids.
    spawn_ids: [cranelift_module::FuncId; 4],
    /// FuncIds for ember_spawn_closure_N. Indexed by the closure's
    /// user-facing arity (0..=3).
    spawn_closure_ids: [cranelift_module::FuncId; 4],
    /// FuncId for the closure-env allocator. Legacy; new code uses
    /// `closure_new_id`.
    closure_alloc_id: cranelift_module::FuncId,
    closure_new_id:      cranelift_module::FuncId,
    closure_retain_id:   cranelift_module::FuncId,
    closure_release_id:  cranelift_module::FuncId,
    box_retain_id:       cranelift_module::FuncId,
    box_release_id:      cranelift_module::FuncId,
    str_new_id:          cranelift_module::FuncId,
    str_retain_id:       cranelift_module::FuncId,
    str_release_id:      cranelift_module::FuncId,
    str_concat_id:       cranelift_module::FuncId,
    str_eq_id:           cranelift_module::FuncId,
    dict_new_id:         cranelift_module::FuncId,
    dict_retain_id:      cranelift_module::FuncId,
    dict_release_id:     cranelift_module::FuncId,
    dict_entry_fill_id:  cranelift_module::FuncId,
    slot_insert_id:      cranelift_module::FuncId,
    array_retain_id:     cranelift_module::FuncId,
    array_release_id:    cranelift_module::FuncId,
    sum_new_id:          cranelift_module::FuncId,
    sum_retain_id:       cranelift_module::FuncId,
    sum_release_id:      cranelift_module::FuncId,
    record_new_id:       cranelift_module::FuncId,
    record_retain_id:    cranelift_module::FuncId,
    record_release_id:   cranelift_module::FuncId,
    record_clone_id:     cranelift_module::FuncId,
}

/// Lower an expression to cranelift IR. Returns the i64 value the
/// expression evaluates to. `module` is borrowed mutably because
/// Expr::Call needs to import callees; `info` is read-only and
/// bundles Program + fn_ids + record_layouts.
fn lower_expr(
    fb: &mut FunctionBuilder,
    ctx: &mut LowerCtx,
    module: &mut ObjectModule,
    info: &CgInfo,
    expr: &Expr,
) -> Result<ir::Value, String> {
    // Tag IR instructions with the source line via SourceLoc so
    // downstream DWARF emission (future work) has pc → line data to
    // consume. cranelift-object doesn't emit .debug_line itself,
    // but set_srcloc records the info on each ir::Inst — enough
    // for a gimli-based post-pass or alternate driver to produce
    // real line tables without re-walking the AST.
    if let Expr::Spanned(line, _) = expr {
        fb.set_srcloc(ir::SourceLoc::new(*line));
    }
    let expr = expr.peel();
    match expr {
        Expr::IntLit(n) => Ok(fb.ins().iconst(ir::types::I64, *n)),

        Expr::StringLit(s) => {
            // Emit the full string block (`[rc][len][bytes]`) as a
            // static data symbol with `rc = i64::MAX` (the runtime's
            // immortal sentinel). Return `block + 16` — the same
            // user-visible pointer a heap-allocated string has, so
            // all downstream code (str_concat, str_len, str_eq, etc.)
            // works unchanged. Retain/release short-circuit on the
            // sentinel, so literals cost no allocation and no atomic
            // ops. We also skip track_resource: interned strings
            // never need releasing.
            let bytes = s.as_bytes();
            let len = bytes.len();
            let mut block = Vec::with_capacity(16 + len);
            block.extend_from_slice(&i64::MAX.to_le_bytes());
            block.extend_from_slice(&(len as i64).to_le_bytes());
            block.extend_from_slice(bytes);

            let sym = format!("__str_{}_{}",
                ctx.fn_name, ctx.str_counter);
            ctx.str_counter += 1;
            // writable=true so the linker places it in .data rather
            // than .rodata — belt-and-suspenders: the sentinel check
            // already prevents atomic writes, but a bug could still
            // try, and a store to .rodata would SIGBUS.
            let data_id = module.declare_data(
                &sym, Linkage::Local, true, false
            ).map_err(|e| format!("declare_data: {}", e))?;
            let mut desc = DataDescription::new();
            desc.define(block.into_boxed_slice());
            // Runtime reads block+0 as *const i64 (rc) and block+8 as
            // *mut i64 (len). Without explicit alignment the linker
            // places the bytes byte-aligned, which rustc 1.91's
            // debug UB check catches as a misaligned dereference.
            desc.set_align(8);
            module.define_data(data_id, &desc)
                .map_err(|e| format!("define_data: {}", e))?;

            let gv = module.declare_data_in_func(data_id, fb.func);
            let base = fb.ins().global_value(ir::types::I64, gv);
            let sixteen = fb.ins().iconst(ir::types::I64, 16);
            let s_val = fb.ins().iadd(base, sixteen);
            Ok(s_val)
        }

        // Bool is represented as I64 (0 or 1) for uniformity — makes
        // If branches type-compatible with Int branches without any
        // extension/truncation dance. The checker already ensured
        // Bool doesn't flow into Int-expecting sites.
        Expr::BoolLit(b) => Ok(fb.ins().iconst(ir::types::I64, if *b { 1 } else { 0 })),

        Expr::UnitLit => Ok(fb.ins().iconst(ir::types::I64, 0)),

        Expr::BinOp { op, lhs, rhs } => {
            // Check LHS type to dispatch. Str operands use the
            // runtime string helpers; everything else uses native
            // integer ops. The checker already enforced matching
            // operand types, so LHS's type is enough.
            let lhs_ty = infer_type(lhs, info.program, &ctx.env_ty);
            let l = lower_expr(fb, ctx, module, info, lhs)?;
            let r = lower_expr(fb, ctx, module, info, rhs)?;
            if matches!(lhs_ty, Ty::Str) {
                return Ok(match op {
                    BinOp::Add => {
                        let cref = module.declare_func_in_func(
                            info.str_concat_id, fb.func);
                        let c = fb.ins().call(cref, &[l, r]);
                        let new_s = fb.inst_results(c)[0];
                        track_resource(fb, ctx, info, module, new_s,
                            ResourceKind::Str)?;
                        new_s
                    }
                    BinOp::Eq => {
                        let eref = module.declare_func_in_func(
                            info.str_eq_id, fb.func);
                        let c = fb.ins().call(eref, &[l, r]);
                        fb.inst_results(c)[0]
                    }
                    BinOp::Neq => {
                        let eref = module.declare_func_in_func(
                            info.str_eq_id, fb.func);
                        let c = fb.ins().call(eref, &[l, r]);
                        let eq = fb.inst_results(c)[0];
                        let one = fb.ins().iconst(ir::types::I64, 1);
                        fb.ins().bxor(eq, one)
                    }
                    other => return Err(format!(
                        "BinOp {:?} not supported on strings", other)),
                });
            }
            Ok(match op {
                BinOp::Add => fb.ins().iadd(l, r),
                BinOp::Sub => fb.ins().isub(l, r),
                BinOp::Mul => fb.ins().imul(l, r),
                BinOp::Div => fb.ins().sdiv(l, r),
                BinOp::Eq  => icmp_as_i64(fb, IntCC::Equal, l, r),
                BinOp::Neq => icmp_as_i64(fb, IntCC::NotEqual, l, r),
                BinOp::Lt  => icmp_as_i64(fb, IntCC::SignedLessThan, l, r),
                BinOp::Leq => icmp_as_i64(fb, IntCC::SignedLessThanOrEqual, l, r),
                BinOp::Gt  => icmp_as_i64(fb, IntCC::SignedGreaterThan, l, r),
                BinOp::Geq => icmp_as_i64(fb, IntCC::SignedGreaterThanOrEqual, l, r),
                // Non-short-circuit &&/||; acceptable for v0 since the
                // language so far has no side effects inside expressions.
                BinOp::And => fb.ins().band(l, r),
                BinOp::Or  => fb.ins().bor(l, r),
            })
        }

        Expr::Not(inner) => {
            let v = lower_expr(fb, ctx, module, info, inner)?;
            let zero = fb.ins().iconst(ir::types::I64, 0);
            Ok(icmp_as_i64(fb, IntCC::Equal, v, zero))
        }

        Expr::Deref(inner) => {
            // *x — load i64 from the pointer that is x's value.
            let addr = lower_expr(fb, ctx, module, info, inner)?;
            Ok(fb.ins().load(ir::types::I64, ir::MemFlags::new(), addr, 0))
        }

        Expr::Spawn(name, args) => {
            // Two paths:
            //   1. `name` names a local Fn-typed binding → spawn
            //      a closure value (zero-arg only in v1).
            //   2. `name` names a global fn → direct fn-pointer
            //      spawn via one of the ember_spawn_N variants.
            if ctx.env.contains_key(name) {
                if args.len() > 3 {
                    return Err(format!(
                        "spawn `{}`: v1 caps closure spawn at 3 args (got {})",
                        name, args.len()));
                }
                let binding = ctx.env.get(name).copied().unwrap();
                let fat = match binding {
                    Binding::Reg(var)   => fb.use_var(var),
                    Binding::Slot(slot) => fb.ins().stack_load(ir::types::I64, slot, 0),
                };
                let mut call_args = vec![fat];
                for a in args {
                    call_args.push(lower_expr(fb, ctx, module, info, a)?);
                }
                let spawn_ref = module.declare_func_in_func(
                    info.spawn_closure_ids[args.len()], fb.func);
                let call = fb.ins().call(spawn_ref, &call_args);
                return Ok(fb.inst_results(call)[0]);
            }

            if args.len() > 3 {
                return Err(format!(
                    "spawn {}: v1 supports up to 3 args (got {})", name, args.len()));
            }
            let target_id = info.fn_ids.get(name).copied()
                .ok_or_else(|| format!("spawn: no compiled fn `{}`", name))?;
            let target_ref = module.declare_func_in_func(target_id, fb.func);
            let fn_addr = fb.ins().func_addr(ir::types::I64, target_ref);

            let mut arg_vals = vec![fn_addr];
            for a in args {
                arg_vals.push(lower_expr(fb, ctx, module, info, a)?);
            }

            let spawn_id = info.spawn_ids[args.len()];
            let spawn_ref = module.declare_func_in_func(spawn_id, fb.func);
            let call = fb.ins().call(spawn_ref, &arg_vals);
            Ok(fb.inst_results(call)[0])
        }

        Expr::If { cond, then, else_ } => {
            let cond_val = lower_expr(fb, ctx, module, info, cond)?;
            let then_block = fb.create_block();
            let else_block = fb.create_block();
            let cont_block = fb.create_block();
            fb.append_block_param(cont_block, ir::types::I64);

            fb.ins().brif(cond_val, then_block, &[], else_block, &[]);

            fb.switch_to_block(then_block);
            fb.seal_block(then_block);
            let then_val = lower_expr(fb, ctx, module, info, then)?;
            fb.ins().jump(cont_block, &[then_val.into()]);

            fb.switch_to_block(else_block);
            fb.seal_block(else_block);
            let else_val = lower_expr(fb, ctx, module, info, else_)?;
            fb.ins().jump(cont_block, &[else_val.into()]);

            fb.switch_to_block(cont_block);
            fb.seal_block(cont_block);
            Ok(fb.block_params(cont_block)[0])
        }

        Expr::For { var, var_ty, iter, body } => {
            // Lower an index loop over an Array. The loop variable
            // lives in a fresh cranelift Variable; iter pointer +
            // length read once (no re-evaluation per iteration).
            //
            // Element type precedence:
            //   1. Explicit `for x: T in arr` annotation.
            //   2. Array<T>'s T inferred from the iter's type.
            //   3. Fallback: Int (legacy unparameterized Array).
            //
            // Element type determines the runtime getter:
            //   - Int / Bool / Unit: array_get_int.
            //   - Str: array_get_str (caller owns +1 string ref).
            //   - Anything else (user sum / record / dict / closure):
            //     array_get, which retains by the array's value_kind.
            let elem_ty = if let Some(t) = var_ty {
                t.clone()
            } else {
                let iter_ty = infer_type(iter, info.program, &ctx.env_ty);
                match iter_ty.array_elem() {
                    Some(Ty::Never) => Ty::Int,
                    Some(other) => other,
                    None => Ty::Int,
                }
            };
            let (getter_name, track_kind) = match &elem_ty {
                Ty::Str =>
                    ("array_get_str", Some(ResourceKind::Str)),
                Ty::Named(n) if info.program.records.contains_key(n) =>
                    ("array_get", Some(ResourceKind::Record)),
                Ty::Named(n) if info.program.types.contains_key(n) =>
                    ("array_get", Some(ResourceKind::Sum)),
                Ty::Dict(..) =>
                    ("array_get", Some(ResourceKind::Dict)),
                _ => ("array_get_int", None),
            };
            let arr_val = lower_expr(fb, ctx, module, info, iter)?;
            let len_id = info.fn_ids.get("array_len").copied()
                .ok_or_else(|| "for: array_len missing".to_string())?;
            let get_id = info.fn_ids.get(getter_name).copied()
                .ok_or_else(|| format!("for: {} missing", getter_name))?;
            let lref = module.declare_func_in_func(len_id, fb.func);
            let lc = fb.ins().call(lref, &[arr_val]);
            let n = fb.inst_results(lc)[0];

            let i_var = ctx.fresh_var();
            fb.declare_var(i_var, ir::types::I64);
            let zero = fb.ins().iconst(ir::types::I64, 0);
            fb.def_var(i_var, zero);

            let header = fb.create_block();
            let body_block = fb.create_block();
            let exit = fb.create_block();

            fb.ins().jump(header, &[]);
            fb.switch_to_block(header);
            let i_now = fb.use_var(i_var);
            let at_end = fb.ins().icmp(IntCC::SignedGreaterThanOrEqual, i_now, n);
            fb.ins().brif(at_end, exit, &[], body_block, &[]);

            fb.switch_to_block(body_block);
            fb.seal_block(body_block);
            let i_cur = fb.use_var(i_var);
            let gref = module.declare_func_in_func(get_id, fb.func);
            let gc = fb.ins().call(gref, &[arr_val, i_cur]);
            let x_val = fb.inst_results(gc)[0];
            if let Some(k) = track_kind {
                track_resource(fb, ctx, info, module, x_val, k)?;
            }
            let x_loc = ctx.fresh_var();
            fb.declare_var(x_loc, ir::types::I64);
            fb.def_var(x_loc, x_val);
            let prev = ctx.env.insert(var.clone(), Binding::Reg(x_loc));
            let prev_ty = ctx.env_ty.insert(var.clone(), elem_ty.clone());
            let _ = lower_expr(fb, ctx, module, info, body)?;
            match prev { Some(o) => { ctx.env.insert(var.clone(), o); },
                         None    => { ctx.env.remove(var); } }
            match prev_ty { Some(o) => { ctx.env_ty.insert(var.clone(), o); },
                            None    => { ctx.env_ty.remove(var); } }
            let one = fb.ins().iconst(ir::types::I64, 1);
            let i_next = fb.ins().iadd(i_cur, one);
            fb.def_var(i_var, i_next);
            fb.ins().jump(header, &[]);

            fb.seal_block(header);
            fb.switch_to_block(exit);
            fb.seal_block(exit);
            Ok(fb.ins().iconst(ir::types::I64, 0))
        }

        Expr::Let { name, ann, value, body, mutable } => {
            let mut val = lower_expr(fb, ctx, module, info, value)?;
            let value_ty = ann.clone()
                .unwrap_or_else(|| infer_type(value, info.program, &ctx.env_ty));

            // Special case: generic calls like `array_get(a, i)`
            // whose sig.ret is Ty::Never but whose actual runtime
            // return is a resource. The runtime has already
            // retained by the array's value_kind; we need to
            // track the result so it's released at fn exit.
            // Triggered by: Let with a resource-typed ann on a
            // Call that returns Ty::Never.
            if let Some(ann_ty) = ann.as_ref() {
                if let Some(k) = return_resource_kind(ann_ty, info.program) {
                    if let Expr::Call { f, .. } = value.peel() {
                        if let Some(sig) = info.program.fns.get(f) {
                            if matches!(sig.ret, Ty::Never) {
                                track_resource(fb, ctx, info, module, val, k)?;
                            }
                        }
                    }
                }
            }

            // MVS: `let y = x` on a record produces an independent
            // copy, not an alias. Detects record-typed value whose
            // source is a Var or Field (i.e. a reference into an
            // existing record somewhere). RecordLit / Call / Apply
            // results are already fresh rc=1 blocks — skip the
            // clone there.
            if is_record_type(&value_ty, info.program)
                && needs_record_clone(value)
            {
                val = clone_record(fb, ctx, info, module, val)?;
            }

            let binding = if *mutable {
                let slot = fb.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot, 8, 3,
                ));
                fb.ins().stack_store(val, slot, 0);
                Binding::Slot(slot)
            } else {
                let var = ctx.fresh_var();
                fb.declare_var(var, ir::types::I64);
                fb.def_var(var, val);
                Binding::Reg(var)
            };
            let prev = ctx.env.insert(name.clone(), binding);
            let prev_ty = ctx.env_ty.insert(name.clone(), value_ty);
            let body_val = lower_expr(fb, ctx, module, info, body)?;
            match prev {
                Some(old) => { ctx.env.insert(name.clone(), old); }
                None      => { ctx.env.remove(name); }
            }
            match prev_ty {
                Some(old) => { ctx.env_ty.insert(name.clone(), old); }
                None      => { ctx.env_ty.remove(name); }
            }
            Ok(body_val)
        }

        Expr::Var(name) => {
            let binding = ctx.env.get(name).copied()
                .ok_or_else(|| format!("undefined binding: {}", name))?;
            Ok(match binding {
                Binding::Reg(var)   => fb.use_var(var),
                Binding::Slot(slot) => fb.ins().stack_load(ir::types::I64, slot, 0),
            })
        }

        Expr::Assign { target, value } => {
            let mut val = lower_expr(fb, ctx, module, info, value)?;
            let target_ty = ctx.env_ty.get(target).cloned();
            // MVS: assigning a record-valued expression that reads
            // from another binding (Var/Field) produces a copy, so
            // `y = x` doesn't alias. Target's declared type drives
            // the check — an `inout R` target unwraps to R.
            let eff_ty = match &target_ty {
                Some(Ty::Inout(_, inner)) => Some((**inner).clone()),
                other => other.clone(),
            };
            if let Some(t) = &eff_ty {
                if is_record_type(t, info.program) && needs_record_clone(value) {
                    val = clone_record(fb, ctx, info, module, val)?;
                }
            }
            let binding = ctx.env.get(target).copied()
                .ok_or_else(|| format!("undefined binding: {}", target))?;
            match binding {
                Binding::Slot(slot) => {
                    // Stack slot — plain overwrite. If the slot's
                    // type is a resource, retain/release balancing
                    // is done at fn-exit via the tracked_slot
                    // machinery, not here.
                    fb.ins().stack_store(val, slot, 0);
                    Ok(fb.ins().iconst(ir::types::I64, 0))
                }
                Binding::Reg(var) => {
                    // Reg holds an i64 address — an inout param or
                    // a synthetic ref-capture local, or a
                    // match-bound Occupied payload. Store through
                    // the address.
                    //
                    // If the address points to a resource
                    // (the binding's type is `inout R`), retain
                    // the incoming value and release the value
                    // already at the slot so the refcount at the
                    // pointed-to location stays balanced.
                    let addr = fb.use_var(var);
                    let inner_ty = match ctx.env_ty.get(target) {
                        Some(Ty::Inout(_, inner)) => Some((**inner).clone()),
                        _ => None,
                    };
                    let kind = inner_ty.as_ref()
                        .and_then(|t| return_resource_kind(t, info.program));
                    if let Some(k) = kind {
                        let retain_id = match k {
                            ResourceKind::Closure => info.closure_retain_id,
                            ResourceKind::Box     => info.box_retain_id,
                            ResourceKind::Str     => info.str_retain_id,
                            ResourceKind::Dict    => info.dict_retain_id,
                            ResourceKind::Array   => info.array_retain_id,
                            ResourceKind::Sum     => info.sum_retain_id,
                            ResourceKind::Record  => info.record_retain_id,
                        };
                        let release_id = match k {
                            ResourceKind::Closure => info.closure_release_id,
                            ResourceKind::Box     => info.box_release_id,
                            ResourceKind::Str     => info.str_release_id,
                            ResourceKind::Dict    => info.dict_release_id,
                            ResourceKind::Array   => info.array_release_id,
                            ResourceKind::Sum     => info.sum_release_id,
                            ResourceKind::Record  => info.record_release_id,
                        };
                        let rref = module.declare_func_in_func(retain_id, fb.func);
                        fb.ins().call(rref, &[val]);
                        let old = fb.ins().load(
                            ir::types::I64, ir::MemFlags::new(), addr, 0);
                        let rlref = module.declare_func_in_func(release_id, fb.func);
                        fb.ins().call(rlref, &[old]);
                    }
                    fb.ins().store(ir::MemFlags::new(), val, addr, 0);
                    Ok(fb.ins().iconst(ir::types::I64, 0))
                }
            }
        }

        Expr::Borrow(name) => {
            let binding = ctx.env.get(name).copied()
                .ok_or_else(|| format!("undefined binding: {}", name))?;
            match binding {
                Binding::Slot(slot) => {
                    // Fresh borrow: take the address of the stack slot.
                    // Pointer-sized i64 on host archs we care about.
                    Ok(fb.ins().stack_addr(ir::types::I64, slot, 0))
                }
                Binding::Reg(var) => {
                    // Reborrow: inout params live in Reg Variables
                    // holding the i64 address. Just pass the address
                    // through — no stack slot involved, exclusivity
                    // was already checked.
                    Ok(fb.use_var(var))
                }
            }
        }

        Expr::Seq(items) => {
            if items.is_empty() {
                return Err("empty Seq (checker should have caught)".into());
            }
            let mut last = None;
            for e in items {
                last = Some(lower_expr(fb, ctx, module, info, e)?);
            }
            Ok(last.unwrap())
        }

        Expr::RecordLit { ty, fields } => {
            let layout = info.record_layouts.get(ty).cloned()
                .ok_or_else(|| format!(
                    "no layout for record `{}` (unregistered?)", ty))?;
            let def = info.program.records.get(ty)
                .ok_or_else(|| format!("record `{}` not registered", ty))?;
            let n_fields = def.fields.len();
            if n_fields > 16 {
                return Err(format!(
                    "v1: record `{}` has {} fields (>16 cap)", ty, n_fields));
            }

            // Build per-field resource bitmap from the declared
            // field types — same encoding as the closure-env /
            // sum bitmap (4 bits per slot).
            let mut bitmap: u64 = 0;
            for (i, (_, fty)) in def.fields.iter().enumerate() {
                let code: u64 = match return_resource_kind(fty, info.program) {
                    Some(ResourceKind::Box)     => 1,
                    Some(ResourceKind::Closure) => 2,
                    Some(ResourceKind::Str)     => 3,
                    Some(ResourceKind::Dict)    => 4,
                    Some(ResourceKind::Array)   => 5,
                    Some(ResourceKind::Sum)     => 6,
                    Some(ResourceKind::Record)  => 7,
                    None => 0,
                };
                bitmap |= code << (i * 4);
            }

            let n_val = fb.ins().iconst(ir::types::I64, n_fields as i64);
            let bm_val = fb.ins().iconst(ir::types::I64, bitmap as i64);
            let new_ref = module.declare_func_in_func(
                info.record_new_id, fb.func);
            let call = fb.ins().call(new_ref, &[n_val, bm_val]);
            let rec_ptr = fb.inst_results(call)[0];

            // Evaluate each field and store at its declared offset.
            // Resource fields get retained so the record holds its
            // own ref, released by record_release at drop.
            for (fname, fexpr) in fields {
                let val = lower_expr(fb, ctx, module, info, fexpr)?;
                let offset = layout.fields.get(fname).copied()
                    .ok_or_else(|| format!(
                        "no field `{}` on record `{}`", fname, ty))?;
                let idx = def.fields.iter().position(|(n, _)| n == fname)
                    .ok_or_else(|| format!("field `{}` not in def", fname))?;
                let code = (bitmap >> (idx * 4)) & 0b1111;
                let retain_id = match code {
                    1 => Some(info.box_retain_id),
                    2 => Some(info.closure_retain_id),
                    3 => Some(info.str_retain_id),
                    4 => Some(info.dict_retain_id),
                    5 => Some(info.array_retain_id),
                    6 => Some(info.sum_retain_id),
                    7 => Some(info.record_retain_id),
                    _ => None,
                };
                let stored = if let Some(id) = retain_id {
                    let r = module.declare_func_in_func(id, fb.func);
                    let c = fb.ins().call(r, &[val]);
                    fb.inst_results(c)[0]
                } else {
                    val
                };
                fb.ins().store(
                    ir::MemFlags::new(), stored, rec_ptr, offset as i32);
            }

            track_resource(fb, ctx, info, module, rec_ptr, ResourceKind::Record)?;
            Ok(rec_ptr)
        }

        Expr::Field(recv, fname) => {
            let recv_ty = infer_type(recv, info.program, &ctx.env_ty);
            let rec_name = match &recv_ty {
                Ty::Named(n) => n.clone(),
                Ty::Inout(_, inner) => match inner.as_ref() {
                    Ty::Named(n) => n.clone(),
                    _ => return Err(format!(
                        "Field: non-record inout receiver: {:?}", recv_ty)),
                },
                _ => return Err(format!(
                    "Field: non-record receiver: {:?}", recv_ty)),
            };
            let layout = info.record_layouts.get(&rec_name)
                .ok_or_else(|| format!(
                    "Field: no layout for `{}`", rec_name))?;
            let offset = layout.fields.get(fname).copied()
                .ok_or_else(|| format!(
                    "Field: no `{}` on `{}`", fname, rec_name))?;
            let addr = lower_expr(fb, ctx, module, info, recv)?;
            Ok(fb.ins().load(
                ir::types::I64,
                ir::MemFlags::new(),
                addr,
                offset as i32,
            ))
        }

        Expr::Variant { ty, variant, args } => {
            if ty == "_" {
                return Err(format!(
                    "`.{}`: write `Type::{}(...)` for v1 (bidirectional typing is future work)",
                    variant, variant));
            }
            let layout = info.sum_layouts.get(ty).cloned()
                .ok_or_else(|| format!("unknown sum type `{}`", ty))?;
            let tag = layout.tags.get(variant).copied()
                .ok_or_else(|| format!(
                    "unknown variant `{}` of `{}`", variant, ty))?;

            // Per-slot resource kind for the bitmap. Derived from
            // the TypeDef's declared payload types.
            let tdef = info.program.types.get(ty)
                .ok_or_else(|| format!("sum type `{}` not registered", ty))?;
            let (_, payload_tys) = tdef.variants.iter()
                .find(|(n, _)| n == variant)
                .ok_or_else(|| format!(
                    "variant `{}` not found on `{}`", variant, ty))?;
            if payload_tys.len() != args.len() {
                return Err(format!(
                    "variant `{}::{}` expects {} payload(s), got {}",
                    ty, variant, payload_tys.len(), args.len()));
            }
            if args.len() > 8 {
                return Err(format!(
                    "v1: variants support at most 8 payloads (got {} in `{}::{}`)",
                    args.len(), ty, variant));
            }

            let mut bitmap: u64 = 0;
            for (i, pty) in payload_tys.iter().enumerate() {
                let code: u64 = match return_resource_kind(pty, info.program) {
                    Some(ResourceKind::Box)     => 1,
                    Some(ResourceKind::Closure) => 2,
                    Some(ResourceKind::Str)     => 3,
                    Some(ResourceKind::Dict)    => 4,
                    Some(ResourceKind::Array)   => 5,
                    Some(ResourceKind::Sum)     => 6,
                    Some(ResourceKind::Record)  => 7,
                    None => 0,
                };
                bitmap |= code << (i * 4);
            }

            // Evaluate payloads (up to 8; pad rest with zero).
            let zero = fb.ins().iconst(ir::types::I64, 0);
            let mut payloads = [zero; 8];
            for (i, a) in args.iter().enumerate() {
                payloads[i] = lower_expr(fb, ctx, module, info, a)?;
            }

            let n_slots = fb.ins().iconst(ir::types::I64, args.len() as i64);
            let bitmap_v = fb.ins().iconst(ir::types::I64, bitmap as i64);
            let tag_val  = fb.ins().iconst(ir::types::I64, tag);
            let new_ref = module.declare_func_in_func(
                info.sum_new_id, fb.func);
            let call = fb.ins().call(new_ref, &[
                n_slots, bitmap_v, tag_val,
                payloads[0], payloads[1], payloads[2], payloads[3],
                payloads[4], payloads[5], payloads[6], payloads[7],
            ]);
            let sum_ptr = fb.inst_results(call)[0];
            track_resource(fb, ctx, info, module, sum_ptr, ResourceKind::Sum)?;
            Ok(sum_ptr)
        }

        Expr::Match { scrutinee, arms } => {
            lower_match(fb, ctx, module, info, scrutinee, arms)
        }

        Expr::Call { f, args } => {
            // Fast path: global fn with a known FuncId — direct call.
            // Fall-through: `f` names a local binding of `Fn(...)`
            // type (e.g. a lambda param). Emit an indirect call using
            // the local's i64 value as the code pointer.
            if let Some(fn_id) = info.fn_ids.get(f).copied() {
                let mut arg_vals = Vec::with_capacity(args.len());
                for a in args {
                    arg_vals.push(lower_expr(fb, ctx, module, info, a)?);
                }
                let callee = module.declare_func_in_func(fn_id, fb.func);
                let call = fb.ins().call(callee, &arg_vals);
                let rets = fb.inst_results(call);
                let ret_val = if rets.is_empty() {
                    fb.ins().iconst(ir::types::I64, 0)
                } else {
                    rets[0]
                };
                // Track ownership of resource-returning calls so
                // they get released at fn-exit.
                if f == "__var_box_new" {
                    track_resource(fb, ctx, info, module, ret_val, ResourceKind::Box)?;
                } else if let Some(sig) = info.program.fns.get(f) {
                    if let Some(k) = return_resource_kind(&sig.ret, info.program) {
                        track_resource(fb, ctx, info, module, ret_val, k)?;
                    }
                }
                Ok(ret_val)
            } else if ctx.env.contains_key(f) {
                // Local Fn-typed binding — fat pointer. Load
                // fn_ptr + env_ptr, call_indirect with env-first.
                let binding = ctx.env.get(f).copied().unwrap();
                let fat = match binding {
                    Binding::Reg(var)   => fb.use_var(var),
                    Binding::Slot(slot) => fb.ins().stack_load(ir::types::I64, slot, 0),
                };
                let fn_ptr  = fb.ins().load(
                    ir::types::I64, ir::MemFlags::new(), fat, 0);
                let env_ptr = fb.ins().load(
                    ir::types::I64, ir::MemFlags::new(), fat, 8);
                let mut arg_vals = Vec::with_capacity(args.len() + 1);
                arg_vals.push(env_ptr);
                for a in args {
                    arg_vals.push(lower_expr(fb, ctx, module, info, a)?);
                }
                let mut sig = module.make_signature();
                for _ in 0..=args.len() {
                    sig.params.push(ir::AbiParam::new(ir::types::I64));
                }
                sig.returns.push(ir::AbiParam::new(ir::types::I64));
                let sig_ref = fb.import_signature(sig);
                let call = fb.ins().call_indirect(sig_ref, fn_ptr, &arg_vals);
                let rets = fb.inst_results(call);
                if rets.is_empty() {
                    Ok(fb.ins().iconst(ir::types::I64, 0))
                } else {
                    Ok(rets[0])
                }
            } else {
                Err(format!("call to `{}`: no body compiled (stdlib stub?)", f))
            }
        }

        Expr::Lambda(_, _) => Err(
            "Lambda reached codegen: closure-lifting pass should have \
             rewritten it to MakeClosure. Compiler bug.".into()),

        Expr::MakeClosure { fn_name, captures, bitmap } => {
            // Allocate a single ref-counted closure block via
            // ember_closure_new(n_slots, bitmap). The runtime sets
            // refcount=1 and records slot_count+bitmap in the header.
            // We then fill in fn_ptr, env_ptr, and each capture slot.
            let fn_id = info.fn_ids.get(fn_name).copied()
                .ok_or_else(|| format!(
                    "MakeClosure: no compiled fn `{}`", fn_name))?;
            let fref = module.declare_func_in_func(fn_id, fb.func);
            let fn_addr = fb.ins().func_addr(ir::types::I64, fref);

            let new_ref = module.declare_func_in_func(
                info.closure_new_id, fb.func);
            let n_slots = fb.ins().iconst(ir::types::I64, captures.len() as i64);
            let bitmap_v = fb.ins().iconst(ir::types::I64, *bitmap as i64);
            let call = fb.ins().call(new_ref, &[n_slots, bitmap_v]);
            let fat = fb.inst_results(call)[0];

            // env_ptr points to slot 0 — fat + 16 — when captures
            // exist, else 0. The runtime zero-initialized that header
            // word already; we only write it if there's an env.
            let env_ptr = if captures.is_empty() {
                fb.ins().iconst(ir::types::I64, 0)
            } else {
                fb.ins().iadd_imm(fat, 16)
            };

            // Header writes: fn_ptr at fat+0, env_ptr at fat+8.
            fb.ins().store(ir::MemFlags::new(), fn_addr, fat, 0);
            fb.ins().store(ir::MemFlags::new(), env_ptr, fat, 8);

            // Evaluate each capture and store. Resource captures
            // (bitmap codes 1-4) are retained first so the closure's
            // env holds an independent refcount; plain values (0)
            // go in unchanged.
            for (i, cap_expr) in captures.iter().enumerate() {
                let val = lower_expr(fb, ctx, module, info, cap_expr)?;
                let code = (bitmap >> (i * 4)) & 0b1111;
                let retain_id = match code {
                    1 => Some(info.box_retain_id),
                    2 => Some(info.closure_retain_id),
                    3 => Some(info.str_retain_id),
                    4 => Some(info.dict_retain_id),
                    _ => None,
                };
                let retained = if let Some(id) = retain_id {
                    let r = module.declare_func_in_func(id, fb.func);
                    let c = fb.ins().call(r, &[val]);
                    fb.inst_results(c)[0]
                } else {
                    val
                };
                fb.ins().store(
                    ir::MemFlags::new(), retained, fat, (16 + i * 8) as i32);
            }

            // Track the new closure so the fn-return path releases it.
            track_resource(fb, ctx, info, module, fat, ResourceKind::Closure)?;
            Ok(fat)
        }

        Expr::EnvLoad(offset) => {
            // Load i64 from the implicit __env parameter of the
            // enclosing lifted fn. __env is always a regular Reg
            // binding (it was declared as a fn param at entry).
            let binding = ctx.env.get("__env").copied()
                .ok_or_else(|| "EnvLoad outside a lifted fn body".to_string())?;
            let env_ptr = match binding {
                Binding::Reg(var)   => fb.use_var(var),
                Binding::Slot(slot) => fb.ins().stack_load(ir::types::I64, slot, 0),
            };
            Ok(fb.ins().load(
                ir::types::I64, ir::MemFlags::new(), env_ptr, *offset as i32))
        }

        Expr::Apply(callee, args) => {
            // Apply a closure value: `callee` evaluates to the
            // fat-pointer block address. Load fn_ptr + env_ptr,
            // call_indirect with env_ptr prepended as the hidden
            // first arg (every lifted closure fn has __env first).
            let fat = lower_expr(fb, ctx, module, info, callee)?;
            let fn_ptr  = fb.ins().load(
                ir::types::I64, ir::MemFlags::new(), fat, 0);
            let env_ptr = fb.ins().load(
                ir::types::I64, ir::MemFlags::new(), fat, 8);

            let mut arg_vals = Vec::with_capacity(args.len() + 1);
            arg_vals.push(env_ptr);
            for a in args {
                arg_vals.push(lower_expr(fb, ctx, module, info, a)?);
            }

            let mut sig = module.make_signature();
            for _ in 0..=args.len() {
                sig.params.push(ir::AbiParam::new(ir::types::I64));
            }
            sig.returns.push(ir::AbiParam::new(ir::types::I64));
            let sig_ref = fb.import_signature(sig);
            let call = fb.ins().call_indirect(sig_ref, fn_ptr, &arg_vals);
            let rets = fb.inst_results(call);
            if rets.is_empty() {
                Ok(fb.ins().iconst(ir::types::I64, 0))
            } else {
                Ok(rets[0])
            }
        }

        Expr::DictEntry { dict, key } => {
            // `dict.entry(k)` returns an Entry sum. We allocate a
            // 16-byte stack slot, hand its address to the runtime
            // along with the dict's slot address and the key, and
            // let the runtime write [tag, payload] into it. The
            // match scrutinee is the slot's address.
            let d_binding = ctx.env.get(dict).copied()
                .ok_or_else(|| format!(
                    "DictEntry: unknown binding `{}`", dict))?;
            let d_slot_addr = match d_binding {
                Binding::Slot(slot) => fb.ins().stack_addr(
                    ir::types::I64, slot, 0),
                Binding::Reg(var)   => fb.use_var(var),
            };
            let k_val = lower_expr(fb, ctx, module, info, key)?;
            let entry_slot = fb.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot, 16, 3,
            ));
            let entry_addr = fb.ins().stack_addr(
                ir::types::I64, entry_slot, 0);
            let fref = module.declare_func_in_func(
                info.dict_entry_fill_id, fb.func);
            fb.ins().call(fref, &[d_slot_addr, k_val, entry_addr]);
            Ok(entry_addr)
        }

        Expr::SlotInsert { slot, value } => {
            // `slot.insert(v)` — consume the Vacant-arm slot handle,
            // insert `v` under the stored key, return the fresh
            // value-box pointer (an `inout V`).
            let s_binding = ctx.env.get(slot).copied()
                .ok_or_else(|| format!(
                    "SlotInsert: unknown binding `{}`", slot))?;
            let s_val = match s_binding {
                Binding::Reg(var)   => fb.use_var(var),
                Binding::Slot(st)   => fb.ins().stack_load(
                    ir::types::I64, st, 0),
            };
            let v_val = lower_expr(fb, ctx, module, info, value)?;
            let fref = module.declare_func_in_func(
                info.slot_insert_id, fb.func);
            let call = fb.ins().call(fref, &[s_val, v_val]);
            Ok(fb.inst_results(call)[0])
        }

        Expr::Array(items) => {
            // Lower `[a, b, c]` into `var tmp = array_new(kind);
            //                          array_push(&tmp, a);
            //                          array_push(&tmp, b);
            //                          ...
            //                          tmp` directly. Element kind
            // comes from the first item's inferred type (checker's
            // Expr::Array case already ensured the literal is
            // compatible). Empty `[]` gets value_kind = 0 (Int) as
            // a neutral default — the array can later be used as
            // Array<Int> or via dynamic retain; the runtime's
            // value_kind field only drives retain/release cascades.
            let elem_ty = if items.is_empty() {
                Ty::Int
            } else {
                infer_type(&items[0], info.program, &ctx.env_ty)
            };
            let kind_code: i64 = match return_resource_kind(&elem_ty, info.program) {
                Some(ResourceKind::Box)     => 1,
                Some(ResourceKind::Closure) => 2,
                Some(ResourceKind::Str)     => 3,
                Some(ResourceKind::Dict)    => 4,
                Some(ResourceKind::Array)   => 5,
                Some(ResourceKind::Sum)     => 6,
                Some(ResourceKind::Record)  => 7,
                None => 0,
            };
            // Allocate.
            let kind_v = fb.ins().iconst(ir::types::I64, kind_code);
            let new_id = info.fn_ids.get("array_new").copied()
                .ok_or_else(|| "array literal: array_new missing".to_string())?;
            let nref = module.declare_func_in_func(new_id, fb.func);
            let nc = fb.ins().call(nref, &[kind_v]);
            let arr = fb.inst_results(nc)[0];
            track_resource(fb, ctx, info, module, arr, ResourceKind::Array)?;
            if items.is_empty() { return Ok(arr); }
            // array_push takes `inout Array`, so we need a stack
            // slot to hand it an address. One slot, reused across
            // all the pushes in this literal.
            let slot = fb.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot, 8, 3,
            ));
            fb.ins().stack_store(arr, slot, 0);
            let addr = fb.ins().stack_addr(ir::types::I64, slot, 0);
            let push_id = info.fn_ids.get("array_push").copied()
                .ok_or_else(|| "array literal: array_push missing".to_string())?;
            let pref = module.declare_func_in_func(push_id, fb.func);
            for item in items {
                let v = lower_expr(fb, ctx, module, info, item)?;
                fb.ins().call(pref, &[addr, v]);
            }
            Ok(arr)
        }

        Expr::DictEmpty(k_ty, v_ty) => {
            // Allocate a refcounted dict. Key flavor: 0 = Int/Bool,
            // 1 = Str. Value kind: same encoding as the closure-env
            // bitmap (0 value, 1 box, 2 closure, 3 str, 4 dict)
            // so the runtime can retain on insert / release on drop.
            let key_is_str: i64 = match k_ty {
                Ty::Str => 1,
                Ty::Int | Ty::Bool => 0,
                other => return Err(format!(
                    "Dict key type {:?} not supported in v1 \
                     (use Int, Bool, or String)", other)),
            };
            let value_kind: i64 = match v_ty {
                Ty::Fn(..)   => 2,
                Ty::Str      => 3,
                Ty::Dict(..) => 4,
                _            => 0,
            };
            let flav = fb.ins().iconst(ir::types::I64, key_is_str);
            let vkind = fb.ins().iconst(ir::types::I64, value_kind);
            let new_ref = module.declare_func_in_func(
                info.dict_new_id, fb.func);
            let call = fb.ins().call(new_ref, &[flav, vkind]);
            let dict_val = fb.inst_results(call)[0];
            track_resource(fb, ctx, info, module, dict_val, ResourceKind::Dict)?;
            Ok(dict_val)
        }

        other => Err(format!(
            "unsupported expr in compiler v0: {:?}", other)),
    }
}

/// Lower an expression that's in tail position — i.e., whose value
/// IS the value of the enclosing function. Emits a terminator
/// (either a `return` or a tail-call `jump` back to the function's
/// loop_header) on every control-flow path. Never returns a
/// cranelift Value because there's nowhere upstream to use it.
///
/// This is how TCO happens: when we see a `Call` in tail position
/// to the current function, instead of emitting a real `call` +
/// `return`, we emit `jump loop_header(new_args)`, turning tail
/// recursion into a loop.
///
/// Nested positions: If, Match, Let, and Seq all preserve tail
/// position — the then/else arms of a tail-position If are
/// themselves in tail position, etc.
fn lower_expr_tail(
    fb: &mut FunctionBuilder,
    ctx: &mut LowerCtx,
    module: &mut ObjectModule,
    info: &CgInfo,
    current_fn: &str,
    loop_header: Block,
    expr: &Expr,
) -> Result<(), String> {
    if let Expr::Spanned(line, _) = expr {
        fb.set_srcloc(ir::SourceLoc::new(*line));
    }
    let expr = expr.peel();
    match expr {
        // Tail-call to self → jump back to loop_header with new args.
        // Tail-call to another fn → normal call + return.
        Expr::Call { f, args } => {
            let mut arg_vals = Vec::with_capacity(args.len());
            for a in args {
                arg_vals.push(lower_expr(fb, ctx, module, info, a)?);
            }
            if f == current_fn {
                // TCO path.
                let jump_args: Vec<ir::BlockArg> = arg_vals.iter()
                    .map(|v| (*v).into()).collect();
                fb.ins().jump(loop_header, &jump_args);
                Ok(())
            } else if let Some(fn_id) = info.fn_ids.get(f).copied() {
                // Non-recursive tail call: still a real call, but we
                // can at least avoid the cont-block dance by returning
                // its result directly.
                let callee = module.declare_func_in_func(fn_id, fb.func);
                let call = fb.ins().call(callee, &arg_vals);
                let rets = fb.inst_results(call);
                let ret_val = if rets.is_empty() {
                    fb.ins().iconst(ir::types::I64, 0)
                } else {
                    rets[0]
                };
                // The tail call already owns +1 on any resource it
                // returns (callee did its own retain-before-release).
                // If our fn's return type is a resource, forward the
                // ownership without additional retain — `None` below
                // skips the extra retain. We still need to release
                // anything we tracked locally.
                emit_return_cleanup(fb, ctx, info, module, None);
                fb.ins().return_(&[ret_val]);
                Ok(())
            } else if ctx.env.contains_key(f) {
                // Local Fn-typed binding — fat-pointer tail call.
                let binding = ctx.env.get(f).copied().unwrap();
                let fat = match binding {
                    Binding::Reg(var)   => fb.use_var(var),
                    Binding::Slot(slot) => fb.ins().stack_load(ir::types::I64, slot, 0),
                };
                let fn_ptr  = fb.ins().load(
                    ir::types::I64, ir::MemFlags::new(), fat, 0);
                let env_ptr = fb.ins().load(
                    ir::types::I64, ir::MemFlags::new(), fat, 8);
                let mut full_args = Vec::with_capacity(arg_vals.len() + 1);
                full_args.push(env_ptr);
                full_args.extend(arg_vals);
                let mut sig = module.make_signature();
                for _ in 0..full_args.len() {
                    sig.params.push(ir::AbiParam::new(ir::types::I64));
                }
                sig.returns.push(ir::AbiParam::new(ir::types::I64));
                let sig_ref = fb.import_signature(sig);
                let call = fb.ins().call_indirect(sig_ref, fn_ptr, &full_args);
                let rets = fb.inst_results(call);
                let ret_val = if rets.is_empty() {
                    fb.ins().iconst(ir::types::I64, 0)
                } else {
                    rets[0]
                };
                emit_return_cleanup(fb, ctx, info, module, None);
                fb.ins().return_(&[ret_val]);
                Ok(())
            } else {
                Err(format!("call to `{}`: no body compiled", f))
            }
        }

        // Tail-position If — each arm is itself in tail position.
        // We emit brif to two new blocks; each block's body is
        // lowered via lower_expr_tail, which emits its own terminator.
        // There is no cont block because the arms don't rejoin —
        // each arm terminates the fn.
        Expr::If { cond, then, else_ } => {
            let cond_val = lower_expr(fb, ctx, module, info, cond)?;
            let then_block = fb.create_block();
            let else_block = fb.create_block();
            fb.ins().brif(cond_val, then_block, &[], else_block, &[]);

            fb.switch_to_block(then_block);
            fb.seal_block(then_block);
            lower_expr_tail(fb, ctx, module, info, current_fn, loop_header, then)?;

            fb.switch_to_block(else_block);
            fb.seal_block(else_block);
            lower_expr_tail(fb, ctx, module, info, current_fn, loop_header, else_)?;

            Ok(())
        }

        // Tail-position Let: the body is tail. Evaluate value
        // normally, bind, recurse tail-ly into body.
        Expr::Let { name, ann, value, body, mutable } => {
            let mut val = lower_expr(fb, ctx, module, info, value)?;
            let value_ty = ann.clone()
                .unwrap_or_else(|| infer_type(value, info.program, &ctx.env_ty));
            // Mirror non-tail Let's MVS clone gate: `let y = x`
            // on a record must produce an independent copy so
            // mutations to y (or its nested arrays/dicts post
            // Phase 9) don't show through x. See the non-tail
            // version for the full rationale; keeping these in
            // sync is a recurring gotcha since tail + non-tail
            // Let have separate codepaths.
            if is_record_type(&value_ty, info.program)
                && needs_record_clone(value)
            {
                val = clone_record(fb, ctx, info, module, val)?;
            }
            // Mirror the non-tail Let's ann-based tracking:
            // `let x: T = some_call(...)` where the callee returns
            // Ty::Never (e.g. `array_get`) — the runtime already
            // retained; we need to track by T's kind so the
            // reference is released on fn exit. Without this the
            // retain accumulates per-iter inside TCO loops.
            if let Some(ann_ty) = ann.as_ref() {
                if let Some(k) = return_resource_kind(ann_ty, info.program) {
                    if let Expr::Call { f, .. } = value.peel() {
                        if let Some(sig) = info.program.fns.get(f) {
                            if matches!(sig.ret, Ty::Never) {
                                track_resource(fb, ctx, info, module, val, k)?;
                            }
                        }
                    }
                }
            }
            let binding = if *mutable {
                let slot = fb.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot, 8, 3,
                ));
                fb.ins().stack_store(val, slot, 0);
                Binding::Slot(slot)
            } else {
                let var = ctx.fresh_var();
                fb.declare_var(var, ir::types::I64);
                fb.def_var(var, val);
                Binding::Reg(var)
            };
            ctx.env.insert(name.clone(), binding);
            ctx.env_ty.insert(name.clone(), value_ty);
            // No shadow-restore: control never returns past this.
            lower_expr_tail(fb, ctx, module, info, current_fn, loop_header, body)
        }

        // Tail-position Seq: evaluate all but the last as side-effects,
        // last element is tail.
        Expr::Seq(items) => {
            if items.is_empty() {
                let v = fb.ins().iconst(ir::types::I64, 0);
                emit_return_cleanup(fb, ctx, info, module, None);
                fb.ins().return_(&[v]);
                return Ok(());
            }
            for e in &items[..items.len() - 1] {
                let _ = lower_expr(fb, ctx, module, info, e)?;
            }
            lower_expr_tail(fb, ctx, module, info, current_fn, loop_header,
                &items[items.len() - 1])
        }

        // Match arms in tail position — would need restructuring
        // of lower_match to terminate each arm rather than jumping
        // to cont. Deferred; evaluate normally and return.
        // Other expression shapes: lower to Value, return.
        _ => {
            let val = lower_expr(fb, ctx, module, info, expr)?;
            // Retain if return value is a resource; release all
            // tracked so fn-local closures/boxes are reclaimed.
            let ret_ty = info.program.fns.get(current_fn)
                .map(|s| s.ret.clone()).unwrap_or(Ty::Never);
            let ret_kind = return_resource_kind(&ret_ty, info.program);
            emit_return_cleanup(fb, ctx, info, module, ret_kind.map(|k| (val, k)));
            fb.ins().return_(&[val]);
            Ok(())
        }
    }
}

/// Helper: emit `icmp <cc>, a, b` and zero-extend the i8 result to
/// i64 so Bool-valued expressions share the same SSA type as
/// Int-valued ones (keeps If's cont-block param type uniform).
fn icmp_as_i64(fb: &mut FunctionBuilder, cc: IntCC, a: ir::Value, b: ir::Value) -> ir::Value {
    let cmp = fb.ins().icmp(cc, a, b);
    fb.ins().uextend(ir::types::I64, cmp)
}

/// Register `value` as a tracked resource: release the prior entry
/// at the allocated slot (no-op on zero), store `value`, append the
/// kind to the tracking vector. Done at every MakeClosure,
/// __var_box_new, and Call whose signature returns Fn.
fn track_resource(
    fb: &mut FunctionBuilder,
    ctx: &mut LowerCtx,
    info: &CgInfo,
    module: &mut ObjectModule,
    value: ir::Value,
    kind: ResourceKind,
) -> Result<(), String> {
    let slot = ctx.tracked_slot
        .ok_or_else(|| "tracked slot unallocated — count_tracked returned 0 \
                        but a track_resource call happened anyway (compiler bug)".to_string())?;
    let idx = ctx.tracked_kinds.len();
    if idx >= ctx.tracked_slot_cap {
        return Err(format!(
            "tracked-slot overflow in fn `{}`: count_tracked predicted {} slots \
             but a {}th track_resource call reached here (kind {:?}). This means \
             count_tracked missed a pattern — look at the fn body for a \
             track-producing expression that the counter walker doesn't \
             recognize.",
            ctx.fn_name, ctx.tracked_slot_cap, idx + 1, kind));
    }
    // Release any prior value at this slot so TCO loops don't leak.
    let offset = (idx * 8) as i32;
    let prior = fb.ins().stack_load(ir::types::I64, slot, offset);
    let release_id = match kind {
        ResourceKind::Closure => info.closure_release_id,
        ResourceKind::Box     => info.box_release_id,
        ResourceKind::Str     => info.str_release_id,
        ResourceKind::Dict    => info.dict_release_id,
        ResourceKind::Array   => info.array_release_id,
        ResourceKind::Sum     => info.sum_release_id,
        ResourceKind::Record  => info.record_release_id,
    };
    let rref = module.declare_func_in_func(release_id, fb.func);
    fb.ins().call(rref, &[prior]);
    fb.ins().stack_store(value, slot, offset);
    ctx.tracked_kinds.push(kind);
    Ok(())
}

/// Emit release calls for every tracked resource. If `ret_value` is
/// Some, it's retained first so its refcount survives our release
/// and ownership transfers to the caller.
fn emit_return_cleanup(
    fb: &mut FunctionBuilder,
    ctx: &LowerCtx,
    info: &CgInfo,
    module: &mut ObjectModule,
    ret_value: Option<(ir::Value, ResourceKind)>,
) {
    let slot = match ctx.tracked_slot {
        Some(s) => s,
        None => return,
    };
    if let Some((v, kind)) = ret_value {
        let retain_id = match kind {
            ResourceKind::Closure => info.closure_retain_id,
            ResourceKind::Box     => info.box_retain_id,
            ResourceKind::Str     => info.str_retain_id,
            ResourceKind::Dict    => info.dict_retain_id,
            ResourceKind::Array   => info.array_retain_id,
            ResourceKind::Sum     => info.sum_retain_id,
            ResourceKind::Record  => info.record_retain_id,
        };
        let rref = module.declare_func_in_func(retain_id, fb.func);
        fb.ins().call(rref, &[v]);
    }
    for (i, kind) in ctx.tracked_kinds.iter().enumerate() {
        let offset = (i * 8) as i32;
        let val = fb.ins().stack_load(ir::types::I64, slot, offset);
        let release_id = match kind {
            ResourceKind::Closure => info.closure_release_id,
            ResourceKind::Box     => info.box_release_id,
            ResourceKind::Str     => info.str_release_id,
            ResourceKind::Dict    => info.dict_release_id,
            ResourceKind::Array   => info.array_release_id,
            ResourceKind::Sum     => info.sum_release_id,
            ResourceKind::Record  => info.record_release_id,
        };
        let rref = module.declare_func_in_func(release_id, fb.func);
        fb.ins().call(rref, &[val]);
    }
}

/// If the current fn returns a Ty::Fn or is returning a known
/// resource kind, classify the return value's kind for retain.
fn return_resource_kind(ret_ty: &Ty, program: &Program) -> Option<ResourceKind> {
    match ret_ty {
        Ty::Fn(..)    => Some(ResourceKind::Closure),
        Ty::Str       => Some(ResourceKind::Str),
        Ty::Dict(..)  => Some(ResourceKind::Dict),
        Ty::Array(..) => Some(ResourceKind::Array),
        Ty::Named(n) if n == "Array" => Some(ResourceKind::Array),
        Ty::Named(n) if program.types.contains_key(n) => Some(ResourceKind::Sum),
        Ty::Named(n) if program.records.contains_key(n) => Some(ResourceKind::Record),
        _ => None,
    }
}

/// True when `ty` names a user-declared record. Used by the MVS
/// clone gate in Let/Assign — we only copy when the type system
/// says a record is involved.
fn is_record_type(ty: &Ty, program: &Program) -> bool {
    match ty {
        Ty::Named(n) => program.records.contains_key(n),
        Ty::Inout(_, inner) => is_record_type(inner, program),
        _ => false,
    }
}

/// Heuristic: does this expression read from an existing
/// structure (as opposed to producing a fresh rc=1 value)? If
/// yes, a record-typed binding of it needs a defensive clone so
/// the binding doesn't alias the source. Whitelist of fresh
/// constructors (RecordLit, direct Call/Apply) skips the clone.
/// Over-cloning a freshly-returned record is merely wasteful,
/// never wrong, so default to "needs clone" for anything we
/// aren't sure about.
fn needs_record_clone(value: &Expr) -> bool {
    match value.peel() {
        Expr::RecordLit { .. } => false,
        Expr::Call { .. }      => false,
        Expr::Apply(..)        => false,
        Expr::If { then, else_, .. } =>
            needs_record_clone(then) || needs_record_clone(else_),
        Expr::Seq(items) => items.last().map_or(false, needs_record_clone),
        Expr::Match { arms, .. } =>
            arms.iter().any(|a| needs_record_clone(&a.body)),
        _ => true,
    }
}

/// Peephole: when a match's scrutinee is a fresh `Variant(...)`
/// whose declared payloads are all non-resource (Int/Bool/Unit),
/// skip heap allocation. Write the tag + payload values into a
/// stack slot shaped like the sum block's data region
/// (offset 0 = tag, offsets 8, 16, ... = payloads) and return the
/// stack address as the scrut_addr. Returns `Ok(None)` when the
/// peephole doesn't apply; the caller falls back to the heap
/// path. We bail on resource payloads because the sum_new path
/// retains them, which the stack fast-path can't replicate
/// without re-implementing the retain/release dance.
fn try_stack_variant(
    fb: &mut FunctionBuilder,
    ctx: &mut LowerCtx,
    module: &mut ObjectModule,
    info: &CgInfo,
    scrutinee: &Expr,
    sum_name: &str,
    sum_layout: &SumLayout,
) -> Result<Option<ir::Value>, String> {
    let (ty, variant, args) = match scrutinee {
        Expr::Variant { ty, variant, args } if ty != "_" =>
            (ty.clone(), variant.clone(), args.clone()),
        _ => return Ok(None),
    };
    if ty != sum_name { return Ok(None); }
    let tdef = match info.program.types.get(&ty) {
        Some(t) => t,
        None => return Ok(None),
    };
    let (_, payload_tys) = match tdef.variants.iter().find(|(n, _)| n == &variant) {
        Some(p) => p,
        None => return Ok(None),
    };
    if payload_tys.len() != args.len() { return Ok(None); }
    // Bail if any payload is a resource type — that would need a
    // retain cascade to match heap-block semantics, which is not
    // worth the complexity for a peephole.
    if payload_tys.iter()
        .any(|t| return_resource_kind(t, info.program).is_some())
    {
        return Ok(None);
    }
    let tag = sum_layout.tags.get(&variant).copied()
        .ok_or_else(|| format!(
            "unknown variant `{}` of `{}`", variant, sum_name))?;
    let size = (1 + payload_tys.len()).max(1) * 8;
    let slot = fb.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot, size as u32, 3,
    ));
    let tag_v = fb.ins().iconst(ir::types::I64, tag);
    fb.ins().stack_store(tag_v, slot, 0);
    for (i, a) in args.iter().enumerate() {
        let v = lower_expr(fb, ctx, module, info, a)?;
        let offset = (8 + i * 8) as i32;
        fb.ins().stack_store(v, slot, offset);
    }
    let addr = fb.ins().stack_addr(ir::types::I64, slot, 0);
    Ok(Some(addr))
}

/// Emit `ember_record_clone(val)` + tracking so the fn-exit path
/// releases the clone. The original's ownership is unaffected
/// (the runtime doesn't decrement the source).
fn clone_record(
    fb: &mut FunctionBuilder,
    ctx: &mut LowerCtx,
    info: &CgInfo,
    module: &mut ObjectModule,
    val: ir::Value,
) -> Result<ir::Value, String> {
    let cref = module.declare_func_in_func(info.record_clone_id, fb.func);
    let call = fb.ins().call(cref, &[val]);
    let new_val = fb.inst_results(call)[0];
    track_resource(fb, ctx, info, module, new_val, ResourceKind::Record)?;
    Ok(new_val)
}

/// Lower a match expression on a sum-type scrutinee.
///
/// Strategy: load tag, emit a chain of "if tag == arm_tag goto
/// arm_block else goto test_next". Each arm block binds the
/// payload (if the pattern is Variant(Bind)) and lowers the
/// arm body, jumping to the cont block with the result. Wild
/// or Bind patterns at the top level match unconditionally.
/// Record-destructure match. Evaluates the scrutinee once, binds
/// the arm's Pattern::Record fields to locals via raw field-offset
/// loads (same addressing the `Expr::Field` path uses), then
/// lowers the arm body. v1 requires a single Record-pattern arm;
/// since records have exactly one shape, multi-arm record matching
/// would need field-literal patterns (e.g. `Point { x: 0, y }`) to
/// be meaningful and we don't have that yet.
fn lower_record_match(
    fb: &mut FunctionBuilder,
    ctx: &mut LowerCtx,
    module: &mut ObjectModule,
    info: &CgInfo,
    scrutinee: &Expr,
    arms: &[Arm],
    rec_name: &str,
) -> Result<ir::Value, String> {
    if arms.len() != 1 {
        return Err(format!(
            "match on record `{}`: v1 accepts exactly one arm (got {}); \
             multi-arm record matching would need field-literal patterns",
            rec_name, arms.len()));
    }
    let arm = &arms[0];
    let (pat_ty, fields) = match &arm.pat {
        Pattern::Record { ty, fields } => (ty.clone(), fields.clone()),
        Pattern::Wild => {
            // Catch-all on a record is fine — just evaluate the body
            // with no new bindings.
            let _ = lower_expr(fb, ctx, module, info, scrutinee)?;
            return lower_expr(fb, ctx, module, info, &arm.body);
        }
        Pattern::Bind(name) => {
            // `match r { x => body }` — rebind scrutinee under a
            // new name for the body's scope.
            let val = lower_expr(fb, ctx, module, info, scrutinee)?;
            let var = ctx.fresh_var();
            fb.declare_var(var, ir::types::I64);
            fb.def_var(var, val);
            let prev = ctx.env.insert(name.clone(), Binding::Reg(var));
            let prev_ty = ctx.env_ty.insert(name.clone(), Ty::named(rec_name));
            let body_val = lower_expr(fb, ctx, module, info, &arm.body)?;
            match prev { Some(o) => { ctx.env.insert(name.clone(), o); }, None => { ctx.env.remove(name); } }
            match prev_ty { Some(o) => { ctx.env_ty.insert(name.clone(), o); }, None => { ctx.env_ty.remove(name); } }
            return Ok(body_val);
        }
        other => return Err(format!(
            "match on record `{}`: arm pattern must be a Record / Wild / Bind, got {:?}",
            rec_name, other)),
    };
    if pat_ty != rec_name {
        return Err(format!(
            "record pattern `{}` doesn't match scrutinee type `{}`",
            pat_ty, rec_name));
    }
    let layout = info.record_layouts.get(rec_name).cloned()
        .ok_or_else(|| format!("record match: no layout for `{}`", rec_name))?;
    let def = info.program.records.get(rec_name).cloned()
        .ok_or_else(|| format!("record match: `{}` not registered", rec_name))?;

    let rec_ptr = lower_expr(fb, ctx, module, info, scrutinee)?;

    // Bind each field pattern. Stash previous env entries so we can
    // restore after the body — fields bindings are arm-local.
    let mut restores: Vec<(String, Option<Binding>, Option<Ty>)> = Vec::new();
    for (fname, fpat) in &fields {
        let offset = layout.fields.get(fname).copied()
            .ok_or_else(|| format!(
                "record pattern `{}`: no field `{}`", rec_name, fname))?;
        let field_ty = def.fields.iter()
            .find(|(n, _)| n == fname)
            .map(|(_, t)| t.clone())
            .ok_or_else(|| format!(
                "record pattern: field `{}` not on `{}`", fname, rec_name))?;
        let loaded = fb.ins().load(
            ir::types::I64, ir::MemFlags::new(), rec_ptr, offset as i32);
        // Pattern binds either a name or is Wild; nested Record
        // destructure would need more work.
        let bind_name = match fpat {
            Pattern::Bind(n) => n.clone(),
            Pattern::Wild   => continue,
            other => return Err(format!(
                "record pattern `{}`: field `{}` sub-pattern {:?} not supported \
                 (use Bind or Wild; nested destructure TBD)",
                rec_name, fname, other)),
        };
        let var = ctx.fresh_var();
        fb.declare_var(var, ir::types::I64);
        fb.def_var(var, loaded);
        let prev = ctx.env.insert(bind_name.clone(), Binding::Reg(var));
        let prev_ty = ctx.env_ty.insert(bind_name.clone(), field_ty);
        restores.push((bind_name, prev, prev_ty));
    }

    let body_val = lower_expr(fb, ctx, module, info, &arm.body)?;

    for (name, prev, prev_ty) in restores.into_iter().rev() {
        match prev { Some(o) => { ctx.env.insert(name.clone(), o); },
                     None    => { ctx.env.remove(&name); } }
        match prev_ty { Some(o) => { ctx.env_ty.insert(name.clone(), o); },
                        None    => { ctx.env_ty.remove(&name); } }
    }
    Ok(body_val)
}

fn lower_match(
    fb: &mut FunctionBuilder,
    ctx: &mut LowerCtx,
    module: &mut ObjectModule,
    info: &CgInfo,
    scrutinee: &Expr,
    arms: &[Arm],
) -> Result<ir::Value, String> {
    let scrut_ty = infer_type(scrutinee, info.program, &ctx.env_ty);
    // Record-destructure fast path: a named-record scrutinee with a
    // single Pattern::Record arm just binds field loads into the
    // arm body's env. No tag comparison, no arm chain — records
    // have only one "shape" by type definition. v1 intentionally
    // rejects multi-arm record matches (would need literal-valued
    // field patterns to be meaningful).
    let record_ty_name: Option<String> = match &scrut_ty {
        Ty::Named(n) if info.program.records.contains_key(n) => Some(n.clone()),
        Ty::Inout(_, inner) => match inner.as_ref() {
            Ty::Named(n) if info.program.records.contains_key(n) => Some(n.clone()),
            _ => None,
        },
        _ => None,
    };
    if let Some(rec_name) = record_ty_name {
        return lower_record_match(fb, ctx, module, info, scrutinee, arms, &rec_name);
    }

    // Resolve to a named sum type. If scrutinee is inout, peek
    // through. v1 doesn't handle Entry/Slot; only user sum types.
    let sum_name = match &scrut_ty {
        Ty::Named(n) => n.clone(),
        Ty::Inout(_, inner) => match inner.as_ref() {
            Ty::Named(n) => n.clone(),
            _ => return Err(format!(
                "match scrutinee must be a named sum, got {:?}", scrut_ty)),
        },
        _ => return Err(format!(
            "match scrutinee must be a named sum, got {:?}", scrut_ty)),
    };
    let sum_layout = info.sum_layouts.get(&sum_name).cloned()
        .ok_or_else(|| format!("no sum layout for `{}`", sum_name))?;

    // If this is a match on `d.entry(k)`, look up the dict's V so
    // the Occupied arm's payload binding can be typed as
    // `inout V`. That lets Assign on the binding know whether the
    // pointed-to slot holds a resource (and emit the right
    // retain/release pair).
    let entry_v_ty: Option<Ty> = if sum_name == "Entry" {
        if let Expr::DictEntry { dict, .. } = scrutinee {
            match ctx.env_ty.get(dict) {
                Some(Ty::Dict(_, v)) => Some((**v).clone()),
                Some(Ty::Inout(_, inner)) => match inner.as_ref() {
                    Ty::Dict(_, v) => Some((**v).clone()),
                    _ => None,
                },
                _ => None,
            }
        } else { None }
    } else { None };

    // Stack-alloc peephole: `match Variant(...)` with non-resource
    // payloads can skip the heap block entirely. Write the tag +
    // payloads into a stack slot and pattern-match against it — no
    // ember_sum_new, no rc op, no tracked-slot entry. Safe because
    // the sum block only has to live for the match, and Int/Bool
    // payloads don't require retain/release. Fast fallback path if
    // the scrutinee is anything else (Call, Var, Field, etc.).
    let scrut_addr = if let Some(addr) = try_stack_variant(
        fb, ctx, module, info, scrutinee.peel(), &sum_name, &sum_layout,
    )? {
        addr
    } else {
        lower_expr(fb, ctx, module, info, scrutinee)?
    };
    let tag = fb.ins().load(
        ir::types::I64, ir::MemFlags::new(), scrut_addr, 0,
    );

    let cont = fb.create_block();
    fb.append_block_param(cont, ir::types::I64);

    // Generate arm blocks + a chain of test blocks.
    for (i, arm) in arms.iter().enumerate() {
        let arm_block = fb.create_block();
        let next_test = if i + 1 < arms.len() {
            fb.create_block()
        } else {
            // Last arm: if it doesn't match, we fall through to a
            // trap block returning 0 (match non-exhaustiveness is
            // a runtime error for v1; a better v2 would abort).
            fb.create_block()
        };

        // Emit the tag comparison for this arm (Variant patterns only;
        // Wild / Bind match unconditionally).
        match &arm.pat {
            Pattern::Variant { variant, .. } => {
                let arm_tag = sum_layout.tags.get(variant).copied()
                    .ok_or_else(|| format!(
                        "match on `{}`: no variant `{}`",
                        sum_name, variant))?;
                let arm_tag_val = fb.ins().iconst(ir::types::I64, arm_tag);
                let matched = fb.ins().icmp(IntCC::Equal, tag, arm_tag_val);
                fb.ins().brif(matched, arm_block, &[], next_test, &[]);
            }
            Pattern::Wild | Pattern::Bind(_) => {
                // Unconditional match.
                fb.ins().jump(arm_block, &[]);
            }
            _ => return Err(format!(
                "match v1: unsupported pattern {:?}", arm.pat)),
        }

        // Body block: bind payload if the pattern is Variant(Bind),
        // lower the body, jump to cont. Nested StringLit / IntLit /
        // Variant-tag guards chain through extra blocks — each
        // guard that fails jumps to next_test; each guard that
        // passes falls through to the next.
        fb.switch_to_block(arm_block);
        fb.seal_block(arm_block);

        let mut payload_bindings: Vec<(String, Variable)> = Vec::new();
        let mut full_match_bind: Option<(String, Variable)> = None;
        match &arm.pat {
            Pattern::Variant { sub, variant: _ } => {
                if sub.len() > 8 {
                    return Err(format!(
                        "match v1: variants support at most 8 payloads (got {})",
                        sub.len()));
                }
                // Payload types per slot (from TypeDef) so nested
                // Variant guards can look up inner sum layouts.
                let variant_name_str = match &arm.pat {
                    Pattern::Variant { variant, .. } => variant.clone(),
                    _ => String::new(),
                };
                let slot_tys: Vec<Ty> = info.program.types.get(&sum_name)
                    .and_then(|t| t.variants.iter()
                        .find(|(n, _)| n == &variant_name_str)
                        .map(|(_, ps)| ps.clone()))
                    .unwrap_or_default();

                for (i, sp) in sub.iter().enumerate() {
                    let offset = (8 + i * 8) as i32;
                    let payload = fb.ins().load(
                        ir::types::I64, ir::MemFlags::new(),
                        scrut_addr, offset);
                    match sp {
                        Pattern::Bind(name) => {
                            let var = ctx.fresh_var();
                            fb.declare_var(var, ir::types::I64);
                            fb.def_var(var, payload);
                            payload_bindings.push((name.clone(), var));
                        }
                        Pattern::Wild => {}
                        Pattern::IntLit(n) => {
                            let want = fb.ins().iconst(ir::types::I64, *n);
                            let matched = fb.ins().icmp(IntCC::Equal, payload, want);
                            let next = fb.create_block();
                            fb.ins().brif(matched, next, &[], next_test, &[]);
                            fb.switch_to_block(next);
                            fb.seal_block(next);
                        }
                        Pattern::StringLit(s) => {
                            // Emit the literal bytes as a Local
                            // data symbol + fresh rc=1 str block,
                            // then call ember_str_eq.
                            let bytes = s.clone().into_bytes();
                            let sym = format!("__match_str_{}_{}",
                                ctx.fn_name, ctx.str_counter);
                            ctx.str_counter += 1;
                            let data_id = module.declare_data(
                                &sym, Linkage::Local, false, false
                            ).map_err(|e| format!("declare_data: {}", e))?;
                            let mut desc = DataDescription::new();
                            desc.define(bytes.into_boxed_slice());
                            module.define_data(data_id, &desc)
                                .map_err(|e| format!("define_data: {}", e))?;
                            let gv = module.declare_data_in_func(data_id, fb.func);
                            let ptr = fb.ins().global_value(ir::types::I64, gv);
                            let len = fb.ins().iconst(
                                ir::types::I64, s.len() as i64);
                            let new_ref = module.declare_func_in_func(
                                info.str_new_id, fb.func);
                            let c = fb.ins().call(new_ref, &[ptr, len]);
                            let lit = fb.inst_results(c)[0];
                            track_resource(fb, ctx, info, module,
                                lit, ResourceKind::Str)?;
                            let eq_ref = module.declare_func_in_func(
                                info.str_eq_id, fb.func);
                            let e_c = fb.ins().call(eq_ref, &[payload, lit]);
                            let eq_v = fb.inst_results(e_c)[0];
                            let next = fb.create_block();
                            fb.ins().brif(eq_v, next, &[], next_test, &[]);
                            fb.switch_to_block(next);
                            fb.seal_block(next);
                        }
                        Pattern::Variant { variant: inner_v, sub: inner_sub } => {
                            if !inner_sub.is_empty() {
                                return Err(format!(
                                    "match v1: deep nested pattern with payloads \
                                     not supported; use a nested match on the \
                                     inner value instead"));
                            }
                            let inner_sum_name = match slot_tys.get(i) {
                                Some(Ty::Named(n)) => n.clone(),
                                _ => return Err(format!(
                                    "match v1: nested variant `.{}` on non-sum payload",
                                    inner_v)),
                            };
                            let inner_layout = info.sum_layouts.get(&inner_sum_name)
                                .cloned().ok_or_else(|| format!(
                                    "no sum layout for `{}`", inner_sum_name))?;
                            let want = inner_layout.tags.get(inner_v).copied()
                                .ok_or_else(|| format!(
                                    "`.{}` not a variant of `{}`", inner_v, inner_sum_name))?;
                            let want_v = fb.ins().iconst(ir::types::I64, want);
                            let inner_tag = fb.ins().load(
                                ir::types::I64, ir::MemFlags::new(), payload, 0);
                            let matched = fb.ins().icmp(
                                IntCC::Equal, inner_tag, want_v);
                            let next = fb.create_block();
                            fb.ins().brif(matched, next, &[], next_test, &[]);
                            fb.switch_to_block(next);
                            fb.seal_block(next);
                        }
                        other => return Err(format!(
                            "match v1: nested pattern {:?} not supported", other)),
                    }
                }
            }
            Pattern::Bind(name) => {
                let var = ctx.fresh_var();
                fb.declare_var(var, ir::types::I64);
                fb.def_var(var, scrut_addr);
                full_match_bind = Some((name.clone(), var));
            }
            _ => {}
        };

        // Install bindings for the arm body, remembering previous
        // bindings with the same name for shadow restore.
        let variant_name = match &arm.pat {
            Pattern::Variant { variant, .. } => Some(variant.clone()),
            _ => None,
        };
        // Look up the variant's declared payload types from the
        // sum's TypeDef so each payload binding gets a real type
        // (not Ty::Never). Enables Field / Match / Call lookups
        // on the bound names.
        let variant_payload_tys: Vec<Ty> = match (
            variant_name.as_deref(),
            info.program.types.get(&sum_name),
        ) {
            (Some(vn), Some(tdef)) => tdef.variants.iter()
                .find(|(n, _)| n == vn)
                .map(|(_, ps)| ps.clone())
                .unwrap_or_default(),
            _ => Vec::new(),
        };

        let mut saved: Vec<(String, Option<Binding>, Option<Ty>)> = Vec::new();
        for (i, (name, var)) in payload_bindings.iter().enumerate() {
            let prev_env = ctx.env.insert(name.clone(), Binding::Reg(*var));
            // Special-case Entry::Occupied — payload binding is
            // `inout V` so Assign can retain/release. All other
            // variants use the declared payload type (or Never).
            let bind_ty = if (variant_name.as_deref(), entry_v_ty.as_ref(), i)
                == (Some("Occupied"), None, 0)
                || (variant_name.as_deref() == Some("Occupied") && i == 0
                    && entry_v_ty.is_some())
            {
                Ty::inout(0, entry_v_ty.clone().unwrap_or(Ty::Never))
            } else {
                variant_payload_tys.get(i).cloned().unwrap_or(Ty::Never)
            };
            let prev_ty = ctx.env_ty.insert(name.clone(), bind_ty);
            saved.push((name.clone(), prev_env, prev_ty));
        }
        if let Some((name, var)) = &full_match_bind {
            let prev_env = ctx.env.insert(name.clone(), Binding::Reg(*var));
            let prev_ty = ctx.env_ty.insert(name.clone(), Ty::Never);
            saved.push((name.clone(), prev_env, prev_ty));
        }

        let body_val = lower_expr(fb, ctx, module, info, &arm.body)?;
        fb.ins().jump(cont, &[body_val.into()]);

        // Restore shadows in reverse order.
        for (name, prev_env, prev_ty) in saved.into_iter().rev() {
            match prev_env {
                Some(old) => { ctx.env.insert(name.clone(), old); }
                None      => { ctx.env.remove(&name); }
            }
            match prev_ty {
                Some(old) => { ctx.env_ty.insert(name, old); }
                None      => { ctx.env_ty.remove(&name); }
            }
        }

        // Continue to the next test (or the trap block for the last arm).
        fb.switch_to_block(next_test);
        fb.seal_block(next_test);
    }

    // After exhausting arms, if control gets here, no arm matched.
    // V1 treats this as a runtime failure producing 0. A real
    // implementation would call a trap/abort.
    let zero = fb.ins().iconst(ir::types::I64, 0);
    fb.ins().jump(cont, &[zero.into()]);

    fb.switch_to_block(cont);
    fb.seal_block(cont);
    Ok(fb.block_params(cont)[0])
}

fn link(obj: &Path, out: &Path) -> Result<(), String> {
    // Locate the runtime staticlib. The ember-build executable lives
    // at <target>/debug/ember-build, so its parent dir is
    // <target>/debug — where libember_runtime.a also lives.
    let exe = std::env::current_exe()
        .map_err(|e| format!("locate self: {}", e))?;
    let target_dir = exe.parent()
        .ok_or_else(|| "cannot find target dir".to_string())?;
    let runtime_lib = target_dir.join("libember_runtime.a");
    if !runtime_lib.exists() {
        return Err(format!(
            "runtime staticlib not found at {}; run `cargo build -p ember_runtime`",
            runtime_lib.display()));
    }

    let mut cmd = Command::new("cc");
    cmd.arg(obj).arg(&runtime_lib).arg("-o").arg(out);
    // `-g` preserves DWARF debug-info references in the Mach-O
    // output so dsymutil (run below) can extract them into a
    // `.dSYM` bundle that lldb consumes. Without the flag the
    // linker drops the debug sections; with it, the binary keeps
    // stabs-style references that dsymutil resolves back to our
    // gimli-emitted DWARF sections.
    cmd.arg("-g");
    if cfg!(target_os = "macos") {
        cmd.arg("-framework").arg("CoreFoundation");
    }
    let status = cmd.status().map_err(|e| format!("spawn cc: {}", e))?;
    if !status.success() {
        return Err(format!("cc exited with {}", status));
    }
    // Generate the .dSYM bundle so `b file.em:N` works in lldb.
    // Failing here isn't fatal — the binary itself runs fine; we
    // just lose source-line breakpoints.
    if cfg!(target_os = "macos") {
        let _ = Command::new("dsymutil").arg(out).status();
    }
    Ok(())
}
