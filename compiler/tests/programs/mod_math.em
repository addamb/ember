// mod_math.em — helper module imported by import_math_test.em.
// Top-level fns are merged flat into the entry program by the
// compiler driver, so `doubled` + `triple` become callable from
// the entry file without any namespacing.

fn doubled(x: Int) -> Int { x * 2 }

fn triple(x: Int) -> Int { x * 3 }
