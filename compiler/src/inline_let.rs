//! Let-match inlining: `let x = Variant(...); match x { ... }` →
//! `match Variant(...) { ... }` when the arms don't reference x.
//!
//! This is the "escape analysis starter": it makes the Phase 6
//! stack-variant peephole reachable through an intermediate Let
//! binding. Without the pass, a common idiom like
//!
//!     let r = Option::Some(42)
//!     match r { .Some(n) => n, .None => 0 }
//!
//! heap-allocates the sum at the Let and then pattern-matches on
//! the pointer. With the pass, it rewrites to the equivalent
//! direct-match form, which lower_match's try_stack_variant
//! detects and stack-allocates instead.
//!
//! Scope is intentionally narrow: value must be a fresh Variant
//! expression (peeled), body must be a Match whose scrutinee is
//! exactly Var(name), and the arm bodies must not reference
//! Var(name). Anything more general lives in a full escape-
//! analysis pass (which would need to walk nested Lets and prove
//! the bound name doesn't escape into a Call / RecordLit / Array
//! / etc.).

use ember_checker::ast::{Expr, Program};

pub fn transform(program: &mut Program) {
    let bodies: Vec<String> = program.fn_bodies.keys().cloned().collect();
    for name in bodies {
        if let Some(mut body) = program.fn_bodies.remove(&name) {
            rewrite(&mut body);
            program.fn_bodies.insert(name, body);
        }
    }
}

