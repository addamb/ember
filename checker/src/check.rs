//! Type checker with the three inout rules + their immediate neighbors.
//!
//! Not yet implemented: full region polymorphism, non-lexical borrows,
//! field projections, closures, generics, async. Enough for the starter tests.

use crate::ast::*;
use crate::env::*;
use std::collections::HashSet;

pub struct Checker {
    program: Program,
    gamma: Vec<(String, Binding)>,
    sigma: Vec<Borrow>,
    /// (gamma_len, sigma_len) at each push_scope
    scope_marks: Vec<(usize, usize)>,
    /// Bindings already consumed by linear operations (e.g., Slot.insert).
    consumed: HashSet<String>,
    next_region: RegionId,
    /// 1-based source line of the expression currently being
    /// checked. Updated whenever `check` peels a Spanned wrapper;
    /// retained across recursive calls so leaf errors inherit the
    /// nearest enclosing expression's line. The driver reads this
    /// after a failed check to include line info in the error.
    current_line: u32,
}

/// Result of resolving `&name` based on the binding's type.
enum BorrowKind {
    /// `name` is a plain mutable var; open a fresh-region borrow on it.
    Fresh(Ty),
    /// `name` is already inout; reborrow under its existing region.
    Reborrow(RegionId, Ty),
}

impl Checker {
    pub fn new(program: Program) -> Self {
        let mut gamma: Vec<(String, Binding)> = Vec::new();
        for (name, ty) in &program.globals {
            gamma.push((
                name.clone(),
                Binding { ty: ty.clone(), mutable: false },
            ));
        }
        Self {
            program,
            gamma,
            sigma: Vec::new(),
            scope_marks: Vec::new(),
            consumed: HashSet::new(),
            next_region: 1,
            current_line: 0,
        }
    }

    /// Most-recent source line the checker has stepped into; 0
    /// before any Spanned wrapper has been visited.
    pub fn current_line(&self) -> u32 { self.current_line }

    fn fresh_region(&mut self) -> RegionId {
        let r = self.next_region;
        self.next_region += 1;
        r
    }

    fn push_scope(&mut self) {
        self.scope_marks.push((self.gamma.len(), self.sigma.len()));
    }

    fn pop_scope(&mut self) {
        let (g_len, s_len) = self.scope_marks.pop().expect("pop without push");
        // Remove `consumed` marks for bindings that are going out of scope.
        for (name, _) in &self.gamma[g_len..] {
            self.consumed.remove(name);
        }
        self.gamma.truncate(g_len);
        self.sigma.truncate(s_len);
    }

    fn lookup(&self, name: &str) -> Option<&Binding> {
        self.gamma.iter().rev().find(|(n, _)| n == name).map(|(_, b)| b)
    }

    fn any_borrow_on(&self, location: &str) -> bool {
        self.sigma.iter().any(|b| b.location == location)
    }

    fn open_borrow_entry(
        &mut self,
        location: &str,
        region: RegionId,
    ) -> Result<(), TypeError> {
        if self.any_borrow_on(location) {
            return Err(TypeError::ExclusivityViolation {
                location: location.to_string(),
                detail: "already borrowed".into(),
            });
        }
        self.sigma.push(Borrow { location: location.to_string(), region });
        Ok(())
    }

    fn open_fresh_borrow(&mut self, location: &str) -> Result<RegionId, TypeError> {
        let region = self.fresh_region();
        self.open_borrow_entry(location, region)?;
        Ok(region)
    }

    /// `&name`: is it a fresh borrow of a mutable var, or a reborrow of an
    /// existing inout binding?
    fn can_borrow_from(&self, name: &str) -> Result<BorrowKind, TypeError> {
        let binding = self
            .lookup(name)
            .ok_or_else(|| TypeError::Undefined(name.to_string()))?;
        match &binding.ty {
            Ty::Inout(r, inner) => Ok(BorrowKind::Reborrow(*r, (**inner).clone())),
            _ if binding.mutable => Ok(BorrowKind::Fresh(binding.ty.clone())),
            _ => Err(TypeError::NotMutable(name.to_string())),
        }
    }

