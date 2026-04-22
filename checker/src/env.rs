//! Typing environment and error types.

use crate::ast::{RegionId, Ty};
use std::fmt;

#[derive(Clone, Debug)]
pub struct Binding {
    pub ty: Ty,
    pub mutable: bool,
}

#[derive(Clone, Debug)]
pub struct Borrow {
    pub location: String,
    pub region: RegionId,
}

#[derive(Clone, Debug)]
pub enum TypeError {
    Undefined(String),
    Mismatch { expected: Ty, actual: Ty, context: String },
    NotMutable(String),
    ExclusivityViolation { location: String, detail: String },
    Escape { what: String },
    LinearUsed(String),
    ArityMismatch { expected: usize, actual: usize },
    UnknownVariant { ty: String, variant: String },
    NonExhaustive,
    NotAnInout { what: String, ty: Ty },
    EmptyMatch,
}

impl fmt::Display for TypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TypeError::Undefined(s) => write!(f, "undefined: {}", s),
            TypeError::Mismatch { expected, actual, context } =>
                write!(f, "type mismatch ({}): expected {}, got {}", context, expected, actual),
            TypeError::NotMutable(s) => write!(f, "not mutable: {}", s),
            TypeError::ExclusivityViolation { location, detail } =>
                write!(f, "exclusivity violation on `{}`: {}", location, detail),
            TypeError::Escape { what } => write!(f, "escape: {}", what),
            TypeError::LinearUsed(s) => write!(f, "linear use: `{}` already consumed", s),
            TypeError::ArityMismatch { expected, actual } =>
                write!(f, "arity: expected {}, got {}", expected, actual),
            TypeError::UnknownVariant { ty, variant } =>
                write!(f, "unknown variant `{}` of `{}`", variant, ty),
            TypeError::NonExhaustive => write!(f, "non-exhaustive match"),
            TypeError::NotAnInout { what, ty } =>
                write!(f, "`{}` has type {}, expected inout", what, ty),
            TypeError::EmptyMatch => write!(f, "empty match"),
        }
    }
}

/// Short category string used by the CLARITY metric.
pub fn error_category(e: &TypeError) -> &'static str {
    match e {
        TypeError::Undefined(_) => "undefined",
        TypeError::Mismatch { .. } => "mismatch",
        TypeError::NotMutable(_) => "mutability",
        TypeError::ExclusivityViolation { .. } => "exclusivity",
        TypeError::Escape { .. } => "escape",
        TypeError::LinearUsed(_) => "linear-use",
        TypeError::ArityMismatch { .. } => "arity",
        TypeError::UnknownVariant { .. } => "variant",
        TypeError::NonExhaustive => "exhaustiveness",
        TypeError::NotAnInout { .. } => "not-inout",
        TypeError::EmptyMatch => "empty-match",
    }
}
