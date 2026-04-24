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

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

// ── Thread-local block allocator ───────────────────────────
//
// Every rc block (sum, record, closure, box, heap str) used to go
// through `vec![0u8; size]` + `Box::into_raw` on alloc and
// `Box::from_raw` on free — a full `malloc`/`free` round-trip each
// time. For programs that cycle through many short-lived blocks
// in a tight loop (exactly the shape this language encourages),
// the allocator becomes the hot path.
//
// The pool is a tiny bucketed freelist indexed by `size / 8`
// (8-byte quantization), covering blocks up to `MAX_BUCKET * 8`
// bytes. Releases push onto the current thread's bucket; allocs
// pop from the same. Thread-local so no synchronization is
// needed. If a block was allocated on thread A and freed on
// thread B, it ends up on B's freelist — correct, just non-
// optimal locality. Blocks outside the bucketed range fall
// through to the system allocator unchanged.
//
// Caps prevent unbounded bloat: a bucket holds at most
// `MAX_PER_BUCKET` entries; overflow falls through to free.

const ALLOC_BUCKETS:    usize = 16;   // up to 128 bytes
const ALLOC_MAX_KEEP:   usize = 1024; // per-bucket cap

// Every block starts with an AtomicI64 refcount at offset 0, so the
// block pointer must be 8-byte aligned. The previous `Vec<u8>`-based
// path returned u8-aligned pointers, which rustc 1.91.1's
// debug-mode UB check catches on the first rc load. Switching to
// `std::alloc::alloc_zeroed` with an explicit Layout makes the
// alignment guarantee real.
const BLOCK_ALIGN: usize = 8;

thread_local! {
    static FREELISTS: RefCell<Vec<Vec<*mut u8>>> =
        RefCell::new((0..ALLOC_BUCKETS).map(|_| Vec::new()).collect());
}

#[inline]
fn bucket_of(size: usize) -> Option<usize> {
    let b = (size + 7) / 8;
    if b < ALLOC_BUCKETS && size > 0 { Some(b) } else { None }
}

#[inline]
fn layout_for(size: usize) -> std::alloc::Layout {
    // SAFETY: BLOCK_ALIGN is a non-zero power of two; caller guards size > 0.
    unsafe { std::alloc::Layout::from_size_align_unchecked(size, BLOCK_ALIGN) }
}

/// Allocate a zeroed block of `size` bytes. Pulls from the
/// thread-local freelist first; falls back to the system
/// allocator. Pointer is owned by the caller; free with
/// `free_block(p, size)` when done. Blocks are 8-byte aligned so
/// the leading AtomicI64 refcount can be read without UB.
fn alloc_block(size: usize) -> *mut u8 {
    if size == 0 {
        return std::ptr::NonNull::<u8>::dangling().as_ptr();
    }
    if let Some(b) = bucket_of(size) {
        let reused = FREELISTS.with(|lists| lists.borrow_mut()[b].pop());
        if let Some(p) = reused {
            unsafe { std::ptr::write_bytes(p, 0, size); }
            return p;
        }
    }
    // SAFETY: size > 0 (guarded above); layout alignment is valid.
    unsafe { std::alloc::alloc_zeroed(layout_for(size)) }
}

/// Return a block to the thread-local freelist if it fits a
/// bucket and the bucket isn't full; otherwise hand back to the
/// system allocator. `size` must match what was passed to
/// `alloc_block`.
fn free_block(p: *mut u8, size: usize) {
    if p.is_null() || size == 0 { return; }
    if let Some(b) = bucket_of(size) {
        let kept = FREELISTS.with(|lists| {
            let mut lists = lists.borrow_mut();
            if lists[b].len() < ALLOC_MAX_KEEP {
                lists[b].push(p);
                true
            } else {
                false
            }
        });
        if kept { return; }
    }
    // SAFETY: `p` came from `alloc_block` (or a bucket that originated
    // from it) with this exact size; layout matches the original alloc.
    unsafe { std::alloc::dealloc(p, layout_for(size)); }
}

/// Reinterpret an `i64` block address as an atomic refcount at the
/// block's first 8 bytes. Used by the retain/release primitives so
/// refcount changes are safe when a resource is shared between a
/// parent fn and a spawned-thread closure.
#[inline]
unsafe fn rc_atomic(block: i64) -> &'static AtomicI64 {
    unsafe { &*(block as *const AtomicI64) }
}

/// Biased-refcount gate. `false` until the first `ember_spawn_*`
/// fires; flips to `true` and stays there for the lifetime of the
/// program. Retain/release check this flag: when `false`, a plain
/// load+add on the rc word is enough (single-threaded ownership);
/// when `true`, we fall back to atomic fetch_add/fetch_sub.
///
/// Why this is safe: the gate flips inside `submit` before the job
/// is handed to a worker via mpsc, and mpsc::send→recv establishes
/// a happens-before edge — so any non-atomic rc write the parent
/// did before spawn is visible to the child when it later touches
/// the object atomically. Every retain/release from any thread
/// after the first spawn sees `GLOBAL_MT == true` and goes atomic.
static GLOBAL_MT: AtomicBool = AtomicBool::new(false);

#[inline(always)]
unsafe fn rc_inc(block: i64) {
    if GLOBAL_MT.load(Ordering::Relaxed) {
        unsafe { rc_atomic(block).fetch_add(1, Ordering::Relaxed); }
    } else {
        unsafe {
            let p = block as *mut i64;
            *p = (*p).wrapping_add(1);
        }
    }
}

