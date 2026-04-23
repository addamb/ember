//! Ember runtime — the C-ABI functions compiled Ember code calls
//! into. Compiled to a staticlib that the ember-build driver
//! links into every output executable.
//!
//! Phase-1 surface so far:
//!   - ember_println_int(i64)       : print int + newline
//!   - ember_spawn_0(fn)            : spawn thread running fn()
//!   - ember_spawn_1(fn, arg)       : spawn thread running fn(arg)
//!   - ember_join(id)               : wait for task
//!   - ember_channel_new()          : create channel, return id
//!   - ember_channel_send(id, v)    : send i64 (non-blocking)
//!   - ember_channel_recv(id)       : recv i64 (blocking)
//!   - ember_channel_close(id)      : drop senders; recv returns 0

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

#[unsafe(no_mangle)]
pub extern "C" fn ember_println_int(n: i64) {
    println!("{}", n);
}

// ── Task machinery ─────────────────────────────────────────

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

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_0(fn_ptr: extern "C" fn() -> i64) -> i64 {
    let id = next_task_id();
    let handle = thread::spawn(move || { let _ = fn_ptr(); });
    task_table().lock().unwrap().insert(id, handle);
    id
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_1(
    fn_ptr: extern "C" fn(i64) -> i64,
    arg0: i64,
) -> i64 {
    let id = next_task_id();
    let handle = thread::spawn(move || { let _ = fn_ptr(arg0); });
    task_table().lock().unwrap().insert(id, handle);
    id
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_2(
    fn_ptr: extern "C" fn(i64, i64) -> i64,
    arg0: i64,
    arg1: i64,
) -> i64 {
    let id = next_task_id();
    let handle = thread::spawn(move || { let _ = fn_ptr(arg0, arg1); });
    task_table().lock().unwrap().insert(id, handle);
    id
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_3(
    fn_ptr: extern "C" fn(i64, i64, i64) -> i64,
    arg0: i64,
    arg1: i64,
    arg2: i64,
) -> i64 {
    let id = next_task_id();
    let handle = thread::spawn(move || { let _ = fn_ptr(arg0, arg1, arg2); });
    task_table().lock().unwrap().insert(id, handle);
    id
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_join(id: i64) -> i64 {
    let handle = task_table().lock().unwrap().remove(&id);
    if let Some(h) = handle { let _ = h.join(); }
    0
}

// ── Channels ───────────────────────────────────────────────
//
// Each channel is a (sender, receiver) pair guarded by a Mutex so
// any task holding the channel handle (an i64 id) can send or
// recv. Sender is cloneable so send from multiple threads works
// without contention beyond mpsc's own. Receiver is
// single-consumer; Mutex enforces serialized recv calls.
//
// We store ChanState in an Arc so the chans-table lock can be
// released before blocking in recv — otherwise one blocked recv
// would freeze the whole channel system.

struct ChanState {
    sender: Mutex<Option<Sender<i64>>>,  // None once closed
    receiver: Mutex<Receiver<i64>>,
}

fn chan_table() -> &'static Mutex<HashMap<i64, Arc<ChanState>>> {
    static T: OnceLock<Mutex<HashMap<i64, Arc<ChanState>>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_chan_id() -> i64 {
    static ID: OnceLock<Mutex<i64>> = OnceLock::new();
    let mut guard = ID.get_or_init(|| Mutex::new(0)).lock().unwrap();
    *guard += 1;
    *guard
}

fn get_chan(id: i64) -> Option<Arc<ChanState>> {
    chan_table().lock().unwrap().get(&id).cloned()
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_channel_new() -> i64 {
    let (tx, rx) = mpsc::channel();
    let state = Arc::new(ChanState {
        sender: Mutex::new(Some(tx)),
        receiver: Mutex::new(rx),
    });
    let id = next_chan_id();
    chan_table().lock().unwrap().insert(id, state);
    id
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_channel_send(id: i64, v: i64) -> i64 {
    if let Some(state) = get_chan(id) {
        if let Some(tx) = state.sender.lock().unwrap().as_ref() {
            let _ = tx.send(v);
        }
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_channel_recv(id: i64) -> i64 {
    if let Some(state) = get_chan(id) {
        // Hold only the receiver lock across the blocking recv;
        // the chan-table lock is already released.
        state.receiver.lock().unwrap().recv().unwrap_or(0)
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_channel_close(id: i64) -> i64 {
    if let Some(state) = get_chan(id) {
        // Dropping all senders causes future recvs to return Err.
        *state.sender.lock().unwrap() = None;
    }
    0
}

// ── Nurseries (structured concurrency) ─────────────────────
//
// A nursery is a set of task ids that will be joined together
// when the nursery is closed. Give tasks to nursery_add as you
// spawn them; one call to nursery_join at the end waits for
// every task the nursery owns. This is the explicit form of
// structured concurrency — user code controls the scope; it
// compiles without closures.

fn nursery_table() -> &'static Mutex<HashMap<i64, Vec<i64>>> {
    static T: OnceLock<Mutex<HashMap<i64, Vec<i64>>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_nursery_id() -> i64 {
    static ID: OnceLock<Mutex<i64>> = OnceLock::new();
    let mut g = ID.get_or_init(|| Mutex::new(0)).lock().unwrap();
    *g += 1;
    *g
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_nursery_new() -> i64 {
    let id = next_nursery_id();
    nursery_table().lock().unwrap().insert(id, Vec::new());
    id
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_nursery_add(nid: i64, tid: i64) -> i64 {
    if let Some(list) = nursery_table().lock().unwrap().get_mut(&nid) {
        list.push(tid);
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_nursery_join(nid: i64) -> i64 {
    // Take the task list out of the table, then join each task.
    // Doing the remove + join outside the table lock so other
    // threads can still access the table if they need to.
    let tasks = nursery_table().lock().unwrap().remove(&nid);
    if let Some(list) = tasks {
        for tid in list {
            let handle = task_table().lock().unwrap().remove(&tid);
            if let Some(h) = handle { let _ = h.join(); }
        }
    }
    0
}
