// selfhost_emit_sum.em — Phase 7 m4.
//
// Extends the bytecode emitter with sum (tagged-union)
// construction + pattern match. Compiles a hand-built AST for
//
//     fn main() -> Int {
//         let s = Option::Some(42)
//         match s {
//             Some(n) => n,
//             None    => 0,
//         }
//     }
//
// → /tmp/emit_sum.embc. Running that through ember-vm exits 42.
//
// v1 AST scope:
//   - ESum(tag, p0) — 1-payload variant only (extending to N
//     payloads needs an Array<Expr>-accepting variant, same
//     scoping note as m3's ERec).
//   - EMatch2(scrut, arm0_tag, arm0_body, arm1_tag, arm1_body):
//     exactly two arms (Some/None-sized). Matches v1 Option
//     naturally; Result would need EMatch3, etc.
//   - Arms with Bind: if arm0_tag has a payload, the body can
//     reference slot 1 as the binding. The emitter always
//     reserves slot 0 = scrutinee and slot 1 = binding.

type Expr {
    case EInt(Int)
    case EVar(Int)
    case EBin(Int, Expr, Expr)
    case ELet(Int, Expr, Expr)
    case ESum(Int, Expr)                 // tag, payload
    case EMatchBind(Expr, Int, Expr, Int, Expr)
                                         // scrut, tag0, body0, tag1, body1
                                         // body0 has access to slot 1
                                         // (the payload binding).
    case ERet(Expr)
}

fn emit_int(code: inout Array, x: Int) {
    array_push(&code, x)
}

fn emit_op2(code: inout Array, op: Int, arg: Int) {
    array_push(&code, op)
    array_push(&code, arg)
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
        .ELet(slot, v, body) => {
            emit_expr(&code, v)
            emit_op2(&code, 3, slot)
            emit_expr(&code, body)
        },
        .ESum(tag, p) => {
            // Tag first (bottom), payload on top — matches VM's
            // SUM_NEW drain order in compiler/src/vm.rs.
            emit_op2(&code, 1, tag)
            emit_expr(&code, p)
            emit_op2(&code, 28, 1)                   // SUM_NEW 1
        },
        .EMatchBind(scrut, tag0, body0, tag1, body1) => {
            // Store scrutinee to slot 0 so each arm can reload it.
            emit_expr(&code, scrut)
            emit_op2(&code, 3, 0)                    // STORE_LOCAL 0

            // Arm 0: check tag == tag0; if so bind payload to
            // slot 1 then run body0. JMP_IF_FALSE targets the
            // arm-1 block, which we backpatch.
            emit_op2(&code, 2, 0)                    // LOAD_LOCAL 0
            emit_int(&code, 29)                      // SUM_TAG
            emit_op2(&code, 1, tag0)                 // expected tag0
            emit_int(&code, 10)                      // EQ
            emit_int(&code, 18)                      // JMP_IF_FALSE
            let patch_else: Int = array_len(*code)
            emit_int(&code, 0)                       // placeholder
            // Extract payload into slot 1.
            emit_op2(&code, 2, 0)                    // LOAD_LOCAL 0
            emit_op2(&code, 30, 0)                   // SUM_FIELD 0
            emit_op2(&code, 3, 1)                    // STORE_LOCAL 1
            emit_expr(&code, body0)
            emit_int(&code, 17)                      // JMP end
            let patch_end1: Int = array_len(*code)
            emit_int(&code, 0)                       // placeholder

            // Arm 1 block starts here.
            let arm1_pc: Int = array_len(*code)
            array_set(&code, patch_else, arm1_pc)
            emit_op2(&code, 2, 0)                    // LOAD_LOCAL 0
            emit_int(&code, 29)                      // SUM_TAG
            emit_op2(&code, 1, tag1)
            emit_int(&code, 10)                      // EQ
            emit_int(&code, 18)                      // JMP_IF_FALSE
            let patch_trap: Int = array_len(*code)
            emit_int(&code, 0)
            emit_expr(&code, body1)
            emit_int(&code, 17)                      // JMP end
            let patch_end2: Int = array_len(*code)
            emit_int(&code, 0)

            // Trap arm — non-exhaustive match fallback. Push -1
            // so the caller sees an unmistakable value and halts.
            let trap_pc: Int = array_len(*code)
            array_set(&code, patch_trap, trap_pc)
            emit_op2(&code, 1, 0 - 1)

            // End pc for both arms' JMPs.
            let end_pc: Int = array_len(*code)
            array_set(&code, patch_end1, end_pc)
            array_set(&code, patch_end2, end_pc)
        },
        .ERet(x) => {
            emit_expr(&code, x)
            emit_int(&code, 20)                      // RET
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

// Source being compiled:
//   let s = Option::Some(42)
//   match s { Some(n) => n, None => 0 }
//
// Option tags: Some = 1, None = 0 (emitter picks any stable
// encoding; VM just compares ints).
fn build_main_body() -> Expr {
    Expr::EMatchBind(
        Expr::ESum(1, Expr::EInt(42)),
        1,                                           // Some tag
        Expr::EVar(1),                               // body: n
        0,                                           // None tag
        Expr::EInt(0))                               // body: 0
}

fn main() -> Int {
    var code: Array = array_new(0)
    emit_expr(&code, build_main_body())
    emit_int(&code, 0)                               // HALT
    let text: String = serialize(code, 0, 2)
    write_file("/tmp/emit_sum.embc", text)
    0
}
