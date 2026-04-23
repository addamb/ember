//! Closure-lifting pass.
//!
//! Runs between type-checking and codegen. Rewrites every
//! `Expr::Lambda` in the program into:
//!  1. A new top-level fn added to program.fn_bodies + program.fns,
//!     whose signature has an implicit `__env: i64` first parameter
//!     followed by the lambda's original params.
//!  2. An `Expr::MakeClosure { fn_name, captures }` at the original
//!     Lambda's position. At runtime, MakeClosure allocates a heap
//!     env block + a 16-byte fat-pointer block `[fn_ptr, env_ptr]`.
//!
//! ## Capture kinds
//!
//! Each free variable becomes either a ByValue or ByRef capture
//! based on the source-level kind of its outer binding:
//!
//!  - **`let` / param**:  ByValue. Env slot holds the value; reads
//!    inside the closure see a snapshot. Writes and borrows are
//!    rejected with a diagnostic.
//!
//!  - **`var`**:  ByRef. Env slot holds the binding's *address*;
//!    reads dereference, writes store through, borrows reuse the
//!    address directly. Mutations inside the closure propagate out
//!    to the underlying stack slot. This matches the expectation
//!    that `var` means "mutation is intended here."
//!
//! ## Substitution
//!
//! Inside the lifted body, each captured name is replaced with a
//! synthetic local `__cap_{name}_{id}` bound at the top of the
//! body to `EnvLoad(offset)`. For ByRef captures, reads become
//! `Deref(Var(__cap_...))`, writes rewrite the Assign target, and
//! borrows become plain `Var(__cap_...)` (which already yields the
//! address). This keeps codegen uniform — the synthetic binding
//! behaves like an inout parameter.
//!
//! ## Unsupported shapes
//!
//! Borrow or Assign of a ByValue capture errors out with a message
//! suggesting the user mark the outer binding `var`. `dict.entry()`
//! and `slot.insert()` on any capture error out (would need a more
//! specific plumbing; not in v1 scope).

use std::collections::{HashMap, HashSet};

use ember_checker::ast::{Arm, Expr, FnSig, Pattern, Program, Ty};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureKind {
    /// Env holds the value; reads are snapshots.
    ByValue,
    /// Env holds the binding's address; reads dereference, writes
    /// store through, borrows reuse the address.
    ByRef,
}

pub fn lift_closures(program: &mut Program) -> Result<(), String> {
    let fn_names: Vec<String> = program.fn_bodies.keys().cloned().collect();
    let globals: HashSet<String> = program.fns.keys().cloned().collect();
    // Precomputed return-type map so `simple_infer` can classify
    // `Call { f, args }` where `f` is a known global fn. Keyed by
    // fn name; not merged with binding_tys because globals occupy
    // a different namespace (they're not captured as values).
    let global_ret_tys: HashMap<String, Ty> = program.fns.iter()
        .map(|(n, s)| (n.clone(), s.ret.clone()))
        .collect();
    let mut counter: u32 = 0;
    let mut new_defs: Vec<(String, FnSig, Expr)> = Vec::new();

    // Per-fn set of local `var` names that got ref-captured by
    // some closure. The hoist-rewrite pass uses this to move
    // their storage to the heap so escaped closures keep a valid
    // address even after the creating fn returns.
    let mut hoisted_vars: HashMap<String, HashSet<String>> = HashMap::new();

    for name in &fn_names {
        let mut body = program.fn_bodies.get(name).cloned().unwrap();
        let mut mutables: HashSet<String> = HashSet::new();
        let mut ref_captured: HashSet<String> = HashSet::new();
        // Seed binding types with this fn's parameters so a
        // ByValue capture of a param can classify correctly
        // (e.g. a Str param captured by a closure).
        let mut binding_tys: HashMap<String, Ty> = HashMap::new();
        if let Some(sig) = program.fns.get(name) {
            for (pname, pty) in &sig.params {
                binding_tys.insert(pname.clone(), pty.clone());
            }
        }
        let mut line: u32 = 0;
        lift_expr(&mut body, &globals, &global_ret_tys, &mut mutables, &mut ref_captured,
                  &mut binding_tys, &mut counter, &mut line, &mut new_defs)
            .map_err(|e| if line > 0 { format!("line {}: {}", line, e) } else { e })?;
        hoisted_vars.insert(name.clone(), ref_captured);
        program.fn_bodies.insert(name.clone(), body);
    }
    // Defensive fixpoint in case a future change leaves nested
    // lambdas inside a freshly lifted body.
    loop {
        let snapshot: Vec<(String, Expr)> = new_defs.iter()
            .map(|(n, _, b)| (n.clone(), b.clone()))
            .collect();
        let mut any_changed = false;
        for (name, _) in &snapshot {
            if let Some(idx) = new_defs.iter().position(|(n, _, _)| n == name) {
                let mut body = new_defs[idx].2.clone();
                let len_before = new_defs.len();
                let mut mutables: HashSet<String> = HashSet::new();
                let mut ref_captured: HashSet<String> = HashSet::new();
                let mut binding_tys: HashMap<String, Ty> = HashMap::new();
                let mut line: u32 = 0;
                lift_expr(&mut body, &globals, &global_ret_tys, &mut mutables, &mut ref_captured,
                          &mut binding_tys, &mut counter, &mut line, &mut new_defs)
                    .map_err(|e| if line > 0 { format!("line {}: {}", line, e) } else { e })?;
                if new_defs.len() != len_before {
                    any_changed = true;
                }
                new_defs[idx].2 = body;
            }
        }
        if !any_changed { break; }
    }

    for (name, sig, body) in new_defs {
        program.add_fn_def(&name, sig, body);
    }

    // Propagate Let annotations into any nested DictEmpty literals
    // that came out of the parser with `Never`-typed keys/values.
    // The parser has no access to the ann and writes
    // `DictEmpty(Never, Never)` for `{}`; codegen needs the real
    // K type to pick the key-flavor word. This runs BEFORE the
    // hoist rewrite — otherwise a `var`-bound DictEmpty gets
    // wrapped in a `Call` that no longer carries the ann.
    for body in program.fn_bodies.values_mut() {
        propagate_dict_ann(body);
    }
    // Apply the hoist rewrite to every user-level fn body.
    // Lifted fns have no user `var` bindings (only synthetic
    // immutable lets), so skipping them is safe.
    for (fn_name, hoisted) in &hoisted_vars {
        if hoisted.is_empty() { continue; }
        if let Some(body) = program.fn_bodies.get_mut(fn_name) {
            let mut bound: HashSet<String> = HashSet::new();
            hoist_rewrite_expr(body, hoisted, &mut bound);
        }
    }
    Ok(())
}

