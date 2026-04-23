// selfhost_emit_hello.em — Phase 7 m2 sprint.
//
// Extends the bytecode emitter to handle string literals + concat
// + equality + println_str, enough to compile `hello_str.em` into
// bytecode that the sibling `ember-vm` binary executes. We
// hand-build the AST here exactly like selfhost_emit.em did for
// fib — plugging the self-hosted parser in is a future arc.
//
// Expected pipeline:
//   ember-build selfhost_emit_hello.em -o /tmp/semh
//   /tmp/semh                        # writes /tmp/emit_hello.embc
//   ember-vm /tmp/emit_hello.embc    # prints Hello, world! / matched
//
// This program itself always exits 0.

// ── AST (extended with string variants) ──

type Expr {
    case EInt(Int)
    case EVar(Int)                        // slot index
    case EStr(String)                     // string literal
    case EBin(Int, Expr, Expr)            // op encoded as raw opcode
    case EIf(Expr, Expr, Expr)
    case ELet(Int, Expr, Expr)            // slot, value, body
    case ECall(String, Expr)              // name, single arg
    case EPrintStr(Expr)                  // seq: print then unit (Int 0)
    case ESeq(Expr, Expr)                 // eval first (discard), then second
    case ERet(Expr)                       // return from current fn
}

// ── String pool helpers ──

// Returns the index at which `s` was added. We don't dedup — each
// occurrence gets its own slot — because equality comparisons are
// done via STR_EQ on contents, not by handle identity.
fn intern(strings: inout Array, s: String) -> Int {
    let idx: Int = array_len(*strings)
    array_push(&strings, s)
    idx
}

// ── Emitter ──

fn emit_int(code: inout Array, x: Int) {
    array_push(&code, x)
}

fn emit_op2(code: inout Array, op: Int, arg: Int) {
    array_push(&code, op)
    array_push(&code, arg)
}

fn emit_expr(code: inout Array, strings: inout Array,
             fn_pcs: inout Dict<String, Int>,
             patches_idx: inout Array, patches_name: inout Array,
             e: Expr) {
    match e {
        .EInt(n) => {
            emit_op2(&code, 1, n)                      // PUSH_INT
        },
        .EVar(slot) => {
            emit_op2(&code, 2, slot)                   // LOAD_LOCAL
        },
        .EStr(s) => {
            let idx: Int = intern(&strings, s)
            emit_op2(&code, 22, idx)                   // PUSH_STR
        },
        .EBin(op, l, r) => {
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, l)
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, r)
            emit_int(&code, op)
        },
        .EIf(c, t, el) => {
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, c)
            emit_int(&code, 18)                        // JMP_IF_FALSE
            let patch_else: Int = array_len(*code)
            emit_int(&code, 0)
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, t)
            emit_int(&code, 17)                        // JMP
            let patch_end: Int = array_len(*code)
            emit_int(&code, 0)
            let else_pc: Int = array_len(*code)
            array_set(&code, patch_else, else_pc)
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, el)
            let end_pc: Int = array_len(*code)
            array_set(&code, patch_end, end_pc)
        },
        .ELet(slot, v, body) => {
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, v)
            emit_op2(&code, 3, slot)                   // STORE_LOCAL
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, body)
        },
        .ECall(name, arg) => {
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, arg)
            emit_int(&code, 19)                        // CALL
            let patch: Int = array_len(*code)
            emit_int(&code, 0)
            array_push(&patches_idx, patch)
            array_push(&patches_name, name)
            emit_int(&code, 1)                         // n_args
            emit_int(&code, 2)                         // n_locals (param + 1 let)
        },
        .EPrintStr(inner) => {
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, inner)
            emit_int(&code, 25)                        // PRINT_STR
            emit_op2(&code, 1, 0)                      // PUSH_INT 0 (unit)
        },
        .ESeq(a, b) => {
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, a)
            // Discard a's value — `let _` style. Pop via STORE_LOCAL
            // to a scratch slot would work; we don't have a pop
            // opcode, so use STORE_LOCAL to a throwaway high slot.
            // For this m2 scope ESeq is only used where `a` is
            // EPrintStr (which pushes Int 0 as its unit result),
            // so we do pop-by-store to slot 1 (scratch).
            emit_op2(&code, 3, 1)                      // STORE_LOCAL 1 (discard)
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, b)
        },
        .ERet(inner) => {
            emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, inner)
            emit_int(&code, 20)                        // RET
        },
    }
}

fn emit_fn(code: inout Array, strings: inout Array,
           fn_pcs: inout Dict<String, Int>,
           patches_idx: inout Array, patches_name: inout Array,
           name: String, body: Expr) {
    let pc: Int = array_len(*code)
    dict_insert(&fn_pcs, name, pc)
    emit_expr(&code, &strings, &fn_pcs, &patches_idx, &patches_name, body)
}

