// url_shortener_v1.em
//
// Subset of url_shortener.em that the prototype can lex, parse, and
// type-check end-to-end. Runs through every implemented rule:
//   T-MatchInout, T-CallInout, T-Entry, T-Reborrow, record access,
//   method desugaring, if/else branch-join, throw→Never.
//
// Elided vs. the real url_shortener.em:
//   - string interpolation, tuple/list patterns, Option<T>, generics
//     beyond Dict, Bytes, From-based error conversion, async runtime,
//     nursery, for-await loops.
//   - `pub`, `async`, `throws`, `try`, `await` are parsed and ignored.
//   - `actor` becomes a plain record type.

import std.http.Server
import std.json
import std.collections.Dict


// ─── Request / response shapes ────────────────────────────

type ShortenRequest = {
    url: String,
}

type ShortenResponse = {
    code: String,
    short_url: String,
}


// ─── API errors ───────────────────────────────────────────

type ApiError {
    case BadRequest(String),
    case NotFound,
    case Internal(String),
}

impl ApiError {
    fn status(self) -> String {
        match self {
            .BadRequest(_) => "400",
            .NotFound      => "404",
            .Internal(_)   => "500",
        }
    }

    fn message(self) -> String {
        match self {
            .BadRequest(m) => m,
            .NotFound      => "not found",
            .Internal(_)   => "internal server error",
        }
    }
}


// ─── Store (actor → parsed as record) ────────────────────

actor LinkStore {
    var links: Dict<String, String>
}

// Inherent operations. Real code would put these in `impl LinkStore`;
// free fns work fine for this prototype.
fn store_create(store: inout LinkStore, url: String) -> String {
    "abc123"
}

fn store_lookup(store: inout LinkStore, code: String) -> String {
    "https://example.com"
}


// ─── Validation ───────────────────────────────────────────

fn is_http_url(s: String) -> Bool {
    true
}


// ─── Handlers ─────────────────────────────────────────────

pub async fn handle_shorten(store: inout LinkStore, body: String)
    throws ApiError -> ShortenResponse
{
    let req = ShortenRequest(url: body)
    if !is_http_url(req.url) {
        throw ApiError::BadRequest("url must start with http:// or https://")
    }
    let code = store_create(&store, req.url)
    ShortenResponse(code: code, short_url: "/s/")
}

pub async fn handle_lookup(store: inout LinkStore, code: String)
    throws ApiError -> String
{
    store_lookup(&store, code)
}


// ─── Routing ──────────────────────────────────────────────

type Route {
    case Shorten,
    case Lookup(String),
    case Unknown,
}

pub async fn route(store: inout LinkStore, r: Route, body: String)
    throws ApiError -> String
{
    match r {
        .Shorten      => handle_shorten(&store, body).code,
        .Lookup(code) => handle_lookup(&store, code),
        .Unknown      => throw ApiError::NotFound,
    }
}


// ─── Using impl methods from elsewhere ───────────────────

fn render_error(e: ApiError) -> String {
    e.message()
}


// ─── Entry point (stub — no runtime yet) ─────────────────

pub async fn main() {
}
