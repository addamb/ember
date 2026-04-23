// spawn_join.em — first concurrent Ember program compiled to native.
//
// Spawns two OS threads, each of which prints a number, then main
// waits for both via join(). Both numbers appear in output; order
// depends on scheduling (typically non-deterministic). Exits 0.
//
// This is the first Phase-1 runtime demo from
// stage0/codegen_strategy.md: nurseries, actors, channels, all
// follow from this primitive.

fn task_a() {
    println_int(100)
}

fn task_b() {
    println_int(200)
}

fn main() -> Int {
    let t1 = spawn task_a
    let t2 = spawn task_b
    join(t1)
    join(t2)
    0
}
