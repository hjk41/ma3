//! Team plan pricing and seat math (architecture §9.3, decision L6-*).
//!
//! All amounts are minor currency units (USD cents, CNY fen). Annual prices are
//! quoted per seat *per month*; `team_term_price` multiplies by the number of
//! months in the interval.

use serde::{Deserialize, Serialize};

use crate::quota::TEAM_MIN_SEATS;

/// Billing currency.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Currency {
    Usd,
    Cny,
}

impl Currency {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usd => "USD",
            Self::Cny => "CNY",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "USD" => Some(Self::Usd),
            "CNY" | "RMB" => Some(Self::Cny),
            _ => None,
        }
    }
}

/// Billing interval.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Interval {
    Month,
    Year,
}

impl Interval {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "month" | "monthly" => Some(Self::Month),
            "year" | "annual" | "yearly" => Some(Self::Year),
            _ => None,
        }
    }

    /// Number of months covered by one term.
    pub const fn months(self) -> u64 {
        match self {
            Self::Month => 1,
            Self::Year => 12,
        }
    }
}

/// Team price per seat per month, in minor units.
///
/// Annual billing is discounted: USD 9.00 vs 12.00, CNY 39.00 vs 49.00.
pub const fn team_price(currency: Currency, interval: Interval) -> u64 {
    match (currency, interval) {
        (Currency::Usd, Interval::Month) => 1_200,
        (Currency::Usd, Interval::Year) => 900,
        (Currency::Cny, Interval::Month) => 4_900,
        (Currency::Cny, Interval::Year) => 3_900,
    }
}

/// Price for one seat for a whole interval (month or year).
pub const fn team_term_price(currency: Currency, interval: Interval) -> u64 {
    team_price(currency, interval) * interval.months()
}

/// Total charge for `seats` on `currency` / `interval`.
pub const fn team_total(currency: Currency, interval: Interval, seats: u32) -> u64 {
    team_term_price(currency, interval) * seats as u64
}

/// Alipay subscriptions are capped at ¥1,600 per charge.
pub const ALIPAY_SUBSCRIPTION_CAP_MINOR: u64 = 160_000;

/// Whether a subscription checkout should show the Alipay cap warning.
pub const fn alipay_cap_warning(currency: Currency, interval: Interval, seats: u32) -> bool {
    matches!(currency, Currency::Cny)
        && team_total(currency, interval, seats) > ALIPAY_SUBSCRIPTION_CAP_MINOR
}

/// Prorated seat top-up amount, rounded up to the minor unit.
///
/// `unit_price` is the one-time price of one seat for the whole current term.
pub fn seat_topup_amount(
    unit_price: u64,
    added_seats: u32,
    remaining_days: i64,
    period_days: i64,
) -> u64 {
    if added_seats == 0 || remaining_days <= 0 || period_days <= 0 {
        return 0;
    }
    let numerator = u128::from(unit_price)
        .saturating_mul(u128::from(added_seats))
        .saturating_mul(remaining_days.max(0) as u128);
    let denominator = period_days.max(1) as u128;
    let amount = numerator.div_ceil(denominator);
    u64::try_from(amount).unwrap_or(u64::MAX)
}

/// Enforce the Team minimum seat count.
pub const fn minimum_seats(requested: u32) -> u32 {
    if requested < TEAM_MIN_SEATS {
        TEAM_MIN_SEATS
    } else {
        requested
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_prices_match_the_product_sheet() {
        assert_eq!(team_price(Currency::Usd, Interval::Month), 1_200);
        assert_eq!(team_price(Currency::Usd, Interval::Year), 900);
        assert_eq!(team_price(Currency::Cny, Interval::Month), 4_900);
        assert_eq!(team_price(Currency::Cny, Interval::Year), 3_900);
        assert_eq!(team_term_price(Currency::Usd, Interval::Year), 10_800);
        assert_eq!(team_total(Currency::Cny, Interval::Month, 2), 9_800);
    }

    #[test]
    fn alipay_cap_is_1600_cny() {
        assert!(!alipay_cap_warning(Currency::Cny, Interval::Month, 2));
        assert!(alipay_cap_warning(Currency::Cny, Interval::Year, 4));
        assert!(!alipay_cap_warning(Currency::Usd, Interval::Year, 100));
    }

    #[test]
    fn topup_rounds_up() {
        // 3900 * 1 * 10 / 30 = 1300
        assert_eq!(seat_topup_amount(3_900, 1, 10, 30), 1_300);
        // 3900 * 1 * 1 / 30 = 130
        assert_eq!(seat_topup_amount(3_900, 1, 1, 30), 130);
        // 100 * 1 * 1 / 3 = 33.33 -> 34
        assert_eq!(seat_topup_amount(100, 1, 1, 3), 34);
        assert_eq!(seat_topup_amount(100, 0, 10, 30), 0);
        assert_eq!(seat_topup_amount(100, 1, 0, 30), 0);
    }

    #[test]
    fn minimum_is_two_seats() {
        assert_eq!(minimum_seats(0), 2);
        assert_eq!(minimum_seats(1), 2);
        assert_eq!(minimum_seats(2), 2);
        assert_eq!(minimum_seats(5), 5);
    }
}
