//! Dead Let elimination.
//!
//! `let x = <side-effect-free>; body` → `body` when `x` is
//! never referenced in `body`. Runs AFTER the inlining passes
//! in `inline_let` / `inline_fn` — those passes can leave behind
//! Lets whose only use got substituted away.
//!
//! "Side-effect-free" is conservatively defined: literals, Var,
//! Borrow, Field reads, BinOps / Not / Deref over pure things.
//! A Call, Variant, RecordLit, Spawn, Match, Let, or closure
//! construction all count as potentially-effecting (even if
//! pure, they allocate — and we don't want to silently drop
//! allocations a user might depend on for timing or debugging).

use ember_checker::ast::{Expr, Program};

pub fn transform(program: &mut Program) {
    let names: Vec<String> = program.fn_bodies.keys().cloned().collect();
    for name in names {
        if let Some(mut body) = program.fn_bodies.remove(&name) {
            rewrite(&mut body);
            program.fn_bodies.insert(name, body);
        }
    }
}

fn rewrite(e: &mut Expr) {
    // Recurse first (post-order).
    match e {
        Expr::Spanned(_, inner) => rewrite(inner),
        Expr::If { cond, then, else_ } => {
            rewrite(cond); rewrite(then); rewrite(else_);
        }
        Expr::Let { value, body, .. } => { rewrite(value); rewrite(body); }
        Expr::Assign { value, .. } => rewrite(value),
        Expr::BinOp { lhs, rhs, .. } => { rewrite(lhs); rewrite(rhs); }
        Expr::Not(x) | Expr::Deref(x) | Expr::Throw(x) | Expr::Field(x, _)
            => rewrite(x),
        Expr::Call { args, .. } | Expr::Variant { args, .. } | Expr::Spawn(_, args)
            => { for a in args { rewrite(a); } }
        Expr::Apply(c, args) => {
            rewrite(c);
            for a in args { rewrite(a); }
        }
        Expr::RecordLit { fields, .. } => {
            for (_, v) in fields { rewrite(v); }
        }
        Expr::Match { scrutinee, arms } => {
            rewrite(scrutinee);
            for arm in arms { rewrite(&mut arm.body); }
        }
        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) => {
            for i in items { rewrite(i); }
        }
        Expr::MakeClosure { captures, .. } => {
            for c in captures { rewrite(c); }
        }
        Expr::DictEntry { key, .. } => rewrite(key),
        Expr::SlotInsert { value, .. } => rewrite(value),
        Expr::For { iter, body, .. } => { rewrite(iter); rewrite(body); }
        Expr::Lambda(_, body) => rewrite(body),
        _ => {}
    }

    // Collapse dead Let at this level.
    let collapse = if let Expr::Let { name, value, body, .. } = e {
        if is_pure(value) && !references(body, name) {
            Some(std::mem::replace(body.as_mut(), Expr::UnitLit))
        } else { None }
    } else { None };
    if let Some(body) = collapse {
        *e = body;
    }
}

fn is_pure(e: &Expr) -> bool {
    match e.peel() {
        Expr::IntLit(_) | Expr::BoolLit(_) | Expr::StringLit(_) | Expr::UnitLit
        | Expr::Var(_) | Expr::Borrow(_) | Expr::EnvLoad(_) => true,
        Expr::BinOp { lhs, rhs, .. } => is_pure(lhs) && is_pure(rhs),
        Expr::Not(x) | Expr::Deref(x) => is_pure(x),
        Expr::Field(recv, _) => is_pure(recv),
        Expr::If { cond, then, else_ } =>
            is_pure(cond) && is_pure(then) && is_pure(else_),
        _ => false,
    }
}

fn references(e: &Expr, name: &str) -> bool {
    match e.peel() {
        Expr::Var(n) | Expr::Borrow(n) => n == name,
        Expr::If { cond, then, else_ } =>
            references(cond, name) || references(then, name) || references(else_, name),
        Expr::Let { value, body, .. } =>
            references(value, name) || references(body, name),
        Expr::Assign { target, value } =>
            target == name || references(value, name),
        Expr::BinOp { lhs, rhs, .. } =>
            references(lhs, name) || references(rhs, name),
        Expr::Not(x) | Expr::Deref(x) | Expr::Throw(x) | Expr::Field(x, _) =>
            references(x, name),
        Expr::Call { args, .. } | Expr::Spawn(_, args) | Expr::Variant { args, .. } =>
            args.iter().any(|a| references(a, name)),
        Expr::Apply(c, args) =>
            references(c, name) || args.iter().any(|a| references(a, name)),
        Expr::RecordLit { fields, .. } =>
            fields.iter().any(|(_, v)| references(v, name)),
        Expr::Match { scrutinee, arms } =>
            references(scrutinee, name)
                || arms.iter().any(|a| references(&a.body, name)),
        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) =>
            items.iter().any(|i| references(i, name)),
        Expr::MakeClosure { captures, .. } =>
            captures.iter().any(|c| references(c, name)),
        Expr::DictEntry { dict, key } => dict == name || references(key, name),
        Expr::SlotInsert { slot, value } => slot == name || references(value, name),
        Expr::For { iter, body, .. } =>
            references(iter, name) || references(body, name),
        Expr::Lambda(_, body) => references(body, name),
        _ => false,
    }
}
