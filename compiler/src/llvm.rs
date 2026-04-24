//! Textual LLVM IR backend for ember-build.
//!
//! Opt-in via `--backend=llvm`. Emits a `.ll` file alongside the
//! requested output path, then shells out to `clang -O3` to compile
//! and link against `libember_runtime.a` in one step.
//!
//! Coverage in this first cut:
//!   - Int / Bool / Unit literals (all i64 at the ABI level).
//!   - BinOp: arithmetic, comparison, logical.
//!   - If / Else with proper SSA merge via phi.
//!   - Let (immutable).
//!   - Fn defs + calls, including self-recursion.
//!   - The `println_int` runtime extern.
//!
//! Deliberately not covered yet: var / assign / inout, records, sums,
//! match, closures, strings, arrays, dicts, TCO, MVS copies,
//! concurrency. Those wire in as subsequent commits against the same
//! textual-emission approach.
//!
//! The cranelift backend (`emit_program` in main.rs) stays the
//! default. This module is a parallel path.
//!
//! Output: `<out>.ll` (human-readable IR, kept for inspection) +
//! `<out>` (executable). The .ll file round-trips through
//! `clang -O3` which runs the full LLVM optimization pipeline.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use ember_checker::ast::{Arm, BinOp, Expr, Pattern, Program, RecordDef, Ty, TypeDef};

/// Subset of the top-level RUNTIME_FNS table: source name → symbol
/// name for every runtime extern this MVP backend can reach. Must be
/// a subset of the cranelift backend's RUNTIME_FNS so programs that
/// work under cranelift keep working here as coverage grows.
const RUNTIME_FNS_LLVM: &[(&str, &str)] = &[
    ("println_int",    "ember_println_int"),
    ("println_str",    "ember_println_str"),
    ("println",        "ember_println_str"),
    ("str_len",        "ember_str_len"),
    ("int_to_str",     "ember_int_to_str"),
    ("__var_box_new",  "ember_var_box_new"),
    ("array_new",      "ember_array_new"),
    ("array_push",     "ember_array_push"),
    ("array_pop",      "ember_array_pop"),
    ("array_len",      "ember_array_len"),
    ("array_get",      "ember_array_get"),
    ("array_get_int",  "ember_array_get_int"),
    ("array_get_str",  "ember_array_get_str"),
    ("array_set",      "ember_array_set"),
    ("dict_insert",    "ember_dict_insert"),
    ("dict_get",       "ember_dict_get"),
    ("dict_has",       "ember_dict_has"),
    ("join",           "ember_join"),
    ("channel",        "ember_channel_new"),
    ("send",           "ember_channel_send"),
    ("recv",           "ember_channel_recv"),
    ("close",          "ember_channel_close"),
    ("nursery_new",    "ember_nursery_new"),
    ("nursery_add",    "ember_nursery_add"),
    ("nursery_join",   "ember_nursery_join"),
    ("atomic_add",     "ember_atomic_add_i64"),
];

pub fn emit_program_llvm(
    program: &Program,
    out_path: &Path,
    _source_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut ir = String::new();

    // Header — target triple comes from host. Apple clang warns and
    // rewrites it to the current macOS triple, which is fine; we
    // write something sensible for non-mac hosts to consume too.
    writeln!(&mut ir, "; ember-build LLVM backend")?;
    writeln!(&mut ir, "target triple = \"{}\"", host_triple())?;
    writeln!(&mut ir)?;

    // Compile-time record + sum layouts. Shared across every fn
    // body through the lowering context.
    let record_layouts = build_record_layouts(program);
    let sum_layouts    = build_sum_layouts(program);
    let uses_records   = any_record_use(program);
    let uses_sums      = any_sum_use(program);

    // Runtime extern declarations — only the ones this program
    // actually references, keyed by source-level name. Skipping
    // unused decls makes the .ll file easier to read.
    let used = collect_runtime_uses(program);
    for (src, sym) in RUNTIME_FNS_LLVM {
        if !used.contains(*src) { continue; }
        let arity = program.fns.get(*src).map(|s| s.params.len()).unwrap_or(1);
        let params = vec!["i64"; arity].join(", ");
        writeln!(&mut ir, "declare i64 @{}({})", sym, params)?;
    }
    // Runtime primitives not exposed as source-level callables —
    // emitted by the compiler itself as part of construct lowering.
    if uses_records {
        writeln!(&mut ir, "declare i64 @ember_record_new(i64, i64)")?;
        writeln!(&mut ir, "declare i64 @ember_record_clone(i64)")?;
    }
    if uses_sums {
        writeln!(&mut ir,
            "declare i64 @ember_sum_new(i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64)")?;
    }
    // Per-kind retain externs. Declared unconditionally when
    // records/sums are in use — record/variant constructors may
    // store resource-typed fields/payloads, which need retains to
    // give the container an independent ref.
    if uses_records || uses_sums {
        writeln!(&mut ir, "declare i64 @ember_box_retain(i64)")?;
        writeln!(&mut ir, "declare i64 @ember_closure_retain(i64)")?;
        writeln!(&mut ir, "declare i64 @ember_str_retain(i64)")?;
        writeln!(&mut ir, "declare i64 @ember_dict_retain(i64)")?;
        writeln!(&mut ir, "declare i64 @ember_array_retain(i64)")?;
        writeln!(&mut ir, "declare i64 @ember_sum_retain(i64)")?;
        writeln!(&mut ir, "declare i64 @ember_record_retain(i64)")?;
    }
    let uses_str_binop = any_string_binop(program);
    if uses_str_binop {
        writeln!(&mut ir, "declare i64 @ember_str_concat(i64, i64)")?;
        writeln!(&mut ir, "declare i64 @ember_str_eq(i64, i64)")?;
    }
    let uses_closures = any_closure_use(program);
    if uses_closures {
        writeln!(&mut ir, "declare i64 @ember_closure_new(i64, i64)")?;
    }
    let uses_dicts = any_dict_empty(program);
    if uses_dicts {
        writeln!(&mut ir, "declare i64 @ember_dict_new(i64, i64)")?;
    }
    // Concurrency — spawn resolves to arity-specific externs the
    // compiler emits directly from Expr::Spawn lowering. Declare
    // every arity up front; unused ones are harmless dead decls.
    let spawn_info = any_spawn_use(program);
    if spawn_info.uses_fn_spawn {
        writeln!(&mut ir, "declare i64 @ember_spawn_0(i64)")?;
        writeln!(&mut ir, "declare i64 @ember_spawn_1(i64, i64)")?;
        writeln!(&mut ir, "declare i64 @ember_spawn_2(i64, i64, i64)")?;
        writeln!(&mut ir, "declare i64 @ember_spawn_3(i64, i64, i64, i64)")?;
    }
    if spawn_info.uses_closure_spawn {
        writeln!(&mut ir, "declare i64 @ember_spawn_closure_0(i64)")?;
        writeln!(&mut ir, "declare i64 @ember_spawn_closure_1(i64, i64)")?;
        writeln!(&mut ir, "declare i64 @ember_spawn_closure_2(i64, i64, i64)")?;
        writeln!(&mut ir, "declare i64 @ember_spawn_closure_3(i64, i64, i64, i64)")?;
    }
    if !used.is_empty() || uses_records || uses_sums || uses_str_binop
        || uses_closures || uses_dicts
        || spawn_info.uses_fn_spawn || spawn_info.uses_closure_spawn {
        writeln!(&mut ir)?;
    }

    let gctx = GlobalCtx {
        program,
        record_layouts: &record_layouts,
        sum_layouts: &sum_layouts,
    };

    // Collect fn bodies separately from global defs so we can print
    // globals between the externs and the fn definitions.
    let mut fn_defs = String::new();
    let mut all_globals: Vec<String> = Vec::new();
    for (name, body) in &program.fn_bodies {
        let sig = program.fns.get(name)
            .ok_or_else(|| format!("fn {} has body but no signature", name))?;
        let emit_name = if name == "main" { "__ember_main".to_string() }
                        else { name.clone() };

        let mut ctx = FnCtx::new(name);
        // Map each param to a uniquely-named SSA value the body can
        // reference. Inout params carry a pointer-as-i64 and get an
        // InoutSlot binding so bare references produce the pointer
        // and `*x` / `x = v` go through it.
        let mut param_decls = Vec::with_capacity(sig.params.len());
        for (pname, pty) in &sig.params {
            let local = ctx.fresh_name(pname);
            if is_inout_ty(pty) {
                ctx.bind_inout_slot(pname, local.clone());
            } else {
                ctx.bind(pname, local.clone());
            }
            ctx.bind_ty(pname, pty.clone());
            param_decls.push(format!("i64 %{}", local));
        }
        let params_str = param_decls.join(", ");

        writeln!(&mut fn_defs, "define i64 @{}({}) {{", emit_name, params_str)?;
        writeln!(&mut fn_defs, "entry:")?;
        let ret = lower_expr(body, &mut ctx, &gctx)?;
        ctx.flush(&mut fn_defs)?;
        writeln!(&mut fn_defs, "  ret i64 {}", ret)?;
        writeln!(&mut fn_defs, "}}")?;
        writeln!(&mut fn_defs)?;
        all_globals.append(&mut ctx.globals);
    }

    // Emit collected globals between externs and fn defs.
    if !all_globals.is_empty() {
        for g in &all_globals { writeln!(&mut ir, "{}", g)?; }
        writeln!(&mut ir)?;
    }
    ir.push_str(&fn_defs);

    // C-ABI `main` wrapper: call __ember_main and truncate its i64
    // return to i32 for the OS exit code. Matches the cranelift
    // backend's shape.
    if program.fn_bodies.contains_key("main") {
        writeln!(&mut ir, "define i32 @main() {{")?;
        writeln!(&mut ir, "entry:")?;
        writeln!(&mut ir, "  %r = call i64 @__ember_main()")?;
        writeln!(&mut ir, "  %r32 = trunc i64 %r to i32")?;
        writeln!(&mut ir, "  ret i32 %r32")?;
        writeln!(&mut ir, "}}")?;
    }

    // Write the .ll next to the requested binary.
    let ll_path = out_path.with_extension("ll");
    std::fs::write(&ll_path, &ir)
        .map_err(|e| format!("write {}: {}", ll_path.display(), e))?;

    // Invoke clang to run the LLVM optimization pipeline and link
    // against the Ember runtime staticlib.
    invoke_clang(&ll_path, out_path)?;

    println!("wrote {}", out_path.display());
    Ok(())
}

