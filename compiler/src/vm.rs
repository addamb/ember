//! ember-vm: a stack-machine VM for Ember bytecode.
//!
//! Phase-7 milestone-1 target: executes bytecode emitted by a
//! self-hosted Ember emitter (written in Ember itself). Scope is
//! deliberately small — Int arithmetic, Bool comparison, `if/else`,
//! `let` locals, and fn call/return with i64 args. That's enough
//! to run recursive fib and similar numeric programs; extension to
//! strings / records / closures lives behind future opcode
//! additions.
//!
//! ## Bytecode file format (text)
//!
//! The emitter writes a newline-delimited stream:
//!
//!   line 1:    n_strings           (i64)
//!   lines 2..  n_strings string literals, one per line, verbatim
//!              (v1 doesn't escape; newline-free literals only)
//!   next:      entry_pc             (i64)
//!   next:      n_locals_hint        (i64)
//!   rest:      opcode, args...      (each i64 on its own line)
//!
//! Every opcode consumes a fixed number of i64 args (see `arity`
//! below). The VM loads the string pool into `Vec<String>` and
//! the code section into `Vec<i64>`, then steps a program
//! counter. String opcodes carry an index into the pool.
//!
//! Execution is stack-based. The value stack holds i64s. Calls
//! push a frame: [saved_pc, saved_fp, n_args]. Locals live below
//! the top of the stack in a window anchored at fp.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

// ── Opcodes ────────────────────────────────────────────────
//
// Kept as plain integer constants (not an enum) so the emitter
// in Ember can emit them as raw Ints without a shared schema.

const OP_HALT:         i64 = 0;
const OP_PUSH_INT:     i64 = 1;   // arg: value
const OP_LOAD_LOCAL:   i64 = 2;   // arg: slot index (relative to fp)
const OP_STORE_LOCAL:  i64 = 3;   // arg: slot index
const OP_ADD:          i64 = 4;
const OP_SUB:          i64 = 5;
const OP_MUL:          i64 = 6;
const OP_DIV:          i64 = 7;
const OP_LT:           i64 = 8;
const OP_GT:           i64 = 9;
const OP_EQ:           i64 = 10;
const OP_NEQ:          i64 = 11;
const OP_LEQ:          i64 = 12;
const OP_GEQ:          i64 = 13;
const OP_AND:          i64 = 14;
const OP_OR:           i64 = 15;
const OP_NOT:          i64 = 16;
const OP_JMP:          i64 = 17;  // arg: absolute pc
const OP_JMP_IF_FALSE: i64 = 18;  // arg: absolute pc
const OP_CALL:         i64 = 19;  // args: fn_pc, n_args, n_locals
const OP_RET:          i64 = 20;
const OP_PRINT:        i64 = 21;  // pops 1, prints as Int
const OP_PUSH_STR:     i64 = 22;  // arg: string-pool index; pushes a
                                  // "string handle" (also the pool
                                  // index — no distinction v1)
const OP_STR_CONCAT:   i64 = 23;  // pops 2 handles, allocates new
                                  // string, pushes its handle
const OP_STR_EQ:       i64 = 24;  // pops 2 handles, pushes 0/1
const OP_PRINT_STR:    i64 = 25;  // pops 1, prints the string
const OP_RECORD_NEW:   i64 = 26;  // arg: n_fields. pops n values
                                  // (bottom → top = field 0 → n-1),
                                  // allocates positional record,
                                  // pushes handle. Legacy: only safe
                                  // when ONE record type uses each
                                  // field name. Hand-coded emit
                                  // tests still use this.
const OP_RECORD_FIELD: i64 = 27;  // arg: field_idx. pops handle,
                                  // pushes record[field_idx].
const OP_SUM_NEW:      i64 = 28;  // arg: n_payloads. pops tag first,
                                  // then n payload values (bottom →
                                  // top = payload 0 → n-1),
                                  // allocates sum, pushes handle.
const OP_SUM_TAG:      i64 = 29;  // pops handle, pushes tag.
const OP_SUM_FIELD:    i64 = 30;  // arg: payload_idx. pops handle,
                                  // pushes payload[idx].
const OP_CLOSURE_NEW:  i64 = 31;  // arg: n_env. pops fn_pc (bottom)
                                  // + n_env captured values (above).
                                  // Allocates closure, pushes handle.
const OP_CALL_CLOSURE: i64 = 32;  // args: n_args, n_locals. Pops
                                  // handle + n_args args; sets up a
                                  // new frame where locals 0..n_env
                                  // hold the closure's env and
                                  // locals n_env..n_env+n_args hold
                                  // the args. Jumps to fn_pc.
