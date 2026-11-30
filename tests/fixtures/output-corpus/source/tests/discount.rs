use orders::discount::DiscountPolicy;

#[test]
fn the_ceiling_caps_the_discount() {
    let policy = DiscountPolicy { percent: 50, ceiling_cents: 100 };
    assert_eq!(policy.apply(1000), 900);
}