    /// Substitute fresh region ids for any placeholder regions in a type.
    /// Used when entering a function body to give its inout params concrete
    /// regions distinct from any other borrow in the checker.
    fn instantiate_regions(&mut self, ty: &Ty) -> Ty {
        match ty {
            Ty::Inout(_, inner) => {
                let fresh = self.fresh_region();
                let inner = self.instantiate_regions(inner);
                Ty::inout(fresh, inner)
            }
            Ty::Entry(_, inner) => {
                let fresh = self.fresh_region();
                let inner = self.instantiate_regions(inner);
                Ty::entry(fresh, inner)
            }
            Ty::Slot(_, inner) => {
                let fresh = self.fresh_region();
                let inner = self.instantiate_regions(inner);
                Ty::slot(fresh, inner)
            }
            Ty::Dict(k, v) => {
                let k = self.instantiate_regions(k);
                let v = self.instantiate_regions(v);
                Ty::dict(k, v)
            }
            _ => ty.clone(),
        }
    }

    /// Type-check every function whose body is provided. Signatures are
    /// already registered; the body's return type is checked structurally
    /// against the signature. Recursive calls see the declared signature.
    pub fn check_program(&mut self) -> Result<(), TypeError> {
        // Snapshot to avoid borrow issues during iteration.
        let bodies: Vec<(String, FnSig, Expr)> = self
            .program
            .fn_bodies
            .iter()
            .map(|(name, body)| {
                let sig = self.program.fns.get(name).cloned()
                    .expect("fn_bodies without matching fn signature");
                (name.clone(), sig, body.clone())
            })
            .collect();

        for (name, sig, body) in bodies {
            self.check_fn_body(&name, &sig, &body)?;
        }
        Ok(())
    }

    fn check_fn_body(
        &mut self,
        name: &str,
        sig: &FnSig,
        body: &Expr,
    ) -> Result<(), TypeError> {
        self.push_scope();

        // Push each param. Inout params get fresh regions so they're
        // distinct from other fn bodies we'll check.
        for (p_name, p_ty) in &sig.params {
            let concrete = self.instantiate_regions(p_ty);
            self.gamma.push((
                p_name.clone(),
                Binding { ty: concrete, mutable: false },
            ));
        }

        let body_ty = match self.check(body) {
            Ok(t) => t,
            Err(e) => {
                self.pop_scope();
                return Err(e);
            }
        };

        // Return type check: structural, ignoring concrete regions.
        let ret_ok = sig.ret.structurally_eq(&body_ty) || body_ty == Ty::Never;
        self.pop_scope();
        if !ret_ok {
            return Err(TypeError::Mismatch {
                expected: sig.ret.clone(),
                actual: body_ty,
                context: format!("return type of fn `{}`", name),
            });
        }
        Ok(())
    }