const OP_DICT_NEW:     i64 = 33;  // pushes a new empty-dict handle.
const OP_DICT_INSERT:  i64 = 34;  // pops v, k, handle. inserts k→v;
                                  // pushes 0 (unit).
const OP_DICT_GET:     i64 = 35;  // pops k, handle. pushes value or
                                  // 0 if key missing.
const OP_DICT_HAS:     i64 = 36;  // pops k, handle. pushes 0/1.
const OP_DICT_LEN:     i64 = 37;  // pops handle. pushes entry count.

// ── String / char / int intrinsics (Phase m9) ──────────────
// Every op pops its args off the stack and pushes the result.
// Char counts are Unicode scalar values, not bytes, matching the
// interp FFI and the runtime's `ember_str_*` functions.
const OP_STR_LEN:      i64 = 38;  // pops handle. pushes char count.
const OP_STR_AT:       i64 = 39;  // pops i, handle. pushes single-
                                  // char string handle.
const OP_STR_SUB:      i64 = 40;  // pops end, start, handle. pushes
                                  // new substring handle.
const OP_STR_TO_INT:   i64 = 41;  // pops handle. pushes parsed i64,
                                  // or 0 on failure.
const OP_INT_TO_STR:   i64 = 42;  // pops i. pushes new string handle.
const OP_IS_ALPHA:     i64 = 43;  // pops handle. pushes 0/1.
const OP_IS_DIGIT:     i64 = 44;  // pops handle. pushes 0/1.
const OP_IS_ALNUM:     i64 = 45;  // pops handle. pushes 0/1.
const OP_IS_SPACE:     i64 = 46;  // pops handle. pushes 0/1.

// ── Host I/O (Phase m10) ────────────────────────────────────
// First opcode that reaches out of the VM. Missing / unreadable
// files push the empty-string handle rather than erroring; that
// lines up with how the interp FFI currently reports IO errors
// (as a runtime error, which at the VM level we'd have no way
// to surface cleanly — we can tighten this if real programs need
// to distinguish empty-file from missing).
const OP_READ_FILE:    i64 = 47;  // pops path handle, pushes
                                  // handle of the file's contents.

// ── Arrays (Phase m12) ─────────────────────────────────────
// Backed by a separate `Vec<Vec<i64>>` pool, like records and
// dicts. Elements are i64 — same uniform handle representation
// the rest of the VM uses (an Int is its own value; a String /
// Record / Sum / Closure / Array is a pool index). The runtime
// doesn't track per-array element types; emberc's emit + the
// surface checker keep the type discipline.
const OP_ARRAY_NEW:    i64 = 48;  // arg: n. pops n elements
                                  // (bottom→top = idx 0 → n-1),
                                  // allocates array, pushes handle.
const OP_ARRAY_LEN:    i64 = 49;  // pops handle, pushes element
                                  // count.
const OP_ARRAY_GET:    i64 = 50;  // pops index, handle. pushes
                                  // element[idx]. Out-of-range
                                  // pushes 0 rather than panicking
                                  // — keeps `for` loops simple at
                                  // the boundary check.
const OP_ARRAY_SET:    i64 = 51;  // pops value, idx, handle. mutates
                                  // array[idx] = value, pushes 0.
                                  // Out-of-range is a silent no-op.
                                  // Used by emberc to implement
                                  // boxed-local writes (var assigns,
                                  // inout-through-call).
const OP_ARRAY_PUSH:   i64 = 52;  // pops value, handle. appends value
                                  // to the array (grows length by 1),
                                  // pushes 0. Bad handle is a no-op.

// ── Host I/O continued (Phase m15) ─────────────────────────
const OP_WRITE_FILE:   i64 = 53;  // pops content handle, path handle.
                                  // writes content to path. pushes 0.
                                  // Failures emit to stderr but don't
                                  // interrupt the VM.
const OP_ARGS_COUNT:   i64 = 54;  // pushes the count of program args
                                  // (everything after the .embc path
                                  // on the ember-vm command line).
const OP_ARGS_GET:     i64 = 55;  // pops idx. pushes a string handle
                                  // for program_args[idx], or the
                                  // empty-string handle for OOB.

// ── Name-keyed records (Phase m15) ─────────────────────────
// Selfhosting needs records to look up fields by name (multiple
// record types can share a field name without colliding). The
// old positional ops stay for hand-coded emit tests.
const OP_RECORD_NEW_NAMED: i64 = 56;  // arg: n_fields. pops 2n items
                                      // off the stack as (name_handle,
                                      // value) pairs (bottom→top),
                                      // builds a name-keyed record,
                                      // pushes the handle.
