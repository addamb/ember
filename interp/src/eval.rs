//! Tree-walking evaluator.
//!
//! Week-2 scope (per `stage0/interp_design.md`): literals, binding
//! read/write, operators, `if`, sequencing, aggregates (Array /
//! Tuple / RecordLit / Field / Assign).
//!
//! Not implemented yet: Borrow, Call, Match, Variant, DictEmpty,
//! DictEntry, SlotInsert, Throw. Hitting these produces a
//! `RuntimeError::NotImplemented` rather than a `todo!()` panic so
//! partial programs report a legible reason instead of aborting.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use ember_checker::ast::{Arm, BinOp, Expr, Pattern, Program};

use crate::env::Env;
use crate::error::RuntimeError;
use crate::ffi::BuiltinFn;
use crate::value::{Cell, ClosureData, InoutRef, Key, SlotRef, Value, cell};

pub struct Evaluator {
    pub program: Program,
    pub env: Env,
    pub builtins: HashMap<String, BuiltinFn>,
}

impl Evaluator {
    pub fn new(program: Program) -> Self {
        Self {
            program,
            env: Env::new(),
            builtins: HashMap::new(),
        }
    }

    pub fn with_builtins(mut self, builtins: HashMap<String, BuiltinFn>) -> Self {
        self.builtins = builtins;
        self
    }

    /// Entry point for running a program: look up `main`'s body and
    /// evaluate it. Week-2 stand-in for what `Expr::Call` will do in
    /// Week 3 for arbitrary fn invocations.
    pub fn call_main(&mut self) -> Result<Value, RuntimeError> {
        let body = self.program
            .fn_bodies
            .get("main")
            .cloned()
            .ok_or_else(|| RuntimeError::UndefinedBinding("main".into()))?;
        self.env.push_scope();
        let result = self.eval(&body);
        self.env.pop_scope();
        result
    }

