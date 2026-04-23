// record.em — record construction + field access compiles.
// Exit code should be 7 (3 + 4).

type Point = { x: Int, y: Int }

fn main() -> Int {
    let p = Point(x: 3, y: 4)
    p.x + p.y
}
