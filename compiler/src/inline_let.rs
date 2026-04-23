//! Let-based peephole rewrites.
//!
//! ## Variant (sum): let-match inlining
//!
//! `let x = Variant(...); match x { ... }` → `match Variant(...) { ... }`
//! when the arms don't reference x. Phase 6's try_stack_variant
//! then stack-allocates the sum block.
//!
//! ## Record: let-destructure inlining
//!
//! `let p = Point(x: EX, y: EY); match p { Point { x: a, y: b } => body }`
//! → substitute `a → EX`, `b → EY` directly into `body`. The
//! RecordLit allocation + match field-loads disappear entirely.
//! Fully analogous to SROA ("scalar replacement of aggregates")
//! but scoped narrowly so we don't need full dataflow analysis.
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

    // Peephole (variant): `let x = Variant(...); <body>` where
    // the body references `x` exactly once, as a Match scrutinee.
    // Swap the Variant into that match's scrutinee and drop the
    // Let. The body can be arbitrarily nested (more Lets, Seqs,
    // Ifs) around the match, as long as no other path references x.
    //
    // Peephole (record): same shape but with RecordLit + a
    // Pattern::Record arm — we substitute the arm's field
    // bindings with the RecordLit field exprs and drop the Let +
    // the Match entirely. Cheaper than routing through a heap
    // record just to immediately tear it apart.
    let rewrite_self = if let Expr::Let { name, value, body, .. } = e {
        match value.peel() {
            Expr::Variant { .. } => {
                if count_refs(body, name) == 1
                    && try_swap_match_scrutinee(body, name, value).is_some()
                {
                    Some(std::mem::replace(body.as_mut(), Expr::UnitLit))
                } else { None }
            }
            Expr::RecordLit { ty: rec_ty, fields: rec_fields } => {
                // First: try match-destructure inlining (single
                // scrutinee use with Pattern::Record).
                if count_refs(body, name) == 1 {
                    if let Some(out) = try_inline_record_destructure(
                        body, name, rec_ty, rec_fields)
                    {
                        Some(out)
                    } else if only_field_reads(body, name) {
                        Some(inline_field_reads(body, name, rec_fields))
                    } else { None }
                } else if only_field_reads(body, name) {
                    // Field-read SROA. Every use of `name` is a
                    // `.field` access, so inline each access with
                    // the corresponding RecordLit field value and
                    // drop the Let + the record. Hits the common
                    // pattern `let p = Point(x: a, y: b); p.x + p.y`.
                    Some(inline_field_reads(body, name, rec_fields))
                } else { None }
            }
            _ => None,
        }
    } else { None };
    if let Some(new_body) = rewrite_self {
        *e = new_body;
    }
}

/// Find a `match <Var(name)> { Type { fa: Bind(a), fb: Bind(b), .. } => body }`
/// inside `host` and, if found, inline it: drop the match, turn the
/// enclosing let into just the substituted body with arm bindings
/// replaced by the record literal's field expressions.
///
/// Only handles the single-arm Pattern::Record case (what Phase 13
/// accepts). Returns the rewritten top-level expression, or None
/// if the shape doesn't fit.
fn try_inline_record_destructure(
    host: &mut Expr,
    name: &str,
    rec_ty: &str,
    rec_fields: &[(String, Expr)],
) -> Option<Expr> {
    // Locate the single match on Var(name) and verify its arm is a
    // Pattern::Record matching our type.
    use ember_checker::ast::Pattern;
    let replace = find_record_match(host, name, rec_ty)?;
    let (scrutinee_parent_path, arm_pat_fields, mut arm_body) = replace;

    // Build substitution map: arm-binding-name → field expression.
    let mut subst: std::collections::HashMap<String, Expr> =
        std::collections::HashMap::new();
    for (pat_fname, pat_sub) in &arm_pat_fields {
        // The RecordLit side gives the value for this field.
        let val = rec_fields.iter()
            .find(|(n, _)| n == pat_fname)
            .map(|(_, v)| v.clone())?;
        // Only Bind + Wild are supported (matches Phase 13).
        match pat_sub {
            Pattern::Bind(n) => { subst.insert(n.clone(), val); }
            Pattern::Wild => {}
            _ => return None,
        }
    }

    // Substitute the bindings into the arm body.
    let mut shadowed: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    crate::inline_fn::substitute_public(&mut arm_body, &subst, &mut shadowed);

    // Replace the match site (inside `host`) with the substituted
    // arm body, then return the whole mutated host as the new
    // enclosing expression (dropping the Let wrapper).
    splice_at_path(host, &scrutinee_parent_path, arm_body);
    Some(std::mem::replace(host, Expr::UnitLit))
}

