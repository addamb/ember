// mvs_dict.em — Phase 12 regression: records with Dict fields
// deep-clone when copied. Inserts a key into y's dict and checks
// that x's dict is unchanged.
//
// Aliased (before Phase 12): dict_has(x, "beta") == true  → exit 11.
// Cloned  (Phase 12):        dict_has(x, "beta") == false → exit 1.

type Bag = { counts: Dict<String, Int> }

fn main() -> Int {
    var d0: Dict<String, Int> = {}
    dict_insert(&d0, "alpha", 7)
    var x: Bag = Bag(counts: d0)
    var y: Bag = x
    // Mutate y's dict via an inout projection through a local.
    var dy: Dict<String, Int> = y.counts
    dict_insert(&dy, "beta", 13)
    let x_has_beta = dict_has(x.counts, "beta")
    let y_has_beta = dict_has(dy, "beta")
    // Encode the two booleans as Int so exit code is informative.
    // Want: x_has=false(0), y_has=true(1) → 0*10 + 1 = 1.
    let xv: Int = if x_has_beta { 1 } else { 0 }
    let yv: Int = if y_has_beta { 1 } else { 0 }
    xv * 10 + yv
}
