// import_math.em — Phase 11: qualified-call module access.
// `import mod_math` loads ./mod_math.em and namespaces its fns
// under `mod_math::`; bare names from the module no longer
// resolve. Exit = doubled(5) + triple(4) = 10 + 12 = 22.

import mod_math

fn main() -> Int {
    // 10 + 12 + 42 = 64. The last call exercises intra-module
    // resolution: sixfold inside mod_math calls doubled + triple
    // by bare name, and Phase 11's rewriter rebinds those to
    // mod_math::doubled / mod_math::triple.
    mod_math::doubled(5) + mod_math::triple(4) + mod_math::sixfold(7)
}