    pub fn check(&mut self, expr: &Expr) -> Result<Ty, TypeError> {
        // Peel spans, remembering the line for error messages.
        // Nested Spanned layers (from recursive parse_expr calls)
        // collapse here — the outermost line wins for this arm,
        // and inner lines re-update on recursion.
        let mut cursor = expr;
        while let Expr::Spanned(line, inner) = cursor {
            self.current_line = *line;
            cursor = inner.as_ref();
        }
        let expr = cursor;
        match expr {
            Expr::IntLit(_) => Ok(Ty::Int),
            Expr::BoolLit(_) => Ok(Ty::Bool),
            Expr::StringLit(_) => Ok(Ty::Str),
            Expr::UnitLit => Ok(Ty::Unit),
            Expr::Panic => Ok(Ty::Never),

            Expr::Not(e) => {
                let t = self.check(e)?;
                if !t.structurally_eq(&Ty::Bool) {
                    return Err(TypeError::Mismatch {
                        expected: Ty::Bool,
                        actual: t,
                        context: "!expr".into(),
                    });
                }
                Ok(Ty::Bool)
            }

            Expr::Deref(e) => {
                let t = self.check(e)?;
                match t {
                    Ty::Inout(_, inner) => Ok(*inner),
                    Ty::Never           => Ok(Ty::Never),
                    other => Err(TypeError::Mismatch {
                        expected: Ty::inout(0, Ty::Never),
                        actual: other,
                        context: "*expr".into(),
                    }),
                }
            }

            Expr::Lambda(params, body) => {
                // Type-check the body with params in scope, then
                // return Ty::Fn(param_tys, body_ty).
                self.push_scope();
                for (pname, pty) in params {
                    self.gamma.push((
                        pname.clone(),
                        Binding { ty: pty.clone(), mutable: false },
                    ));
                }
                let body_ty = self.check(body)?;
                self.pop_scope();
                let param_tys: Vec<Ty> = params.iter()
                    .map(|(_, t)| t.clone()).collect();
                Ok(Ty::Fn(param_tys, Box::new(body_ty)))
            }

            Expr::Apply(callee, args) => {
                let callee_ty = self.check(callee)?;
                let (param_tys, ret_ty) = match callee_ty {
                    Ty::Fn(ps, r) => (ps, *r),
                    Ty::Never     => return Ok(Ty::Never),
                    other => return Err(TypeError::Mismatch {
                        expected: Ty::Fn(vec![], Box::new(Ty::Never)),
                        actual: other,
                        context: "Apply callee".into(),
                    }),
                };
                if param_tys.len() != args.len() {
                    return Err(TypeError::ArityMismatch {
                        expected: param_tys.len(), actual: args.len(),
                    });
                }
                for (arg, pty) in args.iter().zip(param_tys.iter()) {
                    let at = self.check(arg)?;
                    if !pty.structurally_eq(&at) {
                        return Err(TypeError::Mismatch {
                            expected: pty.clone(),
                            actual: at,
                            context: "Apply arg".into(),
                        });
                    }
                }
                Ok(ret_ty)
            }

            Expr::Spawn(name, args) => {
                // `spawn name(args...)` — target is either a global
                // fn (classic path, handled by ember_spawn_N) or a
                // local Fn-typed binding (closure, handled by
                // ember_spawn_closure_0; v1 caps closure spawn at
                // zero args). Either way, returns a Task.
                let local_fn_ty: Option<Ty> = self.lookup(name)
                    .map(|b| b.ty.clone());
                if let Some(Ty::Fn(param_tys, _ret)) = local_fn_ty {
                    if args.len() != param_tys.len() {
                        return Err(TypeError::ArityMismatch {
                            expected: param_tys.len(), actual: args.len(),
                        });
                    }
                    if args.len() > 3 {
                        return Err(TypeError::ArityMismatch {
                            expected: 3, actual: args.len(),
                        });
                    }
                    for (arg, pty) in args.iter().zip(param_tys.iter()) {
                        let arg_ty = self.check(arg)?;
                        if !pty.structurally_eq(&arg_ty) {
                            return Err(TypeError::Mismatch {
                                expected: pty.clone(),
                                actual: arg_ty,
                                context: format!("spawn `{}`", name),
                            });
                        }
                    }
                    return Ok(Ty::named("Task"));
                }

                let sig = self.program.fns.get(name).cloned()
                    .ok_or_else(|| TypeError::Undefined(name.clone()))?;
                if sig.params.len() != args.len() {
                    return Err(TypeError::ArityMismatch {
                        expected: sig.params.len(), actual: args.len(),
                    });
                }
                if args.len() > 3 {
                    return Err(TypeError::ArityMismatch {
                        expected: 3, actual: args.len(),
                    });
                }
                for (arg, (_, param_ty)) in args.iter().zip(sig.params.iter()) {
                    let arg_ty = self.check(arg)?;
                    if !param_ty.structurally_eq(&arg_ty) {
                        return Err(TypeError::Mismatch {
                            expected: param_ty.clone(),
                            actual: arg_ty,
                            context: format!("spawn `{}`", name),
                        });
                    }
                }
                Ok(Ty::named("Task"))
            }

            Expr::Throw(inner) => {
                let _ = self.check(inner)?;
                Ok(Ty::Never)
            }

            Expr::BinOp { op, lhs, rhs } => {
                let lt = self.check(lhs)?;
                let rt = self.check(rhs)?;
                use BinOp::*;
                match op {
                    And | Or => {
                        if !lt.structurally_eq(&Ty::Bool) || !rt.structurally_eq(&Ty::Bool) {
                            return Err(TypeError::Mismatch {
                                expected: Ty::Bool,
                                actual: if lt.structurally_eq(&Ty::Bool) { rt } else { lt },
                                context: format!("{:?} operator operands", op),
                            });
                        }
                        Ok(Ty::Bool)
                    }
                    Eq | Neq => {
                        if !lt.structurally_eq(&rt) {
                            return Err(TypeError::Mismatch {
                                expected: lt, actual: rt,
                                context: "equality operands".into(),
                            });
                        }
                        Ok(Ty::Bool)
                    }
                    Lt | Leq | Gt | Geq => {
                        if !lt.structurally_eq(&Ty::Int)
                            || !rt.structurally_eq(&Ty::Int)
                        {
                            return Err(TypeError::Mismatch {
                                expected: Ty::Int,
                                actual: if lt.structurally_eq(&Ty::Int) { rt } else { lt },
                                context: format!("{:?} operator operands", op),
                            });
                        }
                        Ok(Ty::Bool)
                    }
                    Add | Sub | Mul | Div => {
                        // Permit Int + Int and String + String (concat).
                        if lt.structurally_eq(&Ty::Int) && rt.structurally_eq(&Ty::Int) {
                            Ok(Ty::Int)
                        } else if matches!(op, Add)
                            && lt.structurally_eq(&Ty::Str)
                            && rt.structurally_eq(&Ty::Str)
                        {
                            Ok(Ty::Str)
                        } else {
                            Err(TypeError::Mismatch {
                                expected: lt, actual: rt,
                                context: format!("{:?} operator operands", op),
                            })
                        }
                    }
                }
            }

            Expr::Array(elems) => {
                // Infer element type from the first item (v1: no
                // unification across items; rely on user to keep
                // the literal homogeneous). Empty `[]` gets
                // Array<Never> which unifies with any Array<T>
                // via structurally_eq.
                let mut elem_ty: Option<Ty> = None;
                for e in elems {
                    let t = self.check(e)?;
                    if elem_ty.is_none() && !matches!(t, Ty::Never) {
                        elem_ty = Some(t);
                    }
                }
                Ok(Ty::array(elem_ty.unwrap_or(Ty::Never)))
            }

            Expr::Tuple(elems) => {
                for e in elems {
                    let _ = self.check(e)?;
                }
                Ok(Ty::named("Tuple"))
            }

            Expr::For { var, var_ty, iter, body } => {
                // iter must be Array. Element-type precedence:
                //   1. Explicit `for x: T in arr` annotation.
                //   2. Array<T>'s T from the iter's inferred type.
                //   3. Fallback: Int (legacy unparameterized Array).
                let it = self.check(iter)?;
                if !it.is_array() {
                    return Err(TypeError::Mismatch {
                        expected: Ty::named("Array"),
                        actual: it,
                        context: "for loop: iterable must be Array".into(),
                    });
                }
                let elem_ty = if let Some(t) = var_ty {
                    t.clone()
                } else {
                    match it.array_elem() {
                        Some(Ty::Never) => Ty::Int,
                        Some(other) => other,
                        None => Ty::Int,
                    }
                };
                self.gamma.push((var.clone(),
                    Binding { ty: elem_ty, mutable: false }));
                let _ = self.check(body)?;
                self.gamma.pop();
                Ok(Ty::Unit)
            }

            Expr::If { cond, then, else_ } => {
                let ct = self.check(cond)?;
                if !ct.structurally_eq(&Ty::Bool) {
                    return Err(TypeError::Mismatch {
                        expected: Ty::Bool,
                        actual: ct,
                        context: "if condition".into(),
                    });
                }
                let tt = self.check(then)?;
                let et = self.check(else_)?;
                // Branches must agree structurally; Never unifies with anything.
                if tt == Ty::Never { Ok(et) }
                else if et == Ty::Never { Ok(tt) }
                else if !tt.structurally_eq(&et) {
                    Err(TypeError::Mismatch {
                        expected: tt, actual: et,
                        context: "if branch types".into(),
                    })
                } else { Ok(tt) }
            }

            Expr::Field(receiver, field_name) => {
                let recv_ty = self.check(receiver)?;
                // Field access on inout_ρ T projects inout_ρ F (Rule 1's sibling).
                let (inner, inout_region) = match &recv_ty {
                    Ty::Inout(r, inner) => ((**inner).clone(), Some(*r)),
                    _ => (recv_ty.clone(), None),
                };
                // Pass-through for Never receivers: anywhere a polymorphic
                // stdlib stub hands back Never (json.decode, etc.) field
                // access transitively produces Never. This is the one
                // remaining deliberate loosening, and it's bounded: the
                // receiver had to originate from an explicit `Never`-typed
                // stub, not an unresolved identifier.
                let rec_name = match &inner {
                    Ty::Named(n) => n.clone(),
                    Ty::Never => return Ok(Ty::Never),
                    _ => return Err(TypeError::Mismatch {
                        expected: Ty::named("<record>"),
                        actual: inner.clone(),
                        context: format!(".{}", field_name),
                    }),
                };
                let rdef = self.program.records.get(&rec_name).cloned()
                    .ok_or_else(|| TypeError::Undefined(
                        format!("record type `{}`", rec_name)))?;
                let fty = rdef.fields.iter()
                    .find(|(n, _)| n == field_name)
                    .map(|(_, t)| t.clone())
                    .ok_or_else(|| TypeError::Undefined(
                        format!("field `{}` on `{}`", field_name, rec_name)))?;
                Ok(match inout_region {
                    Some(r) => Ty::inout(r, fty),
                    None => fty,
                })
            }

            Expr::RecordLit { ty, fields } => {
                let rdef = self.program.records.get(ty).cloned()
                    .ok_or_else(|| TypeError::Undefined(
                        format!("record type `{}`", ty)))?;
                for (fname, fexpr) in fields {
                    let actual = self.check(fexpr)?;
                    let expected = rdef.fields.iter()
                        .find(|(n, _)| n == fname)
                        .map(|(_, t)| t.clone())
                        .ok_or_else(|| TypeError::Undefined(
                            format!("field `{}` on `{}`", fname, ty)))?;
                    if !expected.structurally_eq(&actual) {
                        return Err(TypeError::Mismatch {
                            expected,
                            actual,
                            context: format!("{}.{}", ty, fname),
                        });
                    }
                }
                Ok(Ty::named(ty))
            }

            Expr::Var(name) => {
                if self.consumed.contains(name) {
                    return Err(TypeError::LinearUsed(name.clone()));
                }
                let binding = self.lookup(name).cloned()
                    .ok_or_else(|| TypeError::Undefined(name.clone()))?;
                if self.any_borrow_on(name) {
                    return Err(TypeError::ExclusivityViolation {
                        location: name.clone(),
                        detail: "read while borrowed".into(),
                    });
                }
                Ok(binding.ty.clone())
            }

            Expr::Let { mutable, name, ann, value, body } => {
                // Borrows opened during `value` eval are conceptually owned by
                // the new binding. We record sigma before evaluating value so
                // we can close those specific borrows when the binding ends.
                let sigma_before_value = self.sigma.len();
                let value_ty = self.check(value)?;
                // If there's a source-level annotation AND the inferred
                // value type is structurally compatible with it, the
                // annotation wins. This handles the common case where the
                // value is more polymorphic than the annotation — e.g.
                // `var d: Dict<String, Int> = {}` where `{}` is
                // `Dict<Never, Never>`. The structural check catches
                // truly incompatible annotations (e.g. annotating an
                // `Int` binding as `String`).
                let binding_ty = match ann {
                    Some(ann_ty) if ann_ty.structurally_eq(&value_ty) => ann_ty.clone(),
                    Some(ann_ty) => {
                        return Err(TypeError::Mismatch {
                            expected: ann_ty.clone(),
                            actual: value_ty,
                            context: format!("annotation on `{}`", name),
                        });
                    }
                    None => value_ty,
                };
                self.push_scope();
                self.gamma.push((
                    name.clone(),
                    Binding { ty: binding_ty, mutable: *mutable },
                ));
                let body_ty = self.check(body)?;
                self.pop_scope();
                // Close any borrows opened while evaluating `value`; they belong
                // to the binding that just went out of scope.
                self.sigma.truncate(sigma_before_value);
                Ok(body_ty)
            }

            Expr::Assign { target, value } => {
                let binding = self.lookup(target)
                    .ok_or_else(|| TypeError::Undefined(target.clone()))?
                    .clone();

                // Two permitted forms:
                //   1. `x = v` where x is a mutable (`var`) binding —
                //      target type is the binding's direct type.
                //   2. `x = v` where x is an `inout T` param — the
                //      write goes through the inout; RHS must match
                //      the inner type T (not the inout itself).
                let expected = match &binding.ty {
                    Ty::Inout(_, inner) => (**inner).clone(),
                    _ => {
                        if !binding.mutable {
                            return Err(TypeError::NotMutable(target.clone()));
                        }
                        binding.ty.clone()
                    }
                };

                if self.any_borrow_on(target) {
                    return Err(TypeError::ExclusivityViolation {
                        location: target.clone(),
                        detail: "borrowed; cannot assign".into(),
                    });
                }
                let val_ty = self.check(value)?;
                if !expected.structurally_eq(&val_ty) {
                    return Err(TypeError::Mismatch {
                        expected,
                        actual: val_ty,
                        context: format!("assign to `{}`", target),
                    });
                }
                Ok(Ty::Unit)
            }

            Expr::Borrow(name) => {
                match self.can_borrow_from(name)? {
                    BorrowKind::Fresh(inner) => {
                        let region = self.open_fresh_borrow(name)?;
                        Ok(Ty::inout(region, inner))
                    }
                    BorrowKind::Reborrow(region, inner) => {
                        // Track the reborrow on the binding itself so that
                        // simultaneous reborrows of the same inout reject.
                        self.open_borrow_entry(name, region)?;
                        Ok(Ty::inout(region, inner))
                    }
                }
            }

            Expr::Call { f, args } => {
                // If `f` is a local binding with Fn type, treat this
                // like Apply — closures stored in let bindings get
                // called via the normal `f(args)` syntax.
                let local_fn_ty: Option<Ty> = self.lookup(f).map(|b| b.ty.clone());
                if let Some(Ty::Fn(param_tys, ret)) = local_fn_ty {
                    if param_tys.len() != args.len() {
                        return Err(TypeError::ArityMismatch {
                            expected: param_tys.len(), actual: args.len(),
                        });
                    }
                    let sigma_before_args = self.sigma.len();
                    for (arg, pty) in args.iter().zip(param_tys.iter()) {
                        let at = self.check(arg)?;
                        if !pty.structurally_eq(&at) {
                            return Err(TypeError::Mismatch {
                                expected: pty.clone(),
                                actual: at,
                                context: format!("call to `{}` (closure)", f),
                            });
                        }
                    }
                    self.sigma.truncate(sigma_before_args);
                    return Ok(*ret);
                }
                let sig = self.program.fns.get(f).cloned()
                    .ok_or_else(|| TypeError::Undefined(f.clone()))?;
                if sig.params.len() != args.len() {
                    return Err(TypeError::ArityMismatch {
                        expected: sig.params.len(),
                        actual: args.len(),
                    });
                }
                // Snapshot sigma before we open call-arg borrows, so we can close them after.
                let sigma_before_args = self.sigma.len();
                for (arg, (_, param_ty)) in args.iter().zip(sig.params.iter()) {
                    let arg_ty = self.check(arg)?;
                    match (param_ty, &arg_ty) {
                        (Ty::Inout(_, pt), Ty::Inout(_, at)) if pt.structurally_eq(at) => {}
                        (Ty::Inout(_, _), _) => {
                            return Err(TypeError::Mismatch {
                                expected: param_ty.clone(),
                                actual: arg_ty,
                                context: format!("call to `{}`", f),
                            });
                        }
                        (pt, at) if pt.structurally_eq(at) => {}
                        _ => {
                            return Err(TypeError::Mismatch {
                                expected: param_ty.clone(),
                                actual: arg_ty,
                                context: format!("call to `{}`", f),
                            });
                        }
                    }
                }
                // Close call-arg borrows (simplified lexical-borrow model:
                // borrows opened while evaluating args end when the call returns).
                self.sigma.truncate(sigma_before_args);
                Ok(sig.ret.clone())
            }

            Expr::Match { scrutinee, arms } => {
                if arms.is_empty() {
                    return Err(TypeError::EmptyMatch);
                }
                let scrut_ty = self.check(scrutinee)?;
                // Rule 1 (T-MatchInout): if scrutinee is inout, arms get inout
                // payloads. Otherwise pattern bindings get plain types.
                let (inner, inout_region) = match &scrut_ty {
                    Ty::Inout(r, t) => ((**t).clone(), Some(*r)),
                    Ty::Entry(_, _) => (scrut_ty.clone(), None),
                    _ => (scrut_ty.clone(), None),
                };

                let mut arm_tys = Vec::new();
                for arm in arms {
                    self.push_scope();
                    self.check_pattern(&arm.pat, &inner, inout_region)?;
                    let t = self.check(&arm.body)?;
                    self.pop_scope();
                    arm_tys.push(t);
                }
                // Simplified join: first non-Never arm's type wins.
                let result = arm_tys.iter().find(|t| **t != Ty::Never)
                    .cloned()
                    .unwrap_or(Ty::Never);
                Ok(result)
            }

            Expr::Variant { ty, variant, args } => {
                // Shorthand `.Variant(...)` (no explicit type prefix) gets
                // ty == "_". We can't resolve without bidirectional typing,
                // so accept with a permissive type. Parent expressions like
                // `throw` don't care about the inner type anyway.
                if ty == "_" {
                    for a in args {
                        let _ = self.check(a)?;
                    }
                    return Ok(Ty::Never);
                }
                let def = self.program.types.get(ty)
                    .ok_or_else(|| TypeError::Undefined(ty.clone()))?
                    .clone();
                let payload_tys = def.variants.iter()
                    .find(|(n, _)| n == variant)
                    .map(|(_, ts)| ts.clone())
                    .ok_or_else(|| TypeError::UnknownVariant {
                        ty: ty.clone(), variant: variant.clone(),
                    })?;
                if payload_tys.len() != args.len() {
                    return Err(TypeError::ArityMismatch {
                        expected: payload_tys.len(), actual: args.len(),
                    });
                }
                for (arg, expected) in args.iter().zip(payload_tys.iter()) {
                    let actual = self.check(arg)?;
                    if !expected.structurally_eq(&actual) {
                        return Err(TypeError::Mismatch {
                            expected: expected.clone(),
                            actual,
                            context: format!("variant `{}::{}`", ty, variant),
                        });
                    }
                }
                Ok(Ty::named(ty))
            }

            Expr::DictEmpty(k, v) => Ok(Ty::dict(k.clone(), v.clone())),

            Expr::DictEntry { dict, key } => {
                let binding = self.lookup(dict)
                    .ok_or_else(|| TypeError::Undefined(dict.clone()))?
                    .clone();
                let (region, v_ty) = match &binding.ty {
                    Ty::Inout(r, inner) => match &**inner {
                        Ty::Dict(_, v) => (*r, (**v).clone()),
                        _ => return Err(TypeError::NotAnInout {
                            what: dict.clone(), ty: binding.ty.clone(),
                        }),
                    },
                    _ => return Err(TypeError::NotAnInout {
                        what: dict.clone(), ty: binding.ty.clone(),
                    }),
                };
                let _ = self.check(key)?;
                Ok(Ty::entry(region, v_ty))
            }

            Expr::SlotInsert { slot, value } => {
                if self.consumed.contains(slot) {
                    return Err(TypeError::LinearUsed(slot.clone()));
                }
                let binding = self.lookup(slot)
                    .ok_or_else(|| TypeError::Undefined(slot.clone()))?
                    .clone();
                let (region, v_ty) = match &binding.ty {
                    Ty::Slot(r, t) => (*r, (**t).clone()),
                    _ => return Err(TypeError::Mismatch {
                        expected: Ty::slot(0, Ty::Unit),
                        actual: binding.ty.clone(),
                        context: format!("slot.insert on `{}`", slot),
                    }),
                };
                let val_ty = self.check(value)?;
                if !v_ty.structurally_eq(&val_ty) {
                    return Err(TypeError::Mismatch {
                        expected: v_ty,
                        actual: val_ty,
                        context: "slot.insert value".into(),
                    });
                }
                self.consumed.insert(slot.clone());
                Ok(Ty::inout(region, v_ty))
            }

            Expr::Seq(exprs) => {
                let mut last = Ty::Unit;
                for e in exprs {
                    last = self.check(e)?;
                }
                Ok(last)
            }

            Expr::MakeClosure { .. } | Expr::EnvLoad(_) => {
                // Compiler-internal nodes produced by the lift pass.
                // The checker runs *before* the lift pass, so user
                // source can never reach here. Panic — signifies a
                // pipeline ordering bug.
                panic!("checker saw compiler-internal node; lift ordering bug");
            }

            // Peeled above — see the loop at the top of `check`.
            Expr::Spanned(_, _) => unreachable!("Spanned peeled"),
        }
    }