    pub fn eval(&mut self, expr: &Expr) -> Result<Value, RuntimeError> {
        // Peel Spanned wrappers installed by the parser. The
        // interp doesn't surface line info in runtime errors, so
        // we just drop the line value.
        let mut cursor = expr;
        while let Expr::Spanned(_, inner) = cursor {
            cursor = inner.as_ref();
        }
        let expr = cursor;
        match expr {
            // ─── Literals ───────────────────────────────────
            Expr::IntLit(n)    => Ok(Value::Int(*n)),
            Expr::BoolLit(b)   => Ok(Value::Bool(*b)),
            Expr::StringLit(s) => Ok(Value::Str(s.clone())),
            Expr::UnitLit      => Ok(Value::Unit),
            Expr::Panic        => Err(RuntimeError::Panic("panic".into())),

            // ─── Variable read ──────────────────────────────
            // MVS: reading a binding produces an independent value.
            // `Value::clone` deep-clones every interior Cell except
            // `Inout`/`Slot`, so inout bindings correctly reborrow
            // while plain bindings copy.
            Expr::Var(name) => {
                let binding = self.env.lookup(name)?;
                let v = binding.cell.borrow().clone();
                Ok(v)
            }

            // ─── Binding introduction ───────────────────────
            // `let x = value; body` — evaluate value first, then
            // push a new scope, bind x, evaluate body, pop. The
            // `ann` annotation is a type-checker concern only; at
            // runtime we just use whatever value was computed.
            Expr::Let { mutable, name, ann: _, value, body } => {
                let value = self.eval(value)?;
                self.env.push_scope();
                self.env.bind(name, value, *mutable);
                let result = self.eval(body);
                self.env.pop_scope();
                result
            }

            // ─── Mutable binding overwrite ──────────────────
            // The checker proved `target` is a `var`. At runtime we
            // still verify the mutability flag and refuse otherwise
            // (treat as an interpreter/checker-bug trip-wire).
            Expr::Assign { target, value } => {
                let v = self.eval(value)?;
                let binding = self.env.lookup(target)?;
                // Two cases: assigning through an inout binding
                // writes through the InoutRef's cell; assigning
                // to a plain mutable binding writes the binding's
                // cell directly.
                let holds_inout = matches!(*binding.cell.borrow(), Value::Inout(_));
                if holds_inout {
                    // Reread to extract the Rc without borrowing across
                    // the next mutable borrow. The clone-of-Value here
                    // is cheap because Inout's clone shares the Rc.
                    let inout = match binding.cell.borrow().clone() {
                        Value::Inout(r) => r,
                        _ => unreachable!(),
                    };
                    *inout.cell.borrow_mut() = v;
                } else {
                    if !binding.mutable {
                        return Err(RuntimeError::NotMutable(target.clone()));
                    }
                    *binding.cell.borrow_mut() = v;
                }
                Ok(Value::Unit)
            }

            // ─── Operators ──────────────────────────────────
            Expr::Not(e) => match self.eval(e)? {
                Value::Bool(b) => Ok(Value::Bool(!b)),
                _ => Err(RuntimeError::Panic("!: operand not Bool".into())),
            },

            Expr::Deref(e) => match self.eval(e)? {
                // `*x` where x is inout: load the value from behind
                // the InoutRef's cell. Deep-clone per MVS — a value
                // read out doesn't alias.
                Value::Inout(r) => Ok(r.cell.borrow().clone()),
                other => Err(RuntimeError::Panic(
                    format!("*expr: not an inout, got {:?}", other))),
            },

            Expr::Lambda(params, body) => {
                // Snapshot the current env → the closure's captures.
                let captured = self.env.snapshot();
                let param_names: Vec<String> = params.iter()
                    .map(|(n, _)| n.clone()).collect();
                Ok(Value::Closure(std::rc::Rc::new(ClosureData {
                    params: param_names,
                    body: (**body).clone(),
                    captured,
                })))
            }

            Expr::Apply(callee, args) => {
                let callee_val = self.eval(callee)?;
                let closure = match callee_val {
                    Value::Closure(c) => c,
                    other => return Err(RuntimeError::Panic(
                        format!("Apply: not a closure: {:?}", other))),
                };
                let mut arg_vals = Vec::with_capacity(args.len());
                for a in args { arg_vals.push(self.eval(a)?); }
                self.apply_closure(&closure, arg_vals)
            }

            Expr::Spawn(name, args) => {
                // Interp runs the spawned fn SERIALLY (tree-walker is
                // !Send). Preserves semantics (fn completes before
                // the task handle is used); real concurrency only
                // in the compiled backend.
                let sig = self.program.fns.get(name).cloned()
                    .ok_or_else(|| RuntimeError::UndefinedBinding(name.clone()))?;
                let body = self.program.fn_bodies.get(name).cloned()
                    .ok_or_else(|| RuntimeError::UndefinedBinding(name.clone()))?;
                let mut arg_vals = Vec::with_capacity(args.len());
                for a in args {
                    arg_vals.push(self.eval(a)?);
                }
                self.env.push_scope();
                for (arg, (pname, _)) in arg_vals.into_iter().zip(sig.params.iter()) {
                    self.env.bind(pname, arg, false);
                }
                let _ = self.eval(&body)?;
                self.env.pop_scope();
                Ok(Value::Int(0))
            }
            Expr::BinOp { op, lhs, rhs } => self.eval_binop(*op, lhs, rhs),

            // ─── Control flow ───────────────────────────────
            Expr::If { cond, then, else_ } => match self.eval(cond)? {
                Value::Bool(true)  => self.eval(then),
                Value::Bool(false) => self.eval(else_),
                _ => Err(RuntimeError::Panic("if: condition not Bool".into())),
            },
            Expr::Seq(exprs) => {
                let mut last = Value::Unit;
                for e in exprs {
                    last = self.eval(e)?;
                }
                Ok(last)
            }
            Expr::For { var, var_ty: _, iter, body } => {
                let iter_val = self.eval(iter)?;
                let cells = match iter_val {
                    Value::Array(cs) => cs,
                    other => return Err(RuntimeError::Panic(
                        format!("for: iter not Array, got {:?}", other))),
                };
                for c in cells {
                    let elem = c.borrow().clone();
                    self.env.push_scope();
                    self.env.bind(var, elem, false);
                    let _ = self.eval(body)?;
                    self.env.pop_scope();
                }
                Ok(Value::Unit)
            }
            Expr::Throw(_) => Err(RuntimeError::NotImplemented("throw (Week-6+)")),

            // ─── Aggregates ─────────────────────────────────
            Expr::Array(elems) => {
                let mut cells: Vec<Cell> = Vec::with_capacity(elems.len());
                for e in elems {
                    cells.push(cell(self.eval(e)?));
                }
                Ok(Value::Array(cells))
            }
            Expr::Tuple(elems) => {
                // Week-2: reuse Array at runtime for tuples; the type
                // system distinguishes them, the evaluator doesn't need
                // to until pattern matching on tuples lands.
                let mut cells: Vec<Cell> = Vec::with_capacity(elems.len());
                for e in elems {
                    cells.push(cell(self.eval(e)?));
                }
                Ok(Value::Array(cells))
            }
            Expr::RecordLit { ty: _, fields } => {
                let mut record = std::collections::BTreeMap::new();
                for (name, fexpr) in fields {
                    let v = self.eval(fexpr)?;
                    record.insert(name.clone(), cell(v));
                }
                Ok(Value::Record(record))
            }
            Expr::Field(recv, field_name) => {
                let recv_val = self.eval(recv)?;
                self.project_field(recv_val, field_name)
            }

            // ─── Rule-carrying (Week 3) ─────────────────────
            Expr::Borrow(name)           => self.eval_borrow(name),
            Expr::Variant { variant, args, .. } => self.eval_variant(variant, args),
            Expr::Call { f, args }       => self.eval_call(f, args),
            Expr::Match { scrutinee, arms } => self.eval_match(scrutinee, arms),

            // ─── Dicts and Entry/Slot (Rule 2 runtime) ──────
            Expr::DictEmpty(_, _)            => Ok(Value::Dict(BTreeMap::new())),
            Expr::DictEntry { dict, key }    => self.eval_dict_entry(dict, key),
            Expr::SlotInsert { slot, value } => self.eval_slot_insert(slot, value),

            // Compiler-internal nodes — only produced by the
            // closure-lifting pass (compiler side). Interp never
            // runs that pass, so these shouldn't appear; hitting
            // them means AST manipulation has leaked across layers.
            Expr::MakeClosure { .. } | Expr::EnvLoad(_) => Err(
                RuntimeError::Panic(
                    "interp saw compiler-internal closure node".into()
                )),

            // Peeled above — see the loop at the top of `eval`.
            Expr::Spanned(_, _) => unreachable!("Spanned peeled"),
        }
    }

