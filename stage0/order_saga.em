// order_saga.em  —  Stage-0 wedge paper program (saga edition)
//
// Order fulfillment saga: a long-running business transaction made
// of five async steps, each with its own timeout and retry policy,
// each with a compensating action that unwinds its effect if a
// later step fails. Multiple sagas run concurrently. The service
// survives partial failure, operator shutdown, and individual step
// timeouts without leaking work or double-committing state.
//
// ─── Why a second wedge program ───────────────────────────
//
// feed_service.em made the wedge claim for FAN-OUT CONCURRENCY —
// one-to-many routing with backpressure. This program makes the
// wedge claim for LONG-RUNNING STATEFUL WORK — the shape where
// Rust async tends to collapse under three specific failure modes:
//
//   (1) Cancellation un-safety. `tokio::select!` may drop a future
//       mid-.await; whether that's safe depends on the future.
//       The tokio docs contain a multi-page discussion of which
//       futures are "cancellation safe" and which aren't. Saga
//       functions mix both. Getting it wrong means a payment
//       charged but no reservation held, and no rollback.
//
//   (2) No async Drop. Compensating actions need to `.await`
//       network calls, but Rust's Drop is synchronous. Every
//       real Rust saga rolls its own half-fix: scopeguard,
//       typestate, manual match ladders, or a third-party saga
//       crate. Each has different composition problems.
//
//   (3) Supervision boilerplate. Tracking in-flight sagas across
//       shutdown + admin endpoints + metrics requires a manual
//       supervision tree — Arc<RwLock<HashMap<OrderId, Handle>>>
//       with hand-written drain logic.
//
// Three additional claims layered on top of feed_service's C1–C3:
//
//   C4: Cancellation is structural. When a saga is cancelled —
//       operator shutdown, policy timeout, client disconnect —
//       every in-flight step, every retry loop, and every
//       compensating action unwinds correctly. The developer
//       does not reason about which futures are cancellation-
//       safe. The nursery is.
//
//   C5: Compensating actions are first-class. `compensate {}`
//       blocks run in reverse-declared order on abnormal exit,
//       fully await-able, bounded by their own timeouts,
//       discarded on normal return.
//
//   C6: Timeouts and retries are scoped language features, not
//       imperative constructs. `with_timeout(5.seconds) { ... }`
//       wraps a scope. `retry(up: 3, ...) { ... }` wraps a scope.
//       They compose with each other and with the enclosing
//       nursery.
//
// This program is paper. Parts of it invent syntax the checker
// doesn't model (`compensate`, `with_timeout`, `retry`). That is
// the point — if we cannot implement those cleanly against the
// MVS + inout + actor model, that's a hole in the wedge we should
// find on paper, now, before committing to codegen.
//
// ──────────────────────────────────────────────────────────

import std.async.{nursery, with_timeout, retry, sleep, TimedOut, Cancelled}
import std.http.{Server, Request, Response, Status, Connection}
import std.json
import std.log
import std.os.{signal, SigTerm, SigInt}
import std.otel.{Metrics, Counter}
import std.time.{Duration, Instant, seconds, minutes, milliseconds}
import std.collections.{Dict}

// External service clients are actors; their definitions live
// outside this file. Each is value-typed, not Arc<dyn Client>.
import services.{
    InventoryClient,
    PaymentClient,
    WarehouseClient,
    CourierClient,
    EmailClient,
}


// ─── Domain types ─────────────────────────────────────────

type OrderId       = String
type ReservationId = String
type PaymentId     = String
type SlotId        = String
type TrackingId    = String

type Money   = { amount: Int, currency: String }
type Item    = { sku: String, quantity: Int }
type Address = { street: String, city: String, postal: String, country: String }

type Order = {
    id:      OrderId,
    items:   [Item],
    total:   Money,
    card:    String,         // opaque card token, pre-tokenized upstream
    address: Address,
    email:   String,
}

type ShippedOrder = {
    order_id: OrderId,
    tracking: TrackingId,
}

type Services = {
    inventory: InventoryClient,
    payments:  PaymentClient,
    warehouse: WarehouseClient,
    courier:   CourierClient,
    email:     EmailClient,
}


// ─── Errors ───────────────────────────────────────────────

type SagaError {
    case InventoryUnavailable(sku: String)
    case PaymentDeclined(reason: String)
    case WarehouseFull
    case CourierRefused(cause: String)
    case StepTimedOut(step: String)
    case Cancelled
    case Internal(cause: String)
}

impl From<TimedOut> for SagaError {
    fn from(e: TimedOut) -> SagaError { .StepTimedOut(step: e.label) }
}

impl From<Cancelled> for SagaError {
    fn from(_: Cancelled) -> SagaError { .Cancelled }
}