fn propagate_dict_ann(e: &mut Expr) {
    let e = e.peel_mut();
    match e {
        Expr::Let { ann, value, body, .. } => {
            if let (Some(Ty::Dict(k, v)), Expr::DictEmpty(ek, ev)) =
                (ann.as_ref(), value.as_mut().peel_mut())
            {
                if matches!(ek, Ty::Never) { *ek = (**k).clone(); }
                if matches!(ev, Ty::Never) { *ev = (**v).clone(); }
            }
            propagate_dict_ann(value);
            propagate_dict_ann(body);
        }
        Expr::Apply(callee, args) => {
            propagate_dict_ann(callee);
            for a in args { propagate_dict_ann(a); }
        }
        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) => {
            for i in items { propagate_dict_ann(i); }
        }
        Expr::If { cond, then, else_ } => {
            propagate_dict_ann(cond);
            propagate_dict_ann(then);
            propagate_dict_ann(else_);
        }
        Expr::Call { args, .. } => {
            for a in args { propagate_dict_ann(a); }
        }
        Expr::BinOp { lhs, rhs, .. } => {
            propagate_dict_ann(lhs);
            propagate_dict_ann(rhs);
        }
        Expr::Not(inner) | Expr::Deref(inner) | Expr::Throw(inner) => {
            propagate_dict_ann(inner);
        }
        Expr::Field(recv, _) => propagate_dict_ann(recv),
        Expr::Assign { value, .. } => propagate_dict_ann(value),
        Expr::Variant { args, .. } => {
            for a in args { propagate_dict_ann(a); }
        }
        Expr::RecordLit { fields, .. } => {
            for (_, v) in fields { propagate_dict_ann(v); }
        }
        Expr::Match { scrutinee, arms } => {
            propagate_dict_ann(scrutinee);
            for arm in arms { propagate_dict_ann(&mut arm.body); }
        }
        Expr::Spawn(_, args) => {
            for a in args { propagate_dict_ann(a); }
        }
        Expr::DictEntry { key, .. } => propagate_dict_ann(key),
        Expr::SlotInsert { value, .. } => propagate_dict_ann(value),
        Expr::For { iter, body, .. } => {
            propagate_dict_ann(iter);
            propagate_dict_ann(body);
        }
        Expr::MakeClosure { captures, .. } => {
            for c in captures { propagate_dict_ann(c); }
        }
        Expr::Lambda(_, b) => propagate_dict_ann(b),
        _ => {}
    }
}

