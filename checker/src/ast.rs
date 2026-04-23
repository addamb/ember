//! Core language AST for the Ember type checker.
//!
//! Deliberately minimal: enough surface to express the A1/A2/R1/R11 starter
//! tests and scale toward match-on-inout + Entry/Slot rules.

use std::collections::HashMap;
use std::fmt;

pub type RegionId = u32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    Int,
    Bool,
    Str,
    Unit,
    Never,
    Named(String),
    Dict(Box<Ty>, Box<Ty>),
    /// `Array<T>` — mutable heterogeneous-per-call-site array.
    /// Element type is tracked at the type level so `for x in arr`
    /// can infer the loop binding's type and so codegen can pick
    /// the correct runtime getter without a source annotation.
    /// Bare `Array` in source → `Ty::Array(Box::new(Ty::Never))`
    /// for backward compat with programs that predate Phase 22.
    Array(Box<Ty>),
    Inout(RegionId, Box<Ty>),
    Entry(RegionId, Box<Ty>),
    Slot(RegionId, Box<Ty>),
    /// `Fn(T1, T2, ...) -> R` — first-class fn type. Value is a
    /// closure: code pointer + captured environment.
    Fn(Vec<Ty>, Box<Ty>),
}

impl Ty {
    pub fn inout(region: RegionId, inner: Ty) -> Ty { Ty::Inout(region, Box::new(inner)) }
    pub fn entry(region: RegionId, inner: Ty) -> Ty { Ty::Entry(region, Box::new(inner)) }
    pub fn slot(region: RegionId, inner: Ty) -> Ty { Ty::Slot(region, Box::new(inner)) }
    pub fn dict(k: Ty, v: Ty) -> Ty { Ty::Dict(Box::new(k), Box::new(v)) }
    pub fn array(elem: Ty) -> Ty { Ty::Array(Box::new(elem)) }
    pub fn named(s: &str) -> Ty { Ty::Named(s.to_string()) }

    /// True when `ty` is any Array — parameterized or not.
    pub fn is_array(&self) -> bool {
        match self {
            Ty::Array(_) => true,
            Ty::Named(n) => n == "Array",
            _ => false,
        }
    }

    /// Element type of an Array, if known. Returns `Ty::Never` for
    /// the legacy unparameterized `Ty::Named("Array")`.
    pub fn array_elem(&self) -> Option<Ty> {
        match self {
            Ty::Array(t) => Some((**t).clone()),
            Ty::Named(n) if n == "Array" => Some(Ty::Never),
            _ => None,
        }
    }