// ─── The saga orchestrator (the hero fn) ──────────────────
//
// Read this function top-to-bottom. The forward path is linear:
// five steps, each with its own retry + timeout, and each
// immediately followed by the declaration of its compensating
// action. The compensate declaration reads like a scope-local
// "undo button" — you see the forward action and the reversal
// side by side, not in two files or 200 lines apart.
//
// On normal return: compensations are discarded.
// On `throw` or cancellation: compensations run in reverse
//   declared order, each in its own timeout scope, with
//   `try?` swallowing compensation errors (logged, not
//   propagated — compensations are best-effort per standard
//   distributed-systems practice).
//
// ── Rust equivalent, realistic ──
// The idiomatic Rust version without a third-party saga crate
// is a match ladder with rightward drift:
//
//   let reservation = match tokio::time::timeout(
//       Duration::from_secs(2), inventory.reserve(&items)).await {
//       Ok(Ok(r)) => r,
//       Ok(Err(e)) => return Err(e.into()),
//       Err(_) => return Err(SagaError::StepTimedOut("inventory.reserve".into())),
//   };
//   let payment = match tokio::time::timeout(...).await {
//       Ok(Ok(p)) => p,
//       Ok(Err(e)) => {
//           // roll back reservation — hope this doesn't itself hang
//           let _ = tokio::time::timeout(Duration::from_secs(5),
//               inventory.release(&reservation.id)).await;
//           return Err(e.into());
//       }
//       Err(_) => {
//           let _ = tokio::time::timeout(Duration::from_secs(5),
//               inventory.release(&reservation.id)).await;
//           return Err(SagaError::StepTimedOut("payments.authorize".into()));
//       }
//   };
//   // ...three more steps, each rolling back all prior ones...
//
// This is ~40 lines here and ~180 lines in Rust without a crate,
// dominated by the rollback repetition. `?` doesn't compose with
// it because `?` bypasses the rollback blocks. `scopeguard` gets
// you defer-style cleanup but not async cleanup. Every workaround
// loses composition with either `?` or `.await`.

async fn run_order_saga(order: Order, services: Services, metrics: Metrics)
    throws SagaError -> ShippedOrder
{
    metrics.count("saga.started", 1)

    // ── Step 1: Reserve inventory ────────────────────────
    // Transient network failure is common; retry aggressively.
    let reservation = try retry(up: 3, backoff: .exponential(base: 100.milliseconds)) {
        try with_timeout(2.seconds, label: "inventory.reserve") {
            try services.inventory.reserve(order.items)
        }
    }
    compensate {
        // Own timeout: a hung release mustn't block later unwinds.
        // `try?` swallows to log — compensations are best-effort.
        try? with_timeout(5.seconds, label: "inventory.release") {
            try? services.inventory.release(reservation.id)
        }
        log.info("compensated: released inventory \(reservation.id)")
        metrics.count("saga.compensated.inventory", 1)
    }

    // ── Step 2: Authorize payment ────────────────────────
    // Gateways are flaky; more retries, shorter per-attempt bound.
    // NOTE: authorize, not capture. Capture comes after all
    // physical commitments succeed — see step 5.
    let payment = try retry(up: 5, backoff: .exponential(base: 200.milliseconds)) {
        try with_timeout(3.seconds, label: "payments.authorize") {
            try services.payments.authorize(order.total, order.card)
        }
    }
    compensate {
        try? with_timeout(10.seconds, label: "payments.void") {
            try? services.payments.void(payment.id)
        }
        log.info("compensated: voided payment \(payment.id)")
        metrics.count("saga.compensated.payment", 1)
    }

    // ── Step 3: Allocate warehouse slot ──────────────────
    // Internal service, faster and more reliable; tight bounds.
    let slot = try retry(up: 2, backoff: .fixed(200.milliseconds)) {
        try with_timeout(1.second, label: "warehouse.allocate") {
            try services.warehouse.allocate(order.items)
        }
    }
    compensate {
        try? with_timeout(2.seconds, label: "warehouse.release") {
            try? services.warehouse.release(slot.id)
        }
        log.info("compensated: released warehouse slot \(slot.id)")
        metrics.count("saga.compensated.warehouse", 1)
    }

    // ── Step 4: Dispatch to courier ──────────────────────
    // Past this point the physical package is committed. No
    // compensation declared because the business cannot
    // un-dispatch — a cancelled order at this stage becomes a
    // return-handling saga, which is a separate service.
    let shipment = try retry(up: 3, backoff: .exponential(base: 500.milliseconds)) {
        try with_timeout(5.seconds, label: "courier.dispatch") {
            try services.courier.dispatch(slot.id, order.address)
        }
    }

    // ── Step 5: Capture payment, notify customer ─────────
    // Capture AFTER dispatch: if capture fails, a dispatched
    // package with a still-authorized hold is recoverable by
    // ops; a captured payment with no package is a refund case.
    // The asymmetry is deliberate.
    try with_timeout(3.seconds, label: "payments.capture") {
        try services.payments.capture(payment.id)
    }

    // Email is best-effort — the order is shipped regardless.
    try? services.email.send_confirmation(order.email, shipment.tracking)

    metrics.count("saga.succeeded", 1)
    ShippedOrder(order_id: order.id, tracking: shipment.tracking)
}


