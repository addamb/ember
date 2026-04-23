// if_chain.em — exercises nested If (else-if desugars to nested if).
// Classifies 42 as "medium" → exit 2.

fn main() -> Int {
    let n = 42
    if n < 10 {
        1
    } else if n < 100 {
        2
    } else {
        3
    }
}
