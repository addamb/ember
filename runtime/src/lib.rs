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
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

/// Reinterpret an `i64` block address as an atomic refcount at the
/// block's first 8 bytes. Used by the retain/release primitives so
/// refcount changes are safe when a resource is shared between a
/// parent fn and a spawned-thread closure.
#[inline]
unsafe fn rc_atomic(block: i64) -> &'static AtomicI64 {
    unsafe { &*(block as *const AtomicI64) }
}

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

/// Spawn a closure on a fresh OS thread. `fat` is the closure's
/// fat-pointer address; the spawned thread loads fn_ptr + env_ptr
/// from the first two words and calls `fn_ptr(env_ptr, args...)`.
/// The closure is retained before the thread is spawned (so its
/// env stays alive independent of the parent's scope) and released
/// when the thread finishes. Ref-counted resources use atomic ops
/// so the parent can continue to retain/release concurrently.
#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_closure_0(fat: i64) -> i64 {
    if fat == 0 { return 0; }
    ember_closure_retain(fat);
    let id = next_task_id();
    let handle = thread::spawn(move || {
        unsafe {
            let fn_ptr  = *(fat as *const i64);
            let env_ptr = *((fat + 8) as *const i64);
            let f: extern "C" fn(i64) -> i64 =
                std::mem::transmute::<i64, extern "C" fn(i64) -> i64>(fn_ptr);
            let _ = f(env_ptr);
        }
        ember_closure_release(fat);
    });
    task_table().lock().unwrap().insert(id, handle);
    id
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_closure_1(fat: i64, a0: i64) -> i64 {
    if fat == 0 { return 0; }
    ember_closure_retain(fat);
    let id = next_task_id();
    let handle = thread::spawn(move || {
        unsafe {
            let fn_ptr  = *(fat as *const i64);
            let env_ptr = *((fat + 8) as *const i64);
            let f: extern "C" fn(i64, i64) -> i64 =
                std::mem::transmute::<i64, extern "C" fn(i64, i64) -> i64>(fn_ptr);
            let _ = f(env_ptr, a0);
        }
        ember_closure_release(fat);
    });
    task_table().lock().unwrap().insert(id, handle);
    id
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_closure_2(fat: i64, a0: i64, a1: i64) -> i64 {
    if fat == 0 { return 0; }
    ember_closure_retain(fat);
    let id = next_task_id();
    let handle = thread::spawn(move || {
        unsafe {
            let fn_ptr  = *(fat as *const i64);
            let env_ptr = *((fat + 8) as *const i64);
            let f: extern "C" fn(i64, i64, i64) -> i64 =
                std::mem::transmute::<i64, extern "C" fn(i64, i64, i64) -> i64>(fn_ptr);
            let _ = f(env_ptr, a0, a1);
        }
        ember_closure_release(fat);
    });
    task_table().lock().unwrap().insert(id, handle);
    id
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_closure_3(fat: i64, a0: i64, a1: i64, a2: i64) -> i64 {
    if fat == 0 { return 0; }
    ember_closure_retain(fat);
    let id = next_task_id();
    let handle = thread::spawn(move || {
        unsafe {
            let fn_ptr  = *(fat as *const i64);
            let env_ptr = *((fat + 8) as *const i64);
            let f: extern "C" fn(i64, i64, i64, i64) -> i64 =
                std::mem::transmute::<i64, extern "C" fn(i64, i64, i64, i64) -> i64>(fn_ptr);
            let _ = f(env_ptr, a0, a1, a2);
        }
        ember_closure_release(fat);
    });
    task_table().lock().unwrap().insert(id, handle);
    id
}

/// Atomic fetch-and-add through an `inout Int` pointer. Source-
/// level form: `atomic_add(&counter, delta)`. Used when a `var`
/// is ref-captured by multiple spawned closures and needs
/// race-free increment. Returns the value AFTER the add.
#[unsafe(no_mangle)]
pub extern "C" fn ember_atomic_add_i64(ptr: i64, delta: i64) -> i64 {
    if ptr == 0 { return 0; }
    unsafe {
        let atomic = &*(ptr as *const AtomicI64);
        atomic.fetch_add(delta, Ordering::SeqCst) + delta
    }
}

// ── Refcounted dicts ───────────────────────────────────────
//
// Compiler-visible value is a pointer to a `DictBlock`. Keys are
// either Int (i64 interpreted as a plain integer) or Str (i64
// interpreted as a pointer to an Ember string block). The flavor
// is fixed at creation time and stored in the block so get/set
// don't need the caller to supply it.
//
// Values are stored as plain `i64` — if a value is itself a
// refcounted resource (string, closure), the dict currently
// leaks it on release. Tracking value types would need per-dict
// metadata; out of scope for v1.

#[derive(Clone, Hash, Eq, PartialEq)]
enum DictKey {
    Int(i64),
    Str(Vec<u8>),
}

#[repr(C)]
struct DictBlock {
    refcount: AtomicI64,
    key_is_str: i64,
    /// Resource code for each stored value — same encoding as
    /// closure bitmap slots (0=value, 1=box, 2=closure, 3=str,
    /// 4=dict). Used to retain on insert and release on
    /// overwrite/drop.
    value_kind: i64,
    map: std::sync::Mutex<HashMap<DictKey, i64>>,
}

unsafe fn retain_resource(val: i64, kind: i64) {
    if val == 0 { return; }
    match kind {
        1 => { ember_box_retain(val); }
        2 => { ember_closure_retain(val); }
        3 => { ember_str_retain(val); }
        4 => { ember_dict_retain(val); }
        _ => {}
    }
}

unsafe fn release_resource(val: i64, kind: i64) {
    if val == 0 { return; }
    match kind {
        1 => { ember_box_release(val); }
        2 => { ember_closure_release(val); }
        3 => { ember_str_release(val); }
        4 => { ember_dict_release(val); }
        _ => {}
    }
}

fn key_from_raw(k: i64, key_is_str: bool) -> DictKey {
    if key_is_str {
        if k == 0 {
            return DictKey::Str(Vec::new());
        }
        unsafe {
            let len = *((k - 8) as *const i64) as usize;
            let slice = std::slice::from_raw_parts(k as *const u8, len);
            DictKey::Str(slice.to_vec())
        }
    } else {
        DictKey::Int(k)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_dict_new(key_is_str: i64, value_kind: i64) -> i64 {
    let b = Box::new(DictBlock {
        refcount: AtomicI64::new(1),
        key_is_str,
        value_kind,
        map: std::sync::Mutex::new(HashMap::new()),
    });
    Box::into_raw(b) as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_dict_retain(d: i64) -> i64 {
    if d == 0 { return 0; }
    unsafe {
        let b = &*(d as *const DictBlock);
        b.refcount.fetch_add(1, Ordering::Relaxed);
    }
    d
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_dict_release(d: i64) -> i64 {
    if d == 0 { return 0; }
    unsafe {
        let b = &*(d as *const DictBlock);
        let old = b.refcount.fetch_sub(1, Ordering::AcqRel);
        if old > 1 { return 0; }
        // Release each stored value (if a resource kind) and free
        // the per-value box indirection before freeing the block.
        let value_kind = b.value_kind;
        let guard = b.map.lock().unwrap();
        for (_, box_ptr) in guard.iter() {
            let v = free_value_box(*box_ptr);
            if value_kind != 0 {
                release_resource(v, value_kind);
            }
        }
        drop(guard);
        let _ = Box::from_raw(d as *mut DictBlock);
    }
    0
}

// Map stores box pointers (stable heap locations for values) so
// `dict.entry(k)`'s Occupied arm can hand back a pointer that
// survives rehashes. The user's i64 value lives inside the box.
fn alloc_value_box(v: i64) -> i64 {
    Box::into_raw(Box::new(v)) as i64
}

fn free_value_box(ptr: i64) -> i64 {
    if ptr == 0 { return 0; }
    unsafe {
        let v = *(ptr as *mut i64);
        let _ = Box::from_raw(ptr as *mut i64);
        v
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_dict_insert(slot_addr: i64, k: i64, v: i64) -> i64 {
    if slot_addr == 0 { return 0; }
    let d = unsafe { *(slot_addr as *const i64) };
    if d == 0 { return 0; }
    unsafe {
        let b = &*(d as *const DictBlock);
        let key = key_from_raw(k, b.key_is_str != 0);
        if b.value_kind != 0 {
            retain_resource(v, b.value_kind);
        }
        let box_ptr = alloc_value_box(v);
        let mut guard = b.map.lock().unwrap();
        let prior = guard.insert(key, box_ptr);
        drop(guard);
        if let Some(old_box) = prior {
            let old_v = free_value_box(old_box);
            release_resource(old_v, b.value_kind);
        }
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_dict_get(d: i64, k: i64) -> i64 {
    if d == 0 { return 0; }
    unsafe {
        let b = &*(d as *const DictBlock);
        let key = key_from_raw(k, b.key_is_str != 0);
        let guard = b.map.lock().unwrap();
        match guard.get(&key) {
            Some(box_ptr) => *(*box_ptr as *const i64),
            None => 0,
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_dict_has(d: i64, k: i64) -> i64 {
    if d == 0 { return 0; }
    unsafe {
        let b = &*(d as *const DictBlock);
        let key = key_from_raw(k, b.key_is_str != 0);
        let guard = b.map.lock().unwrap();
        if guard.contains_key(&key) { 1 } else { 0 }
    }
}

// Slot handle: allocated by `ember_dict_entry_fill` when the key
// is absent; consumed by `ember_slot_insert`. Stores what's
// needed to write a fresh value under the original key.
#[repr(C)]
struct SlotHandle {
    dict_ptr: i64,
    key: Box<DictKey>,
}

/// `dict.entry(k)` — fills a 16-byte Entry sum at `out`:
///   Occupied → [0, box_ptr]  (box_ptr is the stable value address)
///   Vacant   → [1, slot_ptr] (slot_ptr is a SlotHandle)
/// Caller allocates `out` as a stack slot; runtime writes into it.
#[unsafe(no_mangle)]
pub extern "C" fn ember_dict_entry_fill(
    slot_addr: i64, k: i64, out: i64,
) -> i64 {
    if slot_addr == 0 || out == 0 { return 0; }
    let d = unsafe { *(slot_addr as *const i64) };
    if d == 0 { return 0; }
    unsafe {
        let b = &*(d as *const DictBlock);
        let key = key_from_raw(k, b.key_is_str != 0);
        let guard = b.map.lock().unwrap();
        match guard.get(&key) {
            Some(&box_ptr) => {
                *(out as *mut i64)          = 0;          // tag: Occupied
                *((out + 8) as *mut i64)    = box_ptr;    // payload: value box
            }
            None => {
                drop(guard);
                let slot = Box::new(SlotHandle {
                    dict_ptr: d,
                    key: Box::new(key),
                });
                let slot_ptr = Box::into_raw(slot) as i64;
                *(out as *mut i64)       = 1;            // tag: Vacant
                *((out + 8) as *mut i64) = slot_ptr;     // payload: slot
            }
        }
    }
    0
}

/// Consume a slot: write `v` into the dict under the slot's
/// remembered key, free the slot handle, return a pointer to the
/// freshly allocated value box (inout T for the caller).
#[unsafe(no_mangle)]
pub extern "C" fn ember_slot_insert(slot_ptr: i64, v: i64) -> i64 {
    if slot_ptr == 0 { return 0; }
    unsafe {
        let slot = Box::from_raw(slot_ptr as *mut SlotHandle);
        let b = &*(slot.dict_ptr as *const DictBlock);
        if b.value_kind != 0 {
            retain_resource(v, b.value_kind);
        }
        let box_ptr = alloc_value_box(v);
        let mut guard = b.map.lock().unwrap();
        let key_clone = (*slot.key).clone();
        let prior = guard.insert(key_clone, box_ptr);
        drop(guard);
        if let Some(old_box) = prior {
            let old_v = free_value_box(old_box);
            release_resource(old_v, b.value_kind);
        }
        box_ptr
    }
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

// ── Closure and var-box heap blocks ────────────────────────
//
// Both closures and var-boxes are ref-counted so blocks can be
// reclaimed when the last reference goes out of scope. The compiler
// emits retain/release calls at binding sites and fn boundaries.
//
// ## Closure block layout (total size = 40 + n_slots * 8)
//
//   offset   field         notes
//   ──────   ───────────   ──────────────────────────────────
//       0    refcount      i64; starts at 1 from MakeClosure
//       8    slot_count    i64; number of env slots (≤ 16)
//      16    bitmap        i64; 4 bits per slot:
//                            0 = plain value
//                            1 = var-box  (ember_box_release)
//                            2 = closure  (ember_closure_release)
//                            3 = string   (ember_str_release)
//                            4 = dict     (ember_dict_release)
//      24    fn_ptr        code address of the lifted fn
//      32    env_ptr       block + 40 if n_slots > 0, else 0
//      40..  slots         n_slots × i64 captured values
//
// The fat-pointer the compiler hands around is `block + 24`, so
// `load(fat, 0)` yields fn_ptr and `load(fat, 8)` yields env_ptr —
// call_indirect with env-first sees those at the expected offsets.
//
// ## Var-box layout (total size = 16)
//
//   offset   field       notes
//   ──────   ─────────   ─────────────────────────────────────
//       0    refcount    i64; starts at 1 from __var_box_new
//       8    value       i64; what source-level reads/writes go to
//
// Pointer the compiler hands around is `block + 8` — a plain i64
// address that existing `Deref` / Assign-through-Reg lowering can
// load/store through as if it were a stack slot address.

const CLOSURE_HEADER_SIZE: usize = 40;
const BOX_HEADER_SIZE:     usize = 8;

/// Raw allocator retained for any non-ref-counted uses. New code
/// goes through `ember_closure_new` / `ember_var_box_new`.
#[unsafe(no_mangle)]
pub extern "C" fn ember_closure_alloc(size: i64) -> i64 {
    if size <= 0 { return 0; }
    let v = vec![0u8; size as usize];
    let boxed = v.into_boxed_slice();
    Box::into_raw(boxed) as *mut u8 as i64
}

/// Allocate a refcounted closure block. `n_slots` is the env slot
/// count; `bitmap` flags each slot's resource kind (00/01/10 per slot).
/// Returns the fat-pointer address. Caller fills fn_ptr + env_ptr +
/// slots via store instructions at the documented offsets.
#[unsafe(no_mangle)]
pub extern "C" fn ember_closure_new(n_slots: i64, bitmap: i64) -> i64 {
    let n = n_slots.max(0) as usize;
    let size = CLOSURE_HEADER_SIZE + n * 8;
    let v = vec![0u8; size];
    let boxed = v.into_boxed_slice();
    let block = Box::into_raw(boxed) as *mut u8 as i64;
    unsafe {
        *(block as *mut i64)         = 1;         // refcount
        *((block + 8)  as *mut i64)  = n as i64;  // slot_count
        *((block + 16) as *mut i64)  = bitmap;    // resource bitmap
    }
    block + 24
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_closure_retain(fat: i64) -> i64 {
    if fat == 0 { return 0; }
    let block = fat - 24;
    unsafe { rc_atomic(block).fetch_add(1, Ordering::Relaxed); }
    fat
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_closure_release(fat: i64) -> i64 {
    if fat == 0 { return 0; }
    let block = fat - 24;
    unsafe {
        let old = rc_atomic(block).fetch_sub(1, Ordering::AcqRel);
        if old > 1 { return 0; }
        // old == 1 → this was the last ref.

        let slot_count = *((block + 8)  as *mut i64) as usize;
        let bitmap     = *((block + 16) as *mut i64) as u64;
        let env_ptr    = *((block + 32) as *mut i64);

        if env_ptr != 0 {
            for i in 0..slot_count {
                let code = (bitmap >> (i * 4)) & 0b1111;
                if code == 0 { continue; }
                let slot_val = *((env_ptr + (i as i64) * 8) as *mut i64);
                if slot_val == 0 { continue; }
                match code {
                    1 => { ember_box_release(slot_val); }
                    2 => { ember_closure_release(slot_val); }
                    3 => { ember_str_release(slot_val); }
                    4 => { ember_dict_release(slot_val); }
                    _ => {}
                }
            }
        }

        let size = CLOSURE_HEADER_SIZE + slot_count * 8;
        let _ = Box::from_raw(std::slice::from_raw_parts_mut(
            block as *mut u8, size));
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_var_box_new(init: i64) -> i64 {
    let size = BOX_HEADER_SIZE + 8;
    let v = vec![0u8; size];
    let boxed = v.into_boxed_slice();
    let block = Box::into_raw(boxed) as *mut u8 as i64;
    unsafe {
        *(block as *mut i64)        = 1;     // refcount
        *((block + 8) as *mut i64)  = init;  // value
    }
    block + 8
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_box_retain(box_ptr: i64) -> i64 {
    if box_ptr == 0 { return 0; }
    let block = box_ptr - 8;
    unsafe { rc_atomic(block).fetch_add(1, Ordering::Relaxed); }
    box_ptr
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_box_release(box_ptr: i64) -> i64 {
    if box_ptr == 0 { return 0; }
    let block = box_ptr - 8;
    unsafe {
        let old = rc_atomic(block).fetch_sub(1, Ordering::AcqRel);
        if old > 1 { return 0; }
        let _ = Box::from_raw(std::slice::from_raw_parts_mut(
            block as *mut u8, BOX_HEADER_SIZE + 8));
    }
    0
}

// ── Refcounted strings ─────────────────────────────────────
//
// Block layout: `[rc: i64][len: i64][bytes...]`. User-visible
// pointer is `block + 16`, which points at the first byte of
// the data — the natural form for passing to stdout/stderr
// or other C-ABI consumers. Length is at `ptr - 8`; refcount
// is at `ptr - 16`.
//
// Every `"literal"` in source produces a fresh rc=1 block at
// evaluation time. The compiler emits a static data symbol
// for the bytes and calls `ember_str_new(ptr, len)` to copy
// into a new heap allocation. (Interning would be an easy
// optimization; skipped for v1.)
const STR_HEADER_SIZE: usize = 16;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ember_str_new(bytes: *const u8, len: i64) -> i64 {
    let n = if len < 0 { 0 } else { len as usize };
    let size = STR_HEADER_SIZE + n;
    let v = vec![0u8; size];
    let boxed = v.into_boxed_slice();
    let block = Box::into_raw(boxed) as *mut u8 as i64;
    unsafe {
        *(block as *mut i64)        = 1;         // refcount
        *((block + 8) as *mut i64)  = n as i64;  // length
        if n > 0 && !bytes.is_null() {
            std::ptr::copy_nonoverlapping(
                bytes,
                (block as *mut u8).add(STR_HEADER_SIZE),
                n,
            );
        }
    }
    block + 16
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_retain(s: i64) -> i64 {
    if s == 0 { return 0; }
    let block = s - 16;
    unsafe { rc_atomic(block).fetch_add(1, Ordering::Relaxed); }
    s
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_release(s: i64) -> i64 {
    if s == 0 { return 0; }
    let block = s - 16;
    unsafe {
        let old = rc_atomic(block).fetch_sub(1, Ordering::AcqRel);
        if old > 1 { return 0; }
        let len = *((block + 8) as *mut i64) as usize;
        let size = STR_HEADER_SIZE + len;
        let _ = Box::from_raw(std::slice::from_raw_parts_mut(
            block as *mut u8, size));
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_concat(a: i64, b: i64) -> i64 {
    if a == 0 && b == 0 { return 0; }
    unsafe {
        let len_a = if a == 0 { 0 } else { *((a - 8) as *mut i64) as usize };
        let len_b = if b == 0 { 0 } else { *((b - 8) as *mut i64) as usize };
        let total = len_a + len_b;
        let size = STR_HEADER_SIZE + total;
        let v = vec![0u8; size];
        let boxed = v.into_boxed_slice();
        let block = Box::into_raw(boxed) as *mut u8 as i64;
        *(block as *mut i64)        = 1;
        *((block + 8) as *mut i64)  = total as i64;
        if len_a > 0 {
            std::ptr::copy_nonoverlapping(
                a as *const u8,
                (block as *mut u8).add(STR_HEADER_SIZE),
                len_a,
            );
        }
        if len_b > 0 {
            std::ptr::copy_nonoverlapping(
                b as *const u8,
                (block as *mut u8).add(STR_HEADER_SIZE + len_a),
                len_b,
            );
        }
        block + 16
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_eq(a: i64, b: i64) -> i64 {
    if a == b { return 1; }
    if a == 0 || b == 0 { return 0; }
    unsafe {
        let len_a = *((a - 8) as *mut i64) as usize;
        let len_b = *((b - 8) as *mut i64) as usize;
        if len_a != len_b { return 0; }
        let bytes_a = std::slice::from_raw_parts(a as *const u8, len_a);
        let bytes_b = std::slice::from_raw_parts(b as *const u8, len_b);
        if bytes_a == bytes_b { 1 } else { 0 }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_println_str(s: i64) -> i64 {
    if s == 0 {
        println!();
        return 0;
    }
    unsafe {
        let len = *((s - 8) as *mut i64) as usize;
        let bytes = std::slice::from_raw_parts(s as *const u8, len);
        // Invalid UTF-8 falls back to lossy printing — better than
        // panicking mid-program.
        match std::str::from_utf8(bytes) {
            Ok(st) => println!("{}", st),
            Err(_) => println!("{}", String::from_utf8_lossy(bytes)),
        }
    }
    0
}
