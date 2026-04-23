// selfhost_emit_dict.em — Phase 7 m6.
//
// Extends the bootstrap emitter with dict construction, insert,
// and get. Compiles a hand-built AST for
//
//     fn main() -> Int {
//         let d = {}                     // empty dict
//         dict_insert(&d, 1, 10)
//         dict_insert(&d, 2, 20)
//         dict_get(d, 1) + dict_get(d, 2)
//     }
//
// → /tmp/emit_dict.embc. ember-vm exits 30.
//
// v1 scope: Int keys, Int values. Multi-type dicts need more
// stdlib plumbing than this bootstrap milestone justifies.

type Expr {
    case EInt(Int)
    case EVar(Int)
    case EBin(Int, Expr, Expr)
    case EDictNew                          // allocates empty dict,
                                            // pushes handle
    case EDictInsert(Expr, Expr, Expr)     // dict, key, value
    case EDictGet(Expr, Expr)               // dict, key
    case ESeq2(Expr, Expr)                  // eval first, discard; then second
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
        .EDictNew => emit_int(&code, 33),      // DICT_NEW
        .EDictInsert(d, k, v) => {
            emit_expr(&code, d)
            emit_expr(&code, k)
            emit_expr(&code, v)
            emit_int(&code, 34)                // DICT_INSERT (pushes 0)
        },
        .EDictGet(d, k) => {
            emit_expr(&code, d)
            emit_expr(&code, k)
            emit_int(&code, 35)                // DICT_GET
        },
        .ESeq2(a, b) => {
            emit_expr(&code, a)
            // Discard a's result. VM has no POP opcode; store to a
            // scratch local instead. Slot 1 is used as the scratch
            // slot throughout this emitter (slot 0 = the dict).
            emit_op2(&code, 3, 1)              // STORE_LOCAL 1
            emit_expr(&code, b)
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

// AST: allocate dict, insert (1, 10), insert (2, 20), return
// d.get(1) + d.get(2). The dict handle is stashed in slot 0 and
// re-loaded via EVar(0) at each use site.
fn build_body() -> Expr {
    Expr::ESeq2(
        Expr::EDictNew,                                      // allocate
        Expr::ESeq2(
            Expr::EDictInsert(Expr::EVar(0),
                Expr::EInt(1), Expr::EInt(10)),
            Expr::ESeq2(
                Expr::EDictInsert(Expr::EVar(0),
                    Expr::EInt(2), Expr::EInt(20)),
                Expr::EBin(4,                                // ADD
                    Expr::EDictGet(Expr::EVar(0), Expr::EInt(1)),
                    Expr::EDictGet(Expr::EVar(0), Expr::EInt(2))))))
}

fn main() -> Int {
    var code: Array = array_new(0)

    // The `ESeq2` encoding above would discard the initial
    // DICT_NEW's handle instead of stashing it in slot 0. Do the
    // stash explicitly: emit EDictNew, STORE_LOCAL 0, then emit
    // the rest of the body (which uses EVar(0)).
    emit_int(&code, 33)                        // DICT_NEW
    emit_op2(&code, 3, 0)                      // STORE_LOCAL 0 (d)
    let tail: Expr = Expr::ESeq2(
        Expr::EDictInsert(Expr::EVar(0),
            Expr::EInt(1), Expr::EInt(10)),
        Expr::ESeq2(
            Expr::EDictInsert(Expr::EVar(0),
                Expr::EInt(2), Expr::EInt(20)),
            Expr::EBin(4,
                Expr::EDictGet(Expr::EVar(0), Expr::EInt(1)),
                Expr::EDictGet(Expr::EVar(0), Expr::EInt(2)))))
    emit_expr(&code, tail)
    emit_int(&code, 0)                         // HALT

    let text: String = serialize(code, 0, 2)
    write_file("/tmp/emit_dict.embc", text)
    0
}
