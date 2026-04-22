// 21_variant_match.em — sum type construction + match.
//
// Exercises Variant constructor at runtime, pattern matching on
// Sum values with Bind sub-patterns, fn-call with value args.
//
// Expected stdout: 2

type Result {
    case Ok(Int)
    case Err(Int)
}

fn to_int(r: Result) -> Int {
    match r {
        .Ok(n)  => n,
        .Err(n) => 0 - n,
    }
}

fn main() -> Int {
    to_int(Result::Ok(5)) + to_int(Result::Err(3))
}