    fn check_pattern(
        &mut self,
        pat: &Pattern,
        scrut_ty: &Ty,
        inout_region: Option<RegionId>,
    ) -> Result<(), TypeError> {
        match pat {
            Pattern::Wild => Ok(()),
            Pattern::IntLit(_) | Pattern::StringLit(_) => Ok(()),
            Pattern::Tuple(subs) | Pattern::List(subs) => {
                // Permissive: accept any scrutinee; sub-bindings are typed
                // Never so they unify with whatever downstream callers want.
                // Real tuple/list typing needs structure we don't track yet.
                for sp in subs {
                    self.check_pattern(sp, &Ty::Never, inout_region)?;
                }
                Ok(())
            }
            Pattern::Bind(name) => {
                let ty = match inout_region {
                    Some(r) => Ty::inout(r, scrut_ty.clone()),
                    None => scrut_ty.clone(),
                };
                self.gamma.push((name.clone(), Binding { ty, mutable: false }));
                Ok(())
            }
            Pattern::Record { ty, fields } => {
                let ty_name = match scrut_ty {
                    Ty::Named(n) => n.clone(),
                    Ty::Inout(_, inner) => match inner.as_ref() {
                        Ty::Named(n) => n.clone(),
                        _ => return Err(TypeError::Undefined(
                            format!("record pattern `{}` on non-record scrutinee", ty))),
                    },
                    _ => return Err(TypeError::Undefined(
                        format!("record pattern `{}` vs non-record scrutinee", ty))),
                };
                if ty != &ty_name {
                    return Err(TypeError::Undefined(
                        format!("record pattern `{}` doesn't match scrutinee `{}`", ty, ty_name)));
                }
                let def = self.program.records.get(&ty_name).cloned()
                    .ok_or_else(|| TypeError::Undefined(
                        format!("record type `{}`", ty_name)))?;
                for (fname, fpat) in fields {
                    let fty = def.fields.iter()
                        .find(|(n, _)| n == fname)
                        .map(|(_, t)| t.clone())
                        .ok_or_else(|| TypeError::Undefined(
                            format!("record `{}` has no field `{}`", ty_name, fname)))?;
                    self.check_pattern(fpat, &fty, inout_region)?;
                }
                Ok(())
            }
            Pattern::Variant { variant, sub } => {
                if let Ty::Entry(r, v) = scrut_ty {
                    return self.check_entry_pattern(variant, sub, *r, v);
                }
                // Pass-through for Never / non-Named scrutinees: tuple
                // sub-patterns land here because the tuple branch recurses
                // with Never, and nested .Variant patterns inside an arm
                // only resolve once we have proper tuple typing. Sub-
                // patterns get Never, which unifies with any downstream use.
                let ty_name = match scrut_ty {
                    Ty::Named(n) => n.clone(),
                    _ => {
                        for sp in sub {
                            self.check_pattern(sp, &Ty::Never, inout_region)?;
                        }
                        return Ok(());
                    }
                };
                let def = self.program.types.get(&ty_name).cloned()
                    .ok_or_else(|| TypeError::Undefined(
                        format!("sum type `{}`", ty_name)))?;
                let payload_tys = def.variants.iter()
                    .find(|(n, _)| n == variant)
                    .map(|(_, ts)| ts.clone())
                    .ok_or_else(|| TypeError::UnknownVariant {
                        ty: ty_name.clone(), variant: variant.clone(),
                    })?;
                if payload_tys.len() != sub.len() {
                    return Err(TypeError::ArityMismatch {
                        expected: payload_tys.len(), actual: sub.len(),
                    });
                }
                for (sp, pt) in sub.iter().zip(payload_tys.iter()) {
                    self.check_pattern(sp, pt, inout_region)?;
                }
                Ok(())
            }
        }
    }