fn host_triple() -> String {
    if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        "arm64-apple-darwin".to_string()
    } else if cfg!(all(target_arch = "x86_64", target_os = "macos")) {
        "x86_64-apple-darwin".to_string()
    } else if cfg!(target_os = "linux") {
        // clang picks the concrete triple from the -target flag or
        // host default; an empty triple is valid in textual IR.
        String::new()
    } else {
        String::new()
    }
}

fn collect_runtime_uses(program: &Program) -> HashSet<String> {
    let mut used = HashSet::new();
    for body in program.fn_bodies.values() {
        walk_calls(body, &mut used);
    }
    used
}

/// Field name → byte offset, one table per record type. Matches
/// the cranelift backend's `layout_for`: fields stored sequentially
/// as i64 at 8-byte increments in declaration order.
struct LlvmRecordLayout {
    fields: HashMap<String, u32>,
    ordered: Vec<(String, Ty)>,
}

fn build_record_layouts(program: &Program) -> HashMap<String, LlvmRecordLayout> {
    let mut out = HashMap::new();
    for (name, def) in &program.records {
        out.insert(name.clone(), layout_for_record(def));
    }
    out
}

fn layout_for_record(def: &RecordDef) -> LlvmRecordLayout {
    let mut fields = HashMap::new();
    let mut offset: u32 = 0;
    for (fname, _) in &def.fields {
        fields.insert(fname.clone(), offset);
        offset += 8;
    }
    LlvmRecordLayout { fields, ordered: def.fields.clone() }
}

fn any_record_use(program: &Program) -> bool {
    fn walk(e: &Expr) -> bool {
        let e = e.peel();
        match e {
            Expr::RecordLit { .. } | Expr::Field(..) => true,
            Expr::BinOp { lhs, rhs, .. } => walk(lhs) || walk(rhs),
            Expr::If { cond, then, else_ } => walk(cond) || walk(then) || walk(else_),
            Expr::Let { value, body, .. } => walk(value) || walk(body),
            Expr::Assign { value, .. } => walk(value),
            Expr::Deref(inner) => walk(inner),
            Expr::Call { args, .. } => args.iter().any(walk),
            Expr::Seq(es) => es.iter().any(walk),
            _ => false,
        }
    }
    program.fn_bodies.values().any(walk)
}

fn walk_calls(e: &Expr, out: &mut HashSet<String>) {
    let e = e.peel();
    match e {
        Expr::Call { f, args } => {
            out.insert(f.clone());
            for a in args { walk_calls(a, out); }
        }
        Expr::BinOp { lhs, rhs, .. } => { walk_calls(lhs, out); walk_calls(rhs, out); }
        Expr::If { cond, then, else_ } => {
            walk_calls(cond, out); walk_calls(then, out); walk_calls(else_, out);
        }
        Expr::Let { value, body, .. } => { walk_calls(value, out); walk_calls(body, out); }
        Expr::Assign { value, .. } => walk_calls(value, out),
        Expr::Deref(inner) => walk_calls(inner, out),
        Expr::RecordLit { fields, .. } =>
            for (_, e) in fields { walk_calls(e, out); },
        Expr::Field(recv, _) => walk_calls(recv, out),
        Expr::Variant { args, .. } => for a in args { walk_calls(a, out); },
        Expr::Match { scrutinee, arms } => {
            walk_calls(scrutinee, out);
            for arm in arms { walk_calls(&arm.body, out); }
        }
        Expr::MakeClosure { captures, .. } =>
            for c in captures { walk_calls(c, out); },
        Expr::Apply(callee, args) => {
            walk_calls(callee, out);
            for a in args { walk_calls(a, out); }
        }
        Expr::Array(items) => {
            // Array lit uses these runtime helpers regardless of
            // source-level calls.
            out.insert("array_new".to_string());
            if !items.is_empty() { out.insert("array_push".to_string()); }
            for x in items { walk_calls(x, out); }
        }
        Expr::For { iter, body, .. } => {
            // For loops always need array_len + some getter variant.
            // Declaring the whole set is harmless (the filter later
            // only emits declarations for names that appear here).
            out.insert("array_len".to_string());
            out.insert("array_get_int".to_string());
            out.insert("array_get_str".to_string());
            out.insert("array_get".to_string());
            walk_calls(iter, out);
            walk_calls(body, out);
        }
        Expr::Seq(es) => for x in es { walk_calls(x, out); },
        _ => {}
    }
}

/// Per-fn lowering state: SSA value counter, block counter,
/// variable binding stack, and an accumulating body of instruction
/// lines. Instructions are buffered per-block so phi edges can
/// reference the final block name that produced each incoming value
/// (LLVM requires that name on the phi line).
/// Carrier for per-program lowering info, passed through every
/// recursive descent into `lower_expr`. Keeps the signature tidy
/// instead of threading `&Program` and `&HashMap<...>` everywhere.
struct GlobalCtx<'a> {
    program: &'a Program,
    record_layouts: &'a HashMap<String, LlvmRecordLayout>,
    sum_layouts: &'a HashMap<String, LlvmSumLayout>,
}

/// Variant name → tag number for a sum type. Tags are assigned by
/// declaration order, matching the cranelift backend's SumLayout.
struct LlvmSumLayout {
    tags: HashMap<String, i64>,
    /// Per-variant payload types, needed by match pattern lowering
    /// to know whether a sub-pattern needs a load.
    variants: HashMap<String, Vec<Ty>>,
}

fn build_sum_layouts(program: &Program) -> HashMap<String, LlvmSumLayout> {
    let mut out = HashMap::new();
    for (name, def) in &program.types {
        out.insert(name.clone(), layout_for_sum(def));
    }
    out
}

fn layout_for_sum(def: &TypeDef) -> LlvmSumLayout {
    let mut tags = HashMap::new();
    let mut variants = HashMap::new();
    for (i, (vname, ptys)) in def.variants.iter().enumerate() {
        tags.insert(vname.clone(), i as i64);
        variants.insert(vname.clone(), ptys.clone());
    }
    LlvmSumLayout { tags, variants }
}

/// Conservatively check whether any BinOp in the program might
/// have String operands, which would require the runtime concat /
/// equality helpers. Scans for any StringLit or str-returning
/// intrinsic directly under a BinOp. False positives are fine —
/// worst case we declare an unused extern.
fn any_string_binop(program: &Program) -> bool {
    fn binop_has_string(lhs: &Expr, rhs: &Expr) -> bool {
        has_string(lhs) || has_string(rhs)
    }
    fn has_string(e: &Expr) -> bool {
        let e = e.peel();
        match e {
            Expr::StringLit(_) => true,
            Expr::Call { f, .. } =>
                matches!(f.as_str(),
                    "int_to_str" | "str_sub" | "str_substr" | "str_trim"
                    | "str_at" | "args_get" | "env_get" | "read_file"
                    | "read_line" | "str_split"),
            _ => false,
        }
    }
    fn walk(e: &Expr) -> bool {
        let e = e.peel();
        match e {
            Expr::BinOp { lhs, rhs, .. } if binop_has_string(lhs, rhs) => true,
            Expr::BinOp { lhs, rhs, .. } => walk(lhs) || walk(rhs),
            Expr::If { cond, then, else_ } => walk(cond) || walk(then) || walk(else_),
            Expr::Let { value, body, .. } => walk(value) || walk(body),
            Expr::Assign { value, .. } => walk(value),
            Expr::Deref(inner) => walk(inner),
            Expr::Call { args, .. } => args.iter().any(walk),
            Expr::RecordLit { fields, .. } => fields.iter().any(|(_, e)| walk(e)),
            Expr::Field(recv, _) => walk(recv),
            Expr::Variant { args, .. } => args.iter().any(walk),
            Expr::Match { scrutinee, arms } =>
                walk(scrutinee) || arms.iter().any(|a| walk(&a.body)),
            Expr::Seq(es) => es.iter().any(walk),
            _ => false,
        }
    }
    program.fn_bodies.values().any(walk)
}

struct SpawnInfo {
    uses_fn_spawn: bool,
    uses_closure_spawn: bool,
}