const OP_RECORD_FIELD_NAMED: i64 = 57; // pops field_name_handle, then
                                      // record handle. linear-scan
                                      // the record's pairs; pushes
                                      // the first matching value (or
                                      // 0 if missing).

fn arity(op: i64) -> usize {
    match op {
        OP_HALT | OP_ADD | OP_SUB | OP_MUL | OP_DIV
        | OP_LT | OP_GT | OP_EQ | OP_NEQ | OP_LEQ | OP_GEQ
        | OP_AND | OP_OR | OP_NOT | OP_RET | OP_PRINT
        | OP_STR_CONCAT | OP_STR_EQ | OP_PRINT_STR
        | OP_SUM_TAG
        | OP_DICT_NEW | OP_DICT_INSERT | OP_DICT_GET
        | OP_DICT_HAS | OP_DICT_LEN
        | OP_STR_LEN | OP_STR_AT | OP_STR_SUB
        | OP_STR_TO_INT | OP_INT_TO_STR
        | OP_IS_ALPHA | OP_IS_DIGIT | OP_IS_ALNUM | OP_IS_SPACE
        | OP_READ_FILE
        | OP_ARRAY_LEN | OP_ARRAY_GET | OP_ARRAY_SET | OP_ARRAY_PUSH
        | OP_WRITE_FILE | OP_ARGS_COUNT | OP_ARGS_GET
        | OP_RECORD_FIELD_NAMED => 0,
        OP_ARRAY_NEW => 1,
        OP_PUSH_INT | OP_LOAD_LOCAL | OP_STORE_LOCAL
        | OP_JMP | OP_JMP_IF_FALSE | OP_PUSH_STR
        | OP_RECORD_NEW | OP_RECORD_FIELD | OP_RECORD_NEW_NAMED
        | OP_SUM_NEW | OP_SUM_FIELD
        | OP_CLOSURE_NEW => 1,
        OP_CALL_CLOSURE => 2,
        OP_CALL => 3,
        _ => 0,
    }
}

fn op_name(op: i64) -> &'static str {
    match op {
        OP_HALT => "HALT",
        OP_PUSH_INT => "PUSH_INT",
        OP_LOAD_LOCAL => "LOAD_LOCAL",
        OP_STORE_LOCAL => "STORE_LOCAL",
        OP_ADD => "ADD", OP_SUB => "SUB", OP_MUL => "MUL", OP_DIV => "DIV",
        OP_LT => "LT", OP_GT => "GT", OP_EQ => "EQ", OP_NEQ => "NEQ",
        OP_LEQ => "LEQ", OP_GEQ => "GEQ",
        OP_AND => "AND", OP_OR => "OR", OP_NOT => "NOT",
        OP_JMP => "JMP", OP_JMP_IF_FALSE => "JMP_IF_FALSE",
        OP_CALL => "CALL", OP_RET => "RET",
        OP_PRINT => "PRINT",
        OP_PUSH_STR => "PUSH_STR", OP_STR_CONCAT => "STR_CONCAT",
        OP_STR_EQ => "STR_EQ", OP_PRINT_STR => "PRINT_STR",
        OP_RECORD_NEW => "RECORD_NEW", OP_RECORD_FIELD => "RECORD_FIELD",
        OP_SUM_NEW => "SUM_NEW", OP_SUM_TAG => "SUM_TAG",
        OP_SUM_FIELD => "SUM_FIELD",
        OP_CLOSURE_NEW => "CLOSURE_NEW",
        OP_CALL_CLOSURE => "CALL_CLOSURE",
        OP_DICT_NEW => "DICT_NEW", OP_DICT_INSERT => "DICT_INSERT",
        OP_DICT_GET => "DICT_GET", OP_DICT_HAS => "DICT_HAS",
        OP_DICT_LEN => "DICT_LEN",
        OP_STR_LEN => "STR_LEN", OP_STR_AT => "STR_AT",
        OP_STR_SUB => "STR_SUB", OP_STR_TO_INT => "STR_TO_INT",
        OP_INT_TO_STR => "INT_TO_STR",
        OP_IS_ALPHA => "IS_ALPHA", OP_IS_DIGIT => "IS_DIGIT",
        OP_IS_ALNUM => "IS_ALNUM", OP_IS_SPACE => "IS_SPACE",
        OP_READ_FILE => "READ_FILE",
        OP_ARRAY_NEW => "ARRAY_NEW",
        OP_ARRAY_LEN => "ARRAY_LEN",
        OP_ARRAY_GET => "ARRAY_GET",
        OP_ARRAY_SET => "ARRAY_SET",
        OP_ARRAY_PUSH => "ARRAY_PUSH",
        OP_WRITE_FILE => "WRITE_FILE",
        OP_ARGS_COUNT => "ARGS_COUNT",
        OP_ARGS_GET => "ARGS_GET",
        OP_RECORD_NEW_NAMED => "RECORD_NEW_NAMED",
        OP_RECORD_FIELD_NAMED => "RECORD_FIELD_NAMED",
        _ => "???",
    }
}

