//! Order pricing.
pub mod discount;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderLine {
    pub sku: String,
    pub quantity: u32,
    pub unit_cents: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum PriceError {
    #[error("order has no lines")]
    Empty,
}

/// The order total in cents after the customer's discount.
pub fn price_order(lines: &[OrderLine], policy: &discount::DiscountPolicy) -> Result<u64, PriceError> {
    if lines.is_empty() {
        return Err(PriceError::Empty);
    }
    let gross: u64 = lines.iter().map(|l| l.unit_cents * u64::from(l.quantity)).sum();
    Ok(policy.apply(gross))
}
