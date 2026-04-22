// chat_server.em
//
// Stage-0 paper program: WebSocket chat server.
//
// This file is the direct test of the design doctrine:
//   "Actors for state. Channels for flow."
// The failure mode we flagged in stress-test 1 was: using an actor's
// RPC for broadcast serializes N deliveries behind a single slow client.
// We fix that here with a per-room broadcast channel that users
// subscribe to. Rooms hold *membership* state; deliveries *flow* through
// channels.
//
// Exercises: actors, pub/sub channels, select, per-connection lifecycle,
// backpressure under slow consumers.

import std.async.{nursery, channel, select, sleep, Sender, Receiver}
import std.collections.{Dict, Set, Deque}
import std.http.ws.{WebSocket, Frame, CloseReason}
import std.http.{Server, Request, Response}
import std.json
import std.log
import std.time.{Instant, Duration, seconds, milliseconds}
import std.uuid.{UUID, v7}


// ─── Protocol ───────────────────────────────────────────────

type ClientMsg {
    case Join(room: String)
    case Leave
    case Say(text: String)
    case Ping
}

type ServerMsg {
    case Joined(room: String, history: [ChatLine])
    case Line(line: ChatLine)
    case Left(reason: String)
    case Pong
    case Error(msg: String)
}

type ChatLine {
    id:      UUID
    room:    String
    user_id: UUID
    name:    String
    text:    String
    at:      Instant
}


// ─── Broadcast channel type (pub/sub over a bounded ring) ───

// ISSUE 1 (broadcast semantics):
// A "room" needs many subscribers. Our default channel is MPSC. MPMC
// exists via .clone() on receivers, but MPMC is "each message to one
// consumer," not "each message to every consumer." We need a separate
// broadcast primitive in stdlib.
//
// Proposal: `std.async.broadcast<T>(capacity)` returns `(Sender<T>,
// Subscribe<T>)` where `Subscribe.subscribe()` hands out an independent
// `Receiver<T>` that sees all messages sent after it subscribed. Ring
// buffer of `capacity`; slow subscribers miss messages (documented,
// configurable policy).
//
// This is a distinct primitive, not a clever layering on top of Channel.
// Document it as first-class.

import std.async.{broadcast, Subscribe}


// ─── Room: membership state only ────────────────────────────

type Member {
    user_id: UUID
    name:    String
    joined:  Instant
}

actor Room {
    var name:       String
    var members:    Dict<UUID, Member>
    var history:    Deque<ChatLine>    // bounded ring for reconnect/catchup
    var history_cap: Int

    // Flow-not-state: one broadcast sender per room.
    var broadcast_tx: Sender<ChatLine>
    var subscribe:    Subscribe<ChatLine>

    pub async fn new(name: String, history_cap: Int = 100) -> Room {
        let (tx, sub) = broadcast<ChatLine>(capacity: 256)
        Room(
            name:         name,
            members:      {},
            history:      Deque.with_capacity(history_cap),
            history_cap:  history_cap,
            broadcast_tx: tx,
            subscribe:    sub,
        )
    }

    pub async fn join(user: Member) -> (Receiver<ChatLine>, [ChatLine]) {
        members[user.user_id] = user
        let rx = subscribe.subscribe()
        (rx, history.to_array())
    }

    pub async fn leave(user_id: UUID) {
        members.remove(user_id)
    }

    pub async fn post(line: ChatLine) {
        history.push_back(line)
        if history.length > history_cap { history.pop_front() }
        // broadcast_tx.send with overflow.drop_oldest so slow subscribers
        // don't block the poster. See ISSUE below.
        broadcast_tx.send(line).overflow(.drop_oldest)
        // ISSUE 2 (overflow policy on broadcast):
        // Per-subscriber slow readers cause backpressure in the broadcast
        // ring. We said earlier that overflow policy is configurable per
        // send. For broadcast specifically, .drop_oldest is almost always
        // right — missed messages beat global stalls. Should broadcast
        // *default* to .drop_oldest? I lean yes, with an explicit override
        // for critical-delivery cases.
    }

    pub async fn member_count() -> Int { members.length }
}