fn resolve_patches(code: inout Array, fn_pcs: Dict<String, Int>,
                   patches_idx: Array, patches_name: Array) {
    let n: Int = array_len(patches_idx)
    if n > 0 {
        resolve_one(&code, fn_pcs, patches_idx, patches_name, 0, n)
    }
}

fn resolve_one(code: inout Array, fn_pcs: Dict<String, Int>,
               patches_idx: Array, patches_name: Array,
               i: Int, n: Int) {
    if i < n {
        let idx: Int = array_get_int(patches_idx, i)
        let name: String = array_get_str(patches_name, i)
        let pc: Int = dict_get(fn_pcs, name)
        array_set(&code, idx, pc)
        resolve_one(&code, fn_pcs, patches_idx, patches_name, i + 1, n)
    }
}

// ── Serialization ──

fn serialize(strings: Array, code: Array,
             entry_pc: Int, locals_hint: Int) -> String {
    let n_strings: Int = array_len(strings)
    var s: String = int_to_str(n_strings) + "\n"
    emit_strings(&s, strings, 0, n_strings)
    s = s + int_to_str(entry_pc) + "\n" + int_to_str(locals_hint) + "\n"
    emit_lines(&s, code, 0, array_len(code))
    s
}

fn emit_strings(s: inout String, strings: Array, i: Int, n: Int) {
    if i < n {
        let lit: String = array_get_str(strings, i)
        s = *s + lit + "\n"
        emit_strings(&s, strings, i + 1, n)
    }
}

fn emit_lines(s: inout String, code: Array, i: Int, n: Int) {
    if i < n {
        let x: Int = array_get_int(code, i)
        s = *s + int_to_str(x) + "\n"
        emit_lines(&s, code, i + 1, n)
    }
}

// ── Build the AST for hello_str ──
//
// Source being compiled:
//
//   fn greet(who: String) -> String {
//       "Hello, " + who + "!"
//   }
//   fn main() -> Int {
//       let msg = greet("world")
//       println_str(msg)
//       let expected = "Hello, world!"
//       if msg == expected { println_str("matched"); 0 }
//       else              { println_str("mismatched"); 1 }
//   }

fn build_greet_body() -> Expr {
    // "Hello, " + who + "!"  — left-assoc, so ("Hello, " + who) + "!"
    Expr::ERet(
        Expr::EBin(23,
            Expr::EBin(23,
                Expr::EStr("Hello, "),
                Expr::EVar(0)),
            Expr::EStr("!")))
}

// main body: let msg = greet("world"); println_str(msg);
// let expected = "Hello, world!"; if msg == expected { ... }.
// msg in slot 0, expected in slot 1 (per the ELet slot encoding).
fn build_main_body() -> Expr {
    Expr::ERet(
        Expr::ELet(0,                                 // msg
            Expr::ECall("greet", Expr::EStr("world")),
            Expr::ESeq(
                Expr::EPrintStr(Expr::EVar(0)),
                Expr::ELet(1,                          // expected
                    Expr::EStr("Hello, world!"),
                    Expr::EIf(
                        Expr::EBin(24,                 // STR_EQ msg expected
                            Expr::EVar(0),
                            Expr::EVar(1)),
                        Expr::ESeq(
                            Expr::EPrintStr(Expr::EStr("matched")),
                            Expr::EInt(0)),
                        Expr::ESeq(
                            Expr::EPrintStr(Expr::EStr("mismatched")),
                            Expr::EInt(1)))))))
}

fn main() -> Int {
    var code: Array = array_new(0)
    var strings: Array = array_new(3)             // kind 3 = Str
    var fn_pcs: Dict<String, Int> = {}
    var patches_idx: Array = array_new(0)
    var patches_name: Array = array_new(3)

    // Entry: CALL main, HALT with its result as exit code.
    emit_int(&code, 19)                            // CALL
    let patch_main: Int = array_len(code)
    emit_int(&code, 0)                             // placeholder main_pc
    array_push(&patches_idx, patch_main)
    array_push(&patches_name, "main_fn")
    emit_int(&code, 0)                             // n_args = 0
    emit_int(&code, 2)                             // n_locals = 2 (msg, expected)
    emit_int(&code, 0)                             // HALT (exit = top of stack)

    // greet + main.
    emit_fn(&code, &strings, &fn_pcs, &patches_idx, &patches_name,
        "greet", build_greet_body())
    emit_fn(&code, &strings, &fn_pcs, &patches_idx, &patches_name,
        "main_fn", build_main_body())

    resolve_patches(&code, fn_pcs, patches_idx, patches_name)

    let text: String = serialize(strings, code, 0, 2)
    write_file("/tmp/emit_hello.embc", text)
    0
}
