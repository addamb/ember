// record_fn.em — record as fn param + field access across fn call.
// Exit code should be 30 (10 + 20).

type Point = { x: Int, y: Int }

fn sum(p: Point) -> Int {
    p.x + p.y
}

fn main() -> Int {
    let p = Point(x: 10, y: 20)
    sum(p)
}
