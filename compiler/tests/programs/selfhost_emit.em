// selfhost_emit.em — Phase 7 milestone 1.
//
// An Ember program that walks a hand-built AST for `fib(10)` and
// emits stack-machine bytecode to a text file. The sibling
// binary `ember-vm` loads that file and executes it, printing 55.
//
// This is the first step of self-hosted codegen: Ember (the
// source) produces the same kind of output a real compiler back-
// end produces, just pointed at a bytecode VM instead of
// cranelift. The AST + emission structure here mirrors what a
// generalized `selfhost_codegen.em` will look like — it walks
// Expr nodes, emits opcode sequences, resolves forward calls via
// backpatching. For v1 we hardcode the AST to prove the pipeline
// end-to-end; parsing + checking already exist in the sister
// `selfhost_*.em` programs.
//
// Expected: writes /tmp/emit_fib.embc; `ember-vm` on that file
// prints 55 and exits 0. This program itself always exits 0.

// ── Opcodes — mirror of compiler/src/vm.rs constants ──

// HALT=0, PUSH_INT=1, LOAD_LOCAL=2, STORE_LOCAL=3
// ADD=4, SUB=5, MUL=6, DIV=7
// LT=8, GT=9, EQ=10, NEQ=11, LEQ=12, GEQ=13
// AND=14, OR=15, NOT=16
// JMP=17, JMP_IF_FALSE=18
// CALL=19, RET=20, PRINT=21

// ── AST ──

type Expr {
    case EInt(Int)                         // integer literal
    case EVar(Int)                         // local slot index
    case EBin(Int, Expr, Expr)             // opcode for the binop
    case EIf(Expr, Expr, Expr)             // cond, then, else
    case ECall(String, Expr)               // callee name, single arg
    case ERet(Expr)                        // return expression
}

// ── Emitter state ──

// `code` is the bytecode being accumulated.
// `fn_pcs` maps fn name -> entry pc.
// `patches_idx` / `patches_name` run in parallel as a pending-
// backpatch list: at position patches_idx[i] in code, once we
// learn fn patches_name[i]'s pc, write it there. We use two
// parallel arrays instead of a record because record-valued
// arrays aren't in the Array<T> runtime surface yet.

fn emit_int(code: inout Array, x: Int) {
    array_push(&code, x)
}

fn emit_op2(code: inout Array, op: Int, arg: Int) {
    array_push(&code, op)
    array_push(&code, arg)
}

fn emit_expr(code: inout Array, fn_pcs: inout Dict<String, Int>,
             patches_idx: inout Array, patches_name: inout Array,
             e: Expr) {
    match e {
        .EInt(n) => {
            emit_op2(&code, 1, n)                 // PUSH_INT n
        },
        .EVar(slot) => {
            emit_op2(&code, 2, slot)              // LOAD_LOCAL slot
        },
        .EBin(op, l, r) => {
            emit_expr(&code, &fn_pcs, &patches_idx, &patches_name, l)
            emit_expr(&code, &fn_pcs, &patches_idx, &patches_name, r)
            emit_int(&code, op)                   // op: ADD/SUB/LT/...
        },
        .EIf(c, t, el) => {
            emit_expr(&code, &fn_pcs, &patches_idx, &patches_name, c)
            // JMP_IF_FALSE else_pc (backpatched)
            emit_int(&code, 18)
            let patch_else: Int = array_len(*code)
            emit_int(&code, 0)
            emit_expr(&code, &fn_pcs, &patches_idx, &patches_name, t)
            // JMP end_pc (backpatched)
            emit_int(&code, 17)
            let patch_end: Int = array_len(*code)
            emit_int(&code, 0)
            let else_pc: Int = array_len(*code)
            array_set(&code, patch_else, else_pc)
            emit_expr(&code, &fn_pcs, &patches_idx, &patches_name, el)
            let end_pc: Int = array_len(*code)
            array_set(&code, patch_end, end_pc)
        },
        .ECall(name, arg) => {
            emit_expr(&code, &fn_pcs, &patches_idx, &patches_name, arg)
            emit_int(&code, 19)                   // CALL
            let patch: Int = array_len(*code)
            emit_int(&code, 0)                    // placeholder fn_pc
            array_push(&patches_idx, patch)
            array_push(&patches_name, name)
            emit_int(&code, 1)                    // n_args
            emit_int(&code, 1)                    // n_locals
        },
        .ERet(inner) => {
            emit_expr(&code, &fn_pcs, &patches_idx, &patches_name, inner)
            emit_int(&code, 20)                   // RET
        },
    }
}

