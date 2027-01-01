mod pricing;
#[test]
fn accepted_prices_reconcile() {
    let seed = 1642027u64;
    let mut x = seed;
    for case in 0..384 {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        let input = x.to_le_bytes();
        eprintln!("seed {seed}, case {case}: {input:?}");
        pricing::check(input);
    }
}
