// channel_pipe.em — producer→consumer pipeline via a Channel.
//
// main() creates a channel, spawns a producer task with the
// channel's id as its argument, then recv's three messages off
// the channel and prints them. join waits for producer to finish.
//
// Expected stdout:
//   100
//   200
//   300

fn producer(c: Channel) {
    send(c, 100)
    send(c, 200)
    send(c, 300)
    close(c)
}

fn main() -> Int {
    let c = channel()
    let t = spawn producer(c)
    println_int(recv(c))
    println_int(recv(c))
    println_int(recv(c))
    join(t)
    0
}
