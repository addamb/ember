// http_service.em
//
// Stage-0 paper program: a Todo API with persistence, auth, graceful shutdown.
// Not meant to run. Purpose: write realistic Ember and surface design friction
// before we build a compiler.
//
// Design issues encountered while writing are flagged with "// ISSUE:".

import std.async.{nursery, sleep}
import std.http.{Server, Request, Response, Status, Method, Connection}
import std.json
import std.log
import std.time.{Instant, Duration, seconds}
import std.os.{signal, SigTerm, SigInt}
import std.uuid.{UUID, v7}
import std.net.{SocketAddr}

import db.postgres as pg
import auth


// ─── Domain types ───────────────────────────────────────────

type Todo {
    id:         UUID
    owner_id:   UUID
    title:      String
    done:       Bool
    created_at: Instant
    updated_at: Instant
}

type CreateTodo = { title: String }
type UpdateTodo = { title: Option<String>, done: Option<Bool> }


// ─── API errors ─────────────────────────────────────────────

type ApiError {
    case NotFound
    case Unauthorized
    case BadRequest(msg: String)
    case Conflict(msg: String)
    case Internal(cause: String)
}

impl ApiError {
    fn status(self) -> Status {
        match self {
            NotFound       => .NotFound
            Unauthorized   => .Unauthorized
            BadRequest(_)  => .BadRequest
            Conflict(_)    => .Conflict
            Internal(_)    => .InternalServerError
        }
    }

    fn message(self) -> String {
        match self {
            NotFound       => "not found"
            Unauthorized   => "unauthorized"
            BadRequest(m)  => m
            Conflict(m)    => m
            Internal(_)    => "internal server error"
        }
    }

    fn to_response(self) -> Response {
        // ISSUE 1 (dict-vs-record literal ambiguity):
        // { "error": self.message() } — is this a Dict<String, String> (string keys)
        // or an anonymous record (which we've spelled with bare identifiers)?
        // Proposal: quoted keys => Dict, bare identifiers => record. Need to lock in.
        let body = json.encode({ "error": self.message() })
        Response(status: self.status(), body: body)
    }
}

// Infrastructure errors coerce into ApiError at the handler boundary.
impl From<pg.Error> for ApiError {
    fn from(e: pg.Error) -> ApiError {
        match e {
            .UniqueViolation(col) => .Conflict("\(col) already exists")
            .RowNotFound          => .NotFound
            other                 => .Internal(other.to_string())
        }
    }
}

impl From<json.DecodeError> for ApiError {
    fn from(e: json.DecodeError) -> ApiError {
        .BadRequest("invalid json: \(e.message)")
    }
}


// ─── Repository (actor owns the pool) ────────────────────────

actor TodoRepo {
    var db: pg.Pool

    pub async fn create(owner: UUID, input: CreateTodo) throws pg.Error -> Todo {
        let now = Instant.now()
        let todo = Todo(
            id:         v7(),
            owner_id:   owner,
            title:      input.title,
            done:       false,
            created_at: now,
            updated_at: now,
        )
        try db.exec(
            "INSERT INTO todos (id, owner_id, title, done, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
            todo.id, todo.owner_id, todo.title, todo.done,
            todo.created_at, todo.updated_at,
        )
        todo
    }

    pub async fn list(owner: UUID) throws pg.Error -> [Todo] {
        try db.query_all(Todo,
            "SELECT * FROM todos WHERE owner_id = $1 ORDER BY created_at DESC",
            owner)
    }

    pub async fn get(owner: UUID, id: UUID) throws pg.Error -> Option<Todo> {
        try db.query_opt(Todo,
            "SELECT * FROM todos WHERE id = $1 AND owner_id = $2",
            id, owner)
    }

    pub async fn update(owner: UUID, id: UUID, patch: UpdateTodo)
        throws pg.Error -> Option<Todo>
    {
        // ISSUE 2 (actor reentrancy):
        // Calling self.get() from inside another actor method. Does this
        // re-queue on our own inbox? That would deadlock — we already hold
        // the turn. Proposal (adopt Swift's rule): self-calls inside an
        // actor are DIRECT, not queued. Non-self calls go through inbox.
        match try self.get(owner, id) {
            None => None
            Some(existing) => {
                // ISSUE 3 (spread syntax):
                // `...existing` for struct-literal spread was never committed
                // to in the earlier design. Alternative: `existing with { ... }`
                // (Swift-ish). I prefer spread for terseness. Needs a decision.
                let updated = Todo(
                    ...existing,
                    title:      patch.title ?? existing.title,
                    done:       patch.done  ?? existing.done,
                    updated_at: Instant.now(),
                )
                try db.exec(
                    "UPDATE todos SET title=$1, done=$2, updated_at=$3
                     WHERE id=$4 AND owner_id=$5",
                    updated.title, updated.done, updated.updated_at,
                    updated.id, updated.owner_id,
                )
                Some(updated)
            }
        }
    }

    pub async fn delete(owner: UUID, id: UUID) throws pg.Error -> Bool {
        let rows = try db.exec(
            "DELETE FROM todos WHERE id = $1 AND owner_id = $2",
            id, owner)
        rows > 0
    }
}