fn any_spawn_use(program: &Program) -> SpawnInfo {
    fn walk(e: &Expr, program: &Program, info: &mut SpawnInfo) {
        let e = e.peel();
        match e {
            Expr::Spawn(name, args) => {
                // If `name` is not a global fn body, treat as a
                // closure-spawn. Mirrors the lowering dispatch.
                if program.fn_bodies.contains_key(name) {
                    info.uses_fn_spawn = true;
                } else {
                    info.uses_closure_spawn = true;
                }
                for a in args { walk(a, program, info); }
            }
            Expr::BinOp { lhs, rhs, .. } => { walk(lhs, program, info); walk(rhs, program, info); }
            Expr::If { cond, then, else_ } => { walk(cond, program, info); walk(then, program, info); walk(else_, program, info); }
            Expr::Let { value, body, .. } => { walk(value, program, info); walk(body, program, info); }
            Expr::Assign { value, .. } => walk(value, program, info),
            Expr::Deref(inner) => walk(inner, program, info),
            Expr::Call { args, .. } => for a in args { walk(a, program, info); },
            Expr::RecordLit { fields, .. } => for (_, e) in fields { walk(e, program, info); },
            Expr::Field(recv, _) => walk(recv, program, info),
            Expr::Variant { args, .. } => for a in args { walk(a, program, info); },
            Expr::Match { scrutinee, arms } => {
                walk(scrutinee, program, info);
                for arm in arms { walk(&arm.body, program, info); }
            }
            Expr::Array(items) => for i in items { walk(i, program, info); },
            Expr::For { iter, body, .. } => { walk(iter, program, info); walk(body, program, info); }
            Expr::Apply(c, args) => { walk(c, program, info); for a in args { walk(a, program, info); } }
            Expr::MakeClosure { captures, .. } => for c in captures { walk(c, program, info); },
            Expr::Seq(es) => for e in es { walk(e, program, info); },
            _ => {}
        }
    }
    let mut info = SpawnInfo { uses_fn_spawn: false, uses_closure_spawn: false };
    for body in program.fn_bodies.values() { walk(body, program, &mut info); }
    info
}

fn any_dict_empty(program: &Program) -> bool {
    fn walk(e: &Expr) -> bool {
        let e = e.peel();
        match e {
            Expr::DictEmpty(..) => true,
            Expr::BinOp { lhs, rhs, .. } => walk(lhs) || walk(rhs),
            Expr::If { cond, then, else_ } => walk(cond) || walk(then) || walk(else_),
            Expr::Let { value, body, .. } => walk(value) || walk(body),
            Expr::Assign { value, .. } => walk(value),
            Expr::Deref(inner) => walk(inner),
            Expr::Call { args, .. } => args.iter().any(walk),
            Expr::RecordLit { fields, .. } => fields.iter().any(|(_, e)| walk(e)),
            Expr::Field(recv, _) => walk(recv),
            Expr::Variant { args, .. } => args.iter().any(walk),
            Expr::Match { scrutinee, arms } =>
                walk(scrutinee) || arms.iter().any(|a| walk(&a.body)),
            Expr::Array(items) => items.iter().any(walk),
            Expr::For { iter, body, .. } => walk(iter) || walk(body),
            Expr::Apply(c, args) => walk(c) || args.iter().any(walk),
            Expr::MakeClosure { captures, .. } => captures.iter().any(walk),
            Expr::Seq(es) => es.iter().any(walk),
            _ => false,
        }
    }
    program.fn_bodies.values().any(walk)
}

fn any_closure_use(program: &Program) -> bool {
    fn walk(e: &Expr) -> bool {
        let e = e.peel();
        match e {
            Expr::MakeClosure { .. } | Expr::EnvLoad(_) | Expr::Apply(..) => true,
            Expr::BinOp { lhs, rhs, .. } => walk(lhs) || walk(rhs),
            Expr::If { cond, then, else_ } => walk(cond) || walk(then) || walk(else_),
            Expr::Let { value, body, .. } => walk(value) || walk(body),
            Expr::Assign { value, .. } => walk(value),
            Expr::Deref(inner) => walk(inner),
            Expr::Call { args, .. } => args.iter().any(walk),
            Expr::RecordLit { fields, .. } => fields.iter().any(|(_, e)| walk(e)),
            Expr::Field(recv, _) => walk(recv),
            Expr::Variant { args, .. } => args.iter().any(walk),
            Expr::Match { scrutinee, arms } =>
                walk(scrutinee) || arms.iter().any(|a| walk(&a.body)),
            Expr::Seq(es) => es.iter().any(walk),
            _ => false,
        }
    }
    program.fn_bodies.values().any(walk)
}

fn any_sum_use(program: &Program) -> bool {
    fn walk(e: &Expr) -> bool {
        let e = e.peel();
        match e {
            Expr::Variant { .. } | Expr::Match { .. } => true,
            Expr::BinOp { lhs, rhs, .. } => walk(lhs) || walk(rhs),
            Expr::If { cond, then, else_ } => walk(cond) || walk(then) || walk(else_),
            Expr::Let { value, body, .. } => walk(value) || walk(body),
            Expr::Assign { value, .. } => walk(value),
            Expr::Deref(inner) => walk(inner),
            Expr::Call { args, .. } => args.iter().any(walk),
            Expr::RecordLit { fields, .. } => fields.iter().any(|(_, e)| walk(e)),
            Expr::Field(recv, _) => walk(recv),
            Expr::Seq(es) => es.iter().any(walk),
            _ => false,
        }
    }
    program.fn_bodies.values().any(walk)
}

/// How a named source binding is realized in LLVM IR.
#[derive(Clone)]
enum Binding {
    /// An immediate SSA operand (the bare value, unprefixed). Covers
    /// `let` bindings and plain (non-inout) fn params.
    Value(String),
    /// An i64 operand holding the pointer to a stack-allocated slot.
    /// Covers `var` locals. `Var(name)` implicitly loads; `Assign`
    /// stores; `Borrow` returns the pointer.
    VarSlot(String),
    /// An i64 operand holding a pointer passed in through an inout
    /// parameter. `Var(name)` returns the pointer itself (inout
    /// semantics: the bare name is the reference); `*x` loads; `x
    /// = v` stores; `&x` re-passes the pointer.
    InoutSlot(String),
}

struct FnCtx {
    next_tmp: u32,
    next_block: u32,
    /// Per-fn counter for minting unique string-literal symbol
    /// names. Global IR names must be unique across the module, so
    /// the final symbol combines fn name + this counter.
    str_counter: u32,
    fn_name: String,
    /// Module-level global definitions to emit above the fn defs.
    /// Populated by StringLit lowering; drained by emit_program_llvm
    /// after each fn is built.
    globals: Vec<String>,
    /// Name of the block currently being emitted into. Updated
    /// whenever we switch to a new block via `enter_block`. Phi
    /// nodes read this after lowering each branch to get the
    /// correct incoming-edge label — critical when a branch's
    /// expression itself contains nested control flow and ends in
    /// a block other than the one we originally branched into.
    current_block: String,
    /// Binding stack. Most-recent push wins on shadowing.
    env: Vec<(String, Binding)>,
    /// Parallel stack of declared types — used by the field-access
    /// path to resolve which record layout applies. Populated from
    /// fn params and Let values. Mirrors the cranelift backend's
    /// `env_ty`; kept deliberately minimal (only the cases the
    /// supported expression subset can produce).
    env_ty: Vec<(String, Ty)>,
    /// Instruction stream. Each entry is one line of LLVM text
    /// (already indented). Flushed at the end of lowering.
    lines: Vec<String>,
}

impl FnCtx {
    fn new(fn_name: &str) -> Self {
        Self {
            next_tmp: 0,
            next_block: 0,
            str_counter: 0,
            fn_name: fn_name.to_string(),
            globals: Vec::new(),
            current_block: "entry".to_string(),
            env: Vec::new(),
            env_ty: Vec::new(),
            lines: Vec::new(),
        }
    }
    fn bind_ty(&mut self, name: &str, ty: Ty) {
        self.env_ty.push((name.to_string(), ty));
    }
    fn lookup_ty(&self, name: &str) -> Option<Ty> {
        for (k, v) in self.env_ty.iter().rev() {
            if k == name { return Some(v.clone()); }
        }
        None
    }
    fn enter_block(&mut self, name: &str) {
        self.lines.push(format!("{}:", name));
        self.current_block = name.to_string();
    }
    fn fresh_name(&mut self, hint: &str) -> String {
        let n = self.next_tmp;
        self.next_tmp += 1;
        // Prefix with `t` so LLVM sees these as named (not anonymous)
        // locals. Name hygiene is loose — we just need uniqueness.
        // Sanitize hint to alnum + underscore.
        let clean: String = hint.chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
            .collect();
        format!("t{}_{}", n, clean)
    }
    fn fresh_block(&mut self, hint: &str) -> String {
        let n = self.next_block;
        self.next_block += 1;
        let clean: String = hint.chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
            .collect();
        format!("bb{}_{}", n, clean)
    }
    fn bind(&mut self, name: &str, operand: String) {
        self.env.push((name.to_string(), Binding::Value(operand)));
    }
    fn bind_var_slot(&mut self, name: &str, ptr_as_i64: String) {
        self.env.push((name.to_string(), Binding::VarSlot(ptr_as_i64)));
    }
    fn bind_inout_slot(&mut self, name: &str, ptr_as_i64: String) {
        self.env.push((name.to_string(), Binding::InoutSlot(ptr_as_i64)));
    }
    fn lookup(&self, name: &str) -> Option<Binding> {
        for (k, v) in self.env.iter().rev() {
            if k == name { return Some(v.clone()); }
        }
        None
    }
    fn emit(&mut self, line: String) { self.lines.push(line); }
    fn flush(&self, w: &mut String) -> std::fmt::Result {
        for l in &self.lines { writeln!(w, "{}", l)?; }
        Ok(())
    }
}

