// mod_option.em — a tiny Option module imported by
// import_option.em. Demonstrates 3-segment cross-module variant
// access via Phase 11's namespace pass + the new parser rule.

type Opt {
    case Some(Int)
    case None
}

fn unwrap_or(o: Opt, fallback: Int) -> Int {
    match o {
        .Some(n) => n,
        .None    => fallback,
    }
}
