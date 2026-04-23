//! Playground FFI.
//!
//! Two responsibilities:
//!  1. Register fn signatures in the checker's `Program` so that
//!     calls type-check. Handled by `register_sigs`.
//!  2. Provide Rust implementations that the evaluator dispatches
//!     to on `Expr::Call` when `f` names a builtin. Handled by
//!     `builtins`.
//!
//! Scope: the smallest set of host fns that makes the interpreter
//! a playground (printing, stdin, file I/O, process args and
//! exit) plus enough string manipulation to host a self-written
//! lexer later. Not intended as a services runtime — `log.info`,
//! `json.encode`, and anything asynchronous stay on the stdlib-
//! declared-but-unimplemented side.

use std::collections::HashMap;

use ember_checker::ast::{FnSig, Program, Ty};

use crate::error::RuntimeError;
use crate::value::{Cell, Value, cell};

pub type BuiltinFn = fn(Vec<Value>) -> Result<Value, RuntimeError>;

fn sig(params: Vec<(&str, Ty)>, ret: Ty) -> FnSig {
    FnSig {
        params: params.into_iter().map(|(n, t)| (n.to_string(), t)).collect(),
        ret,
    }
}

/// Register builtin signatures in `prog.fns` so calls type-check.
/// Must run AFTER parsing (the Program is empty until then) and
/// after `stdlib::register` (so stdlib stubs with matching names
/// get overridden by the interp-implemented versions).
pub fn register_sigs(prog: &mut Program) {
    // ── I/O ─────────────────────────────────────────────────
    prog.add_fn("println",   sig(vec![("s", Ty::Str)], Ty::Unit));
    prog.add_fn("print",     sig(vec![("s", Ty::Str)], Ty::Unit));
    prog.add_fn("read_line", sig(vec![], Ty::Str));

    // ── Filesystem ──────────────────────────────────────────
    prog.add_fn("read_file",  sig(vec![("path", Ty::Str)], Ty::Str));
    prog.add_fn("write_file", sig(
        vec![("path", Ty::Str), ("content", Ty::Str)], Ty::Unit));

    // ── Process ─────────────────────────────────────────────
    prog.add_fn("args", sig(vec![], Ty::named("Array")));
    prog.add_fn("exit", sig(vec![("code", Ty::Int)], Ty::Never));

    // ── Numeric <-> string ──────────────────────────────────
    prog.add_fn("int_to_str", sig(vec![("n", Ty::Int)], Ty::Str));
    prog.add_fn("str_to_int", sig(vec![("s", Ty::Str)], Ty::Int));

    // ── Formatted I/O helpers (convenient for compiler-side
    //    programs that don't want to go through int_to_str +
    //    println at each call site). In the native-compiled path
    //    these become runtime calls; here they're regular builtins.
    prog.add_fn("println_int", sig(vec![("n", Ty::Int)], Ty::Unit));

    // ── Concurrency (Phase-1 runtime) ──────────────────────
    // `spawn` is a language construct (Expr::Spawn), not a fn.
    // Everything else (join + channels) is a regular fn.
    prog.add_fn("join",    sig(vec![("task", Ty::named("Task"))], Ty::Unit));
    prog.add_fn("channel", sig(vec![], Ty::named("Channel")));
    prog.add_fn("send",    sig(vec![("c", Ty::named("Channel")), ("v", Ty::Int)], Ty::Unit));
    prog.add_fn("recv",    sig(vec![("c", Ty::named("Channel"))], Ty::Int));
    prog.add_fn("close",   sig(vec![("c", Ty::named("Channel"))], Ty::Unit));
    // Nurseries — structured concurrency primitives.
    prog.add_fn("nursery_new",  sig(vec![], Ty::named("Nursery")));
    prog.add_fn("nursery_add",  sig(
        vec![("n", Ty::named("Nursery")), ("t", Ty::named("Task"))], Ty::Unit));
    prog.add_fn("nursery_join", sig(vec![("n", Ty::named("Nursery"))], Ty::Unit));

    // ── String methods (override stdlib.rs stubs) ───────────
    prog.add_fn("starts_with", sig(
        vec![("self", Ty::Str), ("prefix", Ty::Str)], Ty::Bool));
    prog.add_fn("ends_with", sig(
        vec![("self", Ty::Str), ("suffix", Ty::Str)], Ty::Bool));
    prog.add_fn("str_len",    sig(vec![("s", Ty::Str)], Ty::Int));
    prog.add_fn("str_at",     sig(vec![("s", Ty::Str), ("i", Ty::Int)], Ty::Str));
    prog.add_fn("str_sub",    sig(
        vec![("s", Ty::Str), ("start", Ty::Int), ("end", Ty::Int)], Ty::Str));

    // ── Array introspection ─────────────────────────────────
    prog.add_fn("array_len", sig(vec![("a", Ty::named("Array"))], Ty::Int));
    prog.add_fn("array_at",  sig(
        vec![("a", Ty::named("Array")), ("i", Ty::Int)], Ty::Never));

    // ── Char classification (string ops on single-char inputs) ──
    // Each returns true iff every char in the input passes the
    // predicate. For single-char strings (as produced by str_at),
    // this collapses to the obvious predicate on that char.
    prog.add_fn("is_alpha", sig(vec![("s", Ty::Str)], Ty::Bool));
    prog.add_fn("is_digit", sig(vec![("s", Ty::Str)], Ty::Bool));
    prog.add_fn("is_alnum", sig(vec![("s", Ty::Str)], Ty::Bool));
    prog.add_fn("is_space", sig(vec![("s", Ty::Str)], Ty::Bool));

    // ── Int comparisons ─────────────────────────────────────
    // The language currently lacks surface `<`, `>`, `<=`, `>=`
    // operators — BinOp covers only `==`, `!=`, And, Or, Add,
    // Sub, Mul, Div. Builtins fill the gap so playground
    // programs (including the lexer-in-Ember) can test ordering.
    prog.add_fn("int_lt",  sig(vec![("a", Ty::Int), ("b", Ty::Int)], Ty::Bool));
    prog.add_fn("int_leq", sig(vec![("a", Ty::Int), ("b", Ty::Int)], Ty::Bool));
    prog.add_fn("int_gt",  sig(vec![("a", Ty::Int), ("b", Ty::Int)], Ty::Bool));
    prog.add_fn("int_geq", sig(vec![("a", Ty::Int), ("b", Ty::Int)], Ty::Bool));
}