/// Lower an expression to an LLVM IR operand string (either a
/// `%name` ref or an immediate literal). All Ember values are i64
/// at this layer.
fn lower_expr(
    e: &Expr,
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    let e = e.peel();
    match e {
        Expr::IntLit(n) => Ok(n.to_string()),
        Expr::BoolLit(b) => Ok(if *b { "1".to_string() } else { "0".to_string() }),
        Expr::UnitLit => Ok("0".to_string()),
        Expr::StringLit(s) => lower_string_lit(s, ctx),
        Expr::Var(name) => lower_var_read(name, ctx),
        Expr::BinOp { op, lhs, rhs } => lower_binop(*op, lhs, rhs, ctx, gctx),
        Expr::If { cond, then, else_ } => lower_if(cond, then, else_, ctx, gctx),
        Expr::Let { mutable, name, ann, value, body } => {
            // Determine the binding's type: explicit annotation wins,
            // else infer from the initializer. Used by Field dispatch.
            let bind_ty = ann.clone()
                .unwrap_or_else(|| infer_ty(value, ctx, gctx));
            // The lift pass rewrites mutable captures as
            //   `let n = __var_box_new(init)`
            // — an immutable Let whose value is a heap address the
            // rest of the body treats as a pointer (`n = v` writes
            // through it, `*n` reads, `&n` yields it). For codegen,
            // that's exactly the same shape as an inout parameter
            // holding a pointer, so bind it as InoutSlot.
            let is_box_alias = !*mutable && is_var_box_new(value);
            let needs_clone = is_record_type_llvm(&bind_ty, gctx.program)
                && needs_record_clone_llvm(value);
            let mut v = lower_expr(value, ctx, gctx)?;
            // MVS: `let y = x` on a record yields an independent
            // copy. `ember_record_clone` deep-copies via the field
            // bitmap — recursive through nested dict/array/record
            // fields — which is what "mutable value semantics" means
            // at runtime. Fresh constructors (RecordLit, Call, Apply)
            // already return rc=1 blocks, so skip the clone there.
            if needs_clone {
                let t = ctx.fresh_name(&format!("{}_clone", name));
                ctx.emit(format!(
                    "  %{} = call i64 @ember_record_clone(i64 {})", t, v));
                v = format!("%{}", t);
            }
            if *mutable {
                // `var x = v`: alloca + initial store. We hold the
                // slot pointer as i64 so inout calls can pass it
                // directly via &x (no extra conversion). LLVM's
                // mem2reg promotes these allocas to SSA when nothing
                // escapes, so the alloca+load/store pattern costs
                // nothing after optimization.
                let slot = ctx.fresh_name(&format!("{}_slot", name));
                ctx.emit(format!("  %{} = alloca i64, align 8", slot));
                ctx.emit(format!("  store i64 {}, ptr %{}", v, slot));
                let slot_i64 = ctx.fresh_name(&format!("{}_addr", name));
                ctx.emit(format!("  %{} = ptrtoint ptr %{} to i64", slot_i64, slot));
                ctx.bind_var_slot(name, slot_i64);
            } else if is_box_alias {
                // Bind as an inout-style slot: `*x` / `x = v` / `&x`
                // all work through the stored box address.
                let bound = v.strip_prefix('%').map(str::to_string)
                    .unwrap_or_else(|| {
                        let t = ctx.fresh_name(name);
                        ctx.emit(format!("  %{} = add i64 0, {}", t, v));
                        t
                    });
                ctx.bind_inout_slot(name, bound);
            } else {
                // `let x = v`: immediate SSA binding. If the value
                // is a literal, materialize it so later references
                // uniformly look like `%name`.
                let bound = if let Some(stripped) = v.strip_prefix('%') {
                    stripped.to_string()
                } else {
                    let t = ctx.fresh_name(name);
                    ctx.emit(format!("  %{} = add i64 0, {}", t, v));
                    t
                };
                ctx.bind(name, bound);
            }
            ctx.bind_ty(name, bind_ty);
            let r = lower_expr(body, ctx, gctx)?;
            // No unbind — fn-local scope, each Let adds to env and
            // the whole thing drops at fn end. Shadowing works via
            // rev-lookup in `lookup`.
            Ok(r)
        }
        Expr::Assign { target, value } => {
            // MVS: if the target's declared type is a record and
            // the value is an alias (Var/Field/etc. — not a fresh
            // constructor), clone the value before storing. `inout R`
            // targets unwrap to R for the check.
            let target_ty = ctx.lookup_ty(target);
            let eff_ty = match &target_ty {
                Some(Ty::Inout(_, inner)) => Some((**inner).clone()),
                other => other.clone(),
            };
            let needs_clone = eff_ty.as_ref()
                .map(|t| is_record_type_llvm(t, gctx.program))
                .unwrap_or(false)
                && needs_record_clone_llvm(value);

            let mut v = lower_expr(value, ctx, gctx)?;
            if needs_clone {
                let t = ctx.fresh_name(&format!("{}_clone", target));
                ctx.emit(format!(
                    "  %{} = call i64 @ember_record_clone(i64 {})", t, v));
                v = format!("%{}", t);
            }
            // VarSlot / InoutSlot hold an i64 pointer; Value holds
            // an i64 that, after the lift pass, may itself be a
            // heap-box address (captured-var rewrite). All three
            // cases store through the i64 as a pointer — mirrors
            // the cranelift backend's treatment.
            let addr_i64 = match ctx.lookup(target) {
                Some(Binding::VarSlot(p))
                | Some(Binding::InoutSlot(p))
                | Some(Binding::Value(p)) => format!("%{}", p),
                None => return Err(format!("llvm: assign to unbound `{}`", target)),
            };
            let p = ctx.fresh_name("wptr");
            ctx.emit(format!("  %{} = inttoptr i64 {} to ptr", p, addr_i64));
            ctx.emit(format!("  store i64 {}, ptr %{}", v, p));
            // Assign is a statement; its value is Unit.
            Ok("0".to_string())
        }
        Expr::Borrow(name) => {
            // Same widening as Assign: Value bindings may be post-
            // lift box addresses, in which case `&name` just re-
            // yields the address.
            let addr_i64 = match ctx.lookup(name) {
                Some(Binding::VarSlot(p))
                | Some(Binding::InoutSlot(p))
                | Some(Binding::Value(p)) => format!("%{}", p),
                None => return Err(format!("llvm: borrow of unbound `{}`", name)),
            };
            Ok(addr_i64)
        }
        Expr::Deref(inner) => {
            let addr = lower_expr(inner, ctx, gctx)?;
            let p = ctx.fresh_name("dptr");
            ctx.emit(format!("  %{} = inttoptr i64 {} to ptr", p, addr));
            let v = ctx.fresh_name("dval");
            ctx.emit(format!("  %{} = load i64, ptr %{}", v, p));
            Ok(format!("%{}", v))
        }
        Expr::Call { f, args } => lower_call(f, args, ctx, gctx),
        Expr::RecordLit { ty, fields } => lower_record_lit(ty, fields, ctx, gctx),
        Expr::Field(recv, fname) => lower_field(recv, fname, ctx, gctx),
        Expr::Variant { ty, variant, args } => lower_variant(ty, variant, args, ctx, gctx),
        Expr::Match { scrutinee, arms } => lower_match(scrutinee, arms, ctx, gctx),
        Expr::MakeClosure { fn_name, captures, bitmap } =>
            lower_make_closure(fn_name, captures, *bitmap, ctx, gctx),
        Expr::EnvLoad(offset) => lower_env_load(*offset, ctx),
        Expr::Apply(callee, args) => lower_apply(callee, args, ctx, gctx),
        Expr::Array(items) => lower_array_lit(items, ctx, gctx),
        Expr::DictEmpty(k, v) => lower_dict_empty(k, v, ctx),
        Expr::For { var, var_ty, iter, body } =>
            lower_for(var, var_ty.as_ref(), iter, body, ctx, gctx),
        Expr::Spawn(name, args) => lower_spawn(name, args, ctx, gctx),
        Expr::Seq(exprs) => {
            let mut last = "0".to_string();
            for x in exprs { last = lower_expr(x, ctx, gctx)?; }
            Ok(last)
        }
        other => Err(format!("llvm: unsupported expr: {:?}", std::mem::discriminant(other))),
    }
}

fn lower_record_lit(
    ty: &str,
    fields: &[(String, Expr)],
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    let layout = gctx.record_layouts.get(ty)
        .ok_or_else(|| format!("llvm: no layout for record `{}`", ty))?;
    let n_fields = layout.ordered.len();
    if n_fields > 16 {
        return Err(format!(
            "llvm: record `{}` has {} fields (>16 cap)", ty, n_fields));
    }

    // Per-field resource code (4 bits per slot). Drives per-field
    // retain at construction and the runtime's release cascade on
    // drop + deep-clone on record_clone.
    let mut bitmap: u64 = 0;
    for (i, (_, fty)) in layout.ordered.iter().enumerate() {
        let code = resource_kind_code(fty, gctx) as u64;
        bitmap |= code << (i * 4);
    }

    // Allocate the record block.
    let rec = ctx.fresh_name(&format!("rec_{}", ty));
    ctx.emit(format!(
        "  %{} = call i64 @ember_record_new(i64 {}, i64 {})",
        rec, n_fields, bitmap));

    // Evaluate each field in source order; retain resource fields so
    // the record owns an independent ref; store at the declared
    // offset. Field iteration order follows source order, while the
    // bitmap index follows declaration order — so look up the
    // declaration index per field name.
    for (fname, fexpr) in fields {
        let mut val = lower_expr(fexpr, ctx, gctx)?;
        let offset = layout.fields.get(fname).copied()
            .ok_or_else(|| format!("llvm: no field `{}` on record `{}`", fname, ty))?;
        let decl_idx = layout.ordered.iter().position(|(n, _)| n == fname)
            .ok_or_else(|| format!("llvm: field `{}` not in def of `{}`", fname, ty))?;
        let code = ((bitmap >> (decl_idx * 4)) & 0b1111) as i64;
        if let Some(retain_sym) = retain_fn_for_code(code) {
            let t = ctx.fresh_name(&format!("{}_ret", fname));
            ctx.emit(format!(
                "  %{} = call i64 @{}(i64 {})", t, retain_sym, val));
            val = format!("%{}", t);
        }
        store_at_offset(&format!("%{}", rec), offset, &val, ctx);
    }

    Ok(format!("%{}", rec))
}

