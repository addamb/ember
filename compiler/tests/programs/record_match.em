// record_match.em — Phase 13: pattern match on records.
// Destructure a Point via `match p { Point { x, y } => x + y }`.
// Exit = 3 + 4 = 7 (same as record.em, but via match).

type Point = { x: Int, y: Int }

fn main() -> Int {
    let p = Point(x: 3, y: 4)
    match p {
        Point { x, y } => x + y,
    }
}