// ─── Handlers ───────────────────────────────────────────────

// ISSUE 4 (From-coercion in `try`):
// These handlers declare `throws ApiError` but call repo methods that
// throw `pg.Error`. The `try` operator needs to auto-apply `From<pg.Error>
// for ApiError` to widen. Rust does this via ?+From. We need to specify
// that `try expr` performs an implicit From-coercion when the contextual
// error type differs. Also: inferred `throws` unions should *collapse*
// through available From impls, not accumulate as `pg.Error | ApiError`.

async fn handle_create(repo: TodoRepo, owner: UUID, body: Bytes)
    throws ApiError -> Response
{
    let input: CreateTodo = try json.decode(body)
    let todo = try repo.create(owner, input)
    Response(status: .Created, body: json.encode(todo))
}

async fn handle_list(repo: TodoRepo, owner: UUID) throws ApiError -> Response {
    let todos = try repo.list(owner)
    Response(status: .Ok, body: json.encode(todos))
}

async fn handle_get(repo: TodoRepo, owner: UUID, id: UUID)
    throws ApiError -> Response
{
    match try repo.get(owner, id) {
        None    => throw .NotFound
        Some(t) => Response(status: .Ok, body: json.encode(t))
    }
}

async fn handle_update(repo: TodoRepo, owner: UUID, id: UUID, body: Bytes)
    throws ApiError -> Response
{
    let patch: UpdateTodo = try json.decode(body)
    match try repo.update(owner, id, patch) {
        None    => throw .NotFound
        Some(t) => Response(status: .Ok, body: json.encode(t))
    }
}

async fn handle_delete(repo: TodoRepo, owner: UUID, id: UUID)
    throws ApiError -> Response
{
    if try repo.delete(owner, id) {
        Response(status: .NoContent, body: Bytes.empty())
    } else {
        throw .NotFound
    }
}


// ─── Routing ────────────────────────────────────────────────

async fn route(repo: TodoRepo, req: Request) throws ApiError -> Response {
    let owner = try auth.require_user(req)  // throws ApiError.Unauthorized

    // ISSUE 5 (tuple pattern on enum + slice):
    // Matching (Method, [String]) together is really ergonomic. But
    // pattern-matching string slices needs to be a real feature — can
    // we bind variable names out of slice patterns (`["todos", id]`)?
    // Rust has slice patterns; we haven't specified them. Commit.
    match (req.method, req.path.segments()) {
        (.Post,   ["todos"])         => try handle_create(repo, owner, req.body)
        (.Get,    ["todos"])         => try handle_list(repo, owner)
        (.Get,    ["todos", id])     => try handle_get(repo, owner, try parse_uuid(id))
        (.Patch,  ["todos", id])     => try handle_update(repo, owner, try parse_uuid(id), req.body)
        (.Delete, ["todos", id])     => try handle_delete(repo, owner, try parse_uuid(id))
        _                            => throw .NotFound
    }
}

