// 40_dict_entry_occupied.em — Entry::Occupied / Vacant path.
//
// Empty dict with explicit annotation. First lookup of key "k" is
// Vacant, we insert 42. Second lookup of "k" is Occupied. Each arm
// returns a sentinel string so we can verify the sequence. We don't
// read the integer out of `Occupied(v)` because the language has
// no deref-inout syntax yet — v : inout Int can be reborrowed and
// passed along, but not collapsed back to a plain Int in source.
//
// The annotation `var d: Dict<String, Int> = {}` is now honored by
// the checker (previously the `{}` literal degraded `d` to
// `Dict<Never, Never>`). The difference is invisible here because
// of the deref limitation above, but it makes error messages
// precise and rejects nonsense annotations like `let x: String = 5`.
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