    // ─── Borrow: &x (Rule T-Reborrow sibling) ───────────────
    //
    // Produces a `Value::Inout(InoutRef)`. The InoutRef's cell is:
    //   - If the binding currently holds a non-Inout value (fresh
    //     borrow): the binding's own Cell. Shared Rc means the
    //     InoutRef and the binding point at the same storage.
    //   - If the binding already holds Value::Inout (reborrow —
    //     typical for borrowing an inout parameter from inside a
    //     fn body): the inner Inout's cell, Rc-cloned. The chain
    //     stays one-deep: an InoutRef.cell never points at another
    //     Value::Inout.
    //
    // The checker proved exclusivity. RefCell's borrow_mut panic is
    // the belt-and-braces backstop — a panic there indicates an
    // interpreter or checker bug, not a user bug.
    fn eval_borrow(&self, name: &str) -> Result<Value, RuntimeError> {
        let binding = self.env.lookup(name)?;
        // Decide fresh vs. reborrow by peeking at the binding value.
        let inner_cell = {
            let guard = binding.cell.borrow();
            match &*guard {
                Value::Inout(r) => r.cell.clone(),
                _ => {
                    // Fresh borrow requires the binding itself to be
                    // mutable. Inout params are bound with mutable=false
                    // because they go through the reborrow branch above.
                    if !binding.mutable {
                        return Err(RuntimeError::NotMutable(name.into()));
                    }
                    binding.cell.clone()
                }
            }
        };
        Ok(Value::Inout(InoutRef { cell: inner_cell }))
    }

    // ─── Variant: construct a sum value ─────────────────────
    fn eval_variant(&mut self, variant: &str, args: &[Expr])
        -> Result<Value, RuntimeError>
    {
        let mut payload: Vec<Cell> = Vec::with_capacity(args.len());
        for a in args {
            payload.push(cell(self.eval(a)?));
        }
        Ok(Value::Sum { variant: variant.to_string(), payload })
    }