fn lift_expr(
    e: &mut Expr,
    globals: &HashSet<String>,
    global_ret_tys: &HashMap<String, Ty>,
    mutables: &mut HashSet<String>,
    ref_captured: &mut HashSet<String>,
    binding_tys: &mut HashMap<String, Ty>,
    counter: &mut u32,
    line: &mut u32,
    out: &mut Vec<(String, FnSig, Expr)>,
) -> Result<(), String> {
    // Peel the Spanned wrapper, recording the line for error
    // messages. See also substitute_captures — both pass their
    // &mut line through so errors emit at the right spot.
    let mut cursor: &mut Expr = e;
    loop {
        let is_spanned = matches!(cursor, Expr::Spanned(_, _));
        if !is_spanned { break; }
        if let Expr::Spanned(l, inner) = cursor {
            *line = *l;
            cursor = inner.as_mut();
        } else { unreachable!() }
    }
    let e = cursor;
    match e {
        Expr::Lambda(params, body) => {
            let bound: HashSet<String> = params.iter()
                .map(|(n, _)| n.clone()).collect();
            let mut free: HashSet<String> = HashSet::new();
            collect_free_vars(body, &bound, globals, &mut free);

            // Sort deterministically so env offsets are stable.
            let mut capture_names: Vec<String> = free.into_iter().collect();
            capture_names.sort();

            // Assign the closure's id up front so synthetic capture
            // names share it with the fn name (`__cap_n_3` ↔ `__closure_3`).
            let closure_id = *counter;
            *counter += 1;

            // Classify each capture based on whether its outer
            // binding is currently a `var`. Record ref-captured
            // names so the hoist pass knows to heap-box them.
            let kinds: Vec<CaptureKind> = capture_names.iter()
                .map(|n| if mutables.contains(n) {
                    ref_captured.insert(n.clone());
                    CaptureKind::ByRef
                } else {
                    CaptureKind::ByValue
                })
                .collect();

            // Rename map: capture name → (synthetic local, kind).
            let rename_map: HashMap<String, (String, CaptureKind)> = capture_names.iter()
                .enumerate()
                .map(|(_, n)| {
                    let new_name = format!("__cap_{}_{}", n, closure_id);
                    let k = kinds[capture_names.iter().position(|x| x == n).unwrap()];
                    (n.clone(), (new_name, k))
                })
                .collect();

            // Recurse into the body to lift any nested lambdas
            // first. Nested lambdas see the same `mutables` set —
            // they can independently decide to ref-capture any
            // outer var that's still in scope for them.
            let mut lifted_body = (**body).clone();
            lift_expr(&mut lifted_body, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?;

            // Substitute every captured reference in the body.
            let mut inner_bound = bound.clone();
            substitute_captures(&mut lifted_body, &rename_map, &mut inner_bound, line)?;

            // Wrap the substituted body in one synthetic let per
            // capture. Nested inside-out so the outermost let
            // binds offset 0, matching the order of the capture
            // list in the env block.
            let mut wrapped = lifted_body;
            for (i, n) in capture_names.iter().enumerate().rev() {
                let (new_name, _) = rename_map.get(n).unwrap();
                wrapped = Expr::Let {
                    mutable: false,
                    name: new_name.clone(),
                    // Ty::Int since the __env slot is i64. The
                    // checker never re-inspects lifted bodies.
                    ann: Some(Ty::Int),
                    value: Box::new(Expr::EnvLoad((i * 8) as u32)),
                    body: Box::new(wrapped),
                };
            }

            let name = format!("__closure_{}", closure_id);

            let mut sig_params: Vec<(String, Ty)> = vec![
                ("__env".to_string(), Ty::Int),
            ];
            sig_params.extend(params.iter().cloned());
            let sig = FnSig { params: sig_params, ret: Ty::Int };
            out.push((name.clone(), sig, wrapped));

            // MakeClosure capture expressions. ByValue reads the
            // binding's value; ByRef takes its address via Borrow.
            let capture_exprs: Vec<Expr> = capture_names.iter()
                .zip(kinds.iter())
                .map(|(n, k)| match k {
                    CaptureKind::ByValue => Expr::Var(n.clone()),
                    CaptureKind::ByRef   => Expr::Borrow(n.clone()),
                })
                .collect();

            // Resource bitmap: 4 bits per slot.
            //   0 — plain value
            //   1 — var-box   (ember_box_retain/release)
            //   2 — closure   (ember_closure_retain/release)
            //   3 — string    (ember_str_retain/release)
            //   4 — dict      (ember_dict_retain/release)
            //
            // ByRef captures are always var-boxes (the hoist pass
            // guarantees a `var` capture stores an address). ByValue
            // captures dispatch on the binding's tracked Ty.
            let mut bitmap: u64 = 0;
            if capture_names.len() > 16 {
                return Err(format!(
                    "closure `{}` captures {} names — v1 bitmap caps \
                     captures at 16.", name, capture_names.len()));
            }
            for (i, (n, k)) in capture_names.iter().zip(kinds.iter()).enumerate() {
                let code: u64 = match k {
                    CaptureKind::ByRef => 1,
                    CaptureKind::ByValue => match binding_tys.get(n) {
                        Some(Ty::Fn(..))   => 2,
                        Some(Ty::Str)      => 3,
                        Some(Ty::Dict(..)) => 4,
                        _ => 0,
                    }
                };
                bitmap |= code << (i * 4);
            }

            *e = Expr::MakeClosure {
                fn_name: name,
                captures: capture_exprs,
                bitmap,
            };
            Ok(())
        }

        // Recursive descent into sub-expressions.
        Expr::Apply(callee, args) => {
            lift_expr(callee, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?;
            for a in args { lift_expr(a, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?; }
            Ok(())
        }
        Expr::Let { mutable, name, ann, value, body } => {
            lift_expr(value, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?;
            let added_mut = if *mutable { mutables.insert(name.clone()) } else { false };
            // Remember the binding's type so a later Lambda can
            // pick the right bitmap code for a ByValue capture
            // of this name. Annotation wins; otherwise fall back
            // to a cheap literal/call inference.
            let ty = ann.clone()
                .unwrap_or_else(|| simple_infer(value, binding_tys, global_ret_tys));
            let prev_ty = binding_tys.insert(name.clone(), ty);
            lift_expr(body, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?;
            match prev_ty {
                Some(t) => { binding_tys.insert(name.clone(), t); }
                None    => { binding_tys.remove(name); }
            }
            if added_mut { mutables.remove(name); }
            Ok(())
        }
        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) => {
            for i in items { lift_expr(i, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?; }
            Ok(())
        }
        Expr::If { cond, then, else_ } => {
            lift_expr(cond, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?;
            lift_expr(then, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?;
            lift_expr(else_, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)
        }
        Expr::Call { args, .. } => {
            for a in args { lift_expr(a, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?; }
            Ok(())
        }
        Expr::BinOp { lhs, rhs, .. } => {
            lift_expr(lhs, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?;
            lift_expr(rhs, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)
        }
        Expr::Not(inner) | Expr::Deref(inner) | Expr::Throw(inner) => {
            lift_expr(inner, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)
        }
        Expr::Field(recv, _) => lift_expr(recv, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out),
        Expr::Assign { value, .. } => lift_expr(value, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out),
        Expr::Variant { args, .. } => {
            for a in args { lift_expr(a, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?; }
            Ok(())
        }
        Expr::RecordLit { fields, .. } => {
            for (_, v) in fields { lift_expr(v, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?; }
            Ok(())
        }
        Expr::Match { scrutinee, arms } => {
            lift_expr(scrutinee, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?;
            for Arm { body, .. } in arms {
                lift_expr(body, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?;
            }
            Ok(())
        }
        Expr::Spawn(_, args) => {
            for a in args { lift_expr(a, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?; }
            Ok(())
        }
        Expr::DictEntry { key, .. } => lift_expr(key, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out),
        Expr::SlotInsert { value, .. } => lift_expr(value, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out),
        Expr::For { iter, body, .. } => {
            lift_expr(iter, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?;
            lift_expr(body, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)
        }
        Expr::MakeClosure { captures, .. } => {
            for c in captures { lift_expr(c, globals, global_ret_tys, mutables, ref_captured, binding_tys, counter, line, out)?; }
            Ok(())
        }

        Expr::IntLit(_) | Expr::BoolLit(_) | Expr::StringLit(_)
        | Expr::UnitLit | Expr::Panic | Expr::Var(_) | Expr::Borrow(_)
        | Expr::DictEmpty(_, _) | Expr::EnvLoad(_) => Ok(()),

        // Peeled at the top of lift_expr.
        Expr::Spanned(_, _) => unreachable!("Spanned peeled"),
    }
}

/// Walk `e` and rewrite every free reference to a captured name,
/// dispatching by kind:
///   ByValue: `Var(c)` → `Var(__cap_c)`. Assign/Borrow/etc. error.
///   ByRef:   `Var(c)` → `Deref(Var(__cap_c))`. `Assign(c,v)` →
///            `Assign(__cap_c,v)`. `Borrow(c)` → `Var(__cap_c)`.
///            `Call(c, args)` → `Apply(Deref(Var(__cap_c)), args)`.
fn substitute_captures(
    e: &mut Expr,
    map: &HashMap<String, (String, CaptureKind)>,
    bound: &mut HashSet<String>,
    line: &mut u32,
) -> Result<(), String> {
    // Peel Spanned wrappers while tracking the line for any error
    // that fires inside (e.g. "closure captures X and borrows it").
    let mut cursor: &mut Expr = e;
    loop {
        let is_spanned = matches!(cursor, Expr::Spanned(_, _));
        if !is_spanned { break; }
        if let Expr::Spanned(l, inner) = cursor {
            *line = *l;
            cursor = inner.as_mut();
        } else { unreachable!() }
    }
    let e = cursor;
    match e {
        Expr::Var(n) => {
            if !bound.contains(n) {
                if let Some((new_name, kind)) = map.get(n) {
                    *e = match kind {
                        CaptureKind::ByValue => Expr::Var(new_name.clone()),
                        CaptureKind::ByRef   => Expr::Deref(
                            Box::new(Expr::Var(new_name.clone()))),
                    };
                }
            }
            Ok(())
        }

        Expr::Borrow(n) => {
            if !bound.contains(n) {
                if let Some((new_name, kind)) = map.get(n) {
                    match kind {
                        CaptureKind::ByValue => {
                            return Err(format!(
                                "closure captures `{}` by value and borrows \
                                 it — can't take an inout of a snapshotted \
                                 value. Mark the outer binding `var` to \
                                 capture by reference.", n));
                        }
                        CaptureKind::ByRef => {
                            // __cap_... is a Reg binding holding the
                            // address — Var there already yields the
                            // address, which is what a borrow is.
                            *e = Expr::Var(new_name.clone());
                        }
                    }
                }
            }
            Ok(())
        }

        Expr::Assign { target, value } => {
            if !bound.contains(target) {
                if let Some((new_name, kind)) = map.get(target) {
                    match kind {
                        CaptureKind::ByValue => {
                            return Err(format!(
                                "closure captures `{}` by value and assigns \
                                 to it — value-captured bindings can't be \
                                 mutated; the write wouldn't propagate to \
                                 the outer binding. Mark the outer binding \
                                 `var` to capture by reference.", target));
                        }
                        CaptureKind::ByRef => {
                            *target = new_name.clone();
                        }
                    }
                }
            }
            substitute_captures(value, map, bound, line)
        }

        Expr::Call { .. } => {
            // If the callee name is captured, rewrite to Apply.
            // ByValue: `Apply(Var(new), args)` — new binding holds
            //   the fat-pointer directly.
            // ByRef:   `Apply(Deref(Var(new)), args)` — new binding
            //   holds an address; deref to get the fat pointer.
            let rewrite = if let Expr::Call { f, .. } = e {
                if !bound.contains(f) {
                    map.get(f).cloned()
                } else { None }
            } else { unreachable!() };

            if let Some((new_name, kind)) = rewrite {
                let mut taken_args = if let Expr::Call { args, .. } = e {
                    std::mem::take(args)
                } else { unreachable!() };
                for a in taken_args.iter_mut() {
                    substitute_captures(a, map, bound, line)?;
                }
                let callee = match kind {
                    CaptureKind::ByValue => Expr::Var(new_name),
                    CaptureKind::ByRef   => Expr::Deref(
                        Box::new(Expr::Var(new_name))),
                };
                *e = Expr::Apply(Box::new(callee), taken_args);
            } else if let Expr::Call { args, .. } = e {
                for a in args { substitute_captures(a, map, bound, line)?; }
            }
            Ok(())
        }

        Expr::Let { name, value, body, .. } => {
            substitute_captures(value, map, bound, line)?;
            let inserted = bound.insert(name.clone());
            substitute_captures(body, map, bound, line)?;
            if inserted { bound.remove(name); }
            Ok(())
        }

        Expr::Lambda(params, body) => {
            let mut inner = bound.clone();
            for (n, _) in params { inner.insert(n.clone()); }
            substitute_captures(body, map, &mut inner, line)
        }

        Expr::Match { scrutinee, arms } => {
            substitute_captures(scrutinee, map, bound, line)?;
            for arm in arms {
                let mut inner = bound.clone();
                collect_pattern_bindings(&arm.pat, &mut inner);
                substitute_captures(&mut arm.body, map, &mut inner, line)?;
            }
            Ok(())
        }

        Expr::Apply(callee, args) => {
            substitute_captures(callee, map, bound, line)?;
            for a in args { substitute_captures(a, map, bound, line)?; }
            Ok(())
        }

        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) => {
            for i in items { substitute_captures(i, map, bound, line)?; }
            Ok(())
        }

        Expr::If { cond, then, else_ } => {
            substitute_captures(cond, map, bound, line)?;
            substitute_captures(then, map, bound, line)?;
            substitute_captures(else_, map, bound, line)
        }

        Expr::BinOp { lhs, rhs, .. } => {
            substitute_captures(lhs, map, bound, line)?;
            substitute_captures(rhs, map, bound, line)
        }

        Expr::Not(inner) | Expr::Deref(inner) | Expr::Throw(inner) => {
            substitute_captures(inner, map, bound, line)
        }

        Expr::Field(recv, _) => substitute_captures(recv, map, bound, line),

        Expr::Variant { args, .. } => {
            for a in args { substitute_captures(a, map, bound, line)?; }
            Ok(())
        }

        Expr::RecordLit { fields, .. } => {
            for (_, v) in fields { substitute_captures(v, map, bound, line)?; }
            Ok(())
        }

        Expr::Spawn(_, args) => {
            for a in args { substitute_captures(a, map, bound, line)?; }
            Ok(())
        }

        Expr::DictEntry { dict, key } => {
            if !bound.contains(dict) && map.contains_key(dict) {
                return Err(format!(
                    "closure captures `{}` and uses it as a dict; \
                     `dict.entry()` on a capture isn't supported.", dict));
            }
            substitute_captures(key, map, bound, line)
        }

        Expr::SlotInsert { slot, value } => {
            if !bound.contains(slot) && map.contains_key(slot) {
                return Err(format!(
                    "closure captures `{}` and uses it as a slot; \
                     `slot.insert()` on a capture isn't supported.", slot));
            }
            substitute_captures(value, map, bound, line)
        }

        Expr::MakeClosure { captures: caps, .. } => {
            for c in caps { substitute_captures(c, map, bound, line)?; }
            Ok(())
        }

        Expr::For { var, iter, body, .. } => {
            substitute_captures(iter, map, bound, line)?;
            let inserted = bound.insert(var.clone());
            substitute_captures(body, map, bound, line)?;
            if inserted { bound.remove(var); }
            Ok(())
        }

        Expr::IntLit(_) | Expr::BoolLit(_) | Expr::StringLit(_)
        | Expr::UnitLit | Expr::Panic | Expr::EnvLoad(_)
        | Expr::DictEmpty(_, _) => Ok(()),

        // Peeled at the top of substitute_captures.
        Expr::Spanned(_, _) => unreachable!("Spanned peeled"),
    }
}

fn collect_free_vars(
    e: &Expr,
    bound: &HashSet<String>,
    globals: &HashSet<String>,
    out: &mut HashSet<String>,
) {
    let e = e.peel();
    match e {
        Expr::IntLit(_) | Expr::BoolLit(_) | Expr::StringLit(_)
        | Expr::UnitLit | Expr::Panic | Expr::EnvLoad(_)
        | Expr::DictEmpty(_, _) => {}

        Expr::Var(n) | Expr::Borrow(n) => {
            if !bound.contains(n) && !globals.contains(n) {
                out.insert(n.clone());
            }
        }

        Expr::Assign { target, value } => {
            if !bound.contains(target) && !globals.contains(target) {
                out.insert(target.clone());
            }
            collect_free_vars(value, bound, globals, out);
        }

        Expr::Field(recv, _) => collect_free_vars(recv, bound, globals, out),
        Expr::Not(e) | Expr::Deref(e) | Expr::Throw(e) =>
            collect_free_vars(e, bound, globals, out),

        Expr::BinOp { lhs, rhs, .. } => {
            collect_free_vars(lhs, bound, globals, out);
            collect_free_vars(rhs, bound, globals, out);
        }

        Expr::If { cond, then, else_ } => {
            collect_free_vars(cond, bound, globals, out);
            collect_free_vars(then, bound, globals, out);
            collect_free_vars(else_, bound, globals, out);
        }

        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) => {
            for i in items { collect_free_vars(i, bound, globals, out); }
        }

        Expr::Let { name, value, body, .. } => {
            collect_free_vars(value, bound, globals, out);
            let mut inner = bound.clone();
            inner.insert(name.clone());
            collect_free_vars(body, &inner, globals, out);
        }

        Expr::Lambda(params, body) => {
            let mut inner = bound.clone();
            for (n, _) in params { inner.insert(n.clone()); }
            collect_free_vars(body, &inner, globals, out);
        }

        Expr::Apply(callee, args) => {
            collect_free_vars(callee, bound, globals, out);
            for a in args { collect_free_vars(a, bound, globals, out); }
        }

        Expr::Call { f, args } => {
            if !bound.contains(f) && !globals.contains(f) {
                out.insert(f.clone());
            }
            for a in args { collect_free_vars(a, bound, globals, out); }
        }

        Expr::Variant { args, .. } => {
            for a in args { collect_free_vars(a, bound, globals, out); }
        }

        Expr::RecordLit { fields, .. } => {
            for (_, v) in fields { collect_free_vars(v, bound, globals, out); }
        }

        Expr::Match { scrutinee, arms } => {
            collect_free_vars(scrutinee, bound, globals, out);
            for arm in arms {
                let mut inner = bound.clone();
                collect_pattern_bindings(&arm.pat, &mut inner);
                collect_free_vars(&arm.body, &inner, globals, out);
            }
        }

        Expr::Spawn(_, args) => {
            for a in args { collect_free_vars(a, bound, globals, out); }
        }

        Expr::DictEntry { dict, key } => {
            if !bound.contains(dict) && !globals.contains(dict) {
                out.insert(dict.clone());
            }
            collect_free_vars(key, bound, globals, out);
        }

        Expr::SlotInsert { slot, value } => {
            if !bound.contains(slot) && !globals.contains(slot) {
                out.insert(slot.clone());
            }
            collect_free_vars(value, bound, globals, out);
        }

        Expr::MakeClosure { captures, .. } => {
            for c in captures { collect_free_vars(c, bound, globals, out); }
        }

        Expr::For { var, iter, body, .. } => {
            collect_free_vars(iter, bound, globals, out);
            let mut inner = bound.clone();
            inner.insert(var.clone());
            collect_free_vars(body, &inner, globals, out);
        }

        // Peeled at the top of collect_free_vars.
        Expr::Spanned(_, _) => unreachable!("Spanned peeled"),
    }
}

/// Cheap type inference for Let values without an annotation.
/// Covers the cases that matter for resource-bitmap
/// classification — literal strings, lambdas/closures, calls
/// whose signature return is known, conditionals whose branches
/// produce a resource, and simple aliasing via `Var(name)` where
/// the name's type is already recorded. Unknown shapes return
/// `Ty::Never`, which the bitmap encoder treats as a plain
/// value — a conservative miss (may leak) but never unsound
/// (won't call the wrong release fn on a non-resource value).
///
/// Anything added here must be *right*: guessing `Ty::Str` on
/// a plain Int would have the closure call `ember_str_release`
/// on a bare integer and crash. Prefer `Ty::Never` when unsure.
fn simple_infer(
    e: &Expr,
    binding_tys: &HashMap<String, Ty>,
    global_ret_tys: &HashMap<String, Ty>,
) -> Ty {
    let e = e.peel();
    match e {
        Expr::IntLit(_)    => Ty::Int,
        Expr::BoolLit(_)   => Ty::Bool,
        Expr::StringLit(_) => Ty::Str,
        Expr::UnitLit      => Ty::Unit,
        Expr::Lambda(params, _) => {
            let ps: Vec<Ty> = params.iter().map(|(_, t)| t.clone()).collect();
            Ty::Fn(ps, Box::new(Ty::Int))
        }
        Expr::MakeClosure { .. } => {
            // Already-lifted closure value; only the shape
            // `Ty::Fn(..)` matters to the bitmap classifier.
            Ty::Fn(vec![], Box::new(Ty::Int))
        }
        Expr::Var(n) | Expr::Borrow(n) => {
            binding_tys.get(n).cloned().unwrap_or(Ty::Never)
        }
        Expr::BinOp { op, lhs, .. } => {
            use ember_checker::ast::BinOp;
            match op {
                BinOp::Add => simple_infer(lhs, binding_tys, global_ret_tys),
                BinOp::Sub | BinOp::Mul | BinOp::Div => Ty::Int,
                BinOp::Eq | BinOp::Neq | BinOp::Lt | BinOp::Leq
                | BinOp::Gt | BinOp::Geq
                | BinOp::And | BinOp::Or => Ty::Bool,
            }
        }

        // `f(args)` — look up f's return type. Prefer the
        // precomputed global table; fall back to a local
        // Fn-typed binding (for `call via local fn variable`
        // style, which the lift pass doesn't normally produce
        // but could in theory appear).
        Expr::Call { f, args: _ } => {
            if let Some(ret) = global_ret_tys.get(f) {
                ret.clone()
            } else if let Some(Ty::Fn(_, ret)) = binding_tys.get(f) {
                (**ret).clone()
            } else {
                Ty::Never
            }
        }

        // `if c { a } else { b }` — the checker guarantees both
        // arms agree structurally, so we can infer from the
        // then-branch. Fall back to else if then was Never.
        Expr::If { then, else_, .. } => {
            let t = simple_infer(then, binding_tys, global_ret_tys);
            if matches!(t, Ty::Never) {
                simple_infer(else_, binding_tys, global_ret_tys)
            } else { t }
        }

        // `match s { arm, ... }` — all arms agree; scan until we
        // find a concrete type. If every arm is Never we return
        // Never (the conservative plain-value encoding).
        Expr::Match { arms, .. } => {
            for arm in arms {
                let t = simple_infer(&arm.body, binding_tys, global_ret_tys);
                if !matches!(t, Ty::Never) { return t; }
            }
            Ty::Never
        }

        _ => Ty::Never,
    }
}

fn collect_pattern_bindings(p: &Pattern, into: &mut HashSet<String>) {
    match p {
        Pattern::Wild | Pattern::IntLit(_) | Pattern::StringLit(_) => {}
        Pattern::Bind(n) => { into.insert(n.clone()); }
        Pattern::Variant { sub, .. } | Pattern::Tuple(sub) | Pattern::List(sub) => {
            for sp in sub { collect_pattern_bindings(sp, into); }
        }
        Pattern::Record { fields, .. } => {
            for (_, sp) in fields { collect_pattern_bindings(sp, into); }
        }
    }
}

/// Rewrite a fn body so that each ref-captured `var` lives on the
/// heap instead of the enclosing frame's stack:
///
///  - `var n = v`           → `let n = __var_box_new(v)`
///    (n now binds an i64 address; the stored value lives on the heap)
///  - `n` (read)            → `*n` (Deref through the address)
///  - `n = v` (write)       → unchanged; Assign to a Reg-held address
///                             writes through it (same as an inout param)
///  - `&n`                  → unchanged; Borrow of a Reg-held address
///                             simply yields the address
///
/// Shadowing is respected — a nested Let or Lambda that rebinds
/// one of the hoisted names leaves the inner use alone.
fn hoist_rewrite_expr(
    e: &mut Expr,
    hoisted: &HashSet<String>,
    bound: &mut HashSet<String>,
) {
    let e = e.peel_mut();
    match e {
        Expr::Var(n) => {
            if hoisted.contains(n) && !bound.contains(n) {
                let name = n.clone();
                *e = Expr::Deref(Box::new(Expr::Var(name)));
            }
        }

        Expr::Let { mutable, name, value, body, .. } => {
            hoist_rewrite_expr(value, hoisted, bound);
            let is_hoisting_site =
                *mutable && hoisted.contains(name) && !bound.contains(name);
            if is_hoisting_site {
                // Replace value with __var_box_new(value) so the
                // storage lives on the heap. The binding becomes
                // immutable (from the AST's POV); codegen sees it
                // as a Reg holding a heap address. Subsequent uses
                // of `name` in the body still need rewriting, so
                // DON'T add to `bound`.
                let init_val = std::mem::replace(value.as_mut(), Expr::UnitLit);
                **value = Expr::Call {
                    f: "__var_box_new".to_string(),
                    args: vec![init_val],
                };
                *mutable = false;
                hoist_rewrite_expr(body, hoisted, bound);
            } else {
                // This Let shadows a hoisted name — register the
                // shadow so body uses bind to this inner Let, not
                // the outer box.
                let inserted = if hoisted.contains(name) && !bound.contains(name) {
                    bound.insert(name.clone())
                } else { false };
                hoist_rewrite_expr(body, hoisted, bound);
                if inserted { bound.remove(name); }
            }
        }

        Expr::Lambda(params, body) => {
            // Lift runs before hoist so user Lambdas should already
            // be MakeClosure; this arm is defensive.
            let mut inner = bound.clone();
            for (n, _) in params {
                if hoisted.contains(n) { inner.insert(n.clone()); }
            }
            hoist_rewrite_expr(body, hoisted, &mut inner);
        }

        Expr::Match { scrutinee, arms } => {
            hoist_rewrite_expr(scrutinee, hoisted, bound);
            for arm in arms {
                let mut inner = bound.clone();
                let mut pat_bindings: HashSet<String> = HashSet::new();
                collect_pattern_bindings(&arm.pat, &mut pat_bindings);
                for n in pat_bindings {
                    if hoisted.contains(&n) { inner.insert(n); }
                }
                hoist_rewrite_expr(&mut arm.body, hoisted, &mut inner);
            }
        }

        Expr::Apply(callee, args) => {
            hoist_rewrite_expr(callee, hoisted, bound);
            for a in args { hoist_rewrite_expr(a, hoisted, bound); }
        }

        Expr::Seq(items) | Expr::Array(items) | Expr::Tuple(items) => {
            for i in items { hoist_rewrite_expr(i, hoisted, bound); }
        }

        Expr::If { cond, then, else_ } => {
            hoist_rewrite_expr(cond, hoisted, bound);
            hoist_rewrite_expr(then, hoisted, bound);
            hoist_rewrite_expr(else_, hoisted, bound);
        }

        Expr::Call { args, .. } => {
            for a in args { hoist_rewrite_expr(a, hoisted, bound); }
        }

        Expr::BinOp { lhs, rhs, .. } => {
            hoist_rewrite_expr(lhs, hoisted, bound);
            hoist_rewrite_expr(rhs, hoisted, bound);
        }

        Expr::Not(inner) | Expr::Deref(inner) | Expr::Throw(inner) => {
            hoist_rewrite_expr(inner, hoisted, bound);
        }

        Expr::Field(recv, _) => hoist_rewrite_expr(recv, hoisted, bound),

        Expr::Assign { value, .. } => {
            // Assign target stays as-is: it's a name that will be
            // resolved against the (post-hoist) Reg binding, and
            // Assign-to-Reg writes through the held address.
            hoist_rewrite_expr(value, hoisted, bound);
        }

        Expr::Variant { args, .. } => {
            for a in args { hoist_rewrite_expr(a, hoisted, bound); }
        }

        Expr::RecordLit { fields, .. } => {
            for (_, v) in fields { hoist_rewrite_expr(v, hoisted, bound); }
        }

        Expr::Spawn(_, args) => {
            for a in args { hoist_rewrite_expr(a, hoisted, bound); }
        }

        Expr::DictEntry { key, .. } => hoist_rewrite_expr(key, hoisted, bound),
        Expr::SlotInsert { value, .. } => hoist_rewrite_expr(value, hoisted, bound),

        Expr::MakeClosure { captures, .. } => {
            for c in captures { hoist_rewrite_expr(c, hoisted, bound); }
        }

        Expr::For { var, iter, body, .. } => {
            hoist_rewrite_expr(iter, hoisted, bound);
            let inserted = if hoisted.contains(var) && !bound.contains(var) {
                bound.insert(var.clone())
            } else { false };
            hoist_rewrite_expr(body, hoisted, bound);
            if inserted { bound.remove(var); }
        }

        Expr::IntLit(_) | Expr::BoolLit(_) | Expr::StringLit(_)
        | Expr::UnitLit | Expr::Panic | Expr::Borrow(_)
        | Expr::EnvLoad(_) | Expr::DictEmpty(_, _) => {}

        // Peeled at the top of hoist_rewrite_expr.
        Expr::Spanned(_, _) => unreachable!("Spanned peeled"),
    }
}
