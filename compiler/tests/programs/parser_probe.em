// parser_probe.em — side-by-side check helper.
//
// Reads a source file, feeds it through selfhost_parser's
// lex + parse_program pipeline, and reports the outcome. Pairs
// with the native `ember-build` run over the same file: if both
// succeed (or both fail) we have confidence the two parsers
// accept the same inputs; a discrepancy flags a gap to fix
// before swapping emberc's inline parser out for this one.

import selfhost_parser

fn main() -> Int {
    let n: Int = args_count()
    if n < 2 {
        println_str("usage: parser_probe <file.em>")
        2
    } else {
        let src: String = read_file(args_get(1))
        let tokens = selfhost_parser::lex(src, 0)
        match selfhost_parser::parse_program(tokens) {
            .ProgOk(decls, _) => {
                let c: Int = selfhost_parser::count_decls(decls)
                println_str("selfhost_parser: OK, decls=" + int_to_str(c))
                0
            },
            .ProgErr(msg) => {
                println_str("selfhost_parser: ERR: " + msg)
                1
            },
        }
    }
}
