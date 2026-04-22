// 40_dict_entry_occupied.em — Entry::Occupied / Vacant path.
//
// Empty dict. First lookup is Vacant → insert via slot. Second
// lookup of the same key is Occupied. Each arm returns a sentinel
// Int so we can verify the sequence without needing to deref the
// inout binding (the language as currently implemented doesn't
// expose a "value-out-of-inout" read).
//
// Expected stdout:
//   first: vacant
//   second: occupied

fn main() {
    var d: Dict<String, Int> = {}
    let d_ref = &d

    let first = match d_ref.entry("k") {
        .Occupied(_) => "occupied",
        .Vacant(s) => {
            s.insert(42)
            "vacant"
        },
    }
    println("first: " + first)

    let second = match d_ref.entry("k") {
        .Occupied(_) => "occupied",
        .Vacant(_) => "vacant",
    }
    println("second: " + second)
}
