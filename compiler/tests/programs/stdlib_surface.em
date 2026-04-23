// stdlib_surface.em — exercise the new stdlib surface together.
//
// Reads argv, splits a colon-separated "k=v" pair per arg, logs
// each parse, and reports totals. Uses Array (from args + split),
// string parse helpers (index_of, substr, starts_with), logging,
// and a user-declared Result-like sum for parse outcomes.
//
// Exit code = number of successful parses.

type Parsed {
    case Ok(Int)
    case Err(String)
}

fn parse_kv(pair: String) -> Parsed {
    let eq = str_index_of(pair, "=")
    if eq < 0 {
        Parsed::Err("missing =")
    } else {
        let val = str_substr(pair, eq + 1, str_len(pair))
        Parsed::Ok(str_to_int(val))
    }
}

fn count_ok(argv: Array, i: Int, n: Int, ok: Int) -> Int {
    if i >= n {
        ok
    } else {
        let raw = array_get_str(argv, i)
        if str_starts_with(raw, "--") {
            log_info("flag: " + raw)
            count_ok(argv, i + 1, n, ok)
        } else {
            let trimmed = str_trim(raw)
            match parse_kv(trimmed) {
                Ok(v) => {
                    log_info("ok: " + trimmed + " -> " + int_to_str(v))
                    count_ok(argv, i + 1, n, ok + 1)
                }
                Err(why) => {
                    log_warn("bad: " + trimmed + " (" + why + ")")
                    count_ok(argv, i + 1, n, ok)
                }
            }
        }
    }
}

fn main() -> Int {
    let argv = args()
    let n = array_len(argv)
    log_info("argc=" + int_to_str(n))
    count_ok(argv, 1, n, 0)
}