    /// Compare ignoring concrete region identities (structural equality).
    pub fn structurally_eq(&self, other: &Ty) -> bool {
        match (self, other) {
            (Ty::Int, Ty::Int)
            | (Ty::Bool, Ty::Bool)
            | (Ty::Str, Ty::Str)
            | (Ty::Unit, Ty::Unit)
            | (Ty::Never, _)
            | (_, Ty::Never) => true,
            (Ty::Named(a), Ty::Named(b)) => a == b,
            (Ty::Dict(ak, av), Ty::Dict(bk, bv)) => ak.structurally_eq(bk) && av.structurally_eq(bv),
            // Two Array types are equal when their element types
            // are (structurally). Mixed Array / Array<T> / Array<U>
            // compare via array_elem so the unparameterized legacy
            // form unifies with any T.
            (Ty::Array(a), Ty::Array(b)) => a.structurally_eq(b),
            (Ty::Array(_), Ty::Named(n)) | (Ty::Named(n), Ty::Array(_)) if n == "Array" => true,
            (Ty::Inout(_, a), Ty::Inout(_, b)) => a.structurally_eq(b),
            (Ty::Entry(_, a), Ty::Entry(_, b)) => a.structurally_eq(b),
            (Ty::Slot(_, a), Ty::Slot(_, b)) => a.structurally_eq(b),
            (Ty::Fn(ps_a, r_a), Ty::Fn(ps_b, r_b)) => {
                ps_a.len() == ps_b.len()
                    && ps_a.iter().zip(ps_b.iter()).all(|(a, b)| a.structurally_eq(b))
                    && r_a.structurally_eq(r_b)
            }
            _ => false,
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::Int => write!(f, "Int"),
            Ty::Bool => write!(f, "Bool"),
            Ty::Str => write!(f, "String"),
            Ty::Unit => write!(f, "()"),
            Ty::Never => write!(f, "Never"),
            Ty::Named(n) => write!(f, "{}", n),
            Ty::Dict(k, v) => write!(f, "Dict<{}, {}>", k, v),
            Ty::Array(t) => match t.as_ref() {
                Ty::Never => write!(f, "Array"),
                other => write!(f, "Array<{}>", other),
            },
            Ty::Inout(r, t) => write!(f, "inout_'r{} {}", r, t),
            Ty::Entry(r, t) => write!(f, "Entry<{}>['r{}]", t, r),
            Ty::Slot(r, t) => write!(f, "Slot<{}>['r{}]", t, r),
            Ty::Fn(ps, r) => {
                write!(f, "Fn(")?;
                for (i, p) in ps.iter().enumerate() {
                    if i > 0 { write!(f, ", ")?; }
                    write!(f, "{}", p)?;
                }
                write!(f, ") -> {}", r)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum Expr {
    IntLit(i64),
    BoolLit(bool),
    StringLit(String),
    UnitLit,
    Panic,
    Var(String),
    /// `e.field` — record field access. May project inout when receiver is inout.
    Field(Box<Expr>, String),
    /// `TyName(field: value, ...)` — record construction.
    RecordLit { ty: String, fields: Vec<(String, Expr)> },
    /// `if cond { then } else { else_ }` — both branches must agree on type.
    If { cond: Box<Expr>, then: Box<Expr>, else_: Box<Expr> },
    /// `!expr` — boolean negation.
    Not(Box<Expr>),
    /// `*expr` — dereference an `inout T` to produce a `T`. The inverse
    /// of `&x` in argument position: where `&x` takes the value's
    /// address and packages it as `inout`, `*x` reads the value back
    /// through the inout reference.
    Deref(Box<Expr>),
    /// `spawn fn_name(args...)` — run a fn on a fresh OS thread,
    /// passing args. Returns a `Task` handle. Phase-1 runtime
    /// primitive (see `stage0/codegen_strategy.md`). v1 supports 0
    /// and 1 args; more would need heap-allocated arg blocks.
    Spawn(String, Vec<Expr>),
    /// `{ name: Ty, ... in body }` — closure / lambda expression.
    /// Param types explicit for v1 (no inference). Body is a
    /// single expression. Value is an `Fn(...)  -> R` closure that
    /// can be stored, passed, and applied.
    Lambda(Vec<(String, Ty)>, Box<Expr>),
    /// `callee(args)` where `callee` is any expression (not just
    /// a known fn name). Lowered differently from `Call` — this
    /// is fn-valued dispatch for closures / first-class fns.
    Apply(Box<Expr>, Vec<Expr>),
    /// Compiler-internal: construct a closure value. Produced by
    /// the lift pass; evaluates to a heap block whose user-visible
    /// form is a fat pointer `[fn_ptr, env_ptr]`. `captures` is a
    /// list of expressions evaluated at construction time and
    /// stored in the env block. `bitmap` encodes each capture's
    /// resource kind (2 bits per slot): `00` plain value, `01`
    /// var-box, `10` closure. The runtime uses the bitmap to
    /// recursively release captured resources when the closure
    /// itself is freed.
    MakeClosure { fn_name: String, captures: Vec<Expr>, bitmap: u64 },
    /// Compiler-internal: load an i64 from the lifted fn's implicit
    /// `__env` parameter at the given byte offset. Produced by the
    /// lift pass when rewriting a captured variable reference.
    EnvLoad(u32),
    /// `throw expr` — evaluates inner, has type Never so it unifies with
    /// any branch sibling for type-join purposes.
    Throw(Box<Expr>),
    /// Binary op: logical and/or, equality, int arithmetic, string concat.
    BinOp { op: BinOp, lhs: Box<Expr>, rhs: Box<Expr> },
    /// Array/list literal: `[a, b, c]`.
    Array(Vec<Expr>),
    /// Tuple literal: `(a, b)`.
    Tuple(Vec<Expr>),
    /// `let` (immutable) or `var` (mutable) binding with a body that's type-
    /// checked in the extended environment. `ann` is the optional source-
    /// level type annotation (`let x: T = e`); when present and
    /// structurally compatible with the value's inferred type, it
    /// *overrides* the inferred type — useful when the value is more
    /// polymorphic than the annotation (e.g. `var d: Dict<String, Int>
    /// = {}` where `{}` has inferred type `Dict<Never, Never>`).
    Let {
        mutable: bool,
        name: String,
        ann: Option<Ty>,
        value: Box<Expr>,
        body: Box<Expr>,
    },
    /// `x = value` — assignment to a mutable var. Lvalue is name-only.
    Assign { target: String, value: Box<Expr> },
    /// `&x` — inout reference to a mutable var.
    Borrow(String),
    /// Ordinary function call. No method syntax yet; functions named globally.
    Call { f: String, args: Vec<Expr> },
    /// `match scrutinee { arm, arm, ... }`
    Match { scrutinee: Box<Expr>, arms: Vec<Arm> },
    /// `Ty::Variant(args)` — construct a sum-type variant.
    Variant { ty: String, variant: String, args: Vec<Expr> },
    /// Empty dict literal with known key/value types.
    DictEmpty(Ty, Ty),
    /// `d.entry(k)` — requires `d` to be an inout dict binding in scope.
    DictEntry { dict: String, key: Box<Expr> },
    /// `slot.insert(v)` — consumes a Slot binding (linear).
    SlotInsert { slot: String, value: Box<Expr> },
    /// Expression sequence; value = final expression.
    Seq(Vec<Expr>),
    /// `for name[: T] in iter { body }` — iterate an Array,
    /// binding each element to `name` in the body's scope. The
    /// optional `T` annotation tells codegen which runtime
    /// getter to use (ember_array_get_int / _str / _ for
    /// polymorphic resource-kind retain). Without it, defaults
    /// to Int.
    For { var: String, var_ty: Option<Ty>, iter: Box<Expr>, body: Box<Expr> },
    /// Parser-attached source-line span. Wraps an inner expression
    /// with the 1-based line where it started. Walkers strip this
    /// wrapper at the top of their match via a small helper and
    /// use the stored line to localize error messages. Producing
    /// this variant is the parser's job; no other pass does.
    Spanned(u32, Box<Expr>),
}

impl Expr {
    /// Return the inner Expr, peeling any Spanned wrapper. Walkers
    /// that only care about the expression's shape call this at
    /// the top of their match.
    pub fn peel(&self) -> &Expr {
        let mut e = self;
        while let Expr::Spanned(_, inner) = e {
            e = inner.as_ref();
        }
        e
    }
    /// Mutable-ref version of `peel` for rewrite passes.
    pub fn peel_mut(&mut self) -> &mut Expr {
        let mut e = self;
        while let Expr::Spanned(_, inner) = e {
            e = inner.as_mut();
        }
        e
    }
    /// 1-based source line of this expression, if the parser
    /// attached one. Returns 0 when unspanned.
    pub fn line(&self) -> u32 {
        if let Expr::Spanned(l, _) = self { *l } else { 0 }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BinOp {
    And, Or,                     // Bool operators
    Eq, Neq,                     // equality
    Lt, Leq, Gt, Geq,            // ordering (Int only for now)
    Add, Sub, Mul, Div,          // numeric (Int only for now)
}

#[derive(Clone, Debug)]
pub struct Arm {
    pub pat: Pattern,
    pub body: Expr,
}

#[derive(Clone, Debug)]
pub enum Pattern {
    Wild,
    Bind(String),
    Variant { variant: String, sub: Vec<Pattern> },
    /// `Type { field: pat, ... }` — destructures a record. A bare
    /// `field` with no sub-pattern is shorthand for `field: field`
    /// (bind to a local of the same name). Unlisted fields are
    /// unbound but don't fail the match.
    Record { ty: String, fields: Vec<(String, Pattern)> },
    Tuple(Vec<Pattern>),
    List(Vec<Pattern>),
    StringLit(String),
    IntLit(i64),
}

#[derive(Clone, Debug)]
pub struct TypeDef {
    pub name: String,
    pub variants: Vec<(String, Vec<Ty>)>,
}

#[derive(Clone, Debug)]
pub struct RecordDef {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
}

#[derive(Clone, Debug)]
pub struct FnSig {
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
}

#[derive(Clone, Debug, Default)]
pub struct Program {
    pub types: HashMap<String, TypeDef>,
    pub records: HashMap<String, RecordDef>,
    pub fns: HashMap<String, FnSig>,
    /// Optional bodies — only set for fns whose body should be type-checked.
    pub fn_bodies: HashMap<String, Expr>,
    /// Immutable prelude bindings (typically stdlib module values like
    /// `json`, `log`, and stdlib type names used as static-method receivers
    /// like `Server`, `Response`). Pushed into the checker's gamma once,
    /// before any fn body is checked.
    pub globals: Vec<(String, Ty)>,
    /// Module names mentioned at the top of the source via
    /// `import foo`. The compiler driver resolves each to a file
    /// (e.g. `./foo.em`), lexes+parses+checks it, then merges its
    /// fns/types/records into this program before codegen. The
    /// parser only captures names here; it doesn't do I/O.
    pub imports: Vec<String>,
}

impl Program {
    pub fn new() -> Self { Self::default() }
    pub fn add_type(&mut self, def: TypeDef) {
        self.types.insert(def.name.clone(), def);
    }
    pub fn add_record(&mut self, def: RecordDef) {
        self.records.insert(def.name.clone(), def);
    }
    pub fn add_fn(&mut self, name: &str, sig: FnSig) {
        self.fns.insert(name.to_string(), sig);
    }
    pub fn add_fn_def(&mut self, name: &str, sig: FnSig, body: Expr) {
        self.fns.insert(name.to_string(), sig);
        self.fn_bodies.insert(name.to_string(), body);
    }
    pub fn add_global(&mut self, name: &str, ty: Ty) {
        self.globals.push((name.to_string(), ty));
    }
}
