// import_math.em — Phase 10 MVP: `import mod_math` folds
// mod_math.em's top-level fns into the entry program before
// codegen. Exit = doubled(5) + triple(4) = 10 + 12 = 22.

import mod_math

fn main() -> Int {
    doubled(5) + triple(4)
}
