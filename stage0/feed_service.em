// feed_service.em  —  Stage-0 wedge paper program
//
// Real-time event feed: HTTP POST ingests events, SSE subscribers
// receive filtered streams. A pub/sub hub routes events to per-
// connection subscriber mailboxes with drop-on-overflow backpressure.
// Expiry sweeps remove stale subscribers. Shutdown drains cleanly.
//
// ─── What this program is for ─────────────────────────────
//
// This is NOT a tutorial. It's a wedge demonstration. The claim
// Ember makes about itself that Rust cannot match and Go cannot
// match is:
//
//   "Compile-time data-race freedom, no GC, no lifetime annotations,
//    no Send/Sync/'static bounds. Services-shaped code compiles
//    without concurrency paperwork."
//
// Every concurrency boundary in this file is annotated with the
// Rust equivalent and the Ember equivalent side-by-side. Read the
// annotations — that's where the wedge lives. The happy-path code
// is intentionally boring. The interesting part is what's NOT
// written: no Arc, no Mutex, no Send, no Sync, no 'static, no
// Weak<T>, no careful lock ordering, no Cell/RefCell, no
// #[tokio::main] vs async-std debate.
//
// The program is paper — it hasn't been run, there's no codegen.
// Parts of it rely on stdlib surface the checker doesn't model
// (channels, SSE, OTel, structured ticker). That's fine: Stage-0
// programs document design intent, not implementation.
//
// ─── The three claims this program makes ──────────────────
//
//   C1: No shared mutable state escapes an actor. The compiler
//       proves this structurally (MVS + inout + no first-class
//       references), not via type-class obligations.
//
//   C2: Task lifetimes are bounded by their enclosing nursery.
//       Nothing is `spawn`-and-forget. The compiler rejects
//       any task that would outlive captured state.
//
//   C3: Every import resolves to ONE implementation. No runtime
//       pick (tokio vs async-std). No HTTP library choice. The
//       doctrine is that stdlib is blessed, and there is exactly
//       one of each service-shaped thing.
//
// ──────────────────────────────────────────────────────────

import std.async.{nursery, channel, Channel, ticker}
import std.http.{Server, Request, Response, Status, Connection}
import std.http.sse.{sse_response, SseStream}
import std.json
import std.log
import std.os.{signal, SigTerm, SigInt}
import std.otel.{Metrics, Counter, Gauge}
import std.time.{Instant, Duration, seconds, minutes}
import std.collections.{Dict}


// ─── Event shapes ─────────────────────────────────────────

type Topic    = String
type EventId  = String
type ConnId   = String

type Event = {
    id:      EventId,
    topic:   Topic,
    payload: String,
    at:      Instant,
}

type Filter = {
    topics: [Topic],       // subscribed-to topics; empty ⇒ no filter
    since:  Instant,       // only events strictly newer than this
}


// ─── Errors ───────────────────────────────────────────────

type ApiError {
    case BadRequest(msg: String)
    case Unauthorized
    case NotFound
    case Internal(cause: String)
}

impl ApiError {
    fn status(self) -> Status {
        match self {
            BadRequest(_)  => .BadRequest
            Unauthorized   => .Unauthorized
            NotFound       => .NotFound
            Internal(_)    => .InternalServerError
        }
    }

    fn to_response(self) -> Response {
        Response(
            status: self.status(),
            body:   json.encode({ "error": self.message() }),
        )
    }
}


// ─── Subscriber actor ─────────────────────────────────────
//
// Per-connection state: which topics to receive, what to drop when
// backed up, whether the socket is still live.
//
// Rust equivalent (idiomatic tokio):
//     struct Subscriber { ... }
//     // To share across the dispatch task and the SSE writer task:
//     type SharedSubscriber = Arc<Mutex<Subscriber>>;
//     // Every method: `async fn push(self: Arc<Mutex<Self>>, ...)`
//     // Every field type must be `Send`. The outbox must be `Send`.
//     // If Subscriber holds any `Rc<T>` transitively, the compiler
//     // rejects the spawn with an E0277 trait-bound error.
//     // Captured state in the SSE writer task must be `'static`.
//
// Ember (here):
//     actor Subscriber { ... }
//     Methods are `pub async fn m(self, ...)` — `self` is not a
//     reference, it's the actor's own (unique) handle. No Arc, no
//     Mutex, no Send/Sync. The compiler proves exclusivity
//     structurally: actor methods serialize on the actor's
//     mailbox, and no outside code holds a reference to the
//     actor's fields.

