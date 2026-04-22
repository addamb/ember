//! Evaluator shell. Week-1 deliverable: dispatch on every `Expr`
//! variant; actual evaluation is added per the schedule in
//! `stage0/interp_design.md` (Weeks 2–6).
//!
//! Every arm is `todo!()` with a short tag so when the first test
//! program runs, the panic message names the missing case.

use ember_checker::ast::{Expr, Program};

use crate::env::Env;
use crate::error::RuntimeError;
use crate::value::Value;

pub struct Evaluator {
    #[allow(dead_code)]
    pub program: Program,
    pub env: Env,
}

impl Evaluator {
    pub fn new(program: Program) -> Self {
        Self { program, env: Env::new() }
    }

    pub fn eval(&mut self, expr: &Expr) -> Result<Value, RuntimeError> {
        match expr {
            // ─── Trivial: literals and units ────────────────
            Expr::IntLit(_)    => todo!("eval IntLit"),
            Expr::BoolLit(_)   => todo!("eval BoolLit"),
            Expr::StringLit(_) => todo!("eval StringLit"),
            Expr::UnitLit      => todo!("eval UnitLit"),
            Expr::Panic        => todo!("eval Panic"),

            // ─── Variable read / write ──────────────────────
            Expr::Var(_)    => todo!("eval Var"),
            Expr::Assign { .. } => todo!("eval Assign"),
            Expr::Let { .. }    => todo!("eval Let"),

            // ─── Operators ──────────────────────────────────
            Expr::Not(_)        => todo!("eval Not"),
            Expr::BinOp { .. }  => todo!("eval BinOp"),

            // ─── Control flow ───────────────────────────────
            Expr::If { .. }     => todo!("eval If"),
            Expr::Seq(_)        => todo!("eval Seq"),
            Expr::Throw(_)      => todo!("eval Throw (deferred)"),

            // ─── Aggregates and projections ─────────────────
            Expr::Array(_)           => todo!("eval Array"),
            Expr::Tuple(_)           => todo!("eval Tuple"),
            Expr::RecordLit { .. }   => todo!("eval RecordLit"),
            Expr::Field(_, _)        => todo!("eval Field"),

            // ─── Calls and match ────────────────────────────
            Expr::Call { .. }        => todo!("eval Call"),
            Expr::Match { .. }       => todo!("eval Match"),
            Expr::Variant { .. }     => todo!("eval Variant"),

            // ─── Inout / Entry / Slot ───────────────────────
            Expr::Borrow(_)          => todo!("eval Borrow"),
            Expr::DictEmpty(_, _)    => todo!("eval DictEmpty"),
            Expr::DictEntry { .. }   => todo!("eval DictEntry"),
            Expr::SlotInsert { .. }  => todo!("eval SlotInsert"),
        }
    }
}
