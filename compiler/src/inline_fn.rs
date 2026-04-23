//! Small-fn inlining pass.
//!
//! Identifies fns whose body is a "pure single-expression" —
//! literal, Var, or BinOp/Call/Variant over simple parts — and
//! at each Call site where every argument is also pure (literal
//! or Var), substitutes the body with params replaced by args.
//! Phase 1's accumulator-passing transform creates
//! `fn F(n) { F__acc(n, 0) }`-style trampolines that are exactly
//! the shape this pass targets: each recursive F call through
//! the wrapper becomes a direct F__acc call.
//!
//! Scope deliberately narrow:
//!   - Fn body must pass `is_trivial_body`: no Let, no Seq, no
//!     closure, no side-effecting Call (we allow direct Calls
//!     to other fns, assuming the callee itself is pure or idem-
//!     potent enough that duplicating it is fine — recursive
//!     calls are protected by `is_self_recursive`).
//!   - Call args must pass `is_pure_arg`: IntLit / BoolLit /
//!     StringLit / UnitLit / Var / Borrow. No side effects or
//!     allocation when duplicated.
//!   - The fn must not be self-recursive (would infinite-loop).
//!   - Skip "main" and the C-ABI entry.

use ember_checker::ast::{Expr, Program};
use std::collections::{HashMap, HashSet};

pub fn transform(program: &mut Program) {
    // 1) Identify inlinable fns. Collect (name, params, body) for
    //    each one whose body is trivial + non-recursive.
    let mut candidates: HashMap<String, (Vec<String>, Expr)> = HashMap::new();
    for (name, body) in &program.fn_bodies {
        if name == "main" || name == "__ember_main" { continue; }
        if is_self_recursive(name, body) { continue; }
        if !is_trivial_body(body) { continue; }
        let sig = match program.fns.get(name) { Some(s) => s, None => continue };
        let params: Vec<String> = sig.params.iter().map(|(n, _)| n.clone()).collect();
        candidates.insert(name.clone(), (params, body.clone()));
    }

    if candidates.is_empty() { return; }

    // 2) Walk every fn body (including non-candidate ones) and
    //    inline eligible Call sites.
    let names: Vec<String> = program.fn_bodies.keys().cloned().collect();
    for name in names {
        if let Some(mut body) = program.fn_bodies.remove(&name) {
            inline_calls(&mut body, &candidates);
            program.fn_bodies.insert(name, body);
        }
    }
}

fn is_self_recursive(name: &str, e: &Expr) -> bool {
    match e.peel() {
        Expr::Call { f, args } =>
            f == name || args.iter().any(|a| is_self_recursive(name, a)),
        Expr::If { cond, then, else_ } =>
            is_self_recursive(name, cond)
                || is_self_recursive(name, then)
                || is_self_recursive(name, else_),
        Expr::Let { value, body, .. } =>
            is_self_recursive(name, value) || is_self_recursive(name, body),
        Expr::Assign { value, .. } => is_self_recursive(name, value),
        Expr::BinOp { lhs, rhs, .. } =>
            is_self_recursive(name, lhs) || is_self_recursive(name, rhs),
        Expr::Not(x) | Expr::Deref(x) | Expr::Throw(x) | Expr::Field(x, _) =>
            is_self_recursive(name, x),
        Expr::Variant { args, .. } | Expr::Spawn(_, args) =>
            args.iter().any(|a| is_self_recursive(name, a)),
        Expr::Apply(c, args) =>
            is_self_recursive(name, c) || args.iter().any(|a| is_self_recursive(name, a)),
        Expr::RecordLit { fields, .. } =>
            fields.iter().any(|(_, v)| is_self_recursive(name, v)),
        Expr::Match { scrutinee, arms } =>
            is_self_recursive(name, scrutinee)
                || arms.iter().any(|a| is_self_recursive(name, &a.body)),
        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) =>
            items.iter().any(|i| is_self_recursive(name, i)),
        Expr::MakeClosure { captures, .. } =>
            captures.iter().any(|c| is_self_recursive(name, c)),
        Expr::DictEntry { key, .. } => is_self_recursive(name, key),
        Expr::SlotInsert { value, .. } => is_self_recursive(name, value),
        Expr::For { iter, body, .. } =>
            is_self_recursive(name, iter) || is_self_recursive(name, body),
        Expr::Lambda(_, body) => is_self_recursive(name, body),
        _ => false,
    }
}

