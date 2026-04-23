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

use cranelift_codegen::ir::{Block, InstBuilder, StackSlotData, StackSlotKind};
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::{Context, ir};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};
use target_lexicon::Triple;

use ember_checker::ast::{Arm, BinOp, Expr, FnSig, Pattern, Program, RecordDef, Ty};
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

    if !program.fn_bodies.contains_key("main") {
        eprintln!("no `fn main` defined");
        return std::process::ExitCode::from(5);
    }

    // Emit the object file.
    let obj_path = out_path.with_extension("o");
    match emit_program(&program, &obj_path) {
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
    register_runtime_fns(&mut program);
    let mut checker = Checker::new(program.clone());
    checker.check_program().map_err(|e| {
        eprintln!("type-check rejected ({}): {}", error_category(&e), e); 5
    })?;
    Ok(program)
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
}

/// Map from source-level runtime-fn name → the symbol the
/// runtime staticlib exports.
const RUNTIME_FNS: &[(&str, &str)] = &[
    ("println_int",  "ember_println_int"),
    ("join",         "ember_join"),
    ("channel",      "ember_channel_new"),
    ("send",         "ember_channel_send"),
    ("recv",         "ember_channel_recv"),
    ("close",        "ember_channel_close"),
    ("nursery_new",  "ember_nursery_new"),
    ("nursery_add",  "ember_nursery_add"),
    ("nursery_join", "ember_nursery_join"),
];

/// Runtime primitives for the `spawn` language construct.
/// Separate from RUNTIME_FNS because spawn isn't source-level
/// callable — the compiler picks which arity variant to emit.
const EMBER_SPAWN_0: &str = "ember_spawn_0";
const EMBER_SPAWN_1: &str = "ember_spawn_1";
const EMBER_SPAWN_2: &str = "ember_spawn_2";
const EMBER_SPAWN_3: &str = "ember_spawn_3";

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

fn emit_program(program: &Program, out_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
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
                Linkage::Local,
                &s,
            )?;
            fn_ids.insert("main".into(), id);
        } else {
            let mut s = module.make_signature();
            for _ in &sig.params {
                s.params.push(ir::AbiParam::new(ir::types::I64));
            }
            s.returns.push(ir::AbiParam::new(ir::types::I64));
            let id = module.declare_function(name, Linkage::Local, &s)?;
            fn_ids.insert(name.clone(), id);
        }
    }

    // Pass 2: define each fn's body.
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
            fb.seal_block(entry);

            let loop_header = fb.create_block();
            for _ in &sig_info.params {
                fb.append_block_param(loop_header, ir::types::I64);
            }
            let entry_args: Vec<ir::BlockArg> = fb.block_params(entry)
                .iter().map(|v| (*v).into()).collect();
            fb.ins().jump(loop_header, &entry_args);

            fb.switch_to_block(loop_header);
            // Don't seal loop_header yet — tail-call jumps inside the
            // body will add predecessors. Seal after body is done.

            let mut lctx = LowerCtx::default();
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
            };
            lower_expr_tail(
                &mut fb, &mut lctx, &mut module, &info,
                name, loop_header, body,
            ).map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;

            fb.seal_block(loop_header);
            fb.finalize();
        }

        module.define_function(fn_id, &mut ctx)?;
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

    let product = module.finish();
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

