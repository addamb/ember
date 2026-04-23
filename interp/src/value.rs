//! Runtime value representation.
//!
//! The core design decision is documented in `stage0/interp_design.md`
//! under "Value representation." The short version:
//!
//!   - `Value` is a tagged enum owning its contents by value (no `Rc`
//!     around Value itself). `Clone` deep-clones.
//!   - Each interior slot (record field, sum payload, array element,
//!     dict value) is a `Cell = Rc<RefCell<Value>>`. The Rc<RefCell<_>>
//!     is NOT used to share values broadly — it's used per-slot so that
//!     `Inout` can project into a field or element by cloning the Rc.
//!   - MVS is preserved because `let b = a` deep-clones every Cell,
//!     giving `b` independent storage. The only place Cells are shared
//!     is inside `InoutRef` / `SlotRef`, which is precisely what inout
//!     and slot ARE at runtime.
//!
//! Correctness canary: `let b = a; b.field = 5; print(a.field)` must
//! not print 5. If it ever does, this module has regressed.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

/// A mutable slot holding a `Value`. One `Cell` per binding and per
/// interior slot (field / payload / element / dict value). Shared
/// access happens only through `InoutRef` / `SlotRef`.
pub type Cell = Rc<RefCell<Value>>;

pub fn cell(v: Value) -> Cell {
    Rc::new(RefCell::new(v))
}

/// Dict keys at runtime. Ember dicts are keyed by primitive types;
/// arbitrary-key dicts would require hashing of user records, which
/// we're not solving in v0.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    Int(i64),
    Str(String),
    Bool(bool),
}

#[derive(Debug)]
pub enum Value {
    // ─── Primitives ─────────────────────────────────────────
    Int(i64),
    Bool(bool),
    Str(String),
    Unit,
    /// Uninhabited; produced by `panic` / `throw` paths so downstream
    /// structural matches (e.g. matching Never against a concrete sum)
    /// still behave sanely. Never-typed code is unreachable at runtime.
    Never,

    // ─── Aggregates ─────────────────────────────────────────
    /// BTreeMap for stable iteration order. Fields are owned as Cells
    /// so `inout` can project into a single field via Rc::clone.
    Record(BTreeMap<String, Cell>),
    Sum { variant: String, payload: Vec<Cell> },
    Array(Vec<Cell>),
    Dict(BTreeMap<Key, Cell>),

    // ─── Reference shapes (the only place Cells are shared) ─
    Inout(InoutRef),
    Slot(SlotRef),

    /// Closure — a fn value carrying its captured environment.
    /// First-class: can be stored in bindings, passed as args,
    /// returned from fns. Body and captures are Rc-shared; a
    /// closure is a "reference type" at the value level, which
    /// is the standard choice (e.g. Swift's `() -> ()` closures).
    Closure(std::rc::Rc<ClosureData>),
}

#[derive(Debug)]
pub struct ClosureData {
    pub params: Vec<String>,
    pub body: ember_checker::ast::Expr,
    /// Name → cell captured from the defining env. When the
    /// closure is invoked, these get pushed into scope BEFORE
    /// the params are bound, so params shadow captures of the
    /// same name.
    pub captured: std::collections::HashMap<String, Cell>,
}

/// A live inout reference: a cloneable handle to a `Cell` owned by some
/// binding further up the stack. Reborrows are just `InoutRef::clone`.
/// The exclusivity invariant is enforced by the type checker; RefCell's
/// runtime borrow tracking is a belt-and-braces backstop — a panic
/// there indicates an interpreter or checker bug, not a user bug.
#[derive(Clone, Debug)]
pub struct InoutRef {
    pub cell: Cell,
}

/// A single-use write slot, produced by pattern-matching a `Vacant`
/// entry. Carries the dict's storage cell plus the key to insert at
/// plus a one-shot `consumed` flag so double-insert raises
/// `LinearUseConsumed` at runtime in addition to being rejected
/// statically.
#[derive(Clone, Debug)]
pub struct SlotRef {
    pub dict_cell: Cell,
    pub key: Key,
    pub consumed: Rc<RefCell<bool>>,
}