// ─── Supervisor actor ─────────────────────────────────────
//
// Tracks in-flight sagas for drain + metrics + admin endpoints.
// Deliberately does NOT own the sagas' task trees — those are
// structurally owned by the request handler's nursery. The
// supervisor only holds metadata.
//
// Rust equivalent:
//   struct Supervisor {
//       inflight: DashMap<OrderId, Instant>,
//       succeeded: AtomicU64,
//       failed: AtomicU64,
//   }
//   // shared as Arc<Supervisor>, captured in every spawn,
//   // each capture adds an Arc clone, each clone a ref-count
//   // atomic operation.

actor SagaSupervisor {
    var inflight:  Dict<OrderId, Instant>
    var succeeded: Counter
    var failed:    Counter

    pub async fn started(id: OrderId) {
        inflight[id] = Instant.now()
    }

    pub async fn finished(id: OrderId, outcome: Outcome) {
        inflight.remove(id)
        match outcome {
            .Ok     => self.succeeded.inc()
            .Err(_) => self.failed.inc()
        }
    }

    pub async fn count_inflight() -> Int { inflight.len() }
}

type Outcome { case Ok, case Err(SagaError) }


// ─── HTTP handler ─────────────────────────────────────────
//
// The saga runs synchronously with the request. If the client
// disconnects, the connection's cancellation token cancels the
// saga nursery, which cancels every in-flight step AND unwinds
// every compensation declared so far.
//
// Rust equivalent of "client-disconnect cancels saga with
// compensation": implement Drop on a SagaGuard struct that
// spawns a compensation task. The spawn is detached (not
// awaited by the handler), so compensation can outlive the
// request. That forces every service client to be
// `Send + Sync + 'static` even though the saga itself is
// short-lived — leaking the type-class bound upward.

async fn handle_create_order(
    supervisor: SagaSupervisor,
    services: Services,
    metrics: Metrics,
    body: Bytes,
) throws SagaError -> Response {
    let order: Order = try json.decode(body)

    await supervisor.started(order.id)

    // `try` here propagates the saga's error to the request
    // boundary. Compensations have already unwound by the time
    // we get here (they run inside run_order_saga's unwind, not
    // after this point). Supervisor gets notified either way.
    match run_order_saga(order, services, metrics) {
        Ok(shipped) => {
            await supervisor.finished(order.id, .Ok)
            Response(status: .Created, body: json.encode(shipped))
        }
        Err(e) => {
            await supervisor.finished(order.id, .Err(e))
            throw e
        }
    }
}


// ─── Routing ──────────────────────────────────────────────

async fn route(
    supervisor: SagaSupervisor,
    services: Services,
    metrics: Metrics,
    req: Request,
) throws SagaError -> Response {
    match (req.method, req.path.segments()) {
        (.Post, ["orders"])   => try handle_create_order(supervisor, services, metrics, req.body)
        (.Get,  ["healthz"])  => Response(status: .OK, body: "ok")
        (.Get,  ["inflight"]) => {
            let n = await supervisor.count_inflight()
            Response(status: .OK, body: json.encode({ "inflight": n }))
        }
        _ => throw .Internal(cause: "not found")
    }
}


// ─── Entry point ──────────────────────────────────────────

pub async fn main() throws {
    let port = 8080
    let supervisor = SagaSupervisor(
        inflight:  {},
        succeeded: Counter(),
        failed:    Counter(),
    )
    let services = bootstrap_services()
    let metrics  = Metrics.default()

    let server = try Server.bind("0.0.0.0:\(port)")
    log.info("order_saga listening on :\(port)")

    nursery { group in
        // Signal handler: stop accepting, then drain in-flight.
        group.spawn {
            let sig = await signal.wait([SigTerm, SigInt])
            log.info("received \(sig), draining")
            server.close()

            // Drain window. If sagas haven't finished (or been
            // cancelled-and-compensated) within 30s, the nursery's
            // structural shutdown cancels them forcibly — which
            // triggers their compensations on the way out.
            try? with_timeout(30.seconds, label: "drain") {
                while await supervisor.count_inflight() > 0 {
                    await sleep(500.milliseconds)
                }
            }
        }

        group.spawn {
            for await conn in server.accept() {
                // Each connection's handler is a CHILD of the
                // outer nursery. Shutdown waits for all of them,
                // which means shutdown waits for every saga's
                // compensations to complete (bounded by the drain
                // timeout above).
                group.spawn { await serve(conn, supervisor, services, metrics) }
            }
        }
    }

    log.info("bye")
}