#[derive(Default)]
struct LowerCtx {
    env: HashMap<String, Binding>,
    /// Ember source-level type per binding. Needed because Field
    /// access has to know the receiver's record type to find the
    /// field's offset, and cranelift's i64 values carry no such
    /// information. Populated alongside every env insert.
    env_ty: HashMap<String, Ty>,
    next_var: u32,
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
        _ => Ty::Never,  // Match, Variant, Assign, etc. — the ones
                         // the compiler doesn't handle yet.
    }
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
    match expr {
        Expr::IntLit(n) => Ok(fb.ins().iconst(ir::types::I64, *n)),

        // Bool is represented as I64 (0 or 1) for uniformity — makes
        // If branches type-compatible with Int branches without any
        // extension/truncation dance. The checker already ensured
        // Bool doesn't flow into Int-expecting sites.
        Expr::BoolLit(b) => Ok(fb.ins().iconst(ir::types::I64, if *b { 1 } else { 0 })),

        Expr::UnitLit => Ok(fb.ins().iconst(ir::types::I64, 0)),

        Expr::BinOp { op, lhs, rhs } => {
            let l = lower_expr(fb, ctx, module, info, lhs)?;
            let r = lower_expr(fb, ctx, module, info, rhs)?;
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
            // Address of the target fn + pick the right
            // ember_spawn_N variant by arity.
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

        Expr::Let { name, ann, value, body, mutable } => {
            let val = lower_expr(fb, ctx, module, info, value)?;
            let value_ty = ann.clone()
                .unwrap_or_else(|| infer_type(value, info.program, &ctx.env_ty));
            let binding = if *mutable {
                // Mutable binding — lives on the stack so &x / x = v
                // can take its address and write through.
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
            let val = lower_expr(fb, ctx, module, info, value)?;
            let binding = ctx.env.get(target).copied()
                .ok_or_else(|| format!("undefined binding: {}", target))?;
            match binding {
                Binding::Slot(slot) => {
                    fb.ins().stack_store(val, slot, 0);
                    Ok(fb.ins().iconst(ir::types::I64, 0))
                }
                Binding::Reg(var) => {
                    // Reg here must be an inout param (the checker
                    // rejects assign to plain let-bindings). The
                    // Variable holds an i64 address — store val
                    // through it.
                    let addr = fb.use_var(var);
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
            let slot = fb.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                layout.size,
                3,
            ));
            for (fname, fexpr) in fields {
                let val = lower_expr(fb, ctx, module, info, fexpr)?;
                let offset = layout.fields.get(fname).copied()
                    .ok_or_else(|| format!(
                        "no field `{}` on record `{}`", fname, ty))?;
                fb.ins().stack_store(val, slot, offset as i32);
            }
            Ok(fb.ins().stack_addr(ir::types::I64, slot, 0))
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
            // Refuse the shorthand form (`.Variant(...)` with ty="_")
            // for v1 — we'd need bidirectional typing to find the
            // surrounding sum. Source programs that want a variant
            // constructor must write `Type::Variant(args)`.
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

            // Allocate 16 bytes: tag (8) + payload (8).
            let slot = fb.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot, 16, 3,
            ));
            let tag_val = fb.ins().iconst(ir::types::I64, tag);
            fb.ins().stack_store(tag_val, slot, 0);
            let payload_val = if args.is_empty() {
                fb.ins().iconst(ir::types::I64, 0)
            } else if args.len() == 1 {
                lower_expr(fb, ctx, module, info, &args[0])?
            } else {
                return Err(format!(
                    "v1: variants support at most one payload (got {} in `{}::{}`)",
                    args.len(), ty, variant));
            };
            fb.ins().stack_store(payload_val, slot, 8);
            Ok(fb.ins().stack_addr(ir::types::I64, slot, 0))
        }

        Expr::Match { scrutinee, arms } => {
            lower_match(fb, ctx, module, info, scrutinee, arms)
        }

        Expr::Call { f, args } => {
            let fn_id = info.fn_ids.get(f).copied()
                .ok_or_else(|| format!(
                    "call to `{}`: no body compiled (stdlib stub?)", f))?;
            let mut arg_vals = Vec::with_capacity(args.len());
            for a in args {
                arg_vals.push(lower_expr(fb, ctx, module, info, a)?);
            }
            let callee = module.declare_func_in_func(fn_id, fb.func);
            let call = fb.ins().call(callee, &arg_vals);
            let rets = fb.inst_results(call);
            if rets.is_empty() {
                // void fn — shouldn't happen in Ember since everything
                // evaluates to *something*. Return 0 to keep the type
                // uniform.
                Ok(fb.ins().iconst(ir::types::I64, 0))
            } else {
                Ok(rets[0])
            }
        }

        Expr::Lambda(_, _) => Err(
            "closures (Lambda) are not yet supported in compiled code. \
             Run the program via `ember-run` (the tree-walker) until the \
             compiler's closure story lands.".into()),
        Expr::Apply(_, _) => Err(
            "closure application (Apply) is not yet supported in compiled \
             code. Run via `ember-run`.".into()),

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
            } else {
                // Non-recursive tail call: still a real call, but we
                // can at least avoid the cont-block dance by returning
                // its result directly.
                let fn_id = info.fn_ids.get(f).copied()
                    .ok_or_else(|| format!(
                        "call to `{}`: no body compiled", f))?;
                let callee = module.declare_func_in_func(fn_id, fb.func);
                let call = fb.ins().call(callee, &arg_vals);
                let rets = fb.inst_results(call);
                let ret_val = if rets.is_empty() {
                    fb.ins().iconst(ir::types::I64, 0)
                } else {
                    rets[0]
                };
                fb.ins().return_(&[ret_val]);
                Ok(())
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
            let val = lower_expr(fb, ctx, module, info, value)?;
            let value_ty = ann.clone()
                .unwrap_or_else(|| infer_type(value, info.program, &ctx.env_ty));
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

/// Lower a match expression on a sum-type scrutinee.
///
/// Strategy: load tag, emit a chain of "if tag == arm_tag goto
/// arm_block else goto test_next". Each arm block binds the
/// payload (if the pattern is Variant(Bind)) and lowers the
/// arm body, jumping to the cont block with the result. Wild
/// or Bind patterns at the top level match unconditionally.
fn lower_match(
    fb: &mut FunctionBuilder,
    ctx: &mut LowerCtx,
    module: &mut ObjectModule,
    info: &CgInfo,
    scrutinee: &Expr,
    arms: &[Arm],
) -> Result<ir::Value, String> {
    let scrut_ty = infer_type(scrutinee, info.program, &ctx.env_ty);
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

    let scrut_addr = lower_expr(fb, ctx, module, info, scrutinee)?;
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
        // lower the body, jump to cont.
        fb.switch_to_block(arm_block);
        fb.seal_block(arm_block);

        let payload_binding: Option<(String, Variable)> = match &arm.pat {
            Pattern::Variant { sub, variant: _ } => {
                if sub.is_empty() {
                    None
                } else if sub.len() == 1 {
                    match &sub[0] {
                        Pattern::Bind(name) => {
                            let payload = fb.ins().load(
                                ir::types::I64,
                                ir::MemFlags::new(),
                                scrut_addr,
                                8,
                            );
                            let var = ctx.fresh_var();
                            fb.declare_var(var, ir::types::I64);
                            fb.def_var(var, payload);
                            Some((name.clone(), var))
                        }
                        Pattern::Wild => None,
                        other => return Err(format!(
                            "match v1: nested pattern {:?} not supported", other)),
                    }
                } else {
                    return Err(format!(
                        "match v1: variants with >1 payload not supported"));
                }
            }
            Pattern::Bind(name) => {
                // Matches anything — bind the full scrutinee address
                // to the name.
                let var = ctx.fresh_var();
                fb.declare_var(var, ir::types::I64);
                fb.def_var(var, scrut_addr);
                Some((name.clone(), var))
            }
            _ => None,
        };

        // Install binding for the arm body, remembering any previous
        // binding with the same name for shadow restore.
        let (prev_env, prev_ty) = if let Some((name, var)) = &payload_binding {
            let prev = ctx.env.insert(name.clone(), Binding::Reg(*var));
            // For v1, payload binding's type is not precisely inferred;
            // use Never so Field accesses on it fail gracefully.
            let prev_t = ctx.env_ty.insert(name.clone(), Ty::Never);
            (Some(prev), Some(prev_t))
        } else {
            (None, None)
        };

        let body_val = lower_expr(fb, ctx, module, info, &arm.body)?;
        fb.ins().jump(cont, &[body_val.into()]);

        // Restore shadow.
        if let Some((name, _)) = payload_binding {
            match prev_env.flatten() {
                Some(old) => { ctx.env.insert(name.clone(), old); }
                None      => { ctx.env.remove(&name); }
            }
            match prev_ty.flatten() {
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
    // macOS needs these frameworks for Rust's std::println! under the hood.
    if cfg!(target_os = "macos") {
        cmd.arg("-framework").arg("CoreFoundation");
    }
    let status = cmd.status().map_err(|e| format!("spawn cc: {}", e))?;
    if !status.success() {
        return Err(format!("cc exited with {}", status));
    }
    Ok(())
}