/// Map the 4-bit resource code to the runtime retain symbol, or
/// None for plain values. Matches the cranelift backend's encoding.
fn retain_fn_for_code(code: i64) -> Option<&'static str> {
    match code {
        1 => Some("ember_box_retain"),
        2 => Some("ember_closure_retain"),
        3 => Some("ember_str_retain"),
        4 => Some("ember_dict_retain"),
        5 => Some("ember_array_retain"),
        6 => Some("ember_sum_retain"),
        7 => Some("ember_record_retain"),
        _ => None,
    }
}

fn lower_field(
    recv: &Expr,
    fname: &str,
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    let recv_ty = infer_ty(recv, ctx, gctx);
    let rec_name = match &recv_ty {
        Ty::Named(n) => n.clone(),
        Ty::Inout(_, inner) => match inner.as_ref() {
            Ty::Named(n) => n.clone(),
            _ => return Err(format!("llvm: field on non-record receiver ({:?})", recv_ty)),
        },
        _ => return Err(format!("llvm: field on non-record receiver ({:?})", recv_ty)),
    };
    let layout = gctx.record_layouts.get(&rec_name)
        .ok_or_else(|| format!("llvm: no layout for record `{}`", rec_name))?;
    let offset = layout.fields.get(fname).copied()
        .ok_or_else(|| format!("llvm: no field `{}` on record `{}`", fname, rec_name))?;

    let base = lower_expr(recv, ctx, gctx)?;
    let loaded = load_at_offset(&base, offset, ctx, fname);
    Ok(loaded)
}

fn store_at_offset(base_operand: &str, offset: u32, val: &str, ctx: &mut FnCtx) {
    let p = ctx.fresh_name("fsp");
    // Treat the i64 operand as a ptr, GEP by byte offset, store.
    ctx.emit(format!("  %{} = inttoptr i64 {} to ptr", p, base_operand));
    let off = ctx.fresh_name("foff");
    ctx.emit(format!(
        "  %{} = getelementptr i8, ptr %{}, i64 {}", off, p, offset));
    ctx.emit(format!("  store i64 {}, ptr %{}", val, off));
}

fn load_at_offset(base_operand: &str, offset: u32, ctx: &mut FnCtx, hint: &str) -> String {
    let p = ctx.fresh_name(&format!("lp_{}", hint));
    ctx.emit(format!("  %{} = inttoptr i64 {} to ptr", p, base_operand));
    let off = ctx.fresh_name(&format!("loff_{}", hint));
    ctx.emit(format!(
        "  %{} = getelementptr i8, ptr %{}, i64 {}", off, p, offset));
    let v = ctx.fresh_name(&format!("fld_{}", hint));
    ctx.emit(format!("  %{} = load i64, ptr %{}", v, off));
    format!("%{}", v)
}

fn is_plain_i64_ty(ty: &Ty) -> bool {
    matches!(ty, Ty::Int | Ty::Bool | Ty::Unit)
}

/// Emit a string literal as a module-level constant matching the
/// cranelift backend's layout: `[rc=i64::MAX][len][bytes]` with
/// 8-byte alignment. The user-visible handle is block+16 — a ptr
/// into the bytes section — computed at the use site via a
/// constant GEP. Retain/release on i64::MAX short-circuits in the
/// runtime, so literals cost no allocation.
fn lower_string_lit(s: &str, ctx: &mut FnCtx) -> Result<String, String> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let sym = format!("@.str_{}_{}", ctx.fn_name, ctx.str_counter);
    ctx.str_counter += 1;

    // Build the escape-encoded byte array body for the LLVM literal.
    let mut esc = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        match b {
            b'\\' | b'"' => { esc.push_str(&format!("\\{:02X}", b)); }
            0x20..=0x7e  => { esc.push(b as char); }
            _            => { esc.push_str(&format!("\\{:02X}", b)); }
        }
    }

    // Global definition: `<{ i64, i64, [N x i8] }>` packed-style
    // struct with the three fields concretely laid out. Alignment
    // 8 so the refcount read is well-aligned. `internal` linkage
    // so the symbol stays local to this object.
    ctx.globals.push(format!(
        "{} = internal constant <{{ i64, i64, [{n} x i8] }}> \
         <{{ i64 9223372036854775807, i64 {n}, [{n} x i8] c\"{}\" }}>, align 8",
        sym, esc, n = len));

    // Compute the user-visible handle: (ptr sym) + 16, as i64.
    // `getelementptr inbounds i8, ptr %sym, i64 16` is a constant
    // expression; LLVM folds it at compile time and the resulting
    // i64 is a symbol-relative offset the linker resolves.
    let hp = ctx.fresh_name("strp");
    let h = ctx.fresh_name("strh");
    ctx.emit(format!(
        "  %{} = getelementptr inbounds i8, ptr {}, i64 16", hp, sym));
    ctx.emit(format!("  %{} = ptrtoint ptr %{} to i64", h, hp));
    Ok(format!("%{}", h))
}

fn lower_variant(
    ty: &str,
    variant: &str,
    args: &[Expr],
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    if ty == "_" {
        return Err(format!(
            "llvm: `.{}`: write `Type::{}(...)` explicitly (bidirectional typing pending)",
            variant, variant));
    }
    let layout = gctx.sum_layouts.get(ty)
        .ok_or_else(|| format!("llvm: unknown sum type `{}`", ty))?;
    let tag = *layout.tags.get(variant)
        .ok_or_else(|| format!("llvm: unknown variant `{}::{}`", ty, variant))?;
    let payload_tys = layout.variants.get(variant)
        .ok_or_else(|| format!("llvm: variant `{}::{}` not found", ty, variant))?;
    if payload_tys.len() != args.len() {
        return Err(format!(
            "llvm: variant `{}::{}` expects {} payload(s), got {}",
            ty, variant, payload_tys.len(), args.len()));
    }
    if args.len() > 8 {
        return Err(format!(
            "llvm: variants support at most 8 payloads (got {} in `{}::{}`)",
            args.len(), ty, variant));
    }

    // Build the payload bitmap from the declared types. ember_sum_new
    // uses it to retain resource payloads at construction (and the
    // runtime's release path uses it on drop).
    let mut bitmap: u64 = 0;
    for (i, pty) in payload_tys.iter().enumerate() {
        let code = resource_kind_code(pty, gctx) as u64;
        bitmap |= code << (i * 4);
    }

    // Evaluate payloads, padding with zero up to 8. Note: ember_sum_new
    // itself handles the retains (unlike the record path), so the
    // compiler only needs to hand it the raw values.
    let mut operands = [String::from("0"), String::from("0"), String::from("0"),
                        String::from("0"), String::from("0"), String::from("0"),
                        String::from("0"), String::from("0")];
    for (i, a) in args.iter().enumerate() {
        operands[i] = lower_expr(a, ctx, gctx)?;
    }

    let t = ctx.fresh_name(&format!("sum_{}_{}", ty, variant));
    let args_str = format!(
        "i64 {}, i64 {}, i64 {}, i64 {}, i64 {}, i64 {}, i64 {}, i64 {}, i64 {}, i64 {}, i64 {}",
        args.len(), bitmap, tag,
        operands[0], operands[1], operands[2], operands[3],
        operands[4], operands[5], operands[6], operands[7],
    );
    ctx.emit(format!(
        "  %{} = call i64 @ember_sum_new({})", t, args_str));
    Ok(format!("%{}", t))
}

fn lower_spawn(
    name: &str,
    args: &[Expr],
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    if args.len() > 3 {
        return Err(format!(
            "llvm: spawn `{}`: v1 supports up to 3 args (got {})",
            name, args.len()));
    }

    // Closure-spawn path: `name` is a local binding holding a fat
    // pointer. Pass fat + args directly to ember_spawn_closure_N.
    if ctx.lookup(name).is_some() {
        let fat = lower_var_read(name, ctx)?;
        let mut operands = vec![format!("i64 {}", fat)];
        for a in args {
            let v = lower_expr(a, ctx, gctx)?;
            operands.push(format!("i64 {}", v));
        }
        let t = ctx.fresh_name(&format!("spawn_clos_{}", name));
        ctx.emit(format!(
            "  %{} = call i64 @ember_spawn_closure_{}({})",
            t, args.len(), operands.join(", ")));
        return Ok(format!("%{}", t));
    }

    // Fn-pointer path: spawn a global fn. Take its address, then
    // thread args through ember_spawn_N.
    let fn_addr = ctx.fresh_name(&format!("spawn_fn_{}", name));
    ctx.emit(format!(
        "  %{} = ptrtoint ptr @{} to i64", fn_addr, name));
    let mut operands = vec![format!("i64 %{}", fn_addr)];
    for a in args {
        let v = lower_expr(a, ctx, gctx)?;
        operands.push(format!("i64 {}", v));
    }
    let t = ctx.fresh_name(&format!("spawn_{}", name));
    ctx.emit(format!(
        "  %{} = call i64 @ember_spawn_{}({})",
        t, args.len(), operands.join(", ")));
    Ok(format!("%{}", t))
}

