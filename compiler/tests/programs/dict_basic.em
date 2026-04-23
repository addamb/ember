// dict_basic.em — compiled Dict<String, Int> smoke test.
//
// Creates an empty dict, inserts three entries, reads them back
// individually, and checks that a missing key reports absent.
// Expected stdout: 7, 100, 42, then 0 (the "absent" sentinel).
// Exit code sums the hits: 7 + 100 + 42 = 149.

fn main() -> Int {
    var counts: Dict<String, Int> = {}
    dict_insert(&counts, "alpha", 7)
    dict_insert(&counts, "beta", 100)
    dict_insert(&counts, "gamma", 42)

    let a = dict_get(counts, "alpha")
    let b = dict_get(counts, "beta")
    let c = dict_get(counts, "gamma")
    let missing = dict_get(counts, "delta")
    println_int(a)
    println_int(b)
    println_int(c)
    println_int(missing)
    a + b + c
}