actor Subscriber {
    var id:        ConnId
    var filter:    Filter
    var outbox:    Channel<Event>
    var connected: Bool

    pub async fn push(ev: Event) {
        if !self.connected { return () }
        if !matches_filter(&self.filter, &ev) { return () }

        // Non-blocking send. If the outbox is full, the slow
        // subscriber is dropped rather than back-pressuring the
        // hub — one slow client can't block publishes to others.
        //
        // Rust: this is where `tokio::sync::mpsc::Sender::try_send`
        // lives, and it forces a `Send` bound on Event. A Box<dyn
        // Trait> payload wouldn't be Send without +Send annotation.
        // Ember: Event is a value type. Values in Ember are Send
        // by construction — there's nothing to share.
        match self.outbox.try_send(ev) {
            Ok(_)  => ()
            Err(_) => log.warn("dropped event for slow subscriber \(self.id)")
        }
    }

    pub async fn close() {
        self.connected = false
        self.outbox.close()
    }

    pub async fn touch_filter(f: Filter) {
        // The `inout` region of `self` flows into the field write.
        // Rule 1 (match-inout projection) applies field-by-field:
        // `self.filter` is inout-projected and replaced atomically.
        //
        // Rust: requires `&mut self` on the method and a
        // `Mutex::lock()` call before the field assignment. If
        // another task was holding the lock, the write waits.
        // Ember: serialized by actor mailbox ordering. No lock.
        self.filter = f
    }
}


// ─── Hub actor ────────────────────────────────────────────
//
// Topic routing + subscriber lifecycle. One actor owns the
// subscriber map. Publishes iterate the map and fire into each
// subscriber's mailbox.
//
// Rust equivalent:
//     type Hub = Arc<DashMap<ConnId, Arc<Mutex<Subscriber>>>>;
//     // Or, if you need iteration-atomic-with-writes guarantees:
//     //   Arc<RwLock<HashMap<ConnId, Arc<Mutex<Subscriber>>>>>
//     // — and now you have lock-ordering to reason about between
//     // the hub lock and the subscriber lock.
//     //
//     // Dead subscribers accumulate until a sweep GCs them.
//     // Weak<T> would help except that makes the .iter() awkward
//     // and creates upgrade-failure cases scattered through the
//     // publish hot path.
//     //
//     // Every captured hub reference in a spawned task is
//     // Arc<Hub> + 'static. Every closure that touches a
//     // subscriber holds Arc<Mutex<Subscriber>> + 'static.
//
// Ember (here):
//     Just an actor. Subscribers are value handles; when the
//     hub drops one from its map, the subscriber's actor runtime
//     cleans up its mailbox. No weak references. No Arc counts
//     to balance. The routing is: message → mailbox → handler.

actor Hub {
    var subscribers: Dict<ConnId, Subscriber>
    var published:   Counter
    var dropped:     Counter

    pub async fn subscribe(sub: Subscriber) {
        subscribers[sub.id] = sub
    }

    pub async fn unsubscribe(id: ConnId) {
        match subscribers.entry(id) {
            .Occupied(sub) => {
                // Rule 2 exercised: Occupied projects `inout
                // Subscriber`, we close it, then remove the
                // entry. Ember guarantees no other alias exists
                // while `sub` is held. Rust would need a nested
                // lock acquisition or a clone-out-then-unlock
                // dance to avoid deadlock with the subscriber's
                // own outbound task.
                await sub.close()
                subscribers.remove(id)
            }
            .Vacant(_) => ()
        }
    }

    pub async fn publish(ev: Event) {
        self.published.inc()
        // Fan-out. Each `push` enqueues into the subscriber's
        // mailbox and returns immediately; slow consumers drop.
        //
        // Rust: either:
        //   (a) serial iteration — one slow subscriber blocks
        //       dispatch until its mailbox accepts;
        //   (b) tokio::spawn per subscriber — and now every
        //       captured state becomes 'static + Send, the hub
        //       reference becomes Arc<Hub>, and you've detached
        //       tasks from any enclosing scope.
        // Ember: `await sub.push(ev)` is a scoped message send;
        // the send returns when enqueued (not when processed).
        // No task spawn. No 'static. No Arc.
        for (_, sub) in &subscribers {
            await sub.push(ev)
        }
    }

    pub async fn expire_older_than(cutoff: Instant) {
        // Sweep stale subscribers. In-place mutation of the
        // subscriber map exercises inout through dict iteration.
        let to_remove: [ConnId] = subscribers.iter()
            .filter_map(|(id, sub)| {
                if sub.filter.since < cutoff { .Some(id) }
                else                         { .None    }
            })
            .collect()

        for id in to_remove {
            await self.unsubscribe(id)
            self.dropped.inc()
        }
    }
}