pub fn builtins() -> HashMap<String, BuiltinFn> {
    let mut m: HashMap<String, BuiltinFn> = HashMap::new();

    m.insert("println".into(),    println_);
    m.insert("print".into(),      print_);
    m.insert("read_line".into(),  read_line_);
    m.insert("read_file".into(),  read_file_);
    m.insert("write_file".into(), write_file_);
    m.insert("args".into(),       args_);
    m.insert("exit".into(),       exit_);
    m.insert("int_to_str".into(), int_to_str_);
    m.insert("str_to_int".into(), str_to_int_);
    m.insert("starts_with".into(), starts_with_);
    m.insert("ends_with".into(),   ends_with_);
    m.insert("str_len".into(),    str_len_);
    m.insert("str_at".into(),     str_at_);
    m.insert("str_sub".into(),    str_sub_);
    m.insert("array_len".into(),  array_len_);
    m.insert("array_at".into(),   array_at_);

    m.insert("is_alpha".into(),   is_alpha_);
    m.insert("is_digit".into(),   is_digit_);
    m.insert("is_alnum".into(),   is_alnum_);
    m.insert("is_space".into(),   is_space_);

    m.insert("int_lt".into(),     int_lt_);
    m.insert("int_leq".into(),    int_leq_);
    m.insert("int_gt".into(),     int_gt_);
    m.insert("int_geq".into(),    int_geq_);

    m.insert("println_int".into(), println_int_);
    m.insert("join".into(),        join_);
    m.insert("channel".into(),     channel_);
    m.insert("send".into(),        send_);
    m.insert("recv".into(),        recv_);
    m.insert("close".into(),       close_);
    m.insert("nursery_new".into(), nursery_new_);
    m.insert("nursery_add".into(), nursery_add_);
    m.insert("nursery_join".into(), nursery_join_);

    m
}

// ─── Helpers ────────────────────────────────────────────────

fn take_str(args: &mut Vec<Value>) -> Result<String, RuntimeError> {
    match args.remove(0) {
        Value::Str(s) => Ok(s),
        v => Err(RuntimeError::Panic(format!("expected Str, got {:?}", v))),
    }
}

fn take_int(args: &mut Vec<Value>) -> Result<i64, RuntimeError> {
    match args.remove(0) {
        Value::Int(n) => Ok(n),
        v => Err(RuntimeError::Panic(format!("expected Int, got {:?}", v))),
    }
}

