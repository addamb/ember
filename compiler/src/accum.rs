//! Accumulator-passing transform.
//!
//! Recognizes fns of this exact shape and rewrites them into a tail-
//! recursive pair so the existing TCO pass turns the right-hand
//! recursive call into a loop:
//!
//! ```text
//! fn F(n: Int) -> Int {
//!     if <cond> { <base> }
//!     else     { F(<e1>) + F(<e2>) }
//! }
//! ```
//!
//! becomes
//!
//! ```text
//! fn F(n: Int) -> Int { F__acc(n, 0) }
//! fn F__acc(n: Int, __acc: Int) -> Int {
//!     if <cond> { __acc + <base> }
//!     else     { F__acc(<e2>, F__acc(<e1>, __acc)) }
//! }
//! ```
//!
//! Invariant: `F__acc(n, acc) = acc + F(n)`. The outer recursive
//! call is in tail position (TCO turns it into a loop); the inner
//! recursive call stays real. Both calls go to F__acc directly so
//! the F wrapper stays on the cold path — eliminates the extra
//! call layer that would come from `F(e1) = F__acc(e1, 0)`. Matches
//! what Rust's LLVM does automatically — see the "Could we close the
//! gap" section of `compiler/benchmarks/README.md`.

use ember_checker::ast::{BinOp, Expr, FnSig, Program, Ty};

pub fn transform(program: &mut Program) {
    let names: Vec<String> = program.fn_bodies.keys().cloned().collect();
    for name in names {
        // Skip fns we already synthesized so we can't recurse forever.
        if name.ends_with("__acc") { continue; }
        let sig = match program.fns.get(&name) { Some(s) => s.clone(), None => continue };
        let body = match program.fn_bodies.get(&name) { Some(b) => b.clone(), None => continue };
        if let Some((new_f_body, acc_sig, acc_body, acc_name)) = try_match(&name, &sig, &body) {
            // Avoid collisions with a pre-existing fn of the same
            // name (e.g. user-written `fib__acc`). Bail on the
            // transform rather than shadow user code.
            if program.fns.contains_key(&acc_name) { continue; }
            program.fn_bodies.insert(name.clone(), new_f_body);
            program.fns.insert(acc_name.clone(), acc_sig);
            program.fn_bodies.insert(acc_name, acc_body);
        }
    }
}

fn try_match(
    name: &str,
    sig: &FnSig,
    body: &Expr,
) -> Option<(Expr, FnSig, Expr, String)> {
    if sig.params.len() != 1 { return None; }
    let (param_name, param_ty) = &sig.params[0];
    if !matches!(param_ty, Ty::Int) { return None; }
    if !matches!(sig.ret, Ty::Int) { return None; }

    let body = body.peel();
    let (cond, then_branch, else_branch) = match body {
        Expr::If { cond, then, else_ } => (cond.as_ref(), then.as_ref(), else_.as_ref()),
        _ => return None,
    };

    let (lhs, rhs) = match else_branch.peel() {
        Expr::BinOp { op: BinOp::Add, lhs, rhs } => (lhs.as_ref(), rhs.as_ref()),
        _ => return None,
    };

    let e1 = match lhs.peel() {
        Expr::Call { f, args } if f == name && args.len() == 1 => args[0].clone(),
        _ => return None,
    };
    let e2 = match rhs.peel() {
        Expr::Call { f, args } if f == name && args.len() == 1 => args[0].clone(),
        _ => return None,
    };

    let acc_name = format!("{}__acc", name);
    let acc_param = "__acc".to_string();

    // New F body: F__acc(n, 0).
    let new_f_body = Expr::Call {
        f: acc_name.clone(),
        args: vec![Expr::Var(param_name.clone()), Expr::IntLit(0)],
    };

    // F__acc body:
    //   if <cond> { __acc + <base> }
    //   else     { F__acc(<e2>, F__acc(<e1>, __acc)) }
    let then_with_acc = Expr::BinOp {
        op: BinOp::Add,
        lhs: Box::new(Expr::Var(acc_param.clone())),
        rhs: Box::new(then_branch.clone()),
    };
    let inner_call = Expr::Call {
        f: acc_name.clone(),
        args: vec![e1, Expr::Var(acc_param.clone())],
    };
    let tail = Expr::Call {
        f: acc_name.clone(),
        args: vec![e2, inner_call],
    };
    let acc_body = Expr::If {
        cond: Box::new(cond.clone()),
        then: Box::new(then_with_acc),
        else_: Box::new(tail),
    };

    let acc_sig = FnSig {
        params: vec![
            (param_name.clone(), Ty::Int),
            (acc_param, Ty::Int),
        ],
        ret: Ty::Int,
    };

    Some((new_f_body, acc_sig, acc_body, acc_name))
}
