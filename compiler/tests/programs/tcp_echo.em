// tcp_echo.em — in-process TCP echo demo.
//
// A server closure binds 127.0.0.1:17921, accepts one connection,
// echoes whatever it reads, closes the socket. Main sleeps briefly
// to let the listener come up, connects, writes a payload, reads
// the echo back, and compares. Exits 0 on match, 1 otherwise.

fn serve_once(listener: Int) -> Int {
    let client = tcp_accept(listener)
    let got = tcp_read(client, 1024)
    tcp_write(client, got)
    tcp_close(client)
    0
}

fn main() -> Int {
    let port = 17921
    let listener = tcp_listen(port)
    if listener < 0 {
        println_str("bind failed")
        2
    } else {
        let server = { () in serve_once(listener) }
        let t = spawn server

        // Give the server a moment to enter accept().
        sleep_ms(20)

        let sock = tcp_connect("127.0.0.1", port)
        if sock < 0 {
            println_str("connect failed")
            3
        } else {
            let payload = "hello over tcp"
            tcp_write(sock, payload)
            let echoed = tcp_read(sock, 1024)
            tcp_close(sock)
            join(t)
            tcp_close(listener)

            if echoed == payload {
                println_str("echo ok")
                0
            } else {
                println_str("echo mismatch")
                println_str(echoed)
                1
            }
        }
    }
}
