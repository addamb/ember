// bad_undefined.em
//
// Regression: the checker used to silently accept references to unknown
// identifiers (e.g. stdlib module names) by falling them back to `Never`.
// With the fallback closed, both a bare `unknown_module` reference and a
// call to a non-existent fn must be rejected as `undefined`.
//
// Expected outcome: type-check rejected (undefined).

fn main() -> () {
    let x = unknown_module
    let y = totally_missing_fn(1, 2)
    ()
}