fn is_trivial_body(e: &Expr) -> bool {
    match e.peel() {
        Expr::IntLit(_) | Expr::BoolLit(_) | Expr::StringLit(_) | Expr::UnitLit
        | Expr::Var(_) | Expr::Borrow(_) => true,
        Expr::BinOp { lhs, rhs, .. } =>
            is_trivial_body(lhs) && is_trivial_body(rhs),
        Expr::Call { args, .. } =>
            args.iter().all(is_trivial_body),
        Expr::Variant { args, .. } =>
            args.iter().all(is_trivial_body),
        Expr::Field(recv, _) => is_trivial_body(recv),
        Expr::Not(x) | Expr::Deref(x) => is_trivial_body(x),
        Expr::If { cond, then, else_ } =>
            is_trivial_body(cond) && is_trivial_body(then) && is_trivial_body(else_),
        _ => false,
    }
}

fn is_pure_arg(e: &Expr) -> bool {
    matches!(e.peel(),
        Expr::IntLit(_) | Expr::BoolLit(_) | Expr::StringLit(_) | Expr::UnitLit
        | Expr::Var(_) | Expr::Borrow(_))
}

/// Walk `e`, substituting eligible Call sites with inlined bodies.
/// Post-order so a Call inside an inlined body also gets considered
/// for inlining on the resulting expression.
fn inline_calls(e: &mut Expr, cands: &HashMap<String, (Vec<String>, Expr)>) {
    // Recurse first.
    match e {
        Expr::Spanned(_, inner) => inline_calls(inner, cands),
        Expr::If { cond, then, else_ } => {
            inline_calls(cond, cands);
            inline_calls(then, cands);
            inline_calls(else_, cands);
        }
        Expr::Let { value, body, .. } => {
            inline_calls(value, cands);
            inline_calls(body, cands);
        }
        Expr::Assign { value, .. } => inline_calls(value, cands),
        Expr::BinOp { lhs, rhs, .. } => {
            inline_calls(lhs, cands);
            inline_calls(rhs, cands);
        }
        Expr::Not(x) | Expr::Deref(x) | Expr::Throw(x) | Expr::Field(x, _)
            => inline_calls(x, cands),
        Expr::Call { args, .. } | Expr::Variant { args, .. } | Expr::Spawn(_, args)
            => { for a in args { inline_calls(a, cands); } }
        Expr::Apply(c, args) => {
            inline_calls(c, cands);
            for a in args { inline_calls(a, cands); }
        }
        Expr::RecordLit { fields, .. } => {
            for (_, v) in fields { inline_calls(v, cands); }
        }
        Expr::Match { scrutinee, arms } => {
            inline_calls(scrutinee, cands);
            for arm in arms { inline_calls(&mut arm.body, cands); }
        }
        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) => {
            for i in items { inline_calls(i, cands); }
        }
        Expr::MakeClosure { captures, .. } => {
            for c in captures { inline_calls(c, cands); }
        }
        Expr::DictEntry { key, .. } => inline_calls(key, cands),
        Expr::SlotInsert { value, .. } => inline_calls(value, cands),
        Expr::For { iter, body, .. } => {
            inline_calls(iter, cands);
            inline_calls(body, cands);
        }
        Expr::Lambda(_, body) => inline_calls(body, cands),
        _ => {}
    }

    // Apply inlining at this node.
    let replace = if let Expr::Call { f, args } = e {
        if let Some((params, body)) = cands.get(f) {
            if params.len() == args.len() && args.iter().all(is_pure_arg) {
                let subst: HashMap<String, Expr> = params.iter().cloned()
                    .zip(args.iter().cloned()).collect();
                let mut cloned = body.clone();
                substitute(&mut cloned, &subst, &mut HashSet::new());
                // Recurse once more in case the inlined body
                // itself contains a Call that's also inlinable.
                inline_calls(&mut cloned, cands);
                Some(cloned)
            } else { None }
        } else { None }
    } else { None };
    if let Some(new_e) = replace {
        *e = new_e;
    }
}