    // ─── Call: fn invocation (Rule T-CallInout) ─────────────
    //
    // Evaluate each arg, push a new scope, bind parameters, evaluate
    // the body, pop. Inout parameters: the arg value is `Value::Inout`;
    // the binding stores that Inout directly, so reading the param
    // inside the body yields `Value::Inout` (via clone → Rc::clone),
    // and `&param` reborrows. Value parameters: binding stores a
    // deep-cloned value; mutation inside the fn is confined.
    fn eval_call(&mut self, f: &str, args: &[Expr]) -> Result<Value, RuntimeError> {
        // If `f` is a local binding holding a Closure, dispatch
        // as closure application (matches the checker's Call
        // fall-through for Ty::Fn bindings). Extract the closure
        // Rc first to avoid borrowing self through the lookup.
        let local_closure: Option<std::rc::Rc<crate::value::ClosureData>> =
            match self.env.lookup(f) {
                Ok(b) => match b.cell.borrow().clone() {
                    Value::Closure(c) => Some(c),
                    _ => None,
                },
                Err(_) => None,
            };
        if let Some(c) = local_closure {
            let mut arg_vals = Vec::with_capacity(args.len());
            for a in args { arg_vals.push(self.eval(a)?); }
            return self.apply_closure(&c, arg_vals);
        }
        let sig = self.program.fns.get(f).cloned()
            .ok_or_else(|| RuntimeError::UndefinedBinding(f.into()))?;
        if args.len() != sig.params.len() {
            return Err(RuntimeError::Panic(format!(
                "call `{}`: arity (checker bug)", f)));
        }

        // Evaluate args eagerly, left-to-right.
        let mut arg_vals: Vec<Value> = Vec::with_capacity(args.len());
        for a in args {
            arg_vals.push(self.eval(a)?);
        }

        // Dispatch: builtins (FFI) win over fn_bodies. A user-defined
        // fn named the same as a builtin would override the builtin
        // via the sig-registration path; we don't guard against that.
        if let Some(builtin) = self.builtins.get(f).copied() {
            return builtin(arg_vals);
        }

        let body = self.program.fn_bodies.get(f).cloned()
            .ok_or(RuntimeError::NotImplemented(
                "fn has no body and is not a registered builtin"))?;

        self.env.push_scope();
        for (arg, (pname, _pty)) in arg_vals.into_iter().zip(sig.params.iter()) {
            self.env.bind(pname, arg, false);
        }
        let result = self.eval(&body);
        self.env.pop_scope();
        result
    }

    /// Apply a closure to arguments. Pushes a scope with captured
    /// bindings first, then params (so params shadow captures of
    /// the same name), evaluates body, pops scope.
    fn apply_closure(
        &mut self,
        closure: &ClosureData,
        args: Vec<Value>,
    ) -> Result<Value, RuntimeError> {
        if args.len() != closure.params.len() {
            return Err(RuntimeError::Panic(format!(
                "closure arity: expected {}, got {}",
                closure.params.len(), args.len())));
        }
        self.env.push_scope();
        for (name, captured_cell) in &closure.captured {
            self.env.bind_cell(name, captured_cell.clone(), false);
        }
        for (pname, arg) in closure.params.iter().zip(args.into_iter()) {
            self.env.bind(pname, arg, false);
        }
        let result = self.eval(&closure.body);
        self.env.pop_scope();
        result
    }

    // ─── Dict / Entry / Slot (Rule T-Entry, T-MatchEntry at runtime) ──
    //
    // `dict.entry(k)` on an inout dict either returns an Entry::Occupied
    // whose payload is the existing value's cell (so match-binding gives
    // the user an `inout V`), or Entry::Vacant whose payload is a
    // `Value::Slot` carrying the dict's storage cell plus the key so
    // `slot.insert(v)` can write into the dict.
    //
    // The Occupied/Vacant variants aren't a user-defined sum — they're
    // built-in shapes the checker handles specially (see
    // `check_entry_pattern`). At runtime they're ordinary `Value::Sum`s
    // whose payloads carry the right inout / slot values so regular
    // pattern matching binds them correctly.