// ─── Filter matching (pure; no concurrency) ───────────────

fn matches_filter(f: inout Filter, ev: inout Event) -> Bool {
    if ev.at <= f.since { return false }
    if f.topics.is_empty() { return true }
    f.topics.contains(&ev.topic)
}


// ─── Handlers ─────────────────────────────────────────────
//
// Handler fns take actor handles BY VALUE. That's not a bug: an
// actor handle in Ember is a value, and copying it doesn't
// duplicate state — it duplicates the routing address. All
// real state lives behind the actor boundary.
//
// Rust: handlers would take `Arc<Hub>` (or `Arc<Mutex<...>>`),
// and every cloned handle increments a refcount.
// Ember: handlers take `Hub`; the handle is cheap, the state
// is singular.

async fn handle_ingest(
    hub: Hub,
    metrics: Metrics,
    body: Bytes,
) throws ApiError -> Response {
    let ev: Event = try json.decode(body)
    metrics.count("events.ingest", 1)
    await hub.publish(ev)
    Response(status: .Accepted, body: json.encode({ "id": ev.id }))
}

async fn handle_subscribe(
    hub: Hub,
    metrics: Metrics,
    req: Request,
) throws ApiError -> Response {
    let filter = parse_filter(req.query)
    let conn_id = new_conn_id()
    let outbox = channel<Event>(capacity: 256)

    let sub = Subscriber(
        id:        conn_id,
        filter:    filter,
        outbox:    outbox,
        connected: true,
    )

    await hub.subscribe(sub)
    metrics.gauge("subscribers.active").inc()

    // sse_response consumes the outbox channel (by value) and
    // streams events to the client. When the client disconnects,
    // the channel closes and sse_response returns.
    //
    // Rust equivalent of this pattern:
    //     impl Stream<Item=Result<Bytes, Error>> + Send + 'static
    //   — and every captured reference has to survive the stream's
    //   eventual consumption on the hyper::Body side. A nursery
    //   doesn't help because hyper detaches the body task.
    // Ember: sse_response is nursery-bound. The on-close handler
    // runs synchronously with the channel's close, and `conn_id`
    // is captured by value, not by reference.
    sse_response(outbox) { _closed in
        await hub.unsubscribe(conn_id)
        metrics.gauge("subscribers.active").dec()
    }
}


// ─── Routing ──────────────────────────────────────────────

async fn route(hub: Hub, metrics: Metrics, req: Request)
    throws ApiError -> Response
{
    match (req.method, req.path.segments()) {
        (.Post, ["events"])     => try handle_ingest(hub, metrics, req.body)
        (.Get,  ["subscribe"])  => try handle_subscribe(hub, metrics, req)
        _                       => throw .NotFound
    }
}


// ─── Background: subscriber expiry ────────────────────────
//
// Rust: tokio::spawn { loop { tokio::time::sleep(...); ... } }
//   — spawned detached, Arc<Hub> captured, AtomicBool used as
//   shutdown flag, JoinHandle tracked separately for drain.
//   Forgetting to await the JoinHandle on shutdown leaks work
//   silently.
// Ember: a scoped task inside main's nursery. Cancellation is
// structural: when the nursery shuts down, this task receives
// cancellation AND the `for await` loop exits AND the function
// returns naturally. No join-handle bookkeeping.

