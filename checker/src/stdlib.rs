//! Stdlib stubs.
//!
//! Registers records, sum types, fn signatures, and prelude bindings for the
//! subset of the standard library surface that the shipping example programs
//! reach. Each stub is a type-level declaration only — no runtime, no
//! implementation. The point is to replace the checker's permissive
//! fallbacks (unknown ident → Never, unknown fn → Never, unknown record →
//! Never) with real signatures so `url_shortener.em` type-checks strictly.
//!
//! Kept conservative on purpose. Where real semantics would require
//! generics (json.decode, log.info with any interpolatable value, dict
//! literals of arbitrary type), the stub uses `Ty::Never` as a stand-in —
//! it unifies with anything via `structurally_eq`, so call sites still
//! accept. This is the principled pressure valve: every stub is a *named*
//! polymorphism hole, not an anonymous bypass in the checker.

use crate::ast::*;

pub fn register(prog: &mut Program) {
    register_core(prog);
    register_json(prog);
    register_log(prog);
    register_signal(prog);
    register_random(prog);
    register_http(prog);
    register_async(prog);
    register_string_methods(prog);
}

fn sig(params: Vec<(&str, Ty)>, ret: Ty) -> FnSig {
    FnSig {
        params: params.into_iter().map(|(n, t)| (n.to_string(), t)).collect(),
        ret,
    }
}

// ─── core: Option, Bytes, Array, Tuple ──────────────────────

fn register_core(prog: &mut Program) {
    // Option<T> — payload type stubbed to Never (generic stand-in).
    prog.add_type(TypeDef {
        name: "Option".into(),
        variants: vec![
            ("None".into(), vec![]),
            ("Some".into(), vec![Ty::Never]),
        ],
    });
}

// ─── json module ────────────────────────────────────────────

fn register_json(prog: &mut Program) {
    // Module-as-value: an empty record named `json`, bound as a prelude
    // variable of that type. Method-call desugaring (`json.encode(x)` →
    // `encode(json, x)`) then resolves both the receiver and the fn.
    prog.add_record(RecordDef { name: "json".into(), fields: vec![] });
    prog.add_global("json", Ty::named("json"));

    // Opaque error type for From-coercion; never constructed by the
    // checker in url_shortener.em (the From impl's body is Never-typed),
    // but registered for completeness.
    prog.add_record(RecordDef {
        name: "json.DecodeError".into(),
        fields: vec![("message".into(), Ty::Str)],
    });

    prog.add_fn("encode", sig(
        vec![("self", Ty::named("json")), ("value", Ty::Never)],
        Ty::Str,
    ));
    prog.add_fn("decode", sig(
        vec![("self", Ty::named("json")), ("bytes", Ty::Never)],
        Ty::Never,
    ));
}

// ─── log module ─────────────────────────────────────────────

fn register_log(prog: &mut Program) {
    prog.add_record(RecordDef { name: "log".into(), fields: vec![] });
    prog.add_global("log", Ty::named("log"));

    prog.add_fn("info", sig(
        vec![("self", Ty::named("log")), ("msg", Ty::Str)],
        Ty::Unit,
    ));
    prog.add_fn("warn", sig(
        vec![("self", Ty::named("log")), ("msg", Ty::Str)],
        Ty::Unit,
    ));
    prog.add_fn("error", sig(
        vec![("self", Ty::named("log")), ("msg", Ty::Str)],
        Ty::Unit,
    ));
    prog.add_fn("debug", sig(
        vec![("self", Ty::named("log")), ("msg", Ty::Str)],
        Ty::Unit,
    ));
}

// ─── signal / os ────────────────────────────────────────────

fn register_signal(prog: &mut Program) {
    prog.add_record(RecordDef { name: "signal".into(), fields: vec![] });
    prog.add_global("signal", Ty::named("signal"));

    // Sum type for individual signals, with matching constants so
    // `signal.wait([SigTerm, SigInt])` type-checks with SigTerm and
    // SigInt resolving as bare idents to values of type Signal.
    prog.add_type(TypeDef {
        name: "Signal".into(),
        variants: vec![
            ("SigTerm".into(), vec![]),
            ("SigInt".into(), vec![]),
            ("SigHup".into(), vec![]),
        ],
    });
    prog.add_global("SigTerm", Ty::named("Signal"));
    prog.add_global("SigInt", Ty::named("Signal"));
    prog.add_global("SigHup", Ty::named("Signal"));

    // signal.wait(signals: [Signal]) -> Signal. The signals list is
    // `Ty::named("Array")` (parser's array-literal type) which doesn't
    // carry an element type. Use Never here so the call accepts any list.
    prog.add_fn("wait", sig(
        vec![("self", Ty::named("signal")), ("signals", Ty::Never)],
        Ty::named("Signal"),
    ));
}

