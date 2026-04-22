//! Ember type checker — library interface.
//!
//! Used as a library by the sibling `interp` crate (tree-walker) and
//! as the backing for the `ember_checker` binary's CLI.

pub mod ast;
pub mod check;
pub mod env;
pub mod lexer;
pub mod parser;
pub mod stdlib;
pub mod tests;
