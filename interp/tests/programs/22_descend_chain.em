// 22_descend_chain.em — THE hero test.
//
// The same `descend` that the checker's A-fn-recursive test exercises
// (exercise of Rule 1 + Rule 3 + T-Reborrow composed on a single
// recursive traversal). If this runs, it means the runtime correctly
// handles:
//
//   - Sum construction with a nested-Sum payload (Chain::Next wraps
//     another Chain).
//   - Inout binding for a recursive fn param (c: inout Chain).
//   - Match on an inout scrutinee with inout projection into the
//     variant payload (Rule 1 at runtime).
//   - Reborrow: `&inner` where `inner` is a Bind-pattern binding
//     from the inout-projecting match.
//   - Recursive call threading the reborrow through the nursery of
//     region polymorphism (Rule 3 at runtime).
//
// The body of `descend` is a no-op walk — it doesn't modify the
// chain, it just proves the traversal composes. Returning 7 at the
// end demonstrates we survived.
//
// Expected stdout: 7

type Chain {
    case Next(Chain)
    case End
}

fn descend(c: inout Chain) {
    match c {
        .Next(inner) => descend(&inner),
        .End         => (),
    }
}

fn main() -> Int {
    var c = Chain::Next(Chain::Next(Chain::End))
    descend(&c)
    7
}
