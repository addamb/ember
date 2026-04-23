//! Ember runtime — the C-ABI functions compiled Ember code calls
//! into. Compiled to a staticlib that the ember-build driver
//! links into every output executable.
//!
//! Phase-1 scope (per stage0/codegen_strategy.md) is substantial
//! — scheduler, actor mailboxes, nurseries, channels, collection
//! types. This is the starting scaffold: stdio helpers that let
//! compiled programs produce visible output. Actors / nurseries /
//! channels arrive when there's a language surface that reaches
//! for them in native-compiled programs.

#[unsafe(no_mangle)]
pub extern "C" fn ember_println_int(n: i64) {
    println!("{}", n);
}
