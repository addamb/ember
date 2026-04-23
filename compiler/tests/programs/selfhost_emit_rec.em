// selfhost_emit_rec.em — Phase 7 m3.
//
// Extends the bytecode emitter with record construction +
// field-read opcodes. Compiles a hand-built AST for
//
//     fn main() -> Int {
//         let p = Point(x: 3, y: 4)
//         p.x + p.y
//     }
//
// down to bytecode and writes /tmp/emit_rec.embc. Running that
// file through ember-vm should print 7.
//
// The AST here is the Expr variant the emitter understands —
// EInt / EVar / EBin / ELet / ERec / EField / ERet. `ERec(n, fs)`
// pushes each field expression (in order), then emits RECORD_NEW n
// so the VM pops n values + allocates a record. `EField(r, i)`
// emits the receiver then RECORD_FIELD i.

type Expr {
    case EInt(Int)
    case EVar(Int)                         // slot index
    case EBin(Int, Expr, Expr)             // opcode (ADD=4 etc.)
    case ELet(Int, Expr, Expr)             // slot, value, body
    case ERec(Int, Expr, Expr, Expr)       // n_fields (v1: 2),
                                           //   f0, f1, body (the
                                           //   Let-like body uses
                                           //   slot 0 = handle)
    case EField(Expr, Int)                 // receiver, field index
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
        .EInt(n)       => emit_op2(&code, 1, n),
        .EVar(slot)    => emit_op2(&code, 2, slot),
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
        .ERec(n, f0, f1, body) => {
            emit_expr(&code, f0)
            emit_expr(&code, f1)
            emit_op2(&code, 26, n)         // RECORD_NEW n
            emit_op2(&code, 3, 0)          // STORE_LOCAL 0
            emit_expr(&code, body)
        },
        .EField(r, i) => {
            emit_expr(&code, r)
            emit_op2(&code, 27, i)         // RECORD_FIELD i
        },
        .ERet(x) => {
            emit_expr(&code, x)
            emit_int(&code, 20)            // RET
        },
    }
}

fn serialize(code: Array, entry_pc: Int, locals_hint: Int) -> String {
    var s: String = int_to_str(0) + "\n"    // n_strings = 0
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

// AST for the program we compile.
//
// let p = Point(x: 3, y: 4)
// p.x + p.y
//
// Encoded as an ERec with body = EBin(ADD, EField(EVar(0), 0),
//                                         EField(EVar(0), 1))
fn build_main_body() -> Expr {
    Expr::ERec(2,
        Expr::EInt(3),                              // field 0 = 3
        Expr::EInt(4),                              // field 1 = 4
        Expr::EBin(4,                                // ADD
            Expr::EField(Expr::EVar(0), 0),          // p.x
            Expr::EField(Expr::EVar(0), 1)))         // p.y
}

fn main() -> Int {
    var code: Array = array_new(0)

    // Entry block — just emit the body followed by HALT, since
    // there's one fn and we inline it at pc=0.
    emit_expr(&code, build_main_body())
    emit_int(&code, 0)                               // HALT

    let text: String = serialize(code, 0, 1)
    write_file("/tmp/emit_rec.embc", text)
    0
}