/// Non-atomic fast-path decrement returns the OLD value (same
/// convention as `AtomicI64::fetch_sub`) so callers' `if old > 1`
/// logic stays unchanged.
#[inline(always)]
unsafe fn rc_dec(block: i64) -> i64 {
    if GLOBAL_MT.load(Ordering::Relaxed) {
        unsafe { rc_atomic(block).fetch_sub(1, Ordering::AcqRel) }
    } else {
        unsafe {
            let p = block as *mut i64;
            let old = *p;
            *p = old.wrapping_sub(1);
            old
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_println_int(n: i64) {
    println!("{}", n);
}

// ── Task machinery ─────────────────────────────────────────
//
// Spawn routes every task through a fixed-size worker pool so a
// program that spawns N tasks doesn't pay N OS-thread creations.
// Pool size defaults to `available_parallelism()` (capped at a
// sensible min/max) and is resolved lazily on first spawn.
//
// A task is `Box<dyn FnOnce()>`; workers loop reading jobs off a
// shared mpsc. Completion is signaled per-task via a `TaskDone`
// (Mutex<bool> + Condvar) stored in the task table. `ember_join`
// looks up the TaskDone and waits; the worker sets `done=true`
// and notifies on the way out. This preserves the prior
// thread-per-spawn join semantics at the source level.

type Job = Box<dyn FnOnce() + Send + 'static>;

struct TaskDone {
    done: Mutex<bool>,
    cv:   Condvar,
}

impl TaskDone {
    fn new() -> Arc<Self> {
        Arc::new(TaskDone {
            done: Mutex::new(false),
            cv:   Condvar::new(),
        })
    }
    fn signal(&self) {
        let mut g = self.done.lock().unwrap();
        *g = true;
        self.cv.notify_all();
    }
    fn wait(&self) {
        let mut g = self.done.lock().unwrap();
        while !*g {
            g = self.cv.wait(g).unwrap();
        }
    }
}

fn pool_tx() -> &'static Sender<Job> {
    static POOL: OnceLock<Sender<Job>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let n = thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(4)
            .clamp(2, 64);
        for _ in 0..n {
            let rx = Arc::clone(&rx);
            thread::spawn(move || loop {
                let job = {
                    let guard = match rx.lock() {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                    guard.recv()
                };
                match job {
                    Ok(j)  => j(),
                    Err(_) => return,
                }
            });
        }
        tx
    })
}

fn task_table() -> &'static Mutex<HashMap<i64, Arc<TaskDone>>> {
    static T: OnceLock<Mutex<HashMap<i64, Arc<TaskDone>>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_task_id() -> i64 {
    static ID: AtomicI64 = AtomicI64::new(0);
    ID.fetch_add(1, Ordering::Relaxed) + 1
}

/// Submit `job` to the pool and register its completion handle.
/// Returns the task id. Insert into the table BEFORE submitting so
/// a fast worker cannot signal-and-discard before `ember_join`
/// looks up the id.
fn submit(job: impl FnOnce() + Send + 'static) -> i64 {
    // Once we spawn, rc ops must be atomic forever. The mpsc
    // send/recv below establishes happens-before for anything the
    // parent did before this point — non-atomic writes the parent
    // made earlier are visible to the child.
    GLOBAL_MT.store(true, Ordering::Relaxed);
    let id   = next_task_id();
    let done = TaskDone::new();
    task_table().lock().unwrap().insert(id, Arc::clone(&done));
    let wrapped: Job = Box::new(move || {
        job();
        done.signal();
    });
    // If send fails the pool workers are gone — fall back to an OS
    // thread so the program still makes progress rather than
    // deadlocking on join.
    if pool_tx().send(wrapped).is_err() {
        let done2 = task_table().lock().unwrap().get(&id).cloned();
        thread::spawn(move || {
            if let Some(d) = done2 { d.signal(); }
        });
    }
    id
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_0(fn_ptr: extern "C" fn() -> i64) -> i64 {
    submit(move || { let _ = fn_ptr(); })
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_1(
    fn_ptr: extern "C" fn(i64) -> i64,
    arg0: i64,
) -> i64 {
    submit(move || { let _ = fn_ptr(arg0); })
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_2(
    fn_ptr: extern "C" fn(i64, i64) -> i64,
    arg0: i64,
    arg1: i64,
) -> i64 {
    submit(move || { let _ = fn_ptr(arg0, arg1); })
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
    submit(move || {
        unsafe {
            let fn_ptr  = *(fat as *const i64);
            let env_ptr = *((fat + 8) as *const i64);
            let f: extern "C" fn(i64) -> i64 =
                std::mem::transmute::<i64, extern "C" fn(i64) -> i64>(fn_ptr);
            let _ = f(env_ptr);
        }
        ember_closure_release(fat);
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_closure_1(fat: i64, a0: i64) -> i64 {
    if fat == 0 { return 0; }
    ember_closure_retain(fat);
    submit(move || {
        unsafe {
            let fn_ptr  = *(fat as *const i64);
            let env_ptr = *((fat + 8) as *const i64);
            let f: extern "C" fn(i64, i64) -> i64 =
                std::mem::transmute::<i64, extern "C" fn(i64, i64) -> i64>(fn_ptr);
            let _ = f(env_ptr, a0);
        }
        ember_closure_release(fat);
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_closure_2(fat: i64, a0: i64, a1: i64) -> i64 {
    if fat == 0 { return 0; }
    ember_closure_retain(fat);
    submit(move || {
        unsafe {
            let fn_ptr  = *(fat as *const i64);
            let env_ptr = *((fat + 8) as *const i64);
            let f: extern "C" fn(i64, i64, i64) -> i64 =
                std::mem::transmute::<i64, extern "C" fn(i64, i64, i64) -> i64>(fn_ptr);
            let _ = f(env_ptr, a0, a1);
        }
        ember_closure_release(fat);
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_spawn_closure_3(fat: i64, a0: i64, a1: i64, a2: i64) -> i64 {
    if fat == 0 { return 0; }
    ember_closure_retain(fat);
    submit(move || {
        unsafe {
            let fn_ptr  = *(fat as *const i64);
            let env_ptr = *((fat + 8) as *const i64);
            let f: extern "C" fn(i64, i64, i64, i64) -> i64 =
                std::mem::transmute::<i64, extern "C" fn(i64, i64, i64, i64) -> i64>(fn_ptr);
            let _ = f(env_ptr, a0, a1, a2);
        }
        ember_closure_release(fat);
    })
}

/// Atomic fetch-and-add through an `inout Int` pointer. Source-
/// level form: `atomic_add(&counter, delta)`. Used when a `var`
/// is ref-captured by multiple spawned closures and needs
/// race-free increment. Returns the value AFTER the add.
// ── I/O primitives ─────────────────────────────────────────
//
// File, env, time, and stdin primitives for service programs.
// String-returning fns allocate fresh rc=1 blocks (via
// ember_str_new) and the compiler's Call-returning-Ty::Str
// tracking cleans them up automatically at fn exit.

fn str_to_slice<'a>(s: i64) -> &'a [u8] {
    if s == 0 { return &[]; }
    unsafe {
        let len = *((s - 8) as *const i64) as usize;
        std::slice::from_raw_parts(s as *const u8, len)
    }
}

fn str_to_path_string(s: i64) -> String {
    String::from_utf8_lossy(str_to_slice(s)).into_owned()
}

fn rust_str_to_ember(s: &[u8]) -> i64 {
    unsafe { ember_str_new(s.as_ptr(), s.len() as i64) }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_read_file(path: i64) -> i64 {
    let p = str_to_path_string(path);
    match std::fs::read(&p) {
        Ok(bytes) => rust_str_to_ember(&bytes),
        Err(_) => rust_str_to_ember(b""),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_write_file(path: i64, content: i64) -> i64 {
    let p = str_to_path_string(path);
    let bytes = str_to_slice(content);
    match std::fs::write(&p, bytes) {
        Ok(_) => 0,
        Err(_) => 1,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_file_exists(path: i64) -> i64 {
    let p = str_to_path_string(path);
    if std::path::Path::new(&p).exists() { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_env_get(name: i64) -> i64 {
    let n = str_to_path_string(name);
    match std::env::var(&n) {
        Ok(v) => rust_str_to_ember(v.as_bytes()),
        Err(_) => rust_str_to_ember(b""),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_sleep_ms(ms: i64) -> i64 {
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms as u64));
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_read_line() -> i64 {
    use std::io::BufRead;
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(_) => {
            if line.ends_with('\n') { line.pop(); }
            if line.ends_with('\r') { line.pop(); }
            rust_str_to_ember(line.as_bytes())
        }
        Err(_) => rust_str_to_ember(b""),
    }
}

// ── TCP sockets ────────────────────────────────────────────
//
// Blocking sockets registered in a process-global table. Each
// primitive returns an i64 id the caller stores; -1 indicates
// an error. Pair naturally with the spawn-closure + nursery
// pattern: a server's accept loop hands each new connection to
// a worker closure running on its own OS thread.

use std::net::{TcpListener, TcpStream};
use std::io::{Read, Write};

enum TcpHandle {
    Listener(TcpListener),
    Stream(TcpStream),
}

fn tcp_table() -> &'static Mutex<HashMap<i64, TcpHandle>> {
    static T: OnceLock<Mutex<HashMap<i64, TcpHandle>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_tcp_id() -> i64 {
    static ID: OnceLock<Mutex<i64>> = OnceLock::new();
    let mut guard = ID.get_or_init(|| Mutex::new(0)).lock().unwrap();
    *guard += 1;
    *guard
}

/// Clone out a TcpStream by id (sockets are share-capable via
/// try_clone — the clones share the underlying fd). Used so we
/// can drop the table lock before doing the actual I/O.
fn clone_stream(id: i64) -> Option<TcpStream> {
    let guard = tcp_table().lock().unwrap();
    match guard.get(&id) {
        Some(TcpHandle::Stream(s)) => s.try_clone().ok(),
        _ => None,
    }
}

fn clone_listener(id: i64) -> Option<TcpListener> {
    let guard = tcp_table().lock().unwrap();
    match guard.get(&id) {
        Some(TcpHandle::Listener(l)) => l.try_clone().ok(),
        _ => None,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_tcp_listen(port: i64) -> i64 {
    let addr = format!("127.0.0.1:{}", port);
    match TcpListener::bind(&addr) {
        Ok(l) => {
            let id = next_tcp_id();
            tcp_table().lock().unwrap().insert(id, TcpHandle::Listener(l));
            id
        }
        Err(_) => -1,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_tcp_accept(id: i64) -> i64 {
    let l = match clone_listener(id) {
        Some(l) => l,
        None => return -1,
    };
    match l.accept() {
        Ok((stream, _)) => {
            let sid = next_tcp_id();
            tcp_table().lock().unwrap().insert(sid, TcpHandle::Stream(stream));
            sid
        }
        Err(_) => -1,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_tcp_connect(host: i64, port: i64) -> i64 {
    let h = str_to_path_string(host);
    let addr = format!("{}:{}", h, port);
    match TcpStream::connect(&addr) {
        Ok(s) => {
            let id = next_tcp_id();
            tcp_table().lock().unwrap().insert(id, TcpHandle::Stream(s));
            id
        }
        Err(_) => -1,
    }
}

/// Read up to `max` bytes from socket `id`. Returns the bytes
/// actually received as an Ember string (may be shorter than
/// `max` on partial reads; empty on EOF or error).
#[unsafe(no_mangle)]
pub extern "C" fn ember_tcp_read(id: i64, max: i64) -> i64 {
    if max <= 0 { return rust_str_to_ember(b""); }
    // Cap at 1 MiB so a runaway caller can't OOM us via a huge
    // pre-allocated buffer. Real APIs would stream.
    let n = (max as usize).min(1 << 20);
    let mut buf = vec![0u8; n];
    let mut s = match clone_stream(id) {
        Some(s) => s,
        None => return rust_str_to_ember(b""),
    };
    match s.read(&mut buf) {
        Ok(n) => rust_str_to_ember(&buf[..n]),
        Err(_) => rust_str_to_ember(b""),
    }
}

/// Write the entire string to socket `id`. Returns the byte
/// count on success, -1 on error.
#[unsafe(no_mangle)]
pub extern "C" fn ember_tcp_write(id: i64, data: i64) -> i64 {
    let bytes = str_to_slice(data);
    let mut s = match clone_stream(id) {
        Some(s) => s,
        None => return -1,
    };
    match s.write_all(bytes) {
        Ok(_) => bytes.len() as i64,
        Err(_) => -1,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_tcp_close(id: i64) -> i64 {
    tcp_table().lock().unwrap().remove(&id);
    0
}

// ── CLI args ───────────────────────────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn ember_args_count() -> i64 {
    std::env::args().count() as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_args_get(i: i64) -> i64 {
    if i < 0 { return rust_str_to_ember(b""); }
    match std::env::args().nth(i as usize) {
        Some(v) => rust_str_to_ember(v.as_bytes()),
        None => rust_str_to_ember(b""),
    }
}

// ── String utilities ───────────────────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_len(s: i64) -> i64 {
    if s == 0 { return 0; }
    unsafe { *((s - 8) as *const i64) }
}

/// Parse an Ember string as a signed decimal integer. Returns 0
/// on empty or malformed input — v1 error-less surface matching
/// env_get / read_file.
#[unsafe(no_mangle)]
pub extern "C" fn ember_str_to_int(s: i64) -> i64 {
    if s == 0 { return 0; }
    let bytes = str_to_slice(s);
    match std::str::from_utf8(bytes) {
        Ok(s) => s.trim().parse::<i64>().unwrap_or(0),
        Err(_) => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_int_to_str(n: i64) -> i64 {
    let s = n.to_string();
    rust_str_to_ember(s.as_bytes())
}

// Character-level helpers used by the self-hosted lexer.
#[unsafe(no_mangle)]
pub extern "C" fn ember_str_at(s: i64, i: i64) -> i64 {
    if s == 0 || i < 0 { return rust_str_to_ember(b""); }
    let bytes = str_to_slice(s);
    let i = i as usize;
    if i >= bytes.len() { return rust_str_to_ember(b""); }
    rust_str_to_ember(&bytes[i..i + 1])
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_sub(s: i64, start: i64, end: i64) -> i64 {
    if s == 0 || start < 0 || end <= start {
        return rust_str_to_ember(b"");
    }
    let bytes = str_to_slice(s);
    let start = start as usize;
    if start >= bytes.len() { return rust_str_to_ember(b""); }
    let end = (end as usize).min(bytes.len());
    rust_str_to_ember(&bytes[start..end])
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_is_alpha(s: i64) -> i64 {
    let b = str_to_slice(s);
    if b.len() == 1 && (b[0].is_ascii_alphabetic() || b[0] == b'_') { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_is_digit(s: i64) -> i64 {
    let b = str_to_slice(s);
    if b.len() == 1 && b[0].is_ascii_digit() { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_is_alnum(s: i64) -> i64 {
    let b = str_to_slice(s);
    if b.len() == 1 && (b[0].is_ascii_alphanumeric() || b[0] == b'_') { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_int_geq(a: i64, b: i64) -> i64 {
    if a >= b { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_is_space(s: i64) -> i64 {
    let b = str_to_slice(s);
    if b.len() == 1 && matches!(b[0], b' ' | b'\t' | b'\n' | b'\r') { 1 } else { 0 }
}

// ── Read-only arrays ───────────────────────────────────────
//
// v1 arrays are enough for "iterate argv" and "split a string on
// a delimiter"; mutable array literals need a generics story we
// don't have yet. The runtime block carries its element kind so
// release cascades correctly over string/dict/closure elements.

#[repr(C)]
struct ArrayBlock {
    refcount: AtomicI64,
    value_kind: i64,
    items: Mutex<Vec<i64>>,
}

fn array_new_with(value_kind: i64) -> i64 {
    let b = Box::new(ArrayBlock {
        refcount: AtomicI64::new(1),
        value_kind,
        items: Mutex::new(Vec::new()),
    });
    Box::into_raw(b) as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_array_retain(a: i64) -> i64 {
    if a == 0 { return 0; }
    unsafe {
        let b = &*(a as *const ArrayBlock);
        b.refcount.fetch_add(1, Ordering::Relaxed);
    }
    a
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_array_release(a: i64) -> i64 {
    if a == 0 { return 0; }
    unsafe {
        let b = &*(a as *const ArrayBlock);
        let old = b.refcount.fetch_sub(1, Ordering::AcqRel);
        if old > 1 { return 0; }
        let kind = b.value_kind;
        let items = b.items.lock().unwrap();
        if kind != 0 {
            for v in items.iter() {
                release_resource(*v, kind);
            }
        }
        drop(items);
        let _ = Box::from_raw(a as *mut ArrayBlock);
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_array_len(a: i64) -> i64 {
    if a == 0 { return 0; }
    unsafe {
        let b = &*(a as *const ArrayBlock);
        b.items.lock().unwrap().len() as i64
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_array_get_int(a: i64, i: i64) -> i64 {
    if a == 0 || i < 0 { return 0; }
    unsafe {
        let b = &*(a as *const ArrayBlock);
        let items = b.items.lock().unwrap();
        items.get(i as usize).copied().unwrap_or(0)
    }
}

/// Polymorphic getter: reads slot i, retains the value by the
/// array's value_kind, returns it. Caller owns the reference
/// just like ember_array_get_str does for strings. Returns 0
/// on OOB. The compiler's Let lowering special-cases
/// `let x: T = array_get(a, i)` to track the result as T's
/// resource kind (since sig.ret is Ty::Never and can't convey
/// the concrete type).
#[unsafe(no_mangle)]
pub extern "C" fn ember_array_get(a: i64, i: i64) -> i64 {
    if a == 0 || i < 0 { return 0; }
    unsafe {
        let b = &*(a as *const ArrayBlock);
        let items = b.items.lock().unwrap();
        match items.get(i as usize).copied() {
            Some(v) => {
                retain_resource(v, b.value_kind);
                v
            }
            None => 0,
        }
    }
}

/// Get an Array<String> slot, returning the string pointer with
/// its refcount bumped so the caller can hold onto it
/// independently of the array. Returns an empty string on OOB.
#[unsafe(no_mangle)]
pub extern "C" fn ember_array_get_str(a: i64, i: i64) -> i64 {
    if a == 0 || i < 0 { return rust_str_to_ember(b""); }
    unsafe {
        let b = &*(a as *const ArrayBlock);
        let items = b.items.lock().unwrap();
        match items.get(i as usize).copied() {
            Some(s) => {
                ember_str_retain(s);
                s
            }
            None => rust_str_to_ember(b""),
        }
    }
}

/// Allocate a fresh mutable Array<T> with value_kind
/// determining whether pushed/popped/set values are retained
/// on insertion and released on eviction.
#[unsafe(no_mangle)]
pub extern "C" fn ember_array_new(value_kind: i64) -> i64 {
    array_new_with(value_kind)
}

/// Append `v` to `*slot_addr` (inout Array<T>). Retains `v` if
/// the array's value_kind is a resource so the array owns its
/// own reference.
#[unsafe(no_mangle)]
pub extern "C" fn ember_array_push(slot_addr: i64, v: i64) -> i64 {
    if slot_addr == 0 { return 0; }
    let a = unsafe { *(slot_addr as *const i64) };
    if a == 0 { return 0; }
    unsafe {
        let b = &*(a as *const ArrayBlock);
        if b.value_kind != 0 {
            retain_resource(v, b.value_kind);
        }
        b.items.lock().unwrap().push(v);
    }
    0
}

/// Replace element `i` with `v`. Retains new, releases old.
/// No-op on out-of-range index.
#[unsafe(no_mangle)]
pub extern "C" fn ember_array_set(slot_addr: i64, i: i64, v: i64) -> i64 {
    if slot_addr == 0 || i < 0 { return 0; }
    let a = unsafe { *(slot_addr as *const i64) };
    if a == 0 { return 0; }
    unsafe {
        let b = &*(a as *const ArrayBlock);
        let kind = b.value_kind;
        if kind != 0 { retain_resource(v, kind); }
        let mut items = b.items.lock().unwrap();
        let idx = i as usize;
        if idx >= items.len() {
            drop(items);
            if kind != 0 { release_resource(v, kind); }
            return 0;
        }
        let old = std::mem::replace(&mut items[idx], v);
        drop(items);
        if kind != 0 { release_resource(old, kind); }
    }
    0
}

/// Remove and return the last element. Caller owns the returned
/// i64 (no retain — we transfer the array's reference count to
/// the caller). On empty, returns 0.
#[unsafe(no_mangle)]
pub extern "C" fn ember_array_pop(slot_addr: i64) -> i64 {
    if slot_addr == 0 { return 0; }
    let a = unsafe { *(slot_addr as *const i64) };
    if a == 0 { return 0; }
    unsafe {
        let b = &*(a as *const ArrayBlock);
        let mut items = b.items.lock().unwrap();
        items.pop().unwrap_or(0)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_args() -> i64 {
    let arr = array_new_with(3);  // value_kind = Str
    let b: &ArrayBlock = unsafe { &*(arr as *const ArrayBlock) };
    let mut items = b.items.lock().unwrap();
    for a in std::env::args() {
        items.push(rust_str_to_ember(a.as_bytes()));
    }
    drop(items);
    arr
}

// ── String parse helpers ───────────────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_index_of(s: i64, sub: i64) -> i64 {
    let hay = str_to_slice(s);
    let needle = str_to_slice(sub);
    if needle.is_empty() { return 0; }
    hay.windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p as i64)
        .unwrap_or(-1)
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_contains(s: i64, sub: i64) -> i64 {
    if ember_str_index_of(s, sub) >= 0 { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_starts_with(s: i64, prefix: i64) -> i64 {
    let hay = str_to_slice(s);
    let pre = str_to_slice(prefix);
    if hay.starts_with(pre) { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_substr(s: i64, start: i64, len: i64) -> i64 {
    if s == 0 || start < 0 || len <= 0 {
        return rust_str_to_ember(b"");
    }
    let bytes = str_to_slice(s);
    let start = start as usize;
    if start >= bytes.len() { return rust_str_to_ember(b""); }
    let end = (start + len as usize).min(bytes.len());
    rust_str_to_ember(&bytes[start..end])
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_trim(s: i64) -> i64 {
    let bytes = str_to_slice(s);
    // Byte-level trim on ASCII whitespace — enough for CLI/config.
    let mut start = 0usize;
    let mut end = bytes.len();
    while start < end && matches!(bytes[start], b' ' | b'\t' | b'\n' | b'\r') {
        start += 1;
    }
    while end > start && matches!(bytes[end - 1], b' ' | b'\t' | b'\n' | b'\r') {
        end -= 1;
    }
    rust_str_to_ember(&bytes[start..end])
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_split(s: i64, delim: i64) -> i64 {
    let hay = str_to_slice(s);
    let d = str_to_slice(delim);
    let arr = array_new_with(3);
    let b: &ArrayBlock = unsafe { &*(arr as *const ArrayBlock) };
    let mut items = b.items.lock().unwrap();
    if d.is_empty() {
        items.push(rust_str_to_ember(hay));
        return arr;
    }
    let mut i = 0;
    let mut prev = 0;
    while i + d.len() <= hay.len() {
        if hay[i..i + d.len()] == *d {
            items.push(rust_str_to_ember(&hay[prev..i]));
            i += d.len();
            prev = i;
        } else {
            i += 1;
        }
    }
    items.push(rust_str_to_ember(&hay[prev..]));
    drop(items);
    arr
}

// ── Logging ────────────────────────────────────────────────

fn log_line(level: &str, msg: i64) {
    let body = std::str::from_utf8(str_to_slice(msg))
        .unwrap_or("<invalid utf8>");
    eprintln!("{} {} {}", ember_now_ms(), level, body);
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_log_info(msg: i64)  -> i64 { log_line("INFO",  msg); 0 }
#[unsafe(no_mangle)]
pub extern "C" fn ember_log_warn(msg: i64)  -> i64 { log_line("WARN",  msg); 0 }
#[unsafe(no_mangle)]
pub extern "C" fn ember_log_error(msg: i64) -> i64 { log_line("ERROR", msg); 0 }

// ── Graceful shutdown helper ───────────────────────────────

/// Accept with a millisecond timeout. Returns -1 on error, -2 on
/// timeout (letting an accept loop check a shutdown flag between
/// attempts), or a fresh socket id on success.
// ── Refcounted heap sums ───────────────────────────────────
//
// User-declared `type T { case A(U) case B(V, W) ... }` values
// live on the heap so they survive `return` across fn boundaries
// and so refcounted payloads (String / Closure / Dict / Array /
// nested Sum) can be retained on construction and released on
// drop.
//
// Block layout: `[rc][n_slots][bitmap][tag][slot_0..slot_N]`.
// User-visible pointer = block + 24, so match reads tag at +0
// and successive payload slots at +8, +16, +24, ... Bitmap is
// 4 bits per slot (0=value, 1=box, 2=closure, 3=str, 4=dict,
// 5=array, 6=sum) — same encoding as closure-env bitmaps.
// V1 caps at 4 slots per variant.

const SUM_HEADER_SIZE: usize = 32;
const SUM_MAX_SLOTS: usize = 8;

#[unsafe(no_mangle)]
pub extern "C" fn ember_sum_new(
    n_slots: i64, bitmap: i64, tag: i64,
    p0: i64, p1: i64, p2: i64, p3: i64,
    p4: i64, p5: i64, p6: i64, p7: i64,
) -> i64 {
    let n = (n_slots.max(0) as usize).min(SUM_MAX_SLOTS);
    let size = SUM_HEADER_SIZE + n * 8;
    let block = alloc_block(size) as i64;
    unsafe {
        *(block as *mut i64)         = 1;
        *((block + 8)  as *mut i64)  = n as i64;
        *((block + 16) as *mut i64)  = bitmap;
        *((block + 24) as *mut i64)  = tag;
        let payloads = [p0, p1, p2, p3, p4, p5, p6, p7];
        for i in 0..n {
            *((block + 32 + (i as i64) * 8) as *mut i64) = payloads[i];
            let code = ((bitmap as u64) >> (i * 4)) & 0b1111;
            if code != 0 {
                retain_resource(payloads[i], code as i64);
            }
        }
    }
    block + 24
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_sum_retain(p: i64) -> i64 {
    if p == 0 { return 0; }
    let block = p - 24;
    unsafe { rc_inc(block); }
    p
}

// ── Refcounted heap records ────────────────────────────────
//
// User-declared records used to be stack-allocated — fine while
// the caller's frame stayed alive, but any record returned from
// a fn produced a dangling pointer. Mirror the sum migration:
// heap-allocate, refcount, cascade releases over resource fields
// per a 4-bit-per-slot bitmap.
//
// Layout: `[rc][n_fields][bitmap][...fields]`. User-visible
// pointer = block + 24, so existing Field codegen
// (`load(recv, field_offset)`) is unchanged.

const RECORD_HEADER_SIZE: usize = 24;

#[unsafe(no_mangle)]
pub extern "C" fn ember_record_new(n_fields: i64, bitmap: i64) -> i64 {
    let n = n_fields.max(0) as usize;
    let size = RECORD_HEADER_SIZE + n * 8;
    let block = alloc_block(size) as i64;
    unsafe {
        *(block as *mut i64)        = 1;
        *((block + 8)  as *mut i64) = n as i64;
        *((block + 16) as *mut i64) = bitmap;
    }
    block + 24
}

/// Deep-copy a record block. Used by the compiler to implement
/// MVS assignment: `let y = x` and `y = x` (where both are a record
/// type) must produce an independent copy so mutation of one
/// doesn't observably affect the other. The clone allocates a
/// fresh rc=1 block of the same layout, copies each field word,
/// and recurses into resource-typed fields via `deep_clone` so
/// nested arrays / dicts / records / sums all become independent
/// copies too — this is what full MVS means. Immutable payload
/// types (strings, closures) are still retain-shared; sharing
/// isn't observable when the value can't be mutated.
#[unsafe(no_mangle)]
pub extern "C" fn ember_record_clone(r: i64) -> i64 {
    if r == 0 { return 0; }
    let block = r - 24;
    unsafe {
        let n      = *((block + 8)  as *mut i64) as usize;
        let bitmap = *((block + 16) as *mut i64) as u64;
        if n > 16 { return 0; }
        let size = RECORD_HEADER_SIZE + n * 8;
        let new_block = alloc_block(size) as i64;
        *(new_block as *mut i64)        = 1;
        *((new_block + 8)  as *mut i64) = n as i64;
        *((new_block + 16) as *mut i64) = bitmap as i64;
        for i in 0..n {
            let v = *((r + (i as i64) * 8) as *mut i64);
            let code = (bitmap >> (i * 4)) & 0b1111;
            let out = if code == 0 { v } else { deep_clone(v, code as i64) };
            *((new_block + 24 + (i as i64) * 8) as *mut i64) = out;
        }
        new_block + 24
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_record_retain(r: i64) -> i64 {
    if r == 0 { return 0; }
    let block = r - 24;
    unsafe { rc_inc(block); }
    r
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_record_release(r: i64) -> i64 {
    if r == 0 { return 0; }
    let block = r - 24;
    unsafe {
        let old = rc_dec(block);
        if old > 1 { return 0; }
        let n      = *((block + 8)  as *mut i64) as usize;
        let bitmap = *((block + 16) as *mut i64) as u64;
        if n > 16 { return 0; }
        for i in 0..n {
            let slot_val = *((r + (i as i64) * 8) as *mut i64);
            let code = (bitmap >> (i * 4)) & 0b1111;
            if code != 0 {
                release_resource(slot_val, code as i64);
            }
        }
        let size = RECORD_HEADER_SIZE + n * 8;
        free_block(block as *mut u8, size);
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_sum_release(p: i64) -> i64 {
    if p == 0 { return 0; }
    let block = p - 24;
    unsafe {
        let old = rc_dec(block);
        if old > 1 { return 0; }
        let n      = *((block + 8)  as *mut i64) as usize;
        let bitmap = *((block + 16) as *mut i64) as u64;
        // Defensive: a corrupted block (e.g. from a latent double-
        // release elsewhere) would produce an absurd n and shift by
        // >63 would overflow the u64 shift in debug builds. Bail
        // early if obviously bogus.
        if n > 8 { return 0; }
        for i in 0..n {
            let slot_val = *((block + 32 + (i as i64) * 8) as *mut i64);
            let code2 = ((bitmap as u64) >> (i * 4)) & 0b1111;
            if code2 != 0 {
                release_resource(slot_val, code2 as i64);
            }
        }
        let size = SUM_HEADER_SIZE + n * 8;
        free_block(block as *mut u8, size);
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_tcp_accept_timeout(id: i64, timeout_ms: i64) -> i64 {
    let l = match clone_listener(id) {
        Some(l) => l,
        None => return -1,
    };
    if l.set_nonblocking(true).is_err() { return -1; }
    let deadline = std::time::Instant::now()
        + std::time::Duration::from_millis(timeout_ms.max(0) as u64);
    loop {
        match l.accept() {
            Ok((stream, _)) => {
                // Hand the socket back in blocking mode —
                // per-connection reads/writes expect it.
                let _ = stream.set_nonblocking(false);
                let _ = l.set_nonblocking(false);
                let sid = next_tcp_id();
                tcp_table().lock().unwrap().insert(sid, TcpHandle::Stream(stream));
                return sid;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    let _ = l.set_nonblocking(false);
                    return -2;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => {
                let _ = l.set_nonblocking(false);
                return -1;
            }
        }
    }
}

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
        5 => { ember_array_retain(val); }
        6 => { ember_sum_retain(val); }
        7 => { ember_record_retain(val); }
        _ => {}
    }
}

/// MVS deep copy: recursively clone a value so the result aliases
/// nothing shared with the source. Immutable types (strings,
/// closures) fall back to retain because sharing is invisible;
/// mutable containers (arrays, dicts) and user-declared
/// records/sums allocate independent blocks with their
/// contents deep-cloned in turn. Called from record_clone on each
/// resource-typed field so `let y = x` on a record produces a
/// fully-independent snapshot — no observable aliasing through
/// nested arrays or nested records.
unsafe fn deep_clone(val: i64, kind: i64) -> i64 {
    if val == 0 { return 0; }
    match kind {
        1 => { ember_box_retain(val);     val }
        2 => { ember_closure_retain(val); val }
        3 => { ember_str_retain(val);     val }
        4 => ember_dict_clone(val),
        5 => ember_array_clone(val),
        6 => ember_sum_clone(val),
        7 => ember_record_clone(val),
        _ => val,
    }
}

/// Deep-copy an array. Allocates a fresh rc=1 ArrayBlock with the
/// same value_kind, then pushes a deep_clone of each element into
/// it. For primitive element kinds this is just a memcpy of the
/// items; for resource kinds the clone cascades recursively.
#[unsafe(no_mangle)]
pub extern "C" fn ember_array_clone(a: i64) -> i64 {
    if a == 0 { return 0; }
    unsafe {
        let src = &*(a as *const ArrayBlock);
        let kind = src.value_kind;
        let new_a = array_new_with(kind);
        let new_b = &*(new_a as *const ArrayBlock);
        let src_items = src.items.lock().unwrap();
        let mut dst_items = new_b.items.lock().unwrap();
        dst_items.reserve(src_items.len());
        for v in src_items.iter() {
            let cloned = if kind == 0 { *v } else { deep_clone(*v, kind) };
            dst_items.push(cloned);
        }
        new_a
    }
}

/// Deep-copy a sum block. Matches ember_record_clone's layout but
/// for sums: header of `[rc][n_slots][bitmap][tag]` then payloads.
/// Each payload slot whose bitmap code names a resource kind is
/// deep-cloned; value-kind payloads (Int, Bool) are copied as-is.
#[unsafe(no_mangle)]
pub extern "C" fn ember_sum_clone(p: i64) -> i64 {
    if p == 0 { return 0; }
    let block = p - 24;
    unsafe {
        let n      = *((block + 8)  as *mut i64) as usize;
        let bitmap = *((block + 16) as *mut i64) as u64;
        let tag    = *((block + 24) as *mut i64);
        if n > SUM_MAX_SLOTS { return 0; }
        let size = SUM_HEADER_SIZE + n * 8;
        let new_block = alloc_block(size) as i64;
        *(new_block as *mut i64)         = 1;
        *((new_block + 8)  as *mut i64)  = n as i64;
        *((new_block + 16) as *mut i64)  = bitmap as i64;
        *((new_block + 24) as *mut i64)  = tag;
        for i in 0..n {
            let v = *((block + 32 + (i as i64) * 8) as *mut i64);
            let code = (bitmap >> (i * 4)) & 0b1111;
            let cloned = if code == 0 { v } else { deep_clone(v, code as i64) };
            *((new_block + 32 + (i as i64) * 8) as *mut i64) = cloned;
        }
        new_block + 24
    }
}

unsafe fn release_resource(val: i64, kind: i64) {
    if val == 0 { return; }
    match kind {
        1 => { ember_box_release(val); }
        2 => { ember_closure_release(val); }
        3 => { ember_str_release(val); }
        4 => { ember_dict_release(val); }
        5 => { ember_array_release(val); }
        6 => { ember_sum_release(val); }
        7 => { ember_record_release(val); }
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

/// Deep-copy a dict. Allocates a fresh rc=1 block with the same
/// key_is_str / value_kind, then iterates the source map and
/// inserts each (key, deep-cloned value) pair. Values that the
/// dict's value_kind marks as resources are cloned via the
/// shared deep_clone dispatch; primitive values copy as-is.
/// Keys are already owned by the dict (Ember strings are
/// immutable; integer keys are plain values) so no key clone is
/// needed. However the per-value `box_ptr` indirection that
/// `ember_dict_insert` uses to support inout projection means
/// the value we copy is NOT the pointer in the map — it's the
/// i64 stored inside that box. We round-trip through
/// free_value_box semantics by dereferencing each box, cloning
/// the underlying i64, and boxing it in the new dict via the
/// normal insert path.
#[unsafe(no_mangle)]
pub extern "C" fn ember_dict_clone(d: i64) -> i64 {
    if d == 0 { return 0; }
    unsafe {
        let src = &*(d as *const DictBlock);
        let new_d = ember_dict_new(src.key_is_str, src.value_kind);
        let new_b = &*(new_d as *const DictBlock);
        let src_map = src.map.lock().unwrap();
        let mut dst_map = new_b.map.lock().unwrap();
        for (k, box_ptr) in src_map.iter() {
            // Read the underlying value through the box.
            let val = *(*box_ptr as *const i64);
            let cloned = if src.value_kind == 0 {
                val
            } else {
                deep_clone(val, src.value_kind)
            };
            // Allocate a fresh box for the cloned value so the
            // new dict's entries aren't aliased to source boxes.
            let new_box = Box::into_raw(Box::new(cloned)) as i64;
            dst_map.insert(k.clone(), new_box);
        }
        new_d
    }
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
    submit(move || { let _ = fn_ptr(arg0, arg1, arg2); })
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_join(id: i64) -> i64 {
    let done = task_table().lock().unwrap().remove(&id);
    if let Some(d) = done { d.wait(); }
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
            let done = task_table().lock().unwrap().remove(&tid);
            if let Some(d) = done { d.wait(); }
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
    let block = alloc_block(size) as i64;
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
    unsafe { rc_inc(block); }
    fat
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_closure_release(fat: i64) -> i64 {
    if fat == 0 { return 0; }
    let block = fat - 24;
    unsafe {
        let old = rc_dec(block);
        if old > 1 { return 0; }
        // old == 1 → this was the last ref.

        let slot_count = *((block + 8)  as *mut i64) as usize;
        let bitmap     = *((block + 16) as *mut i64) as u64;
        let env_ptr    = *((block + 32) as *mut i64);

        if env_ptr != 0 {
            for i in 0..slot_count {
                let code = ((bitmap as u64) >> (i * 4)) & 0b1111;
                if code == 0 { continue; }
                let slot_val = *((env_ptr + (i as i64) * 8) as *mut i64);
                if slot_val == 0 { continue; }
                release_resource(slot_val, code as i64);
            }
        }

        let size = CLOSURE_HEADER_SIZE + slot_count * 8;
        free_block(block as *mut u8, size);
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_var_box_new(init: i64) -> i64 {
    let size = BOX_HEADER_SIZE + 8;
    let block = alloc_block(size) as i64;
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
    unsafe { rc_inc(block); }
    box_ptr
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_box_release(box_ptr: i64) -> i64 {
    if box_ptr == 0 { return 0; }
    let block = box_ptr - 8;
    unsafe {
        let old = rc_dec(block);
        if old > 1 { return 0; }
        free_block(block as *mut u8, BOX_HEADER_SIZE + 8);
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
// ## Interned string literals
//
// Every `"literal"` in source gets emitted as a *static* block
// with `rc = i64::MAX` (the `STR_IMMORTAL_RC` sentinel) directly
// in the object file. Retain/release short-circuit when they see
// this sentinel so interned strings incur no heap-alloc, no atomic
// ops, and never get freed. The same literal reused N times in a
// hot loop costs nothing past initial load time. `ember_str_concat`
// and other producers still allocate fresh rc=1 heap blocks.
const STR_HEADER_SIZE: usize = 16;
const STR_IMMORTAL_RC: i64 = i64::MAX;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ember_str_new(bytes: *const u8, len: i64) -> i64 {
    let n = if len < 0 { 0 } else { len as usize };
    let size = STR_HEADER_SIZE + n;
    let block = alloc_block(size) as i64;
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
    unsafe {
        // Interned literals carry MAX as a sentinel; skip so rc
        // never overflows and we don't attempt a store on
        // read-only memory if the literal ended up in `.rodata`.
        // Plain load works for both MT and ST — MAX never changes.
        if *(block as *const i64) == STR_IMMORTAL_RC { return s; }
        rc_inc(block);
    }
    s
}

#[unsafe(no_mangle)]
pub extern "C" fn ember_str_release(s: i64) -> i64 {
    if s == 0 { return 0; }
    let block = s - 16;
    unsafe {
        // Interned literals are never freed — see ember_str_retain.
        if *(block as *const i64) == STR_IMMORTAL_RC { return 0; }
        let old = rc_dec(block);
        if old <= 0 { return 0; }  // defensive against double-free
        if old > 1 { return 0; }
        let len = *((block + 8) as *mut i64) as usize;
        if len > (1 << 30) { return 0; }  // defensive
        let size = STR_HEADER_SIZE + len;
        free_block(block as *mut u8, size);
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
        let block = alloc_block(size) as i64;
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