fn arity(args: &[Value], n: usize, who: &str) -> Result<(), RuntimeError> {
    if args.len() == n { Ok(()) }
    else { Err(RuntimeError::Panic(
        format!("{}: arity (got {}, expected {})", who, args.len(), n))) }
}

// ─── Implementations ────────────────────────────────────────

fn println_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "println")?;
    let s = take_str(&mut args)?;
    println!("{}", s);
    Ok(Value::Unit)
}

fn print_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "print")?;
    let s = take_str(&mut args)?;
    print!("{}", s);
    use std::io::Write;
    let _ = std::io::stdout().flush();
    Ok(Value::Unit)
}

fn read_line_(args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 0, "read_line")?;
    let mut buf = String::new();
    std::io::stdin().read_line(&mut buf)?;
    if buf.ends_with('\n') { buf.pop(); }
    if buf.ends_with('\r') { buf.pop(); }
    Ok(Value::Str(buf))
}

fn read_file_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "read_file")?;
    let path = take_str(&mut args)?;
    Ok(Value::Str(std::fs::read_to_string(path)?))
}

fn write_file_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 2, "write_file")?;
    let path = take_str(&mut args)?;
    let content = take_str(&mut args)?;
    std::fs::write(path, content)?;
    Ok(Value::Unit)
}

fn args_(args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 0, "args")?;
    // Skip argv[0] (this binary) and argv[1] (the .em file).
    let user_args: Vec<Cell> = std::env::args()
        .skip(2)
        .map(|s| cell(Value::Str(s)))
        .collect();
    Ok(Value::Array(user_args))
}

fn exit_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "exit")?;
    let code = take_int(&mut args)?;
    std::process::exit(code as i32);
}

fn int_to_str_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "int_to_str")?;
    let n = take_int(&mut args)?;
    Ok(Value::Str(n.to_string()))
}

fn str_to_int_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "str_to_int")?;
    let s = take_str(&mut args)?;
    s.trim().parse::<i64>()
        .map(Value::Int)
        .map_err(|e| RuntimeError::Panic(format!("str_to_int: {}", e)))
}

fn starts_with_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 2, "starts_with")?;
    let s = take_str(&mut args)?;
    let p = take_str(&mut args)?;
    Ok(Value::Bool(s.starts_with(&p)))
}

fn ends_with_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 2, "ends_with")?;
    let s = take_str(&mut args)?;
    let suf = take_str(&mut args)?;
    Ok(Value::Bool(s.ends_with(&suf)))
}

fn str_len_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "str_len")?;
    let s = take_str(&mut args)?;
    // Char count (not byte count). Matches the "one codepoint at a
    // time" model that `str_at` exposes.
    Ok(Value::Int(s.chars().count() as i64))
}

fn str_at_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 2, "str_at")?;
    let s = take_str(&mut args)?;
    let i = take_int(&mut args)?;
    if i < 0 {
        return Err(RuntimeError::IndexOutOfBounds(i));
    }
    let ch = s.chars().nth(i as usize)
        .ok_or(RuntimeError::IndexOutOfBounds(i))?;
    Ok(Value::Str(ch.to_string()))
}

fn str_sub_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 3, "str_sub")?;
    let s = take_str(&mut args)?;
    let start = take_int(&mut args)?;
    let end = take_int(&mut args)?;
    if start < 0 || end < start {
        return Err(RuntimeError::IndexOutOfBounds(start));
    }
    let sub: String = s.chars()
        .skip(start as usize)
        .take((end - start) as usize)
        .collect();
    Ok(Value::Str(sub))
}

fn array_len_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "array_len")?;
    match args.remove(0) {
        Value::Array(xs) => Ok(Value::Int(xs.len() as i64)),
        v => Err(RuntimeError::Panic(
            format!("array_len: not an array: {:?}", v))),
    }
}

fn array_at_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 2, "array_at")?;
    let arr = args.remove(0);
    let i = take_int(&mut args)?;
    match arr {
        Value::Array(xs) => {
            if i < 0 || i as usize >= xs.len() {
                return Err(RuntimeError::IndexOutOfBounds(i));
            }
            Ok(xs[i as usize].borrow().clone())
        }
        v => Err(RuntimeError::Panic(
            format!("array_at: not an array: {:?}", v))),
    }
}

// ─── Char classification ───────────────────────────────────
//
// Each predicate runs against every char in the input string.
// The typical call site is `is_alpha(str_at(src, i))` where
// `str_at` returns a single-char string, so the "all chars"
// phrasing is equivalent to "the single char" there.

