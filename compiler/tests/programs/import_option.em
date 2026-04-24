// import_option.em — exercises module-qualified variant
// constructors (`mod_option::Opt::Some(42)`) introduced by the
// 3-segment namespacing rule. After Phase 11's module pass
// renamed the imported `Opt` type to `mod_option__Opt`, the
// parser's lowercase::Upper::Upper handler synthesizes a
// Variant referencing that mangled name. Exit should be 42.

import mod_option

fn main() -> Int {
    let x = mod_option::Opt::Some(42)
    mod_option::unwrap_or(x, 0)
}
