// 10_mvs_independence.em — THE critical correctness canary.
//
// `let b = a` must deep-copy, not alias. If `b.x = 99` also mutates
// `a.x`, the Value representation has regressed to shared storage
// and every program written against this interpreter will develop
// latent divergence from the compiled backend.
//
// Expected stdout: 40
//
// If this program ever prints 99, STOP. Fix the Value representation
// before doing anything else.

type Point = { x: Int, y: Int }

fn main() -> Int {
    var a = Point(x: 40, y: 2)
    var b = a                 // deep-copy, not alias
    b = Point(x: 99, y: 99)   // mutates b's binding only
    a.x                        // should still be 40
}
