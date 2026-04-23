// integration_concurrent_tally.em — end-to-end integration test.
//
// Four worker closures run on separate threads. Each one:
//   (a) atomically bumps a shared `var counter` via atomic_add,
//       getting back a unique sequence number;
//   (b) inserts a mapping `id -> sequence_number` into a shared
//       Dict<Int, Int> (dict_insert serializes through the
//       dict's internal mutex, so concurrent writes to different
//       keys are safe).
// After the nursery joins, main reads every entry back, sums them
// (1 + 2 + 3 + 4 = 10), and combines with the final counter (4)
// for an exit code of 14.
//
// Exercises: heap-hoisted `var` captures, ref-capture across
// threads, closure spawn with zero args, atomic_add on a shared
// counter, thread-safe dict insert, nursery join, dict_get after
// join, and the resource-tracking machinery that cleans up the
// dict + boxes at main's return.

fn worker(shared: inout Dict<Int, Int>, counter: inout Int, id: Int) -> Int {
    let assigned = atomic_add(&counter, 1)
    dict_insert(&shared, id, assigned)
    0
}

fn main() -> Int {
    var shared: Dict<Int, Int> = {}
    var counter = 0
    let n = nursery_new()

    let w1 = { () in worker(&shared, &counter, 1) }
    let w2 = { () in worker(&shared, &counter, 2) }
    let w3 = { () in worker(&shared, &counter, 3) }
    let w4 = { () in worker(&shared, &counter, 4) }

    let t1 = spawn w1
    let t2 = spawn w2
    let t3 = spawn w3
    let t4 = spawn w4
    nursery_add(n, t1)
    nursery_add(n, t2)
    nursery_add(n, t3)
    nursery_add(n, t4)
    nursery_join(n)

    let sum = dict_get(shared, 1) + dict_get(shared, 2)
            + dict_get(shared, 3) + dict_get(shared, 4)
    println_int(counter)
    println_int(sum)
    counter + sum
}