    fn check_entry_pattern(
        &mut self,
        variant: &str,
        sub: &[Pattern],
        region: RegionId,
        v_ty: &Ty,
    ) -> Result<(), TypeError> {
        match variant {
            "Occupied" => {
                if sub.len() != 1 {
                    return Err(TypeError::ArityMismatch { expected: 1, actual: sub.len() });
                }
                match &sub[0] {
                    Pattern::Bind(name) => {
                        let ty = Ty::inout(region, v_ty.clone());
                        self.gamma.push((name.clone(), Binding { ty, mutable: false }));
                        Ok(())
                    }
                    Pattern::Wild => Ok(()),
                    _ => Err(TypeError::NonExhaustive),
                }
            }
            "Vacant" => {
                if sub.len() != 1 {
                    return Err(TypeError::ArityMismatch { expected: 1, actual: sub.len() });
                }
                match &sub[0] {
                    Pattern::Bind(name) => {
                        let ty = Ty::slot(region, v_ty.clone());
                        self.gamma.push((name.clone(), Binding { ty, mutable: false }));
                        Ok(())
                    }
                    Pattern::Wild => Ok(()),
                    _ => Err(TypeError::NonExhaustive),
                }
            }
            _ => Err(TypeError::UnknownVariant {
                ty: "Entry".into(), variant: variant.to_string(),
            }),
        }
    }
}