    fn eval_dict_entry(&mut self, dict_name: &str, key_expr: &Expr)
        -> Result<Value, RuntimeError>
    {
        let dict_cell = {
            let binding = self.env.lookup(dict_name)?;
            let guard = binding.cell.borrow();
            match &*guard {
                Value::Inout(r) => r.cell.clone(),
                _ => return Err(RuntimeError::Panic(format!(
                    "dict.entry: `{}` not an inout binding", dict_name))),
            }
        };

        let key_val = self.eval(key_expr)?;
        let key = match key_val {
            Value::Int(n)  => Key::Int(n),
            Value::Str(s)  => Key::Str(s),
            Value::Bool(b) => Key::Bool(b),
            v => return Err(RuntimeError::Panic(format!(
                "dict key must be Int/Str/Bool, got {:?}", v))),
        };

        // Probe the dict. Check membership; if present, grab the
        // value cell. If absent, construct a slot. Do both with a
        // single borrow of the dict cell to avoid any race with
        // our own re-borrow on the way out.
        let existing_cell: Option<Cell> = {
            let guard = dict_cell.borrow();
            match &*guard {
                Value::Dict(map) => map.get(&key).cloned(),
                _ => return Err(RuntimeError::Panic(
                    "dict.entry: binding does not hold a Dict".into())),
            }
        };

        match existing_cell {
            Some(value_cell) => Ok(Value::Sum {
                variant: "Occupied".into(),
                payload: vec![cell(Value::Inout(InoutRef { cell: value_cell }))],
            }),
            None => {
                let slot = SlotRef {
                    dict_cell,
                    key,
                    consumed: Rc::new(RefCell::new(false)),
                };
                Ok(Value::Sum {
                    variant: "Vacant".into(),
                    payload: vec![cell(Value::Slot(slot))],
                })
            }
        }
    }

    fn eval_slot_insert(&mut self, slot_name: &str, value_expr: &Expr)
        -> Result<Value, RuntimeError>
    {
        // Extract the SlotRef from the binding by clone — SlotRef is
        // Rc-based so cloning doesn't duplicate state, only the handle.
        let slot = {
            let binding = self.env.lookup(slot_name)?;
            let guard = binding.cell.borrow();
            match &*guard {
                Value::Slot(s) => s.clone(),
                _ => return Err(RuntimeError::Panic(format!(
                    "slot.insert: `{}` is not a slot", slot_name))),
            }
        };

        if *slot.consumed.borrow() {
            return Err(RuntimeError::LinearUseConsumed(slot_name.into()));
        }

        let new_value = self.eval(value_expr)?;
        *slot.consumed.borrow_mut() = true;

        // Insert into the underlying dict and produce an inout to the
        // newly-inserted value. Returning the inout matches the
        // checker's T-Entry rule: `Slot<T>[ρ].insert` → `inout_ρ T`.
        let inserted = cell(new_value);
        match &mut *slot.dict_cell.borrow_mut() {
            Value::Dict(map) => { map.insert(slot.key.clone(), inserted.clone()); }
            _ => return Err(RuntimeError::Panic(
                "slot.insert: dict_cell does not hold a Dict".into())),
        }
        Ok(Value::Inout(InoutRef { cell: inserted }))
    }

    // ─── Match (Rule T-MatchInout at runtime) ───────────────
    //
    // If the scrutinee is `Value::Inout(r)`, we match against the
    // underlying value but remember the cell for projection — any
    // `Pattern::Bind` inside the successful arm produces a
    // `Value::Inout` pointing at the corresponding payload cell.
    // This is how the type-level rule "pattern binding in each arm
    // inherits the scrutinee's inout region" gets realized.
    //
    // Primary rollback concern: if a pattern partially binds names
    // before failing on a sub-pattern, those bindings must not leak
    // into the arm body. We push a scope before each attempt and
    // pop it if the pattern fails.
    fn eval_match(&mut self, scrutinee: &Expr, arms: &[Arm])
        -> Result<Value, RuntimeError>
    {
        let scrut = self.eval(scrutinee)?;
        // Split scrut into (value-to-match-against, cell-if-inout).
        let (scrut_val, scrut_cell) = match scrut {
            Value::Inout(r) => {
                let v = r.cell.borrow().clone();
                (v, Some(r.cell))
            }
            other => (other, None),
        };

        for arm in arms {
            self.env.push_scope();
            let matched = self.match_pattern(
                &arm.pat,
                &scrut_val,
                scrut_cell.as_ref(),
            )?;
            if matched {
                let result = self.eval(&arm.body);
                self.env.pop_scope();
                return result;
            }
            self.env.pop_scope();
        }
        Err(RuntimeError::Panic("non-exhaustive match".into()))
    }