/// Path from `host` to the Match expression we want to replace,
/// encoded as a sequence of child indices. We walk `host` to find
/// the unique Match {scrutinee: Var(name), arms: [Record{ty:rec_ty, ..}]}
/// and return (path, arm_fields, arm_body). `path` isn't used
/// lexically in my stubbed implementation — I just re-walk host to
/// mutate the same spot. Keeping the signature simple for v1.
fn find_record_match(
    host: &mut Expr,
    name: &str,
    rec_ty: &str,
) -> Option<(Vec<()>, Vec<(String, ember_checker::ast::Pattern)>, Expr)> {
    use ember_checker::ast::Pattern;
    // Walk and grab the match shape (without mutating yet).
    let m = find_match_scrutinee_of_type(host, name, rec_ty)?;
    let (arm_fields, arm_body) = m;
    // Sanity: arm pattern fields are cloned; `splice_at_path` does
    // the actual replacement on a second walk.
    Some((vec![], arm_fields, arm_body))
}

fn find_match_scrutinee_of_type(
    e: &mut Expr,
    name: &str,
    rec_ty: &str,
) -> Option<(Vec<(String, ember_checker::ast::Pattern)>, Expr)> {
    use ember_checker::ast::Pattern;
    match e {
        Expr::Spanned(_, inner) => find_match_scrutinee_of_type(inner, name, rec_ty),
        Expr::Match { scrutinee, arms } => {
            if matches!(scrutinee.peel(), Expr::Var(n) if n == name)
                && arms.len() == 1
            {
                if let Pattern::Record { ty, fields } = &arms[0].pat {
                    if ty == rec_ty {
                        return Some((fields.clone(), arms[0].body.clone()));
                    }
                }
            }
            find_match_scrutinee_of_type(scrutinee, name, rec_ty)
                .or_else(|| arms.iter_mut()
                    .find_map(|a| find_match_scrutinee_of_type(&mut a.body, name, rec_ty)))
        }
        Expr::Let { value, body, .. } => {
            find_match_scrutinee_of_type(value, name, rec_ty)
                .or_else(|| find_match_scrutinee_of_type(body, name, rec_ty))
        }
        Expr::If { cond, then, else_ } => {
            find_match_scrutinee_of_type(cond, name, rec_ty)
                .or_else(|| find_match_scrutinee_of_type(then, name, rec_ty))
                .or_else(|| find_match_scrutinee_of_type(else_, name, rec_ty))
        }
        Expr::Seq(items) => {
            for i in items {
                if let Some(r) = find_match_scrutinee_of_type(i, name, rec_ty) {
                    return Some(r);
                }
            }
            None
        }
        _ => None,
    }
}

/// Walk `host` again and replace the Match on `name` with
/// `replacement`.
fn splice_at_path(host: &mut Expr, _path: &[()], replacement: Expr) {
    splice_match_on(host, replacement);
}

