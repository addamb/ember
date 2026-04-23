// var_assign.em — var binding + Assign compiles to stack-slot writes.
// Exit code should be 17 (42 overwritten with 17).

fn main() -> Int {
    var n = 42
    n = 17
    n
}
