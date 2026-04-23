// answer.em — the smallest possible compiled Ember program.
//
//   $ cargo run -p ember_compiler -- compiler/tests/programs/answer.em \
//         -o /tmp/answer
//   $ /tmp/answer; echo "exit=$?"
//   exit=42
//
// v0 of the cranelift compiler accepts only `fn main() -> Int
// { <IntLit> }`. This is the minimum worth calling codegen.

fn main() -> Int {
    42
}