// Push a string into the pool, deduplicating against existing
// entries. emberc's dict ops use string handles as i64 keys —
// same content needs to map to the same handle, otherwise
// `dict_has(d, "fib")` after `dict_insert(d, "fib", v)` would
// fail because the two "fib" handles came from different
// allocations (e.g. two str_sub calls during lexing).
fn intern_runtime(s: String, strings: &mut Vec<String>) -> i64 {
    for (i, existing) in strings.iter().enumerate() {
        if existing == &s {
            return i as i64;
        }
    }
    let idx = strings.len();
    strings.push(s);
    idx as i64
}

// Unescape a string-pool entry read from a bytecode file. Mirrors
// emberc's `escape_for_bytecode` — the file is line-delimited, so
// any newline / backslash inside a string literal must be escaped
// at write time and unescaped here. Recognized: \n \r \t \" \\.
// Anything else after `\` is passed through as the literal char.
fn unescape_pool_entry(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n')  => out.push('\n'),
                Some('r')  => out.push('\r'),
                Some('t')  => out.push('\t'),
                Some('"')  => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: ember-vm <bytecode.embc> [--trace] [program-args...]");
        return ExitCode::from(64);
    }
    let trace = args.iter().any(|a| a == "--trace");
    // Everything after argv[1] (the bytecode path) and the optional
    // --trace flag becomes program-visible args. OP_ARGS_COUNT and
    // OP_ARGS_GET expose them — programs that themselves act as CLI
    // tools (emerc-as-bytecode is the canonical case) read input/
    // output paths from these.
    //
    // We prepend a synthetic argv[0] (the bytecode path) so the
    // program sees the same indexing the native runtime exposes:
    // args_count() includes the binary slot, args_get(0) returns
    // it, args_get(1) is the first user arg, etc.
    let mut program_args: Vec<String> = vec![args[1].clone()];
    program_args.extend(
        args.iter()
            .skip(2)
            .filter(|a| a.as_str() != "--trace")
            .cloned()
    );
    let path = PathBuf::from(&args[1]);
    let src = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => { eprintln!("read {}: {}", path.display(), e); return ExitCode::from(2); }
    };

    // Parse: header is `n_strings`, then n_strings lines (verbatim
    // string literals), then a tail of decimal i64s for entry_pc,
    // n_locals_hint, and the opcode stream. Using a line iterator
    // rather than whitespace-split so string literals preserve
    // leading / internal whitespace.
    let mut lines = src.lines();
    let n_strings: usize = lines.next()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(|n| n.max(0) as usize)
        .unwrap_or(0);
    let mut strings: Vec<String> = Vec::with_capacity(n_strings);
    for _ in 0..n_strings {
        match lines.next() {
            Some(s) => strings.push(unescape_pool_entry(s)),
            None => {
                eprintln!("bytecode: string header promised {} strings but file ended early", n_strings);
                return ExitCode::from(5);
            }
        }
    }
    let mut words: Vec<i64> = Vec::with_capacity(src.len() / 3);
    for (ln, line) in lines.enumerate() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') { continue; }
        match t.parse::<i64>() {
            Ok(n) => words.push(n),
            Err(e) => {
                eprintln!("bytecode parse error (code line {}): `{}`: {}", ln + 1, t, e);
                return ExitCode::from(3);
            }
        }
    }
    if words.len() < 2 {
        eprintln!("bytecode too short: need at least entry_pc + n_locals_hint");
        return ExitCode::from(4);
    }
    let entry_pc = words[0] as usize;
    let _locals_hint = words[1];
    let code: Vec<i64> = words[2..].to_vec();

    // Two record pools — positional (legacy) and name-keyed (m15
    // self-hosting). Positional handles index `records`; named
    // handles index `records_named`. Programs don't mix the two
    // shapes for a given handle, so the i64 namespace overlap is
    // harmless. emerc-emitted code uses the NAMED ops; hand-coded
    // bytecode (selfhost_*_rec test programs) uses the positional
    // ones.
    let mut records: Vec<Vec<i64>> = Vec::new();
    let mut records_named: Vec<Vec<(i64, i64)>> = Vec::new();
    let mut sums: Vec<(i64, Vec<i64>)> = Vec::new();
    let mut closures: Vec<(usize, Vec<i64>)> = Vec::new();
    let mut dicts: Vec<HashMap<i64, i64>> = Vec::new();
    let mut arrays: Vec<Vec<i64>> = Vec::new();
    run(&code, &mut strings, &mut records, &mut records_named, &mut sums,
        &mut closures, &mut dicts, &mut arrays, &program_args, entry_pc, trace)
}