// ─── Deep clone ─────────────────────────────────────────────
//
// A derived `Clone` on `Value` would clone the outer enum but share
// Rc-based interior Cells. That would break MVS: `let b = a` must
// produce a Value whose cells are independent from `a`'s cells.
//
// Exception: `Inout(InoutRef)` and `Slot(SlotRef)` clones DO share
// Rcs. That's correct — reborrowing / passing a slot by value is
// exactly what the shared Rc means.

impl Clone for Value {
    fn clone(&self) -> Self {
        match self {
            Value::Int(n)  => Value::Int(*n),
            Value::Bool(b) => Value::Bool(*b),
            Value::Str(s)  => Value::Str(s.clone()),
            Value::Unit    => Value::Unit,
            Value::Never   => Value::Never,
            Value::Record(fs) => Value::Record(
                fs.iter()
                    .map(|(k, c)| (k.clone(), deep_clone_cell(c)))
                    .collect()
            ),
            Value::Sum { variant, payload } => Value::Sum {
                variant: variant.clone(),
                payload: payload.iter().map(deep_clone_cell).collect(),
            },
            Value::Array(xs) => Value::Array(
                xs.iter().map(deep_clone_cell).collect()
            ),
            Value::Dict(d) => Value::Dict(
                d.iter()
                    .map(|(k, c)| (k.clone(), deep_clone_cell(c)))
                    .collect()
            ),
            // Reference shapes: share the Rc. This is the only
            // intentional sharing in the representation.
            Value::Inout(r) => Value::Inout(r.clone()),
            Value::Slot(s)  => Value::Slot(s.clone()),
            Value::Closure(c) => Value::Closure(c.clone()),
        }
    }
}

/// Produce a brand-new `Cell` holding a deep clone of `c`'s contents.
/// Used by `Value::clone` for every interior slot except the reference
/// shapes.
fn deep_clone_cell(c: &Cell) -> Cell {
    Rc::new(RefCell::new(c.borrow().clone()))
}

// ─── Display ───────────────────────────────────────────────
//
// Formats a value the way a user would want to see it (for the
// interim "print the result of main" diagnostic, and later for
// the println builtin).

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Int(n)  => write!(f, "{}", n),
            Value::Bool(b) => write!(f, "{}", b),
            Value::Str(s)  => write!(f, "{}", s),
            Value::Unit    => write!(f, "()"),
            Value::Never   => write!(f, "<never>"),
            Value::Record(fields) => {
                write!(f, "{{")?;
                for (i, (k, c)) in fields.iter().enumerate() {
                    if i > 0 { write!(f, ", ")?; }
                    write!(f, "{}: {}", k, c.borrow())?;
                }
                write!(f, "}}")
            }
            Value::Sum { variant, payload } => {
                write!(f, ".{}", variant)?;
                if !payload.is_empty() {
                    write!(f, "(")?;
                    for (i, c) in payload.iter().enumerate() {
                        if i > 0 { write!(f, ", ")?; }
                        write!(f, "{}", c.borrow())?;
                    }
                    write!(f, ")")?;
                }
                Ok(())
            }
            Value::Array(xs) => {
                write!(f, "[")?;
                for (i, c) in xs.iter().enumerate() {
                    if i > 0 { write!(f, ", ")?; }
                    write!(f, "{}", c.borrow())?;
                }
                write!(f, "]")
            }
            Value::Dict(d) => {
                write!(f, "{{")?;
                for (i, (k, c)) in d.iter().enumerate() {
                    if i > 0 { write!(f, ", ")?; }
                    let key_str: String = match k {
                        Key::Int(n)  => n.to_string(),
                        Key::Str(s)  => format!("\"{}\"", s),
                        Key::Bool(b) => b.to_string(),
                    };
                    write!(f, "{}: {}", key_str, c.borrow())?;
                }
                write!(f, "}}")
            }
            Value::Inout(r)  => write!(f, "inout {}", r.cell.borrow()),
            Value::Slot(_)   => write!(f, "<slot>"),
            Value::Closure(c) => write!(f, "<closure/{}>", c.params.len()),
        }
    }
}
