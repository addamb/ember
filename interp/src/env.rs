//! Lexical environment for the tree-walker.
//!
//! Scope-stack with `Vec<(String, Binding)>` inside each scope (not a
//! HashMap — shadowing relies on insertion order, and scopes are
//! short). Each binding owns a fresh `Cell` so `&x` can produce an
//! `Inout` that shares the binding's storage via `Rc::clone`.

use crate::error::RuntimeError;
use crate::value::{Cell, Value, cell};

#[derive(Debug)]
pub struct Binding {
    pub cell: Cell,
    pub mutable: bool,
}

#[derive(Debug, Default)]
pub struct Scope {
    pub bindings: Vec<(String, Binding)>,
}

#[derive(Debug, Default)]
pub struct Env {
    scopes: Vec<Scope>,
}

impl Env {
    pub fn new() -> Self {
        // Always start with one root scope so lookup/bind never find
        // an empty stack.
        Self { scopes: vec![Scope::default()] }
    }

    pub fn push_scope(&mut self) {
        self.scopes.push(Scope::default());
    }

    pub fn pop_scope(&mut self) {
        debug_assert!(self.scopes.len() > 1, "pop underflow (root scope)");
        self.scopes.pop();
    }

    /// Bind a name to a fresh Cell holding `value`. Mutability matches
    /// the source-level `let` (false) / `var` (true) distinction.
    pub fn bind(&mut self, name: &str, value: Value, mutable: bool) {
        let top = self.scopes.last_mut().expect("env has no scopes");
        top.bindings.push((
            name.to_string(),
            Binding { cell: cell(value), mutable },
        ));
    }

    /// Bind a name directly to an existing Cell. Used by function-call
    /// parameter binding: an inout parameter must share the caller's
    /// Cell, not a deep-cloned copy.
    pub fn bind_cell(&mut self, name: &str, cell: Cell, mutable: bool) {
        let top = self.scopes.last_mut().expect("env has no scopes");
        top.bindings.push((
            name.to_string(),
            Binding { cell, mutable },
        ));
    }

    pub fn lookup(&self, name: &str) -> Result<&Binding, RuntimeError> {
        for scope in self.scopes.iter().rev() {
            for (n, b) in scope.bindings.iter().rev() {
                if n == name {
                    return Ok(b);
                }
            }
        }
        Err(RuntimeError::UndefinedBinding(name.to_string()))
    }

    /// Clone the `Rc` for `name`'s Cell. This is the only way an
    /// `InoutRef` is constructed — `&x` cases call this.
    pub fn lookup_cell(&self, name: &str) -> Result<Cell, RuntimeError> {
        Ok(self.lookup(name)?.cell.clone())
    }

    /// Snapshot every binding currently in scope into a flat
    /// name→Cell map. Used by closure construction — the closure
    /// captures all accessible bindings, keeping inner-scope
    /// shadowing (first occurrence seen wins since we walk from
    /// innermost outward).
    pub fn snapshot(&self) -> std::collections::HashMap<String, Cell> {
        let mut out = std::collections::HashMap::new();
        for scope in self.scopes.iter().rev() {
            for (name, binding) in scope.bindings.iter().rev() {
                out.entry(name.clone()).or_insert_with(|| binding.cell.clone());
            }
        }
        out
    }
}
