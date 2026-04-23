// io_basic.em — exercise the file, env, and time I/O primitives.
//
// Writes a short string to /tmp/ember_io_test.txt, reads it
// back, checks equality, and prints environment + timestamp
// for visual confirmation. The test exits 0 on success.

fn main() -> Int {
    let path = "/tmp/ember_io_test.txt"
    let payload = "ember-io-roundtrip"

    let wrote = write_file(path, payload)
    if wrote != 0 {
        println_str("write failed")
        1
    } else if file_exists(path) == false {
        println_str("file missing after write")
        2
    } else {
        let got = read_file(path)
        if got == payload {
            println_str("roundtrip ok")
            println_str("USER=" + env_get("USER"))
            // Prove now_ms is monotonic-ish across a short sleep.
            let t0 = now_ms()
            sleep_ms(10)
            let t1 = now_ms()
            if t1 >= t0 {
                println_str("time monotonic")
                0
            } else {
                println_str("time went backwards")
                3
            }
        } else {
            println_str("roundtrip mismatch")
            4
        }
    }
}