// ─── Room registry (another actor) ──────────────────────────

actor Rooms {
    var byname: Dict<String, Room>

    pub async fn get_or_create(name: String) -> Room {
        match byname.get(name) {
            Some(r) => r
            None => {
                let r = Room.new(name)
                byname[name] = r
                r
            }
        }
    }

    pub async fn cleanup_if_empty(name: String) {
        if let Some(r) = byname.get(name) {
            // ISSUE 3 (cross-actor reads):
            // Calling `r.member_count()` from inside another actor. This
            // is a real cross-actor call (goes through r's inbox). If r
            // is busy processing a .post, we wait. Fine — but worth
            // noting: cross-actor chains can stack up. The two-lane inbox
            // from stress-test 1 helps reply delivery specifically; the
            // request itself still queues.
            if await r.member_count() == 0 {
                byname.remove(name)
            }
        }
    }
}


// ─── Connection handling ────────────────────────────────────

type Session {
    user_id: UUID
    name:    String
    room:    Option<Room>
    room_rx: Option<Receiver<ChatLine>>
    room_name: Option<String>
}

impl Session {
    fn new(user_id: UUID, name: String) -> Session {
        Session(
            user_id:   user_id,
            name:      name,
            room:      None,
            room_rx:   None,
            room_name: None,
        )
    }
}

async fn serve_connection(ws: WebSocket, rooms: Rooms) {
    let user_id = v7()
    let name = "user-\(user_id.short())"
    var session = Session.new(user_id, name)

    defer {
        if let Some(r) = session.room {
            await r.leave(user_id)
            if let Some(rn) = session.room_name {
                await rooms.cleanup_if_empty(rn)
            }
        }
        ws.close(.Normal)
    }

    // ISSUE 4 (mutable captures in nested async):
    // `session` is a `var` we mutate based on inbound client messages AND
    // read when delivering outbound room messages. Two concurrent branches
    // both touch it in the `select` below. Our exclusivity rule says that's
    // not allowed. But within ONE select loop iteration only one branch
    // fires — so it's temporally exclusive.
    //
    // Question: does the region checker understand "one-of-many-branches"
    // as exclusive access? Rust's select! with tokio does, via the macro.
    // We need select-as-keyword to grant the same guarantee — each arm
    // has exclusive access to the captured env for its body.
    //
    // This is a LOAD-BEARING design point. If select doesn't grant this,
    // half of all real concurrent code becomes un-writeable without
    // wrapping every shared var in a Mutex/actor.

    loop {
        select {
            // Inbound from client
            frame in ws.frames() => {
                let msg = match parse_client_msg(frame) {
                    Ok(m)  => m
                    Err(e) => {
                        send_server(ws, .Error("bad frame: \(e)"))
                        continue
                    }
                }
                handle_client(ws, rooms, &session, msg)
            }

            // Inbound from room (only if subscribed)
            line in session.room_rx.as_some() => {
                send_server(ws, .Line(line))
            }

            // Idle ping
            after(30.seconds) => {
                send_server(ws, .Pong)
            }
        }
    }
    // ISSUE 5 (conditional select arm):
    // `line in session.room_rx.as_some()` — an arm that's only active
    // when a value is Some. Rust's tokio::select has `biased;` + guards,
    // but per-arm "only enabled when condition X" isn't trivial. Without
    // it, the user writes a state-machine by hand. Proposal: select arms
    // accept an optional `if <cond>` guard *and* an `in <Option<stream>>`
    // that treats None as "don't poll this arm." Pick one; implement.
}

