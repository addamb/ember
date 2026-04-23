// option_unwrap.em — sum-type construction + match pattern.
// Exit code should be 42 (Some(42) unwraps to 42).

type Opt {
    case None
    case Some(Int)
}

fn unwrap_or(o: Opt, default: Int) -> Int {
    match o {
        .None    => default,
        .Some(n) => n,
    }
}

fn main() -> Int {
    unwrap_or(Opt::Some(42), 0)
}
