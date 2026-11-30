/// A percentage discount with a ceiling in cents.
pub struct DiscountPolicy {
    pub percent: u8,
    pub ceiling_cents: u64,
}

impl DiscountPolicy {
    pub fn apply(&self, gross: u64) -> u64 {
        let discount = (gross * u64::from(self.percent) / 100).min(self.ceiling_cents);
        gross - discount
    }
}