fn parse_uuid(s: String) throws ApiError -> UUID {
    match UUID.parse(s) {
        Ok(u)  => u
        Err(_) => throw .BadRequest("invalid uuid")
    }
}


// ─── Entry point + graceful shutdown ────────────────────────

pub async fn main() throws {
    // ISSUE 6 (pub + throws without error type):
    // Our rule is: pub fn requires explicit `throws E`. But `main` is the
    // entry point and there's no sensible E — the runtime just prints and
    // exits with nonzero. Proposal: main is exempt; uncaught errors format
    // to stderr via Display and exit(1). Document the exception.

    let cfg = try load_config()
    log.info("starting on \(cfg.bind_addr)")

    let pool = try pg.Pool.connect(cfg.database_url, max_conns: 20)
    let repo = TodoRepo(db: pool)

    let server = try Server.bind(cfg.bind_addr)

    nursery { group in
        // Shutdown handler: stops accepting on signal, lets in-flight finish.
        group.spawn {
            let sig = signal.wait([SigTerm, SigInt])
            log.info("received \(sig), draining")
            server.close()
        }

        // Accept loop. Per-connection tasks join the outer nursery so
        // shutdown waits for them.
        group.spawn {
            // ISSUE 7 (AsyncSequence iteration syntax):
            // server.accept() is an AsyncSequence<Connection>. Earlier I
            // wrote `for await conn in ...`. Then I said await was inferred
            // in async bodies. Those contradict. Proposal: DROP implicit
            // await. `for await` for async sequences, `for` for sync.
            // Explicit is better — matches Rust/Swift/Kotlin and makes
            // suspension points visible (critical for perf reasoning).
            for await conn in server.accept() {
                group.spawn { serve_connection(conn, repo) }
            }
        }

        // Liveness ticker
        group.spawn {
            loop {
                await sleep(30.seconds)
                log.info("alive pool_stats=\(pool.stats())")
            }
        }
    }

    log.info("draining pool")
    try pool.close(timeout: 10.seconds)
    log.info("shutdown complete")
}

async fn serve_connection(conn: Connection, repo: TodoRepo) {
    for await req in conn.requests() {
        // ISSUE 8 (throw→Result conversion):
        // Want to catch a thrown error locally and keep going. Using
        // `try?` here to turn `throws T` into `Result<T, E>`. Swift's
        // `try?` returns `T?`, not `Result`. Ember needs its own name —
        // maybe `result { route(repo, req) }` as a block form, or
        // `try! as Result`. I've written `try?` below for readability
        // but the exact spelling is open.
        let outcome = try? route(repo, req)
        let resp = match outcome {
            Ok(r)  => r
            Err(e) => {
                log.warn("handler error: \(e.message())")
                e.to_response()
            }
        }
        await conn.send(resp)
    }
}

fn load_config() throws -> Config {
    // Reads from env with TOML overlay. Implementation elided — the
    // interesting bits are covered in config_parser.em.
    ...
}

type Config {
    bind_addr:    SocketAddr
    database_url: String
}


// ─── Unit tests (in-file, see module-private items) ─────────

test "ApiError.status maps variants correctly" {
    assert ApiError.NotFound.status() == Status.NotFound
    assert ApiError.BadRequest("x").status() == Status.BadRequest
}

test "pg.Error coerces to ApiError via From" {
    let api: ApiError = pg.Error.RowNotFound.into()
    match api {
        NotFound => assert true
        _        => assert false
    }
}

// ISSUE 9 (actor method testing):
// No way in this file to unit-test TodoRepo methods without a real pg.Pool.
// Need a story for test doubles / traits against actor boundaries. Swift
// uses protocol-backed actors; Rust uses traits. We have protocols — but
// can an `actor` conform to a `protocol`? Need to specify.