async fn handle_client(
    ws: WebSocket,
    rooms: Rooms,
    session: inout Session,
    msg: ClientMsg,
) {
    match msg {
        .Join(room_name) => {
            // Leave current room if any
            if let Some(r) = session.room {
                await r.leave(session.user_id)
            }
            let room = await rooms.get_or_create(room_name)
            let (rx, history) = await room.join(Member(
                user_id: session.user_id,
                name:    session.name,
                joined:  Instant.now(),
            ))
            session.room      = Some(room)
            session.room_rx   = Some(rx)
            session.room_name = Some(room_name)
            send_server(ws, .Joined(room_name, history))
        }

        .Leave => {
            if let Some(r) = session.room {
                await r.leave(session.user_id)
            }
            session.room      = None
            session.room_rx   = None
            session.room_name = None
            send_server(ws, .Left("user left"))
        }

        .Say(text) => {
            let Some(room) = session.room else {
                send_server(ws, .Error("not in a room"))
                return
            }
            let line = ChatLine(
                id:      v7(),
                room:    session.room_name ?? "",
                user_id: session.user_id,
                name:    session.name,
                text:    text,
                at:      Instant.now(),
            )
            await room.post(line)
        }

        .Ping => send_server(ws, .Pong)
    }
    // ISSUE 6 (Swift-style "let else"):
    // `let Some(room) = session.room else { ... return }` — a nice pattern
    // for early-exit when a match fails. Haven't specified it. We have
    // match; we don't have let-else. Swift and Rust both have it; it's
    // worth the grammar cost.
}

fn send_server(ws: WebSocket, msg: ServerMsg) {
    let payload = json.encode(msg)
    ws.send(Frame.Text(payload))
    // ISSUE 7 (sync-looking send with buffered write):
    // ws.send is fire-and-forget here. But WebSocket has a write buffer
    // that can fill. If we just drop on buffer full, we lose messages.
    // Realistic: ws.send should be async and backpressure. But then
    // callers need to be async and we just made every send-path async.
    // I've bitten that bullet: make it async, make send_server async,
    // propagate. For brevity I've written it sync here and am flagging.
}

fn parse_client_msg(frame: Frame) throws json.DecodeError -> ClientMsg {
    match frame {
        .Text(s) => try json.decode(s)
        .Binary(_) => throw json.DecodeError(message: "binary not supported")
        _ => throw json.DecodeError(message: "unexpected frame")
    }
}


// ─── Entry point ────────────────────────────────────────────

pub async fn main() throws {
    let rooms = Rooms(byname: {})
    let server = try Server.bind("0.0.0.0:8080")

    nursery { group in
        group.spawn {
            for await conn in server.accept() {
                group.spawn {
                    match await WebSocket.upgrade(conn) {
                        Ok(ws) => serve_connection(ws, rooms)
                        Err(e) => log.warn("upgrade failed: \(e)")
                    }
                }
            }
        }
    }
}


// ─── Tests ──────────────────────────────────────────────────

test "joining a fresh room returns empty history" {
    let rooms = Rooms(byname: {})
    let r = await rooms.get_or_create("lobby")
    let m = Member(user_id: v7(), name: "a", joined: Instant.now())
    let (_, history) = await r.join(m)
    assert history.length == 0
}

test "posting propagates to subscribers" {
    let r = await Room.new("test")
    let u1 = Member(user_id: v7(), name: "a", joined: Instant.now())
    let u2 = Member(user_id: v7(), name: "b", joined: Instant.now())
    let (rx1, _) = await r.join(u1)
    let (rx2, _) = await r.join(u2)

    let line = ChatLine(
        id: v7(), room: "test", user_id: u1.user_id,
        name: "a", text: "hi", at: Instant.now(),
    )
    await r.post(line)

    let got1 = await rx1.recv()
    let got2 = await rx2.recv()
    assert got1.id == line.id
    assert got2.id == line.id
}

// ISSUE 8 (test-time async + scheduler):
// `await r.post(...)` in a test implies the test runs in an async context,
// which implies the test harness has a runtime. Fine. But do tests run on
// ONE shared runtime or a fresh one per test? Erlang/Go isolate per test;
// JUnit/Tokio share. Need to decide — affects actor identity, port reuse,
// determinism.