// ─── random ─────────────────────────────────────────────────

fn register_random(prog: &mut Program) {
    prog.add_record(RecordDef { name: "random".into(), fields: vec![] });
    prog.add_global("random", Ty::named("random"));

    prog.add_fn("base62", sig(
        vec![("self", Ty::named("random")), ("length", Ty::Int)],
        Ty::Str,
    ));
}

// ─── http ───────────────────────────────────────────────────

fn register_http(prog: &mut Program) {
    // Status: response/status codes used in url_shortener.em.
    prog.add_type(TypeDef {
        name: "Status".into(),
        variants: vec![
            ("OK".into(), vec![]),
            ("Created".into(), vec![]),
            ("Found".into(), vec![]),
            ("BadRequest".into(), vec![]),
            ("NotFound".into(), vec![]),
            ("InternalServerError".into(), vec![]),
        ],
    });

    // Server — opaque record, plus a prelude binding of the same name
    // so `Server.bind(...)` resolves (our parser desugars dotted calls to
    // method-call form, which needs the receiver to be a var).
    prog.add_record(RecordDef { name: "Server".into(), fields: vec![] });
    prog.add_global("Server", Ty::named("Server"));
    prog.add_fn("bind", sig(
        vec![("self", Ty::named("Server")), ("addr", Ty::Str)],
        Ty::named("Server"),
    ));
    prog.add_fn("close", sig(
        vec![("self", Ty::named("Server"))],
        Ty::Unit,
    ));
    prog.add_fn("accept", sig(
        vec![("self", Ty::named("Server"))],
        Ty::named("Array"),
    ));

    // Connection.
    prog.add_record(RecordDef { name: "Connection".into(), fields: vec![] });
    prog.add_global("Connection", Ty::named("Connection"));
    prog.add_fn("requests", sig(
        vec![("self", Ty::named("Connection"))],
        Ty::named("Array"),
    ));
    prog.add_fn("send", sig(
        vec![("self", Ty::named("Connection")), ("resp", Ty::named("Response"))],
        Ty::Unit,
    ));

    // Request — fields used by the router. `method`/`path` are Never to
    // match any downstream use without modeling a full URL type; `body`
    // is `Bytes` so handle_shorten can pass it through.
    prog.add_record(RecordDef {
        name: "Request".into(),
        fields: vec![
            ("method".into(), Ty::Never),
            ("path".into(), Ty::Never),
            ("body".into(), Ty::named("Bytes")),
        ],
    });
    prog.add_global("Request", Ty::named("Request"));

    // Response — fields used in construction.
    prog.add_record(RecordDef {
        name: "Response".into(),
        fields: vec![
            ("status".into(), Ty::named("Status")),
            ("body".into(), Ty::Str),
        ],
    });
    prog.add_global("Response", Ty::named("Response"));
    prog.add_fn("redirect", sig(
        vec![
            ("self", Ty::named("Response")),
            ("status", Ty::named("Status")),
            ("location", Ty::Str),
        ],
        Ty::named("Response"),
    ));

    // Array-like method used by the router on `req.path`.
    prog.add_fn("segments", sig(
        vec![("self", Ty::Never)],
        Ty::named("Array"),
    ));
}

// ─── async / structured concurrency ─────────────────────────

fn register_async(prog: &mut Program) {
    // nursery { ... } — trailing-closure call desugared by the parser
    // to `Call { f: "nursery", args: [UnitLit] }`.
    prog.add_fn("nursery", sig(
        vec![("_body", Ty::Unit)],
        Ty::Unit,
    ));
}

// ─── String methods ────────────────────────────────────────

fn register_string_methods(prog: &mut Program) {
    // `"...".starts_with(prefix)` — desugared to `starts_with(self, prefix)`.
    prog.add_fn("starts_with", sig(
        vec![("self", Ty::Str), ("prefix", Ty::Str)],
        Ty::Bool,
    ));
    prog.add_fn("ends_with", sig(
        vec![("self", Ty::Str), ("suffix", Ty::Str)],
        Ty::Bool,
    ));
}
