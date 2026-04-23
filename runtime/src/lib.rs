//! Ember runtime — the C-ABI functions compiled Ember code calls
//! into. Compiled to a staticlib that the ember-build driver
//! links into every output executable.
//!
//! Phase-1 starts here. Current surface:
//!   - ember_println_int(i64)       : print an int and newline
//!   - ember_spawn(fn_ptr) → i64    : spawn an OS thread, return task id
//!   - ember_join(i64)              : wait for task to finish
//!
//! Scheduler / actors / nurseries / channels all Phase-1 follow-
//! ups; this is the minimum primitive that demonstrates visible
//! concurrency from compiled Ember code.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::thread::{self, JoinHandle};

#[unsafe(no_mangle)]
pub extern "C" fn ember_println_int(n: i64) {
    println!("{}", n);
}

// ── Phase-1 concurrency ─────────────────────────────────────
//
// Task handles are i64 ids; the runtime keeps a global table
// mapping ids to JoinHandles. `ember_spawn` adds an entry,
// `ember_join` looks it up, removes it, and joins. Simple
// enough for a first demo; a real scheduler would replace this.

fn task_table() -> &'static Mutex<HashMap<i64, JoinHandle<()>>> {
    static T: OnceLock<Mutex<HashMap<i64, JoinHandle<()>>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_task_id() -> i64 {
    static ID: OnceLock<Mutex<i64>> = OnceLock::new();
    let mut guard = ID.get_or_init(|| Mutex::new(0)).lock().unwrap();
    *guard += 1;
    *guard
}

/// Spawn a new OS thread running the given fn. The fn is an
/// `extern "C" fn() -> i64` — compiled Ember nullary fns have
/// that shape. Returns a task id.
#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn(fn_ptr: extern "C" fn() -> i64) -> i64 {
    let id = next_task_id();
    let handle = thread::spawn(move || {
        // Call the spawned fn. Result (an i64 from Ember's point of
        // view, typically Unit-as-0) is discarded; tasks run for
        // side effects.
        let _ = fn_ptr();
    });
    task_table().lock().unwrap().insert(id, handle);
    id
}

/// Wait for the task with the given id to finish.
#[unsafe(no_mangle)]
pub extern "C" fn ember_join(id: i64) -> i64 {
    let handle = task_table().lock().unwrap().remove(&id);
    if let Some(h) = handle {
        let _ = h.join();
    }
    0  // Unit
}
