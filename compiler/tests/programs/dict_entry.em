// dict_entry.em — exercise `dict.entry(k)` + `slot.insert(v)`
// in compiled code. The first entry call on an absent key hits
// the Vacant arm and inserts a fresh 1. The second call on the
// same key hits Occupied and bumps the existing value. Across
// five calls on "hit" and three on "miss", "hit" ends at 5 and
// "miss" at 3. Exit = 5 + 3*10 = 35.

fn bump(d: inout Dict<String, Int>, key: String) {
    match d.entry(key) {
        Occupied(v) => { v = *v + 1 }
        Vacant(slot) => { slot.insert(1) }
    }
}

fn main() -> Int {
    var counts: Dict<String, Int> = {}
    bump(&counts, "hit")
    bump(&counts, "hit")
    bump(&counts, "hit")
    bump(&counts, "hit")
    bump(&counts, "hit")
    bump(&counts, "miss")
    bump(&counts, "miss")
    bump(&counts, "miss")

    dict_get(counts, "hit") + dict_get(counts, "miss") * 10
}
