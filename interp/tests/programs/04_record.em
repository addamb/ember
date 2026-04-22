// 04_record.em — record literal + field access.
// Expected stdout: 42

type Point = { x: Int, y: Int }

fn main() -> Int {
    let p = Point(x: 40, y: 2)
    p.x + p.y
}