fn splice_match_on(e: &mut Expr, mut replacement: Expr) -> Option<Expr> {
    match e {
        Expr::Spanned(_, inner) => splice_match_on(inner, replacement),
        Expr::Match { .. } => {
            // Replace THIS match with the replacement. Signal "done"
            // by returning None.
            *e = replacement;
            None
        }
        Expr::Let { value, body, .. } => {
            if let Some(r) = splice_match_on(value, replacement) {
                splice_match_on(body, r)
            } else { None }
        }
        Expr::If { cond, then, else_ } => {
            if let Some(r) = splice_match_on(cond, replacement) {
                if let Some(r) = splice_match_on(then, r) {
                    splice_match_on(else_, r)
                } else { None }
            } else { None }
        }
        Expr::Seq(items) => {
            for i in items.iter_mut() {
                if let Some(r) = splice_match_on(i, replacement) {
                    replacement = r;
                } else { return None; }
            }
            Some(replacement)
        }
        _ => Some(replacement),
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

/// True if every free reference to `name` in `e` is of the form
/// `Expr::Field(Var(name), _)`. Bare `Var(name)` disqualifies,
/// as does any use in a position that would escape the record
/// (Call arg, Spawn, Variant payload, RecordLit field, Assign
/// value, Closure capture, etc.). Conservative — returns false
/// the moment any non-field use is seen.
fn only_field_reads(e: &Expr, name: &str) -> bool {
    // Strip Spanned first.
    let e = e.peel();
    // `x.f` with inner `Var(x)` is OK at this level — but the
    // Field receiver might itself be a non-var expression that
    // *contains* Var(name), in which case it'd escape. Handle
    // the Field-Var case specially; any other use of Var(name)
    // is escape.
    fn walk(e: &Expr, name: &str) -> bool {
        match e.peel() {
            // Allowed: `Var(name).field`. Recurse into nothing
            // further — the Var position is accounted for.
            Expr::Field(recv, _)
                if matches!(recv.peel(), Expr::Var(n) if n == name) => true,
            // Disallowed bare reference or Borrow.
            Expr::Var(n) | Expr::Borrow(n) => n != name,
            // Recurse through composite expressions; bare Var(name)
            // anywhere inside them counts as escape.
            Expr::Field(recv, _) => walk(recv, name),
            Expr::If { cond, then, else_ } =>
                walk(cond, name) && walk(then, name) && walk(else_, name),
            Expr::Let { value, body, .. } =>
                walk(value, name) && walk(body, name),
            Expr::Assign { target, value } =>
                target != name && walk(value, name),
            Expr::BinOp { lhs, rhs, .. } =>
                walk(lhs, name) && walk(rhs, name),
            Expr::Not(x) | Expr::Deref(x) | Expr::Throw(x) => walk(x, name),
            Expr::Call { args, .. } | Expr::Spawn(_, args)
            | Expr::Variant { args, .. } =>
                args.iter().all(|a| walk(a, name)),
            Expr::Apply(c, args) =>
                walk(c, name) && args.iter().all(|a| walk(a, name)),
            Expr::RecordLit { fields, .. } =>
                fields.iter().all(|(_, v)| walk(v, name)),
            Expr::Match { scrutinee, arms } =>
                walk(scrutinee, name)
                    && arms.iter().all(|a| walk(&a.body, name)),
            Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) =>
                items.iter().all(|i| walk(i, name)),
            Expr::MakeClosure { captures, .. } =>
                captures.iter().all(|c| walk(c, name)),
            Expr::DictEntry { dict, key } =>
                dict != name && walk(key, name),
            Expr::SlotInsert { slot, value } =>
                slot != name && walk(value, name),
            Expr::For { iter, body, .. } =>
                walk(iter, name) && walk(body, name),
            Expr::Lambda(_, body) => walk(body, name),
            _ => true,
        }
    }
    walk(e, name)
}

/// Inline-rewrite `*body` by substituting each `Var(name).field`
/// expression with the corresponding RecordLit field value.
/// Returns the new top-level expression (caller replaces the
/// enclosing Let wrapper with this).
fn inline_field_reads(
    body: &mut Box<Expr>,
    name: &str,
    rec_fields: &[(String, Expr)],
) -> Expr {
    let mut fld_map: std::collections::HashMap<String, Expr> =
        std::collections::HashMap::new();
    for (fname, fval) in rec_fields {
        fld_map.insert(fname.clone(), fval.clone());
    }
    let mut out = (**body).clone();
    substitute_field_reads(&mut out, name, &fld_map,
        &mut std::collections::HashSet::new());
    out
}

/// Post-order walk: whenever we see `Field(Var(name), fname)`,
/// replace it with the field's value expression. Shadowing of
/// `name` by inner Lets is honored via the `shadowed` set.
fn substitute_field_reads(
    e: &mut Expr,
    name: &str,
    fld_map: &std::collections::HashMap<String, Expr>,
    shadowed: &mut std::collections::HashSet<String>,
) {
    use ember_checker::ast::Pattern;
    // Peel Spanned by recursing into inner first, but we also need
    // to potentially replace the Spanned wrapper's inner itself.
    let replace = match e {
        Expr::Spanned(_, inner) => {
            substitute_field_reads(inner, name, fld_map, shadowed);
            None
        }
        Expr::Field(recv, fname) => {
            // Recurse into recv first so nested Var.field patterns
            // (if any) get handled.
            substitute_field_reads(recv, name, fld_map, shadowed);
            if !shadowed.contains(name)
                && matches!(recv.peel(), Expr::Var(n) if n == name)
            {
                fld_map.get(fname).cloned()
            } else { None }
        }
        Expr::If { cond, then, else_ } => {
            substitute_field_reads(cond, name, fld_map, shadowed);
            substitute_field_reads(then, name, fld_map, shadowed);
            substitute_field_reads(else_, name, fld_map, shadowed);
            None
        }
        Expr::Let { name: ln, value, body, .. } => {
            substitute_field_reads(value, name, fld_map, shadowed);
            let inserted = if ln == name { shadowed.insert(ln.clone()) } else { false };
            substitute_field_reads(body, name, fld_map, shadowed);
            if inserted { shadowed.remove(ln); }
            None
        }
        Expr::Assign { value, .. } => {
            substitute_field_reads(value, name, fld_map, shadowed);
            None
        }
        Expr::BinOp { lhs, rhs, .. } => {
            substitute_field_reads(lhs, name, fld_map, shadowed);
            substitute_field_reads(rhs, name, fld_map, shadowed);
            None
        }
        Expr::Not(x) | Expr::Deref(x) | Expr::Throw(x) => {
            substitute_field_reads(x, name, fld_map, shadowed);
            None
        }
        Expr::Call { args, .. } | Expr::Variant { args, .. } | Expr::Spawn(_, args) => {
            for a in args { substitute_field_reads(a, name, fld_map, shadowed); }
            None
        }
        Expr::Apply(c, args) => {
            substitute_field_reads(c, name, fld_map, shadowed);
            for a in args { substitute_field_reads(a, name, fld_map, shadowed); }
            None
        }
        Expr::RecordLit { fields, .. } => {
            for (_, v) in fields { substitute_field_reads(v, name, fld_map, shadowed); }
            None
        }
        Expr::Match { scrutinee, arms } => {
            substitute_field_reads(scrutinee, name, fld_map, shadowed);
            for arm in arms {
                let mut local = shadowed.clone();
                collect_pattern_bindings_into(&arm.pat, &mut local);
                substitute_field_reads(&mut arm.body, name, fld_map, &mut local);
            }
            None
        }
        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) => {
            for i in items { substitute_field_reads(i, name, fld_map, shadowed); }
            None
        }
        Expr::MakeClosure { captures, .. } => {
            for c in captures { substitute_field_reads(c, name, fld_map, shadowed); }
            None
        }
        Expr::DictEntry { key, .. } => {
            substitute_field_reads(key, name, fld_map, shadowed);
            None
        }
        Expr::SlotInsert { value, .. } => {
            substitute_field_reads(value, name, fld_map, shadowed);
            None
        }
        Expr::For { var, iter, body, .. } => {
            substitute_field_reads(iter, name, fld_map, shadowed);
            let inserted = if var == name { shadowed.insert(var.clone()) } else { false };
            substitute_field_reads(body, name, fld_map, shadowed);
            if inserted { shadowed.remove(var); }
            None
        }
        Expr::Lambda(params, body) => {
            let was_shadowed = shadowed.contains(name);
            if params.iter().any(|(p, _)| p == name) && !was_shadowed {
                shadowed.insert(name.to_string());
                substitute_field_reads(body, name, fld_map, shadowed);
                shadowed.remove(name);
            } else {
                substitute_field_reads(body, name, fld_map, shadowed);
            }
            None
        }
        _ => None,
    };
    if let Some(new_e) = replace {
        *e = new_e;
    }
    // Strip the Pattern import warning.
    let _ = std::marker::PhantomData::<Pattern>;
}

fn collect_pattern_bindings_into(
    p: &ember_checker::ast::Pattern,
    into: &mut std::collections::HashSet<String>,
) {
    use ember_checker::ast::Pattern as P;
    match p {
        P::Bind(n) => { into.insert(n.clone()); }
        P::Variant { sub, .. } | P::Tuple(sub) | P::List(sub) => {
            for sp in sub { collect_pattern_bindings_into(sp, into); }
        }
        P::Record { fields, .. } => {
            for (_, sp) in fields { collect_pattern_bindings_into(sp, into); }
        }
        _ => {}
    }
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
