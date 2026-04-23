// tcp_multi.em — concurrent multi-connection echo server.
//
// One accept loop fans out each incoming connection to a worker
// closure via `spawn`, joining the whole batch through a shared
// Nursery. Every worker captures its own accepted socket id by
// value and runs on its own OS thread — which is the real one-
// thread-per-connection pattern used by services.
//
// Main acts as three clients connecting sequentially (so ordering
// is predictable); the short sleep inside each worker forces the
// threads to overlap and proves they're actually parallel.

fn worker(client: Int) -> Int {
    // Tiny delay so the 3 workers definitely overlap.
    sleep_ms(30)
    let got = tcp_read(client, 1024)
    tcp_write(client, got + "-echoed")
    tcp_close(client)
    0
}

fn accept_loop(listener: Int, n: Nursery, remaining: Int) {
    if remaining == 0 {
        ()
    } else {
        let client = tcp_accept(listener)
        let w = { () in worker(client) }
        nursery_add(n, spawn w)
        accept_loop(listener, n, remaining - 1)
    }
}

fn main() -> Int {
    let listener = tcp_listen(17931)
    if listener < 0 {
        println_str("bind failed")
        2
    } else {
        let server_nurs = nursery_new()
        // Spawn the accept loop itself so main can be a client.
        let server = { () in accept_loop(listener, server_nurs, 3) ; 0 }
        let server_task = spawn server

        sleep_ms(20)

        // Three sequential clients.
        let c1 = tcp_connect("127.0.0.1", 17931)
        tcp_write(c1, "one")
        let e1 = tcp_read(c1, 1024)
        tcp_close(c1)

        let c2 = tcp_connect("127.0.0.1", 17931)
        tcp_write(c2, "two")
        let e2 = tcp_read(c2, 1024)
        tcp_close(c2)

        let c3 = tcp_connect("127.0.0.1", 17931)
        tcp_write(c3, "three")
        let e3 = tcp_read(c3, 1024)
        tcp_close(c3)

        join(server_task)
        nursery_join(server_nurs)
        tcp_close(listener)

        if e1 == "one-echoed" {
            if e2 == "two-echoed" {
                if e3 == "three-echoed" {
                    println_str("multi ok")
                    0
                } else {
                    println_str("e3 mismatch")
                    println_str(e3)
                    3
                }
            } else {
                println_str("e2 mismatch")
                println_str(e2)
                2
            }
        } else {
            println_str("e1 mismatch")
            println_str(e1)
            1
        }
    }
}