fn lower_array_lit(
    items: &[Expr],
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    // Element kind: 0 plain (Int/Bool/Unit), 3 str, 5 array, etc.
    // Matches the cranelift backend's return_resource_kind encoding.
    let elem_ty = if items.is_empty() {
        Ty::Int
    } else {
        infer_ty(&items[0], ctx, gctx)
    };
    let kind_code: i64 = resource_kind_code(&elem_ty, gctx);

    let arr = ctx.fresh_name("arr_new");
    ctx.emit(format!(
        "  %{} = call i64 @ember_array_new(i64 {})", arr, kind_code));
    if items.is_empty() {
        return Ok(format!("%{}", arr));
    }

    // array_push takes an inout Array (a stack-slot address), so
    // materialize one and pass its address across every push.
    let slot = ctx.fresh_name("arr_slot");
    ctx.emit(format!("  %{} = alloca i64, align 8", slot));
    ctx.emit(format!("  store i64 %{}, ptr %{}", arr, slot));
    let slot_i64 = ctx.fresh_name("arr_slot_i64");
    ctx.emit(format!("  %{} = ptrtoint ptr %{} to i64", slot_i64, slot));

    for item in items {
        let v = lower_expr(item, ctx, gctx)?;
        let tmp = ctx.fresh_name("push_ret");
        ctx.emit(format!(
            "  %{} = call i64 @ember_array_push(i64 %{}, i64 {})",
            tmp, slot_i64, v));
    }

    // Re-read the handle in case the runtime reallocated during any
    // of the pushes. The runtime writes the new pointer back through
    // the slot, so loading the slot gives the current handle.
    let final_v = ctx.fresh_name("arr_final");
    ctx.emit(format!("  %{} = load i64, ptr %{}", final_v, slot));
    Ok(format!("%{}", final_v))
}

fn lower_dict_empty(
    k_ty: &Ty,
    v_ty: &Ty,
    ctx: &mut FnCtx,
) -> Result<String, String> {
    // Key flavor: 0 for Int/Bool, 1 for Str. Value kind follows the
    // same resource-bitmap encoding used elsewhere.
    let key_is_str: i64 = match k_ty {
        Ty::Str => 1,
        Ty::Int | Ty::Bool => 0,
        _ => return Err(format!(
            "llvm: Dict key type {:?} unsupported (use Int, Bool, or String)", k_ty)),
    };
    let value_kind: i64 = match v_ty {
        Ty::Fn(..)   => 2,
        Ty::Str      => 3,
        Ty::Dict(..) => 4,
        _            => 0,
    };
    let d = ctx.fresh_name("dict_new");
    ctx.emit(format!(
        "  %{} = call i64 @ember_dict_new(i64 {}, i64 {})",
        d, key_is_str, value_kind));
    Ok(format!("%{}", d))
}

fn lower_for(
    var: &str,
    var_ty: Option<&Ty>,
    iter: &Expr,
    body: &Expr,
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    // Element type + getter resolution mirrors the cranelift path.
    let elem_ty = if let Some(t) = var_ty {
        t.clone()
    } else {
        match infer_ty(iter, ctx, gctx).array_elem() {
            Some(Ty::Never) => Ty::Int,
            Some(t) => t,
            None => Ty::Int,
        }
    };
    let getter_sym = match &elem_ty {
        Ty::Str => "ember_array_get_str",
        Ty::Named(n) if gctx.program.records.contains_key(n) => "ember_array_get",
        Ty::Named(n) if gctx.program.types.contains_key(n)   => "ember_array_get",
        Ty::Dict(..) => "ember_array_get",
        _ => "ember_array_get_int",
    };

    let arr = lower_expr(iter, ctx, gctx)?;
    let len = ctx.fresh_name("arr_len");
    ctx.emit(format!(
        "  %{} = call i64 @ember_array_len(i64 {})", len, arr));

    // Loop index in a fresh alloca — mem2reg turns this back into SSA.
    let i_slot = ctx.fresh_name("i_slot");
    ctx.emit(format!("  %{} = alloca i64, align 8", i_slot));
    ctx.emit(format!("  store i64 0, ptr %{}", i_slot));

    let hdr  = ctx.fresh_block("for_hdr");
    let body_bb = ctx.fresh_block("for_body");
    let cont = ctx.fresh_block("for_cont");
    ctx.emit(format!("  br label %{}", hdr));

    // Loop header: i < n? branch to body or exit.
    ctx.enter_block(&hdr);
    let i_cur = ctx.fresh_name("i_cur");
    ctx.emit(format!("  %{} = load i64, ptr %{}", i_cur, i_slot));
    let cmp = ctx.fresh_name("for_cmp");
    ctx.emit(format!("  %{} = icmp slt i64 %{}, %{}", cmp, i_cur, len));
    ctx.emit(format!(
        "  br i1 %{}, label %{}, label %{}", cmp, body_bb, cont));

    // Body: load element, bind, execute body, increment.
    ctx.enter_block(&body_bb);
    let i_body = ctx.fresh_name("i_body");
    ctx.emit(format!("  %{} = load i64, ptr %{}", i_body, i_slot));
    let elem = ctx.fresh_name("for_elem");
    ctx.emit(format!(
        "  %{} = call i64 @{}(i64 {}, i64 %{})",
        elem, getter_sym, arr, i_body));
    let prev_env_len = ctx.env.len();
    let prev_ty_len  = ctx.env_ty.len();
    ctx.bind(var, elem.clone());
    ctx.bind_ty(var, elem_ty.clone());
    let _ = lower_expr(body, ctx, gctx)?;
    // Scope cleanup: drop the var and ty bindings added for this body.
    ctx.env.truncate(prev_env_len);
    ctx.env_ty.truncate(prev_ty_len);

    let next = ctx.fresh_name("i_next");
    ctx.emit(format!("  %{} = add i64 %{}, 1", next, i_body));
    ctx.emit(format!("  store i64 %{}, ptr %{}", next, i_slot));
    ctx.emit(format!("  br label %{}", hdr));

    // For returns Unit.
    ctx.enter_block(&cont);
    Ok("0".to_string())
}

fn resource_kind_code(ty: &Ty, gctx: &GlobalCtx) -> i64 {
    match ty {
        Ty::Str                 => 3,
        Ty::Dict(..)            => 4,
        Ty::Array(..)           => 5,
        Ty::Fn(..)              => 2,
        // Bare `Array` without a type parameter comes through as a
        // named type — treat it the same as Ty::Array for resource
        // accounting. Matches `return_resource_kind` in main.rs.
        Ty::Named(n) if n == "Array" => 5,
        Ty::Named(n) if gctx.program.types.contains_key(n)   => 6,
        Ty::Named(n) if gctx.program.records.contains_key(n) => 7,
        _ => 0,
    }
}

fn lower_make_closure(
    fn_name: &str,
    captures: &[Expr],
    bitmap: u64,
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    // MVP skips resource retains — matches the record/variant path.
    // Any non-plain capture would leak through the closure's lifetime
    // without a release, but basic int-captured closures work.
    let _ = gctx;

    let n = captures.len();
    let fat = ctx.fresh_name(&format!("clos_{}", fn_name));
    ctx.emit(format!(
        "  %{} = call i64 @ember_closure_new(i64 {}, i64 {})",
        fat, n, bitmap));

    // Store fn_ptr at fat+0. Use a ptrtoint on the fn's address so
    // the stored value is an i64 — matches the cranelift backend's
    // `func_addr` path exactly.
    let fn_addr = ctx.fresh_name("fn_addr");
    ctx.emit(format!(
        "  %{} = ptrtoint ptr @{} to i64", fn_addr, fn_name));
    store_at_offset(&format!("%{}", fat), 0, &format!("%{}", fn_addr), ctx);

    // env_ptr at fat+8 = fat + 16 when captures exist, else 0.
    let env_ptr = if n == 0 {
        "0".to_string()
    } else {
        let t = ctx.fresh_name("env_ptr");
        ctx.emit(format!("  %{} = add i64 %{}, 16", t, fat));
        format!("%{}", t)
    };
    store_at_offset(&format!("%{}", fat), 8, &env_ptr, ctx);

    // Each capture goes at fat + 16 + i*8. Plain-value captures;
    // resource types would need runtime retain wiring (mirror the
    // record-field restriction — deferred to the same follow-up).
    for (i, cap_expr) in captures.iter().enumerate() {
        let v = lower_expr(cap_expr, ctx, gctx)?;
        let offset = 16 + (i as u32) * 8;
        store_at_offset(&format!("%{}", fat), offset, &v, ctx);
    }

    Ok(format!("%{}", fat))
}

fn lower_env_load(offset: u32, ctx: &mut FnCtx) -> Result<String, String> {
    let env_binding = ctx.lookup("__env")
        .ok_or_else(|| "llvm: EnvLoad outside a lifted-closure body".to_string())?;
    let env_i64 = match env_binding {
        Binding::Value(op)   => format!("%{}", op),
        Binding::VarSlot(p)  | Binding::InoutSlot(p) => format!("%{}", p),
    };
    let v = load_at_offset(&env_i64, offset, ctx, "env");
    Ok(v)
}