// Emit a named fn's body. Records its entry pc in fn_pcs so
// backpatches referring to it resolve.
fn emit_fn(code: inout Array, fn_pcs: inout Dict<String, Int>,
           patches_idx: inout Array, patches_name: inout Array,
           name: String, body: Expr) {
    let pc = array_len(*code)
    dict_insert(&fn_pcs, name, pc)
    emit_expr(&code, &fn_pcs, &patches_idx, &patches_name, body)
}

// Apply all pending backpatches. After this runs every CALL has
// a real target pc.
fn resolve_patches(code: inout Array, fn_pcs: Dict<String, Int>,
                   patches_idx: Array, patches_name: Array) {
    var i: Int = 0
    let n = array_len(patches_idx)
    if n > 0 {
        resolve_one(&code, fn_pcs, patches_idx, patches_name, i, n)
    }
}

fn resolve_one(code: inout Array, fn_pcs: Dict<String, Int>,
               patches_idx: Array, patches_name: Array,
               i: Int, n: Int) {
    if i < n {
        let idx = array_get_int(patches_idx, i)
        let name = array_get_str(patches_name, i)
        let pc = dict_get(fn_pcs, name)
        array_set(&code, idx, pc)
        resolve_one(&code, fn_pcs, patches_idx, patches_name, i + 1, n)
    }
}

// Serialize the Array<Int> to a string of decimal numbers, one
// per line. Prepends entry_pc and locals_hint lines per the
// bytecode format spec (see compiler/src/vm.rs).
fn serialize(code: Array, entry_pc: Int, locals_hint: Int) -> String {
    var s: String = int_to_str(entry_pc) + "\n" + int_to_str(locals_hint) + "\n"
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

// ── The program we compile ──
//
// Source:
//   fn fib(n: Int) -> Int {
//       if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
//   }
//   fn main -> entry point:
//       push 10; call fib; print; push 0; halt.
//
// Encoded as an Expr tree (single param `n` lives in slot 0).

fn build_fib_body() -> Expr {
    Expr::ERet(
        Expr::EIf(
            Expr::EBin(8, Expr::EVar(0), Expr::EInt(2)),   // n < 2
            Expr::EVar(0),                                  // then: n
            Expr::EBin(4,                                   // else: fib(n-1)+fib(n-2)
                Expr::ECall("fib",
                    Expr::EBin(5, Expr::EVar(0), Expr::EInt(1))),
                Expr::ECall("fib",
                    Expr::EBin(5, Expr::EVar(0), Expr::EInt(2))))))
}

fn main() -> Int {
    var code: Array = array_new(0)
    var fn_pcs: Dict<String, Int> = {}
    var patches_idx: Array = array_new(0)
    var patches_name: Array = array_new(3)

    // Entry block: push 10, call fib, print, push 0, halt.
    // All at pc=0 so entry_pc=0 in the header.
    emit_op2(&code, 1, 10)                      // PUSH_INT 10
    emit_int(&code, 19)                          // CALL
    let patch = array_len(code)
    emit_int(&code, 0)                           // placeholder fib pc
    array_push(&patches_idx, patch)
    array_push(&patches_name, "fib")
    emit_int(&code, 1)                           // n_args
    emit_int(&code, 1)                           // n_locals
    emit_int(&code, 21)                          // PRINT
    emit_op2(&code, 1, 0)                        // PUSH_INT 0
    emit_int(&code, 0)                           // HALT

    // fib body.
    emit_fn(&code, &fn_pcs, &patches_idx, &patches_name,
        "fib", build_fib_body())

    // Resolve CALL placeholders.
    resolve_patches(&code, fn_pcs, patches_idx, patches_name)

    // Write to file.
    let text: String = serialize(code, 0, 1)
    write_file("/tmp/emit_fib.embc", text)
    0
}
