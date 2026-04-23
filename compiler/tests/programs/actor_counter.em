// actor_counter.em — the actor pattern, built from spawn +
// channels + tail recursion. No new language primitives.
//
// counter_loop is a long-running task owning private state
// (`n`). It processes messages from its mailbox `mbox` and,
// on a stop request (negative value), sends its final count
// on the `reply` channel.
//
// Two channels separate request flow from response flow,
// avoiding the "who gets the next message" race between the
// actor and its client. This is the classical actor shape:
// private mutable state behind a mailbox, accessed only via
// message passing. With TCO, counter_loop is a real loop
// despite being tail-recursive.
//
// Expected output: 22  (5 + 10 + 7)

fn counter_loop(mbox: Channel, reply: Channel, n: Int) {
    let msg = recv(mbox)
    if msg < 0 {
        // Stop: reply with current count, exit.
        send(reply, n)
    } else {
        counter_loop(mbox, reply, n + msg)
    }
}

fn main() -> Int {
    let mbox = channel()
    let reply = channel()
    let t = spawn counter_loop(mbox, reply, 0)

    send(mbox, 5)
    send(mbox, 10)
    send(mbox, 7)
    send(mbox, -1)              // stop request

    let total = recv(reply)     // actor's final count
    println_int(total)
    join(t)
    0
}