/// Public alias so sibling inline passes (see `inline_let.rs`'s
/// record-destructure inlining) can reuse the same substitution
/// logic without re-implementing shadowing.
pub fn substitute_public(
    e: &mut Expr,
    subst: &HashMap<String, Expr>,
    shadowed: &mut HashSet<String>,
) {
    substitute(e, subst, shadowed);
}

/// Replace every free `Var(p)` in `e` with `args[p]`. Respects
/// inner bindings that shadow a param name (Lets, Match arms,
/// Lambdas, For loops) via the `shadowed` set.
fn substitute(e: &mut Expr, subst: &HashMap<String, Expr>, shadowed: &mut HashSet<String>) {
    match e {
        Expr::Spanned(_, inner) => substitute(inner, subst, shadowed),
        Expr::Var(n) => {
            if !shadowed.contains(n) {
                if let Some(replacement) = subst.get(n) {
                    *e = replacement.clone();
                }
            }
        }
        Expr::Borrow(n) => {
            if !shadowed.contains(n) {
                if let Some(Expr::Var(other)) = subst.get(n) {
                    *n = other.clone();
                }
            }
        }
        Expr::If { cond, then, else_ } => {
            substitute(cond, subst, shadowed);
            substitute(then, subst, shadowed);
            substitute(else_, subst, shadowed);
        }
        Expr::Let { name, value, body, .. } => {
            substitute(value, subst, shadowed);
            let inserted = shadowed.insert(name.clone());
            substitute(body, subst, shadowed);
            if inserted { shadowed.remove(name); }
        }
        Expr::Assign { target: _, value } => substitute(value, subst, shadowed),
        Expr::BinOp { lhs, rhs, .. } => {
            substitute(lhs, subst, shadowed);
            substitute(rhs, subst, shadowed);
        }
        Expr::Not(x) | Expr::Deref(x) | Expr::Throw(x) | Expr::Field(x, _)
            => substitute(x, subst, shadowed),
        Expr::Call { args, .. } | Expr::Variant { args, .. } | Expr::Spawn(_, args)
            => { for a in args { substitute(a, subst, shadowed); } }
        Expr::Apply(c, args) => {
            substitute(c, subst, shadowed);
            for a in args { substitute(a, subst, shadowed); }
        }
        Expr::RecordLit { fields, .. } => {
            for (_, v) in fields { substitute(v, subst, shadowed); }
        }
        Expr::Match { scrutinee, arms } => {
            substitute(scrutinee, subst, shadowed);
            // Conservative: arm pattern bindings may shadow; for v1
            // we just block substitution inside arms entirely if
            // the pattern might bind. This makes the transform miss
            // some opportunities but stays sound.
            for arm in arms {
                let mut local = shadowed.clone();
                pattern_bindings(&arm.pat, &mut local);
                substitute(&mut arm.body, subst, &mut local);
            }
        }
        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items)
            => { for i in items { substitute(i, subst, shadowed); } }
        Expr::MakeClosure { captures, .. } => {
            for c in captures { substitute(c, subst, shadowed); }
        }
        Expr::DictEntry { key, .. } => substitute(key, subst, shadowed),
        Expr::SlotInsert { value, .. } => substitute(value, subst, shadowed),
        Expr::For { var, iter, body, .. } => {
            substitute(iter, subst, shadowed);
            let inserted = shadowed.insert(var.clone());
            substitute(body, subst, shadowed);
            if inserted { shadowed.remove(var); }
        }
        Expr::Lambda(params, body) => {
            let mut local = shadowed.clone();
            for (p, _) in params { local.insert(p.clone()); }
            substitute(body, subst, &mut local);
        }
        _ => {}
    }
}

fn pattern_bindings(p: &ember_checker::ast::Pattern, into: &mut HashSet<String>) {
    use ember_checker::ast::Pattern as P;
    match p {
        P::Bind(n) => { into.insert(n.clone()); }
        P::Variant { sub, .. } | P::Tuple(sub) | P::List(sub) => {
            for sp in sub { pattern_bindings(sp, into); }
        }
        P::Record { fields, .. } => {
            for (_, sp) in fields { pattern_bindings(sp, into); }
        }
        _ => {}
    }
}