fn lower_apply(
    callee: &Expr,
    args: &[Expr],
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    let fat = lower_expr(callee, ctx, gctx)?;
    // Load fn_ptr (offset 0) as ptr; load env_ptr (offset 8) as i64.
    let fat_p = ctx.fresh_name("fat_p");
    ctx.emit(format!("  %{} = inttoptr i64 {} to ptr", fat_p, fat));
    let fn_ptr = ctx.fresh_name("fn_ptr");
    ctx.emit(format!("  %{} = load ptr, ptr %{}", fn_ptr, fat_p));
    let env_off = ctx.fresh_name("env_off");
    ctx.emit(format!("  %{} = getelementptr i8, ptr %{}, i64 8", env_off, fat_p));
    let env_ptr = ctx.fresh_name("env_ptr");
    ctx.emit(format!("  %{} = load i64, ptr %{}", env_ptr, env_off));

    // Evaluate each arg, then indirect-call fn_ptr(env_ptr, args...).
    let mut operands = Vec::with_capacity(args.len() + 1);
    operands.push(format!("i64 %{}", env_ptr));
    for a in args {
        let v = lower_expr(a, ctx, gctx)?;
        operands.push(format!("i64 {}", v));
    }
    let ret = ctx.fresh_name("apply_ret");
    ctx.emit(format!(
        "  %{} = call i64 %{}({})",
        ret, fn_ptr, operands.join(", ")));
    Ok(format!("%{}", ret))
}

fn lower_match(
    scrutinee: &Expr,
    arms: &[Arm],
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    // Determine the scrutinee's sum type so we can resolve variant
    // names to tag numbers.
    let scrut_ty = infer_ty(scrutinee, ctx, gctx);
    let sum_name = match &scrut_ty {
        Ty::Named(n) => n.clone(),
        Ty::Inout(_, inner) => match inner.as_ref() {
            Ty::Named(n) => n.clone(),
            _ => return Err(format!("llvm: match on non-sum receiver ({:?})", scrut_ty)),
        },
        _ => return Err(format!("llvm: match on non-sum receiver ({:?})", scrut_ty)),
    };
    let sum_layout = gctx.sum_layouts.get(&sum_name)
        .ok_or_else(|| format!("llvm: no sum layout for `{}`", sum_name))?;

    // Lower scrutinee once; load the tag at offset 0.
    let scrut_v = lower_expr(scrutinee, ctx, gctx)?;
    let sp = ctx.fresh_name("scrut_p");
    ctx.emit(format!("  %{} = inttoptr i64 {} to ptr", sp, scrut_v));
    let tag = ctx.fresh_name("scrut_tag");
    ctx.emit(format!("  %{} = load i64, ptr %{}", tag, sp));

    let cont_bb = ctx.fresh_block("match_cont");
    let mut incoming: Vec<(String, String)> = Vec::with_capacity(arms.len());
    let mut hit_catchall = false;

    for (i, arm) in arms.iter().enumerate() {
        match &arm.pat {
            Pattern::Variant { variant, sub } => {
                let expected = *sum_layout.tags.get(variant)
                    .ok_or_else(|| format!("llvm: unknown variant `{}` in match", variant))?;
                let arm_bb  = ctx.fresh_block(&format!("arm_{}", i));
                let next_bb = ctx.fresh_block(&format!("test_{}", i + 1));
                let eq = ctx.fresh_name(&format!("eq_{}", variant));
                ctx.emit(format!(
                    "  %{} = icmp eq i64 %{}, {}", eq, tag, expected));
                ctx.emit(format!(
                    "  br i1 %{}, label %{}, label %{}", eq, arm_bb, next_bb));

                // Arm body: bind each sub-pattern from the payload.
                ctx.enter_block(&arm_bb);
                let payload_tys = sum_layout.variants.get(variant).cloned()
                    .unwrap_or_default();
                for (idx, sp_pat) in sub.iter().enumerate() {
                    let pty = payload_tys.get(idx).cloned().unwrap_or(Ty::Int);
                    // Payload i lives at offset 8 + i*8 from the
                    // user-visible scrutinee pointer.
                    let off = 8 + (idx as u32) * 8;
                    match sp_pat {
                        Pattern::Bind(name) => {
                            let loaded = load_at_offset(&scrut_v,
                                off, ctx, &format!("p{}", idx));
                            // Strip %, store bare so lookup returns %-prefixed.
                            let bare = loaded.trim_start_matches('%').to_string();
                            ctx.bind(name, bare);
                            ctx.bind_ty(name, pty);
                        }
                        Pattern::Wild => {
                            // No binding needed, no load emitted.
                        }
                        _ => return Err(format!(
                            "llvm: nested / literal sub-patterns not supported yet ({:?})",
                            sp_pat)),
                    }
                }
                let v = lower_expr(&arm.body, ctx, gctx)?;
                let exit_block = ctx.current_block.clone();
                ctx.emit(format!("  br label %{}", cont_bb));
                incoming.push((v, exit_block));

                // Move on to testing the next arm.
                ctx.enter_block(&next_bb);
            }
            Pattern::Wild => {
                let v = lower_expr(&arm.body, ctx, gctx)?;
                let exit_block = ctx.current_block.clone();
                ctx.emit(format!("  br label %{}", cont_bb));
                incoming.push((v, exit_block));
                hit_catchall = true;
                break;
            }
            Pattern::Bind(name) => {
                let bare = scrut_v.trim_start_matches('%').to_string();
                ctx.bind(name, bare);
                ctx.bind_ty(name, scrut_ty.clone());
                let v = lower_expr(&arm.body, ctx, gctx)?;
                let exit_block = ctx.current_block.clone();
                ctx.emit(format!("  br label %{}", cont_bb));
                incoming.push((v, exit_block));
                hit_catchall = true;
                break;
            }
            other => return Err(format!(
                "llvm: match pattern not supported yet: {:?}",
                std::mem::discriminant(other))),
        }
    }

    // After the last Variant test with no catch-all, we land in a
    // block that should be unreachable if the match was exhaustive.
    // Emit `unreachable` — LLVM's propagator will fold it away if
    // the check passes.
    if !hit_catchall {
        ctx.emit("  unreachable".to_string());
    }

    ctx.enter_block(&cont_bb);
    let phi = ctx.fresh_name("match_phi");
    let edges: Vec<String> = incoming.iter()
        .map(|(v, b)| format!("[ {}, %{} ]", v, b))
        .collect();
    ctx.emit(format!("  %{} = phi i64 {}", phi, edges.join(", ")));
    Ok(format!("%{}", phi))
}

/// Minimal type inference over the subset this backend handles.
/// Mirrors `main.rs::infer_type` but limited to what RecordLit /
/// Field access can currently observe.
fn infer_ty(expr: &Expr, ctx: &FnCtx, gctx: &GlobalCtx) -> Ty {
    let expr = expr.peel();
    match expr {
        Expr::IntLit(_)    => Ty::Int,
        Expr::BoolLit(_)   => Ty::Bool,
        Expr::UnitLit      => Ty::Unit,
        Expr::StringLit(_) => Ty::Str,
        Expr::Var(name)    => ctx.lookup_ty(name).unwrap_or(Ty::Never),
        Expr::BinOp { op, lhs, .. } => match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => infer_ty(lhs, ctx, gctx),
            _ => Ty::Bool,
        },
        Expr::If { then, .. } => infer_ty(then, ctx, gctx),
        Expr::Let { body, .. } => infer_ty(body, ctx, gctx),
        Expr::Seq(items) => items.last()
            .map(|e| infer_ty(e, ctx, gctx))
            .unwrap_or(Ty::Unit),
        Expr::RecordLit { ty, .. } => Ty::named(ty),
        Expr::Variant { ty, .. } => Ty::named(ty),
        Expr::Match { arms, .. } => {
            for arm in arms {
                let t = infer_ty(&arm.body, ctx, gctx);
                if !matches!(t, Ty::Never) { return t; }
            }
            Ty::Never
        }
        Expr::Field(recv, fname) => {
            let rty = infer_ty(recv, ctx, gctx);
            let rname = match &rty {
                Ty::Named(n) => n.clone(),
                Ty::Inout(_, inner) => match inner.as_ref() {
                    Ty::Named(n) => n.clone(),
                    _ => return Ty::Never,
                },
                _ => return Ty::Never,
            };
            if let Some(def) = gctx.program.records.get(&rname) {
                if let Some((_, fty)) = def.fields.iter().find(|(n, _)| n == fname) {
                    return fty.clone();
                }
            }
            Ty::Never
        }
        Expr::Call { f, .. } => gctx.program.fns.get(f)
            .map(|s| s.ret.clone())
            .unwrap_or(Ty::Never),
        Expr::Borrow(name) => {
            let inner = ctx.lookup_ty(name).unwrap_or(Ty::Never);
            Ty::inout(0, inner)
        }
        Expr::Deref(inner) => match infer_ty(inner, ctx, gctx) {
            Ty::Inout(_, t) => *t,
            _ => Ty::Never,
        },
        Expr::Apply(callee, _) => match infer_ty(callee, ctx, gctx) {
            Ty::Fn(_, ret) => *ret,
            _ => Ty::Never,
        },
        Expr::Array(items) => {
            let elem = items.first()
                .map(|e| infer_ty(e, ctx, gctx))
                .unwrap_or(Ty::Never);
            Ty::array(elem)
        }
        Expr::For { .. } => Ty::Unit,
        Expr::DictEmpty(k, v) => Ty::Dict(Box::new(k.clone()), Box::new(v.clone())),
        _ => Ty::Never,
    }
}

