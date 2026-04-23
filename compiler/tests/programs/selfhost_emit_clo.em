// selfhost_emit_clo.em — Phase 7 m5.
//
// Extends the bytecode emitter with closure construction +
// invocation. Compiles a hand-built AST for
//
//     fn main() -> Int {
//         let add5 = make_adder(5)
//         add5(3)
//     }
//
// by writing out:
//   - an `adder_body` block that uses locals 0 = x (env), 1 = y (arg).
//   - an entry block that builds a closure over x=5, invokes it
//     with y=3, and halts with the result.
// Running the emitted bytecode through ember-vm exits 8.
//
// Note this is the first m* emitter test where we emit two
// distinct code sequences (body + entry) and wire the entry to
// the body's pc. We use a forward-declared `body_pc: inout Int`
// pattern: emit the entry first with a placeholder PUSH_INT, then
// emit the body and backpatch its pc in.

type Expr {
    case EInt(Int)
    case EVar(Int)
    case EBin(Int, Expr, Expr)
    case EMakeClo(Int, Int)                  // body_pc_slot (index
                                              // into code to patch),
                                              // env_value (v1: one
                                              // Int captured)
    case ECallClo(Int, Int, Expr)             // n_args (v1: 1),
                                              // n_locals, arg0
}

fn emit_int(code: inout Array, x: Int) {
    array_push(&code, x)
}

fn emit_op2(code: inout Array, op: Int, arg: Int) {
    array_push(&code, op)
    array_push(&code, arg)
}

fn emit_op3(code: inout Array, op: Int, a0: Int, a1: Int) {
    array_push(&code, op)
    array_push(&code, a0)
    array_push(&code, a1)
}

fn emit_expr(code: inout Array, e: Expr) {
    match e {
        .EInt(n)    => emit_op2(&code, 1, n),
        .EVar(slot) => emit_op2(&code, 2, slot),
        .EBin(op, l, r) => {
            emit_expr(&code, l)
            emit_expr(&code, r)
            emit_int(&code, op)
        },
        .EMakeClo(_body_patch, env_val) => {
            // PUSH_INT body_pc (placeholder 0; patched later)
            // PUSH_INT env_val
            // CLOSURE_NEW 1
            emit_op2(&code, 1, 0)                // body_pc placeholder
            emit_op2(&code, 1, env_val)
            emit_op2(&code, 31, 1)               // CLOSURE_NEW
        },
        .ECallClo(n_args, n_locals, arg0) => {
            emit_expr(&code, arg0)               // push args first
            emit_op2(&code, 2, 0)                // LOAD_LOCAL 0 (handle)
            emit_op3(&code, 32, n_args, n_locals)  // CALL_CLOSURE
        },
    }
}

fn serialize(code: Array, entry_pc: Int, locals_hint: Int) -> String {
    var s: String = int_to_str(0) + "\n"
    s = s + int_to_str(entry_pc) + "\n"
    s = s + int_to_str(locals_hint) + "\n"
    emit_lines(&s, code, 0, array_len(code))
    s
}

fn emit_lines(s: inout String, code: Array, i: Int, n: Int) {
    if i < n {
        let x: Int = array_get_int(code, i)
        s = *s + int_to_str(x) + "\n"
        emit_lines(&s, code, i + 1, n)
    }
}

fn main() -> Int {
    var code: Array = array_new(0)

    // Entry block:
    //   PUSH_INT <adder_body_pc>    ← placeholder, patched below
    //   PUSH_INT 5                   ← env[0] = x
    //   CLOSURE_NEW 1
    //   STORE_LOCAL 0                ← stash handle in slot 0
    //   PUSH_INT 3                   ← arg = 3
    //   LOAD_LOCAL 0                 ← reload handle
    //   CALL_CLOSURE 1 2             ← call with 1 arg, frame
    //                                  holds env + arg = 2 locals
    //   HALT                         ← top of stack is result
    emit_op2(&code, 1, 0)                          // placeholder
    let body_patch: Int = array_len(code) - 1
    emit_op2(&code, 1, 5)                          // env = 5
    emit_op2(&code, 31, 1)                         // CLOSURE_NEW
    emit_op2(&code, 3, 0)                          // STORE_LOCAL 0
    emit_op2(&code, 1, 3)                          // arg = 3
    emit_op2(&code, 2, 0)                          // LOAD_LOCAL 0 (handle)
    emit_op3(&code, 32, 1, 2)                      // CALL_CLOSURE
    emit_int(&code, 0)                             // HALT

    // Closure body: x + y where x is env, y is arg0.
    let body_pc: Int = array_len(code)
    array_set(&code, body_patch, body_pc)
    emit_op2(&code, 2, 0)                          // LOAD_LOCAL 0 (x from env)
    emit_op2(&code, 2, 1)                          // LOAD_LOCAL 1 (y from arg)
    emit_int(&code, 4)                             // ADD
    emit_int(&code, 20)                            // RET

    let text: String = serialize(code, 0, 2)
    write_file("/tmp/emit_clo.embc", text)
    0
}