fn rewrite(e: &mut Expr) {
    // Walk the whole tree first — we want nested lets/matches to
    // be rewritten from the bottom up, so an inner `let x = Variant;
    // match x {...}` collapses before its outer context decides
    // whether the outer name escapes.
    match e {
        Expr::Spanned(_, inner) => rewrite(inner),
        Expr::If { cond, then, else_ } => {
            rewrite(cond); rewrite(then); rewrite(else_);
        }
        Expr::Let { value, body, .. } => {
            rewrite(value); rewrite(body);
        }
        Expr::Assign { value, .. } => rewrite(value),
        Expr::BinOp { lhs, rhs, .. } => { rewrite(lhs); rewrite(rhs); }
        Expr::Not(x) | Expr::Deref(x) | Expr::Throw(x) | Expr::Field(x, _)
            => rewrite(x),
        Expr::Call { args, .. } | Expr::Spawn(_, args) | Expr::Variant { args, .. }
            => { for a in args { rewrite(a); } }
        Expr::Apply(callee, args) => {
            rewrite(callee);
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

    // Peephole: `let x = Variant(...); <body>` where the body
    // references `x` exactly once, as a Match scrutinee. Swap the
    // Variant into that match's scrutinee and drop the Let. The
    // body can be arbitrarily nested (more Lets, Seqs, Ifs)
    // around the match, as long as no other path references x.
    let rewrite_self = if let Expr::Let { name, value, body, .. } = e {
        if matches!(value.peel(), Expr::Variant { .. }) {
            let total = count_refs(body, name);
            if total == 1 {
                // Exactly one use; check if it's a match scrutinee.
                if let Some(()) = try_swap_match_scrutinee(body, name, value) {
                    // body has been mutated; we drop the Let
                    // wrapper by replacing *e with *body.
                    Some(std::mem::replace(
                        body.as_mut(),
                        Expr::UnitLit,
                    ))
                } else { None }
            } else { None }
        } else { None }
    } else { None };
    if let Some(new_body) = rewrite_self {
        *e = new_body;
    }
}

/// Count free references to `name` in `e` (Var + Borrow + Assign-target +
/// DictEntry/SlotInsert-target). Pattern-bound shadowing isn't modeled
/// precisely — conservative overcounting just prevents the transform
/// from firing, which is fine.
fn count_refs(e: &Expr, name: &str) -> usize {
    match e.peel() {
        Expr::Var(n) | Expr::Borrow(n) => if n == name { 1 } else { 0 },
        Expr::If { cond, then, else_ } =>
            count_refs(cond, name) + count_refs(then, name) + count_refs(else_, name),
        Expr::Let { value, body, .. } =>
            count_refs(value, name) + count_refs(body, name),
        Expr::Assign { target, value } =>
            (if target == name { 1 } else { 0 }) + count_refs(value, name),
        Expr::BinOp { lhs, rhs, .. } =>
            count_refs(lhs, name) + count_refs(rhs, name),
        Expr::Not(x) | Expr::Deref(x) | Expr::Throw(x) | Expr::Field(x, _) =>
            count_refs(x, name),
        Expr::Call { args, .. } | Expr::Spawn(_, args) | Expr::Variant { args, .. } =>
            args.iter().map(|a| count_refs(a, name)).sum(),
        Expr::Apply(c, args) =>
            count_refs(c, name) + args.iter().map(|a| count_refs(a, name)).sum::<usize>(),
        Expr::RecordLit { fields, .. } =>
            fields.iter().map(|(_, v)| count_refs(v, name)).sum(),
        Expr::Match { scrutinee, arms } =>
            count_refs(scrutinee, name) + arms.iter().map(|a| count_refs(&a.body, name)).sum::<usize>(),
        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) =>
            items.iter().map(|i| count_refs(i, name)).sum(),
        Expr::MakeClosure { captures, .. } =>
            captures.iter().map(|c| count_refs(c, name)).sum(),
        Expr::DictEntry { dict, key } =>
            (if dict == name { 1 } else { 0 }) + count_refs(key, name),
        Expr::SlotInsert { slot, value } =>
            (if slot == name { 1 } else { 0 }) + count_refs(value, name),
        Expr::For { iter, body, .. } =>
            count_refs(iter, name) + count_refs(body, name),
        Expr::Lambda(_, body) => count_refs(body, name),
        _ => 0,
    }
}

/// Walk `e`, find the unique Match whose scrutinee is Var(name),
/// and swap the scrutinee with a clone of `new_scrut`. Returns
/// Some(()) on success, None if no such match is reachable or
/// the structure is wrong. Caller has already verified via
/// `count_refs` that name appears exactly once.
fn try_swap_match_scrutinee(
    e: &mut Expr,
    name: &str,
    new_scrut: &Box<Expr>,
) -> Option<()> {
    match e {
        Expr::Spanned(_, inner) => try_swap_match_scrutinee(inner, name, new_scrut),
        Expr::Match { scrutinee, .. } => {
            if matches!(scrutinee.peel(), Expr::Var(n) if n == name) {
                *scrutinee = Box::new((**new_scrut).clone());
                Some(())
            } else {
                try_swap_match_scrutinee(scrutinee, name, new_scrut)
            }
        }
        Expr::Let { value, body, .. } => {
            // At most one of value/body can contain the single ref
            // (by count_refs precondition). Try value first.
            if try_swap_match_scrutinee(value, name, new_scrut).is_some() {
                Some(())
            } else {
                try_swap_match_scrutinee(body, name, new_scrut)
            }
        }
        Expr::If { cond, then, else_ } => {
            try_swap_match_scrutinee(cond, name, new_scrut)
                .or_else(|| try_swap_match_scrutinee(then, name, new_scrut))
                .or_else(|| try_swap_match_scrutinee(else_, name, new_scrut))
        }
        Expr::Seq(items) => {
            for i in items {
                if try_swap_match_scrutinee(i, name, new_scrut).is_some() {
                    return Some(());
                }
            }
            None
        }
        Expr::BinOp { lhs, rhs, .. } => {
            try_swap_match_scrutinee(lhs, name, new_scrut)
                .or_else(|| try_swap_match_scrutinee(rhs, name, new_scrut))
        }
        _ => None,
    }
}

fn is_var(e: &Expr, name: &str) -> bool {
    matches!(e.peel(), Expr::Var(n) if n == name)
}

fn any_ref_to(arms: &[ember_checker::ast::Arm], name: &str) -> bool {
    arms.iter().any(|a| references(&a.body, name))
}

/// True if `name` appears free (non-shadowed) anywhere in `e`.
/// Conservative — we don't track pattern shadows precisely, so a
/// match inside that binds the same name still counts as a
/// reference. That just keeps the transform from firing; safety-
/// preserving.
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
            references(scrutinee, name) || arms.iter().any(|a| references(&a.body, name)),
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