    /// Attempt to match `pat` against `scrut`. Returns Ok(true) with
    /// bindings installed in the current scope; Ok(false) if the
    /// shape/tag doesn't match and this arm should be skipped;
    /// Err for internal errors.
    ///
    /// `scrut_cell` is Some when the scrutinee was projected out of
    /// an inout — in that case, `Bind` patterns produce an Inout
    /// pointing at the same cell (Rule 1 runtime), so downstream
    /// writes through the binding propagate.
    fn match_pattern(
        &mut self,
        pat: &Pattern,
        scrut: &Value,
        scrut_cell: Option<&Cell>,
    ) -> Result<bool, RuntimeError> {
        match pat {
            Pattern::Wild => Ok(true),

            Pattern::IntLit(n) => Ok(matches!(scrut, Value::Int(m) if m == n)),
            Pattern::StringLit(s) => {
                Ok(matches!(scrut, Value::Str(t) if t == s))
            }

            Pattern::Bind(name) => {
                let v = match scrut_cell {
                    Some(c) => Value::Inout(InoutRef { cell: c.clone() }),
                    None    => scrut.clone(),
                };
                self.env.bind(name, v, false);
                Ok(true)
            }

            Pattern::Variant { variant, sub } => {
                let Value::Sum { variant: sv, payload } = scrut else {
                    return Ok(false);
                };
                if variant != sv { return Ok(false); }
                if sub.len() != payload.len() {
                    // Checker should reject this; belt-and-braces.
                    return Ok(false);
                }
                for (subpat, payload_cell) in sub.iter().zip(payload.iter()) {
                    let sub_val = payload_cell.borrow().clone();
                    let sub_cell = if scrut_cell.is_some() {
                        Some(payload_cell)
                    } else {
                        None
                    };
                    if !self.match_pattern(subpat, &sub_val, sub_cell)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }

            Pattern::Tuple(subs) | Pattern::List(subs) => {
                let Value::Array(elems) = scrut else { return Ok(false); };
                if subs.len() != elems.len() { return Ok(false); }
                for (subpat, elem_cell) in subs.iter().zip(elems.iter()) {
                    let sub_val = elem_cell.borrow().clone();
                    let sub_cell = if scrut_cell.is_some() {
                        Some(elem_cell)
                    } else {
                        None
                    };
                    if !self.match_pattern(subpat, &sub_val, sub_cell)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }

            Pattern::Record { ty: _, fields } => {
                let Value::Record(record) = scrut else { return Ok(false); };
                for (fname, subpat) in fields {
                    let field_cell = match record.get(fname) {
                        Some(c) => c,
                        None => return Ok(false),
                    };
                    let sub_val = field_cell.borrow().clone();
                    let sub_cell = if scrut_cell.is_some() {
                        Some(field_cell)
                    } else {
                        None
                    };
                    if !self.match_pattern(subpat, &sub_val, sub_cell)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }

    fn eval_binop(&mut self, op: BinOp, lhs: &Expr, rhs: &Expr)
        -> Result<Value, RuntimeError>
    {
        // Short-circuit for And/Or.
        match op {
            BinOp::And => {
                let l = self.eval(lhs)?;
                return match l {
                    Value::Bool(false) => Ok(Value::Bool(false)),
                    Value::Bool(true)  => match self.eval(rhs)? {
                        Value::Bool(b) => Ok(Value::Bool(b)),
                        _ => Err(RuntimeError::Panic("&&: rhs not Bool".into())),
                    },
                    _ => Err(RuntimeError::Panic("&&: lhs not Bool".into())),
                };
            }
            BinOp::Or => {
                let l = self.eval(lhs)?;
                return match l {
                    Value::Bool(true)  => Ok(Value::Bool(true)),
                    Value::Bool(false) => match self.eval(rhs)? {
                        Value::Bool(b) => Ok(Value::Bool(b)),
                        _ => Err(RuntimeError::Panic("||: rhs not Bool".into())),
                    },
                    _ => Err(RuntimeError::Panic("||: lhs not Bool".into())),
                };
            }
            _ => {}
        }

        let l = self.eval(lhs)?;
        let r = self.eval(rhs)?;

        match op {
            BinOp::Eq  => Ok(Value::Bool(values_equal(&l, &r))),
            BinOp::Neq => Ok(Value::Bool(!values_equal(&l, &r))),
            BinOp::Lt | BinOp::Leq | BinOp::Gt | BinOp::Geq => match (l, r) {
                (Value::Int(a), Value::Int(b)) => Ok(Value::Bool(match op {
                    BinOp::Lt  => a <  b,
                    BinOp::Leq => a <= b,
                    BinOp::Gt  => a >  b,
                    BinOp::Geq => a >= b,
                    _ => unreachable!(),
                })),
                _ => Err(RuntimeError::Panic(
                    format!("{:?}: operands not Int", op))),
            },
            BinOp::Add => match (l, r) {
                (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a + b)),
                (Value::Str(a), Value::Str(b)) => Ok(Value::Str(a + &b)),
                _ => Err(RuntimeError::Panic("+: incompatible operands".into())),
            },
            BinOp::Sub => match (l, r) {
                (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a - b)),
                _ => Err(RuntimeError::Panic("-: operands not Int".into())),
            },
            BinOp::Mul => match (l, r) {
                (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a * b)),
                _ => Err(RuntimeError::Panic("*: operands not Int".into())),
            },
            BinOp::Div => match (l, r) {
                (Value::Int(_), Value::Int(0)) => Err(RuntimeError::DivisionByZero),
                (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a / b)),
                _ => Err(RuntimeError::Panic("/: operands not Int".into())),
            },
            // And/Or handled above.
            BinOp::And | BinOp::Or => unreachable!(),
        }
    }

    /// Project a field out of a Record, handling both plain-record
    /// receivers and inout-record receivers. For inout receivers,
    /// the result is a fresh `Inout` whose cell IS the field's
    /// storage — the checker's Rule 1 (inout projection on match)
    /// has its sibling form here for field access.
    fn project_field(&self, recv: Value, field_name: &str)
        -> Result<Value, RuntimeError>
    {
        match recv {
            Value::Record(fields) => {
                let field_cell = fields.get(field_name).ok_or_else(|| {
                    RuntimeError::Panic(format!(
                        "missing field `{}` (checker bug)", field_name))
                })?;
                Ok(field_cell.borrow().clone())
            }
            Value::Inout(inout) => {
                // Peek at the inout's contents, find the field cell,
                // then build a new Inout that references the field
                // cell directly.
                let cell_ref = inout.cell.borrow();
                match &*cell_ref {
                    Value::Record(fields) => {
                        let field_cell = fields.get(field_name).ok_or_else(|| {
                            RuntimeError::Panic(format!(
                                "missing field `{}` (checker bug)", field_name))
                        })?;
                        Ok(Value::Inout(InoutRef { cell: field_cell.clone() }))
                    }
                    _ => Err(RuntimeError::Panic(
                        "field access on non-record inout (checker bug)".into()
                    )),
                }
            }
            _ => Err(RuntimeError::Panic(
                "field access on non-record (checker bug)".into()
            )),
        }
    }
}

// ─── Value equality ────────────────────────────────────────
//
// Implemented manually because our `Value` contains `Rc<RefCell<Value>>`
// cells which don't derive PartialEq. This is the recursive deep-
// equality needed for `==` and `!=` at runtime.

pub fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Int(x),  Value::Int(y))  => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Str(x),  Value::Str(y))  => x == y,
        (Value::Unit,    Value::Unit)    => true,
        (Value::Never,   _) | (_, Value::Never) => false,
        (Value::Record(a), Value::Record(b)) => {
            a.len() == b.len()
                && a.iter().zip(b.iter()).all(|((ka, ca), (kb, cb))| {
                    ka == kb && values_equal(&ca.borrow(), &cb.borrow())
                })
        }
        (Value::Sum { variant: va, payload: pa },
         Value::Sum { variant: vb, payload: pb }) => {
            va == vb && pa.len() == pb.len()
                && pa.iter().zip(pb.iter()).all(|(ca, cb)| {
                    values_equal(&ca.borrow(), &cb.borrow())
                })
        }
        (Value::Array(xs), Value::Array(ys)) => {
            xs.len() == ys.len()
                && xs.iter().zip(ys.iter()).all(|(ca, cb)| {
                    values_equal(&ca.borrow(), &cb.borrow())
                })
        }
        // Inout / Slot / Dict equality not exposed to user programs yet.
        _ => false,
    }
}
