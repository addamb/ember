// simple.em — smallest program that exercises every rule the checker implements.
// Run with:  cargo run -- examples/simple.em

type Chain {
    case Next(Chain)
    case End
}

fn inc(x: inout Int) {
}

fn double_inc(x: inout Int) {
    inc(&x)
    inc(&x)
}

fn descend(c: inout Chain) {
    match c {
        .Next(inner) => descend(&inner),
        .End => (),
    }
}

fn main() {
    var n = 0
    inc(&n)
    inc(&n)
}