async fn expire_loop(hub: Hub, timeout: Duration) {
    for await _tick in ticker(interval: 30.seconds) {
        let cutoff = Instant.now() - timeout
        await hub.expire_older_than(cutoff)
    }
}


// ─── Entry point ──────────────────────────────────────────

pub async fn main() throws {
    let port = 8080
    let hub = Hub(subscribers: {}, published: Counter(), dropped: Counter())
    let metrics = Metrics.default()

    let server = try Server.bind("0.0.0.0:\(port)")
    log.info("feed_service listening on :\(port)")

    // ── The nursery claim ──
    // Every task spawned here is structurally bound to this scope.
    // If any task panics, the nursery cancels its siblings and
    // propagates the error out of `main`. If `main` returns
    // normally, the nursery waits for every spawned task to
    // finish first. There is no tokio::spawn escape hatch.
    //
    // The contrast with idiomatic Rust async matters most here:
    // Rust services tend to accumulate "helper" tokio::spawn calls
    // scattered through modules, each with an Arc<Shared>-captured
    // state and its own cancellation story. Tracking which tasks
    // are alive at shutdown becomes a cross-cutting concern. With
    // structured concurrency + actors, it's a single visible tree.
    nursery { group in
        // Shutdown on SIGTERM/SIGINT. Cancels siblings.
        group.spawn {
            let sig = await signal.wait([SigTerm, SigInt])
            log.info("received \(sig), draining")
            server.close()
        }

        // Background subscriber expiry.
        group.spawn { await expire_loop(hub, timeout: 5.minutes) }

        // Accept loop. Per-connection tasks join the OUTER nursery,
        // so shutdown waits for in-flight requests to drain.
        group.spawn {
            for await conn in server.accept() {
                group.spawn { await serve(conn, hub, metrics) }
            }
        }
    }

    log.info("bye")
}

async fn serve(conn: Connection, hub: Hub, metrics: Metrics) {
    for await req in conn.requests() {
        let resp = match try { route(hub, metrics, req) } {
            Ok(r)  => r
            Err(e) => {
                log.warn("\(req.method) \(req.path): \(e.message())")
                metrics.count("request.error", 1)
                e.to_response()
            }
        }
        await conn.send(resp)
    }
}


// ─── Helpers (stubs) ──────────────────────────────────────

fn parse_filter(q: Query) throws ApiError -> Filter {
    // Real impl parses ?topics=a,b&since=<rfc3339>. Stub.
    Filter(topics: [], since: Instant.epoch())
}

fn new_conn_id() -> ConnId { random.base62(length: 12) }


// ─── What this program claims, plainly ────────────────────
//
// Read the file. Count the concurrency annotations:
//
//   0 × Arc
//   0 × Mutex / RwLock / DashMap
//   0 × Send  / Sync   / 'static
//   0 × Weak<T>
//   0 × tokio::spawn   (replaced by nursery-bound spawn)
//   0 × #[tokio::main] (no runtime pick — one blessed runtime)
//   0 × lock-ordering commentary
//
// This is not because we stripped them for cosmetics. It is
// because the MVS + inout + actors combination structurally
// obviates them:
//
//   - Values don't alias, so there is nothing to lock.
//   - Inout is scoped, so there are no escaping mutable
//     references to prove Send/Sync on.
//   - Actors serialize their own mailbox, so cross-task
//     access to actor state is sequentially consistent by
//     construction.
//   - Structured concurrency bounds task lifetimes to their
//     enclosing nursery, so captured state never needs to
//     outlive its scope.
//
// The comparable Rust program is not a stylistic variant —
// it is a different artifact. The Rust version would need
// 250–400 additional characters of type-class paperwork in
// signatures alone, plus the cognitive tax of reasoning
// about lock ordering between the hub and its subscribers.
// Go avoids the paperwork but trades correctness — races
// are detectable at runtime only, with -race.
//
// If Ember's codegen delivers performance within 2× of Rust
// and within 1.2× of Go on this workload, the wedge is
// defensible. Without codegen, this file is the argument,
// not the proof.
//
// ──────────────────────────────────────────────────────────
