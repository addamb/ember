// mvs_deep.em — Phase 9 regression: full MVS deep-copy on record
// clone. Before Phase 9, `let y = x` cloned the record header but
// retained x's inner Array — so y.items aliased x.items and
// pushing through one was visible in the other.
// With Phase 9, ember_record_clone deep-clones Array/Dict/sum/
// record fields via a `deep_clone` dispatch; immutable fields
// (strings, closures) still retain-share since sharing is
// invisible there.
//
// Exit = 100*len(x.items) + len(y.items).
//   Aliased  → 202  (both have [10, 99])
//   Deep MVS → 102  (x has [10], y has [10, 99])

type Holder = { items: Array }

fn main() -> Int {
    var inner0: Array = array_new(0)
    array_push(&inner0, 10)
    var x: Holder = Holder(items: inner0)
    var y: Holder = x
    // Push to a local read of y.items; that Array handle still
    // points at y's cloned block — mutation stays in y.
    var ya: Array = y.items
    array_push(&ya, 99)
    array_len(x.items) * 100 + array_len(y.items)
}