fn lower_var_read(name: &str, ctx: &mut FnCtx) -> Result<String, String> {
    match ctx.lookup(name) {
        Some(Binding::Value(op)) => Ok(format!("%{}", op)),
        Some(Binding::VarSlot(p)) => {
            // `var` locals do an implicit load on each reference.
            let pp = ctx.fresh_name(&format!("{}_rp", name));
            ctx.emit(format!("  %{} = inttoptr i64 %{} to ptr", pp, p));
            let v = ctx.fresh_name(&format!("{}_rv", name));
            ctx.emit(format!("  %{} = load i64, ptr %{}", v, pp));
            Ok(format!("%{}", v))
        }
        Some(Binding::InoutSlot(p)) => {
            // Inout bare-reference yields the pointer itself. The
            // source uses `*x` for reads and `x = v` for writes.
            Ok(format!("%{}", p))
        }
        None => Err(format!("llvm: unbound var `{}`", name)),
    }
}

fn is_inout_ty(ty: &Ty) -> bool {
    matches!(ty, Ty::Inout(_, _))
}

/// Is this expression a `__var_box_new(...)` call injected by the
/// lift pass? Only direct Call — the lift pass doesn't wrap it in
/// anything else.
fn is_var_box_new(e: &Expr) -> bool {
    matches!(e.peel(), Expr::Call { f, .. } if f == "__var_box_new")
}

/// Does the declared type name a user-declared record (maybe
/// wrapped in an `inout` layer)? Matches `main.rs::is_record_type`.
/// MVS clone gating fires exclusively on record types; arrays,
/// dicts and sums get their deep-copy behavior transitively through
/// a containing record's field-bitmap cascade in `ember_record_clone`.
fn is_record_type_llvm(ty: &Ty, program: &Program) -> bool {
    match ty {
        Ty::Named(n) => program.records.contains_key(n),
        Ty::Inout(_, inner) => is_record_type_llvm(inner, program),
        _ => false,
    }
}

/// Heuristic: does this expression read from an existing structure
/// (i.e. might return an alias to something already in scope)? If
/// yes, a record-typed binding of it defensively clones so the new
/// binding doesn't share storage. Known-fresh constructors return
/// `false`; anything else defaults to `true` — cloning a fresh
/// value is wasteful but never wrong. Mirrors
/// `main.rs::needs_record_clone`.
fn needs_record_clone_llvm(value: &Expr) -> bool {
    match value.peel() {
        Expr::RecordLit { .. } => false,
        Expr::Call { .. }      => false,
        Expr::Apply(..)        => false,
        Expr::If { then, else_, .. } =>
            needs_record_clone_llvm(then) || needs_record_clone_llvm(else_),
        Expr::Seq(items) =>
            items.last().map_or(false, needs_record_clone_llvm),
        Expr::Match { arms, .. } =>
            arms.iter().any(|a| needs_record_clone_llvm(&a.body)),
        _ => true,
    }
}

fn lower_binop(
    op: BinOp,
    lhs: &Expr,
    rhs: &Expr,
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    // Dispatch on operand type. The checker already enforced that
    // lhs and rhs agree, so lhs is enough. String operands route
    // to the runtime concat / equality helpers; everything else
    // uses native integer ops.
    let lhs_ty = infer_ty(lhs, ctx, gctx);
    let l = lower_expr(lhs, ctx, gctx)?;
    let r = lower_expr(rhs, ctx, gctx)?;
    if matches!(lhs_ty, Ty::Str) {
        return lower_str_binop(op, &l, &r, ctx);
    }
    let t = ctx.fresh_name("bin");
    let (instr, is_cmp) = match op {
        BinOp::Add => ("add i64",  false),
        BinOp::Sub => ("sub i64",  false),
        BinOp::Mul => ("mul i64",  false),
        BinOp::Div => ("sdiv i64", false),
        BinOp::And => ("and i64",  false),
        BinOp::Or  => ("or i64",   false),
        BinOp::Eq  => ("icmp eq i64",  true),
        BinOp::Neq => ("icmp ne i64",  true),
        BinOp::Lt  => ("icmp slt i64", true),
        BinOp::Leq => ("icmp sle i64", true),
        BinOp::Gt  => ("icmp sgt i64", true),
        BinOp::Geq => ("icmp sge i64", true),
    };
    if is_cmp {
        // icmp produces i1; zext to i64 to match Ember's uniform ABI.
        let cmp = ctx.fresh_name("cmp");
        ctx.emit(format!("  %{} = {} {}, {}", cmp, instr, l, r));
        ctx.emit(format!("  %{} = zext i1 %{} to i64", t, cmp));
    } else {
        ctx.emit(format!("  %{} = {} {}, {}", t, instr, l, r));
    }
    Ok(format!("%{}", t))
}

fn lower_str_binop(
    op: BinOp,
    l: &str,
    r: &str,
    ctx: &mut FnCtx,
) -> Result<String, String> {
    match op {
        BinOp::Add => {
            let t = ctx.fresh_name("str_cat");
            ctx.emit(format!(
                "  %{} = call i64 @ember_str_concat(i64 {}, i64 {})", t, l, r));
            Ok(format!("%{}", t))
        }
        BinOp::Eq => {
            let t = ctx.fresh_name("str_eq");
            ctx.emit(format!(
                "  %{} = call i64 @ember_str_eq(i64 {}, i64 {})", t, l, r));
            Ok(format!("%{}", t))
        }
        BinOp::Neq => {
            let eq = ctx.fresh_name("str_eq");
            ctx.emit(format!(
                "  %{} = call i64 @ember_str_eq(i64 {}, i64 {})", eq, l, r));
            let t = ctx.fresh_name("str_neq");
            // XOR with 1 to flip the boolean.
            ctx.emit(format!("  %{} = xor i64 %{}, 1", t, eq));
            Ok(format!("%{}", t))
        }
        other => Err(format!("llvm: BinOp {:?} not supported on strings", other)),
    }
}

fn lower_if(
    cond: &Expr,
    then_e: &Expr,
    else_e: &Expr,
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    let c = lower_expr(cond, ctx, gctx)?;
    // Cond is i64; branch on ne 0 to get an i1.
    let c1 = ctx.fresh_name("ifc");
    ctx.emit(format!("  %{} = icmp ne i64 {}, 0", c1, c));

    let then_bb = ctx.fresh_block("then");
    let else_bb = ctx.fresh_block("else");
    let cont_bb = ctx.fresh_block("cont");
    ctx.emit(format!("  br i1 %{}, label %{}, label %{}", c1, then_bb, else_bb));

    // Then branch.
    ctx.enter_block(&then_bb);
    let tv = lower_expr(then_e, ctx, gctx)?;
    // Incoming-edge label is whatever block we ended up in, which
    // may differ from then_bb if the then expression contained
    // its own control flow.
    let then_exit = ctx.current_block.clone();
    ctx.emit(format!("  br label %{}", cont_bb));

    // Else branch.
    ctx.enter_block(&else_bb);
    let ev = lower_expr(else_e, ctx, gctx)?;
    let else_exit = ctx.current_block.clone();
    ctx.emit(format!("  br label %{}", cont_bb));

    // Merge.
    ctx.enter_block(&cont_bb);
    let phi = ctx.fresh_name("phi");
    ctx.emit(format!(
        "  %{} = phi i64 [ {}, %{} ], [ {}, %{} ]",
        phi, tv, then_exit, ev, else_exit,
    ));
    Ok(format!("%{}", phi))
}

fn lower_call(
    f: &str,
    args: &[Expr],
    ctx: &mut FnCtx,
    gctx: &GlobalCtx,
) -> Result<String, String> {
    // `f` may name a global fn (direct call) or a local closure-
    // typed binding (indirect via fat-pointer). Mirror cranelift's
    // Expr::Call dispatch: if the name resolves in the current
    // lexical env, treat as a local closure value; else assume a
    // global symbol.
    if ctx.lookup(f).is_some() {
        // Local binding — load fn_ptr + env_ptr from the fat ptr,
        // then indirect call. This is structurally the same path
        // as lower_apply; forward to it by synthesizing an Apply.
        let callee = Expr::Var(f.to_string());
        return lower_apply(&callee, args, ctx, gctx);
    }

    // Evaluate all args, left to right.
    let mut operands = Vec::with_capacity(args.len());
    for a in args {
        operands.push(lower_expr(a, ctx, gctx)?);
    }
    let args_str = operands.iter()
        .map(|v| format!("i64 {}", v))
        .collect::<Vec<_>>()
        .join(", ");

    // Resolve the target symbol: runtime extern (remapped) or user fn.
    let symbol = match RUNTIME_FNS_LLVM.iter().find(|(src, _)| *src == f) {
        Some((_, sym)) => sym.to_string(),
        None => {
            // User fn lives under its own name except main → __ember_main.
            if f == "main" { "__ember_main".to_string() } else { f.to_string() }
        }
    };

    let t = ctx.fresh_name(&format!("call_{}", f));
    ctx.emit(format!("  %{} = call i64 @{}({})", t, symbol, args_str));
    Ok(format!("%{}", t))
}

fn invoke_clang(ll_path: &Path, out_path: &Path) -> Result<(), String> {
    // Find libember_runtime.a in the target dir, the same way the
    // cranelift linker path does.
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

    let mut cmd = Command::new("clang");
    cmd.arg("-O3").arg("-Wno-override-module")
       .arg(ll_path).arg(&runtime_lib).arg("-o").arg(out_path);
    if cfg!(target_os = "macos") {
        cmd.arg("-framework").arg("CoreFoundation");
    }
    let status = cmd.status().map_err(|e| format!("spawn clang: {}", e))?;
    if !status.success() {
        return Err(format!("clang exited with {}", status));
    }
    Ok(())
}

// Path is returned for tests that want to inspect the emitted IR.
#[allow(dead_code)]
pub fn ll_path_for(out_path: &Path) -> PathBuf {
    out_path.with_extension("ll")
}
