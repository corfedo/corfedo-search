use corfedo_scoring::*;

#[test]
fn zero_returns_zero() {
    assert_eq!(saturate(0, 1.2), 0.0);
}

#[test]
fn approaches_one() {
    let result = saturate(1000, 1.2);
    assert!(result > 0.99);
    assert!(result < 1.0);
}

#[test]
fn k_1_2_at_tf_1() {
    let result = saturate(1, 1.2);
    let expected = 1.0 / (1.0 + 1.2);
    assert!((result - expected).abs() < 1e-6);
}