/// Execution core. `pc` is an index into `code`. The value stack
/// and frame stack are just one Vec<i64>: frames are stored below
/// their locals + working-set, with fp pointing at the first local.
/// `strings` is the string pool; indices on the stack are string
/// handles. `records` is the record pool: each entry is a Vec<i64>
/// of field values (Phase 7 m3). Record handles on the stack are
/// indices into this pool.
fn run(
    code: &[i64],
    strings: &mut Vec<String>,
    records: &mut Vec<Vec<i64>>,
    records_named: &mut Vec<Vec<(i64, i64)>>,
    sums: &mut Vec<(i64, Vec<i64>)>,
    closures: &mut Vec<(usize, Vec<i64>)>,
    dicts: &mut Vec<HashMap<i64, i64>>,
    arrays: &mut Vec<Vec<i64>>,
    program_args: &[String],
    entry_pc: usize,
    trace: bool,
) -> ExitCode {
    let mut stack: Vec<i64> = Vec::with_capacity(4096);
    // Frame: [saved_pc, saved_fp, saved_n_args]. On RET we restore
    // pc + fp and pop n_args (caller cleanup could alternatively be
    // explicit — we keep it in the callee for simplicity).
    let mut frames: Vec<(usize, usize, usize)> = Vec::with_capacity(256);
    let mut pc: usize = entry_pc;
    let mut fp: usize = 0;

    loop {
        if pc >= code.len() {
            eprintln!("vm: pc {} out of range ({})", pc, code.len());
            return ExitCode::from(10);
        }
        let op = code[pc];
        if trace {
            eprintln!("pc={} fp={} sp={} op={} ({})",
                pc, fp, stack.len(), op, op_name(op));
        }
        pc += 1;
        match op {
            OP_HALT => {
                let exit = stack.pop().unwrap_or(0);
                let code = (exit & 0xFF) as u8;
                return ExitCode::from(code);
            }
            OP_PUSH_INT => {
                let v = code[pc]; pc += 1;
                stack.push(v);
            }
            OP_LOAD_LOCAL => {
                let idx = code[pc] as usize; pc += 1;
                let v = stack[fp + idx];
                stack.push(v);
            }
            OP_STORE_LOCAL => {
                let idx = code[pc] as usize; pc += 1;
                let v = stack.pop().unwrap();
                if fp + idx >= stack.len() {
                    // Extend with zeros until the slot exists. Lets
                    // the emitter write into locals it declared but
                    // hasn't pushed initial values for yet.
                    stack.resize(fp + idx + 1, 0);
                }
                stack[fp + idx] = v;
            }
            OP_ADD => bin(&mut stack, |a, b| a.wrapping_add(b)),
            OP_SUB => bin(&mut stack, |a, b| a.wrapping_sub(b)),
            OP_MUL => bin(&mut stack, |a, b| a.wrapping_mul(b)),
            OP_DIV => bin(&mut stack, |a, b| if b == 0 { 0 } else { a / b }),
            OP_LT  => bin(&mut stack, |a, b| (a <  b) as i64),
            OP_GT  => bin(&mut stack, |a, b| (a >  b) as i64),
            OP_EQ  => bin(&mut stack, |a, b| (a == b) as i64),
            OP_NEQ => bin(&mut stack, |a, b| (a != b) as i64),
            OP_LEQ => bin(&mut stack, |a, b| (a <= b) as i64),
            OP_GEQ => bin(&mut stack, |a, b| (a >= b) as i64),
            OP_AND => bin(&mut stack, |a, b| ((a != 0) && (b != 0)) as i64),
            OP_OR  => bin(&mut stack, |a, b| ((a != 0) || (b != 0)) as i64),
            OP_NOT => {
                let v = stack.pop().unwrap();
                stack.push((v == 0) as i64);
            }
            OP_JMP => {
                let target = code[pc] as usize;
                pc = target;
            }
            OP_JMP_IF_FALSE => {
                let target = code[pc] as usize; pc += 1;
                let v = stack.pop().unwrap();
                if v == 0 { pc = target; }
            }
            OP_CALL => {
                let fn_pc   = code[pc] as usize;        pc += 1;
                let n_args  = code[pc] as usize;        pc += 1;
                let n_locals = code[pc] as usize;       pc += 1;
                // Args are already on the stack (emitter pushes
                // them). New frame base: sp - n_args. Reserve n_locals
                // total slots (args live in first n_args; remaining
                // are initialized to 0 as needed by STORE_LOCAL).
                let new_fp = stack.len() - n_args;
                // Pad out local slots.
                if n_locals > n_args {
                    stack.resize(new_fp + n_locals, 0);
                }
                frames.push((pc, fp, n_args));
                pc = fn_pc;
                fp = new_fp;
            }
            OP_RET => {
                // The top of the stack is the return value. Collapse
                // the frame: pop locals/scratch, push the return value
                // in the caller's frame.
                let ret = stack.pop().unwrap_or(0);
                stack.truncate(fp);
                let (saved_pc, saved_fp, _) = frames.pop()
                    .unwrap_or_else(|| {
                        eprintln!("vm: RET with no frame");
                        std::process::exit(11);
                    });
                pc = saved_pc;
                fp = saved_fp;
                stack.push(ret);
            }
            OP_PRINT => {
                let v = stack.pop().unwrap_or(0);
                println!("{}", v);
            }
            OP_PUSH_STR => {
                let idx = code[pc]; pc += 1;
                stack.push(idx);  // handle IS the pool index for v1
            }
            OP_STR_CONCAT => {
                let b = stack.pop().unwrap_or(0) as usize;
                let a = stack.pop().unwrap_or(0) as usize;
                let s = format!("{}{}",
                    strings.get(a).map(|s| s.as_str()).unwrap_or(""),
                    strings.get(b).map(|s| s.as_str()).unwrap_or(""));
                stack.push(intern_runtime(s, strings));
            }
            OP_STR_EQ => {
                let b = stack.pop().unwrap_or(0) as usize;
                let a = stack.pop().unwrap_or(0) as usize;
                let eq = strings.get(a) == strings.get(b);
                stack.push(eq as i64);
            }
            OP_PRINT_STR => {
                let idx = stack.pop().unwrap_or(0) as usize;
                if let Some(s) = strings.get(idx) { println!("{}", s); }
            }
            OP_RECORD_NEW => {
                // Legacy positional: pop n values bottom→top and
                // store as Vec<i64>. Hand-coded test programs
                // (selfhost_*_rec) use this.
                let n = code[pc] as usize; pc += 1;
                let base = stack.len().saturating_sub(n);
                let fields: Vec<i64> = stack.drain(base..).collect();
                let idx = records.len();
                records.push(fields);
                stack.push(idx as i64);
            }
            OP_RECORD_FIELD => {
                let fidx = code[pc] as usize; pc += 1;
                let handle = stack.pop().unwrap_or(0) as usize;
                let v = records.get(handle)
                    .and_then(|r| r.get(fidx).copied())
                    .unwrap_or(0);
                stack.push(v);
            }
            OP_RECORD_NEW_NAMED => {
                let n = code[pc] as usize; pc += 1;
                // Pop 2n items as (name_handle, value) pairs.
                let total = n * 2;
                let base = stack.len().saturating_sub(total);
                let raw: Vec<i64> = stack.drain(base..).collect();
                let mut fields: Vec<(i64, i64)> = Vec::with_capacity(n);
                let mut i = 0;
                while i + 1 < raw.len() {
                    fields.push((raw[i], raw[i + 1]));
                    i += 2;
                }
                let idx = records_named.len();
                records_named.push(fields);
                stack.push(idx as i64);
            }
            OP_RECORD_FIELD_NAMED => {
                let name_h = stack.pop().unwrap_or(0);
                let handle = stack.pop().unwrap_or(0) as usize;
                let v = records_named.get(handle)
                    .and_then(|r| r.iter()
                        .find(|(n, _)| *n == name_h)
                        .map(|(_, v)| *v))
                    .unwrap_or(0);
                stack.push(v);
            }
            OP_SUM_NEW => {
                let n = code[pc] as usize; pc += 1;
                // Stack layout at entry (bottom → top):
                //   [... tag, p0, p1, ..., p(n-1)]
                // Pop (n + 1) total. Drain from the position
                // right after `tag`.
                let total = n + 1;
                let base = stack.len().saturating_sub(total);
                let mut drained: Vec<i64> = stack.drain(base..).collect();
                let tag = drained.remove(0);  // drained now has just payloads
                let idx = sums.len();
                sums.push((tag, drained));
                stack.push(idx as i64);
            }
            OP_SUM_TAG => {
                let handle = stack.pop().unwrap_or(0) as usize;
                let tag = sums.get(handle).map(|(t, _)| *t).unwrap_or(0);
                stack.push(tag);
            }
            OP_SUM_FIELD => {
                let idx = code[pc] as usize; pc += 1;
                let handle = stack.pop().unwrap_or(0) as usize;
                let v = sums.get(handle)
                    .and_then(|(_, p)| p.get(idx).copied())
                    .unwrap_or(0);
                stack.push(v);
            }
            OP_CLOSURE_NEW => {
                let n_env = code[pc] as usize; pc += 1;
                // Stack bottom → top: [... fn_pc, env0, env1, ..., envN-1]
                let base = stack.len().saturating_sub(n_env + 1);
                let mut drained: Vec<i64> = stack.drain(base..).collect();
                let fn_pc = drained.remove(0) as usize;
                let idx = closures.len();
                closures.push((fn_pc, drained));
                stack.push(idx as i64);
            }
            OP_DICT_NEW => {
                let idx = dicts.len();
                dicts.push(HashMap::new());
                stack.push(idx as i64);
            }
            OP_DICT_INSERT => {
                let v = stack.pop().unwrap_or(0);
                let k = stack.pop().unwrap_or(0);
                let h = stack.pop().unwrap_or(0) as usize;
                if let Some(d) = dicts.get_mut(h) { d.insert(k, v); }
                stack.push(0);
            }
            OP_DICT_GET => {
                let k = stack.pop().unwrap_or(0);
                let h = stack.pop().unwrap_or(0) as usize;
                let v = dicts.get(h).and_then(|d| d.get(&k).copied()).unwrap_or(0);
                stack.push(v);
            }
            OP_DICT_HAS => {
                let k = stack.pop().unwrap_or(0);
                let h = stack.pop().unwrap_or(0) as usize;
                let hit = dicts.get(h).map_or(false, |d| d.contains_key(&k));
                stack.push(hit as i64);
            }
            OP_DICT_LEN => {
                let h = stack.pop().unwrap_or(0) as usize;
                let n = dicts.get(h).map_or(0, |d| d.len() as i64);
                stack.push(n);
            }
            OP_STR_LEN => {
                let h = stack.pop().unwrap_or(0) as usize;
                let n = strings.get(h).map_or(0, |s| s.chars().count() as i64);
                stack.push(n);
            }
            OP_STR_AT => {
                let i = stack.pop().unwrap_or(0);
                let h = stack.pop().unwrap_or(0) as usize;
                let ch = if i < 0 {
                    None
                } else {
                    strings.get(h).and_then(|s| s.chars().nth(i as usize))
                };
                let s = ch.map(|c| c.to_string()).unwrap_or_default();
                stack.push(intern_runtime(s, strings));
            }
            OP_STR_SUB => {
                let end = stack.pop().unwrap_or(0);
                let start = stack.pop().unwrap_or(0);
                let h = stack.pop().unwrap_or(0) as usize;
                let sub: String = if start < 0 || end < start {
                    String::new()
                } else {
                    strings.get(h).map(|s| s.chars()
                        .skip(start as usize)
                        .take((end - start) as usize)
                        .collect())
                        .unwrap_or_default()
                };
                stack.push(intern_runtime(sub, strings));
            }
            OP_STR_TO_INT => {
                let h = stack.pop().unwrap_or(0) as usize;
                let n = strings.get(h)
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .unwrap_or(0);
                stack.push(n);
            }
            OP_INT_TO_STR => {
                let n = stack.pop().unwrap_or(0);
                stack.push(intern_runtime(n.to_string(), strings));
            }
            OP_IS_ALPHA => {
                let h = stack.pop().unwrap_or(0) as usize;
                let b = strings.get(h).map_or(false, |s|
                    !s.is_empty() && s.chars().all(|c| c.is_alphabetic() || c == '_'));
                stack.push(b as i64);
            }
            OP_IS_DIGIT => {
                let h = stack.pop().unwrap_or(0) as usize;
                let b = strings.get(h).map_or(false, |s|
                    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
                stack.push(b as i64);
            }
            OP_IS_ALNUM => {
                let h = stack.pop().unwrap_or(0) as usize;
                let b = strings.get(h).map_or(false, |s|
                    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_'));
                stack.push(b as i64);
            }
            OP_IS_SPACE => {
                let h = stack.pop().unwrap_or(0) as usize;
                let b = strings.get(h).map_or(false, |s|
                    !s.is_empty() && s.chars().all(|c| c.is_whitespace()));
                stack.push(b as i64);
            }
            OP_READ_FILE => {
                let h = stack.pop().unwrap_or(0) as usize;
                let path = strings.get(h).cloned().unwrap_or_default();
                let content = fs::read_to_string(&path).unwrap_or_else(|e| {
                    eprintln!("vm: read_file({}): {}", path, e);
                    String::new()
                });
                stack.push(intern_runtime(content, strings));
            }
            OP_ARRAY_NEW => {
                // Stack bottom→top: [... e0, e1, …, e(n-1)]. Drain
                // from the position of e0 so the resulting Vec is in
                // the same order the emitter pushed elements.
                let n = code[pc] as usize; pc += 1;
                let base = stack.len().saturating_sub(n);
                let elems: Vec<i64> = stack.drain(base..).collect();
                let idx = arrays.len();
                arrays.push(elems);
                stack.push(idx as i64);
            }
            OP_ARRAY_LEN => {
                let h = stack.pop().unwrap_or(0) as usize;
                let n = arrays.get(h).map_or(0, |v| v.len() as i64);
                stack.push(n);
            }
            OP_ARRAY_GET => {
                let i = stack.pop().unwrap_or(0);
                let h = stack.pop().unwrap_or(0) as usize;
                let v = if i < 0 {
                    0
                } else {
                    arrays.get(h)
                        .and_then(|v| v.get(i as usize).copied())
                        .unwrap_or(0)
                };
                stack.push(v);
            }
            OP_ARRAY_SET => {
                let v = stack.pop().unwrap_or(0);
                let i = stack.pop().unwrap_or(0);
                let h = stack.pop().unwrap_or(0) as usize;
                if i >= 0 {
                    if let Some(arr) = arrays.get_mut(h) {
                        let idx = i as usize;
                        if idx < arr.len() {
                            arr[idx] = v;
                        }
                    }
                }
                stack.push(0);
            }
            OP_ARRAY_PUSH => {
                let v = stack.pop().unwrap_or(0);
                let h = stack.pop().unwrap_or(0) as usize;
                if let Some(arr) = arrays.get_mut(h) {
                    arr.push(v);
                }
                stack.push(0);
            }
            OP_WRITE_FILE => {
                let content_h = stack.pop().unwrap_or(0) as usize;
                let path_h = stack.pop().unwrap_or(0) as usize;
                let path = strings.get(path_h).cloned().unwrap_or_default();
                let content = strings.get(content_h).cloned().unwrap_or_default();
                if let Err(e) = fs::write(&path, &content) {
                    eprintln!("vm: write_file({}): {}", path, e);
                }
                stack.push(0);
            }
            OP_ARGS_COUNT => {
                stack.push(program_args.len() as i64);
            }
            OP_ARGS_GET => {
                let i = stack.pop().unwrap_or(0);
                let s = if i < 0 || (i as usize) >= program_args.len() {
                    String::new()
                } else {
                    program_args[i as usize].clone()
                };
                stack.push(intern_runtime(s, strings));
            }
            OP_CALL_CLOSURE => {
                let n_args  = code[pc] as usize; pc += 1;
                let n_locals = code[pc] as usize; pc += 1;
                // Stack bottom → top: [... arg0, ..., argN-1, handle]
                let handle = stack.pop().unwrap_or(0) as usize;
                let (fn_pc, env) = match closures.get(handle).cloned() {
                    Some(c) => c,
                    None => {
                        eprintln!("vm: CALL_CLOSURE: bad handle {}", handle);
                        return ExitCode::from(13);
                    }
                };
                // Rearrange stack: env first, then args.
                let base = stack.len().saturating_sub(n_args);
                let args: Vec<i64> = stack.drain(base..).collect();
                for v in &env { stack.push(*v); }
                for v in &args { stack.push(*v); }
                // Frame setup mirrors OP_CALL. Total locals =
                // max(env.len()+n_args, n_locals). n_locals carries
                // scratch space the emitter predeclared.
                let total = env.len() + n_args;
                let want = n_locals.max(total);
                let new_fp = stack.len() - total;
                if want > total {
                    stack.resize(new_fp + want, 0);
                }
                frames.push((pc, fp, total));
                pc = fn_pc;
                fp = new_fp;
            }
            _ => {
                eprintln!("vm: unknown opcode {} at pc {}", op, pc - 1);
                return ExitCode::from(12);
            }
        }
    }
}

#[inline]
fn bin(stack: &mut Vec<i64>, f: impl Fn(i64, i64) -> i64) {
    let b = stack.pop().unwrap();
    let a = stack.pop().unwrap();
    stack.push(f(a, b));
}

// Silence unused-const warnings the match arms already cover via
// the catch-all `_ => 0`.
#[allow(dead_code)]
fn _referenced_by_arity() { let _ = arity(0); }