fn is_alpha_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "is_alpha")?;
    let s = take_str(&mut args)?;
    Ok(Value::Bool(!s.is_empty() && s.chars().all(|c| c.is_alphabetic() || c == '_')))
}

fn is_digit_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "is_digit")?;
    let s = take_str(&mut args)?;
    Ok(Value::Bool(!s.is_empty() && s.chars().all(|c| c.is_ascii_digit())))
}

fn is_alnum_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "is_alnum")?;
    let s = take_str(&mut args)?;
    Ok(Value::Bool(!s.is_empty()
        && s.chars().all(|c| c.is_alphanumeric() || c == '_')))
}

fn is_space_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "is_space")?;
    let s = take_str(&mut args)?;
    Ok(Value::Bool(!s.is_empty() && s.chars().all(|c| c.is_whitespace())))
}

// ─── Int comparisons ───────────────────────────────────────

fn int_lt_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 2, "int_lt")?;
    let a = take_int(&mut args)?;
    let b = take_int(&mut args)?;
    Ok(Value::Bool(a < b))
}

fn int_leq_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 2, "int_leq")?;
    let a = take_int(&mut args)?;
    let b = take_int(&mut args)?;
    Ok(Value::Bool(a <= b))
}

fn int_gt_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 2, "int_gt")?;
    let a = take_int(&mut args)?;
    let b = take_int(&mut args)?;
    Ok(Value::Bool(a > b))
}

fn int_geq_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 2, "int_geq")?;
    let a = take_int(&mut args)?;
    let b = take_int(&mut args)?;
    Ok(Value::Bool(a >= b))
}

fn println_int_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "println_int")?;
    let n = take_int(&mut args)?;
    println!("{}", n);
    Ok(Value::Unit)
}

fn join_(args: Vec<Value>) -> Result<Value, RuntimeError> {
    // Interp runs spawned fns serially (see Expr::Spawn in eval.rs),
    // so join is a no-op. Arity check only.
    arity(&args, 1, "join")?;
    Ok(Value::Unit)
}

// ── Channels (serial; Phase-1 compiler has real ones) ────────
// Interpreter channels are FIFO queues keyed by an i64 id. Since
// spawn runs fns synchronously in the interp, all sends always
// happen before any recvs, and recv on empty returns 0 as a
// safe fallback.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

fn chan_table() -> &'static Mutex<std::collections::HashMap<i64, VecDeque<i64>>> {
    static T: OnceLock<Mutex<std::collections::HashMap<i64, VecDeque<i64>>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn next_chan_id() -> i64 {
    static ID: OnceLock<Mutex<i64>> = OnceLock::new();
    let mut g = ID.get_or_init(|| Mutex::new(0)).lock().unwrap();
    *g += 1;
    *g
}

fn channel_(args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 0, "channel")?;
    let id = next_chan_id();
    chan_table().lock().unwrap().insert(id, VecDeque::new());
    Ok(Value::Int(id))
}

fn send_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 2, "send")?;
    let id = take_int(&mut args)?;
    let v = take_int(&mut args)?;
    if let Some(q) = chan_table().lock().unwrap().get_mut(&id) {
        q.push_back(v);
    }
    Ok(Value::Unit)
}

fn recv_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "recv")?;
    let id = take_int(&mut args)?;
    let v = chan_table().lock().unwrap()
        .get_mut(&id)
        .and_then(|q| q.pop_front())
        .unwrap_or(0);
    Ok(Value::Int(v))
}

fn close_(mut args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "close")?;
    let _id = take_int(&mut args)?;
    // In the interp's serial model, close is a no-op: the queue
    // just drains naturally when recvs exhaust it.
    Ok(Value::Unit)
}

// ── Nurseries (serial in interp — spawns already ran) ───────

fn next_nursery_id_interp() -> i64 {
    static ID: OnceLock<Mutex<i64>> = OnceLock::new();
    let mut g = ID.get_or_init(|| Mutex::new(0)).lock().unwrap();
    *g += 1;
    *g
}

fn nursery_new_(args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 0, "nursery_new")?;
    Ok(Value::Int(next_nursery_id_interp()))
}

fn nursery_add_(args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 2, "nursery_add")?;
    // Interp's spawn already ran the task synchronously; adding to
    // a list and joining later would be a no-op. Just arity-check.
    Ok(Value::Unit)
}

fn nursery_join_(args: Vec<Value>) -> Result<Value, RuntimeError> {
    arity(&args, 1, "nursery_join")?;
    Ok(Value::Unit)
}
