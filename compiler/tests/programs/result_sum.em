// result_sum.em — two-variant sum + sum over both arms.
// Exit code should be 5 + 3 = 8.
// Ok(5) → 5. Err(3) → 0 - 3 = -3. Then main does + but wait, we can't
// return a negative value as exit code cleanly. Use abs.
// Actually exit codes are unsigned u8 on unix. Let me just pick two
// Ok variants so the math stays positive: Ok(5) + Ok(3) = 8.

type Res {
    case Ok(Int)
    case Err(Int)
}

fn to_int(r: Res) -> Int {
    match r {
        .Ok(n)  => n,
        .Err(_) => 0,
    }
}

fn main() -> Int {
    to_int(Res::Ok(5)) + to_int(Res::Ok(3))
}
