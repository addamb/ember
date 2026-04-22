//! Runtime errors raised during evaluation.
//!
//! These are distinct from `ember_checker::env::TypeError`: type errors
//! are caught pre-execution, runtime errors are only reachable if the
//! program type-checked and still hit a dynamic failure (division by
//! zero, a deferred-FFI stub, IO failure, etc.).

use crate::value::Value;
use std::fmt;

#[derive(Debug)]
pub enum RuntimeError {
    /// Explicit `panic` expression evaluated.
    Panic(String),
    /// A write through a binding that isn't `var`.
    NotMutable(String),
    /// Name lookup failure. A well-typed program shouldn't hit this;
    /// if it does, treat as interpreter bug.
    UndefinedBinding(String),
    /// A stdlib fn that's declared in `stdlib.rs` for type-checking but
    /// has no tree-walker implementation (e.g. `log.info`, HTTP server).
    NotImplemented(&'static str),
    /// Integer division by zero, or similar.
    DivisionByZero,
    /// Array or tuple index outside the valid range.
    IndexOutOfBounds(i64),
    /// Dict lookup missing a required key.
    KeyNotFound(String),
    /// Slot.insert called twice. The checker tracks this statically;
    /// runtime is a belt-and-braces check.
    LinearUseConsumed(String),
    /// Host IO failure — file not found, write failed, etc.
    Io(std::io::Error),
    /// `throw expr` — deferred for v0; included so the variant exists.
    Thrown(Value),
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RuntimeError::Panic(m) => write!(f, "panic: {}", m),
            RuntimeError::NotMutable(n) => write!(f, "not mutable: {}", n),
            RuntimeError::UndefinedBinding(n) =>
                write!(f, "undefined binding: {} (interpreter bug)", n),
            RuntimeError::NotImplemented(n) =>
                write!(f, "not implemented in tree-walker: {}", n),
            RuntimeError::DivisionByZero => write!(f, "division by zero"),
            RuntimeError::IndexOutOfBounds(i) =>
                write!(f, "index out of bounds: {}", i),
            RuntimeError::KeyNotFound(k) =>
                write!(f, "dict key not found: {}", k),
            RuntimeError::LinearUseConsumed(n) =>
                write!(f, "linear use: `{}` already consumed", n),
            RuntimeError::Io(e) => write!(f, "io: {}", e),
            RuntimeError::Thrown(v) => write!(f, "thrown: {:?}", v),
        }
    }
}

impl std::error::Error for RuntimeError {}

impl From<std::io::Error> for RuntimeError {
    fn from(e: std::io::Error) -> Self { RuntimeError::Io(e) }
}