async fn serve(conn: Connection, supervisor: SagaSupervisor,
               services: Services, metrics: Metrics) {
    for await req in conn.requests() {
        let resp = match try { route(supervisor, services, metrics, req) } {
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

fn bootstrap_services() -> Services {
    // Real impl reads config, dials each service, returns the bundle.
    // Elided for this Stage-0 program.
    Services(
        inventory: InventoryClient.connect(),
        payments:  PaymentClient.connect(),
        warehouse: WarehouseClient.connect(),
        courier:   CourierClient.connect(),
        email:     EmailClient.connect(),
    )
}


// ─── What this program claims, plainly ────────────────────
//
// The saga function is ~50 lines counting blank lines and
// compensate blocks. Idiomatic Rust without a third-party saga
// crate is ~180 lines minimum, dominated by:
//
//   - Rightward-drifting match ladders for rollback on each
//     step's failure path.
//   - Hand-rolled async scope guards to approximate compensate.
//   - Cancellation-safety reasoning at every .await point.
//   - Send + Sync + 'static bounds on every client handle,
//     forced upward by detached compensation tasks.
//
// Zero-counts in this file:
//
//   0 × Drop impls for scope-guard emulation
//   0 × scopeguard / defer-rs / third-party saga crates
//   0 × tokio::select! cancellation-safety commentary
//   0 × match ladder rollback blocks (they would be ~100 lines
//       of the Rust version)
//   0 × Arc<dyn SomeClient + Send + Sync + 'static>
//
//
// ─── Design pressure: holes this program surfaces ─────────
//
// Unlike feed_service.em, this program intentionally invents
// syntax the checker doesn't model. That's because the wedge
// claim for sagas rests on primitives (compensate, with_timeout,
// retry) that DON'T EXIST YET in the type rules. The value of
// a Stage-0 program is that it forces those primitives to be
// specified before codegen.
//
// Three design questions this program puts on the table:
//
// (D1) Compensate-block capture semantics.
//   A compensate block reads values from the enclosing scope
//   (e.g. `reservation.id`). Under MVS, what is the block
//   capturing? If by value (copy), the enclosing scope can
//   still mutate its binding between declaration and firing —
//   does the compensate see the original or the latest value?
//   If by inout, we have a reborrow that must stay alive until
//   the enclosing scope's unwind point, which interacts with
//   the exclusivity invariant. Proposed resolution: compensate
//   blocks capture by VALUE at declaration time. Subsequent
//   mutations don't affect them. This matches "the state I
//   need to undo was produced HERE, not there."
//
// (D2) Compensate + early-return interaction.
//   If the fn body contains `return early`, do prior
//   compensates fire? Proposed resolution: NO — early return
//   is normal exit, compensates only fire on `throw` or
//   cancellation. Matches errdefer semantics from Zig.
//
// (D3) Retry + compensate composition.
//   If a `retry { step() }` block's step throws and is retried,
//   do any compensates declared INSIDE the step body fire on
//   each attempt? Proposed resolution: YES — each attempt is
//   its own scope, compensates fire on attempt failure, next
//   attempt starts fresh. This means compensates should NEVER
//   appear inside a retry body for the forward action itself
//   — they belong outside the retry, for the successful
//   attempt's effects. The example above follows this: each
//   `retry { with_timeout { ... } }` produces a single
//   reservation/payment/slot, and the compensate is declared
//   AFTER the retry-that-produced-it.
//
// These three resolutions are proposals, not settled design.
// A third Stage-0 program that STRESSES them — e.g. nested
// sagas, sagas-inside-retries, compensation-during-compensation
// — would further pressure the design before any of it becomes
// concrete syntax.
//
// ─── What Ember deliberately does NOT promise ─────────────
//
// Durability. Sagas here survive process cancellation only via
// compensating actions running inside the still-live process.
// A hard crash leaves reservations, authorizations, and slots
// dangling. Production sagas need a persistent event log +
// resumable compensations. That's a runtime/service problem,
// not a language problem — the language's guarantees stop at
// the process boundary.
//
// Idempotency. `retry(up: 5) { ... authorize ... }` assumes
// payments.authorize is safe to call more than once after a
// transient failure (i.e., has a dedupe key). If the remote
// service is not idempotent, retry-after-timeout can double-
// authorize. That's a service contract, not a language
// feature. The language does not fix non-idempotent APIs.
//
// ──────────────────────────────────────────────────────────
