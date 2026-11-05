//! Public plan catalogue: prices, limits and trials (decisions L6-2, L6-14, L6-15).
//!
//! Amounts are integer major units (USD dollars, CNY yuan) per seat per month,
//! except where a constant name says otherwise. The web pricing page and the
//! Paddle integration (M3-C) both render from this module so the two can never
//! drift apart.

use serde::{Deserialize, Serialize};

/// Billing currency.
#[derive(
    Debug,
    Clone,
    Copy,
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
    /// Parse a `?currency=` value or a currency code.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "usd" | "us$" | "$" => Some(Self::Usd),
            "cny" | "rmb" | "¥" | "￥" => Some(Self::Cny),
            _ => None,
        }
    }

    /// Uppercase currency code.
    pub fn code(self) -> &'static str {
        match self {
            Self::Usd => "USD",
            Self::Cny => "CNY",
        }
    }

    /// Lowercase code used in query strings and `data-currency`.
    pub fn tag(self) -> &'static str {
        match self {
            Self::Usd => "usd",
            Self::Cny => "cny",
        }
    }

    /// Currency symbol.
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Usd => "$",
            Self::Cny => "¥",
        }
    }

    /// Default currency for an interface locale: zh-CN uses CNY, everything
    /// else uses USD.
    pub fn default_for_locale(locale: &str) -> Self {
        if locale.to_ascii_lowercase().starts_with("zh") {
            Self::Cny
        } else {
            Self::Usd
        }
    }
}

/// Billing interval.
#[derive(
    Debug,
    Clone,
    Copy,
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
    /// Wire / query-string name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    /// Parse `month` / `year` (and common aliases).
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

/// Per-seat Team prices in one currency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeamPrice {
    /// Price per seat per month when billed annually.
    pub annual_per_seat_month: u32,
    /// Price per seat per month when billed monthly.
    pub monthly_per_seat_month: u32,
}

/// Team prices for both supported currencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prices {
    pub usd: TeamPrice,
    pub cny: TeamPrice,
}

impl Prices {
    /// The price pair for `currency`.
    pub fn for_currency(self, currency: Currency) -> TeamPrice {
        match currency {
            Currency::Usd => self.usd,
            Currency::Cny => self.cny,
        }
    }
}

/// The single source of truth for Team pricing (decision L6-14).
pub const PRICES: Prices = Prices {
    usd: TeamPrice {
        annual_per_seat_month: 9,
        monthly_per_seat_month: 12,
    },
    cny: TeamPrice {
        annual_per_seat_month: 39,
        monthly_per_seat_month: 49,
    },
};

/// Enterprise entry price per seat per month (USD).
pub const ENTERPRISE_USD_PER_SEAT_MONTH: u32 = 25;

/// Enterprise entry price per year (CNY).
pub const ENTERPRISE_CNY_PER_YEAR: u32 = 20_000;

/// Minimum Team seats.
pub const TEAM_MIN_SEATS: u32 = 2;

/// Minimum Enterprise seats.
pub const ENTERPRISE_MIN_SEATS: u32 = 20;

/// Team free trial length in days.
pub const TEAM_TRIAL_DAYS: u32 = 14;

/// Enterprise proof-of-concept length in days.
pub const ENTERPRISE_POC_DAYS: u32 = 30;

/// Free personal-space record limit.
pub const FREE_PERSONAL_RECORDS: u32 = 5_000;

/// Team organization-space record limit per seat (pooled).
pub const TEAM_RECORDS_PER_SEAT: u32 = 20_000;

/// Free requests per minute per account.
pub const FREE_RPM: u32 = 60;

/// Team requests per minute per member.
pub const TEAM_RPM_PER_MEMBER: u32 = 300;

/// Alipay caps a single renewal at this amount in CNY (decision L8-7).
pub const ALIPAY_RENEWAL_CAP_CNY: u32 = 1_600;

/// Team price per seat per month, in minor units (USD cents / CNY fen).
///
/// Annual billing is discounted: USD 9.00 vs 12.00, CNY 39.00 vs 49.00.
pub const fn team_price(currency: Currency, interval: Interval) -> u64 {
    let price = match (currency, interval) {
        (Currency::Usd, Interval::Month) => PRICES.usd.monthly_per_seat_month,
        (Currency::Usd, Interval::Year) => PRICES.usd.annual_per_seat_month,
        (Currency::Cny, Interval::Month) => PRICES.cny.monthly_per_seat_month,
        (Currency::Cny, Interval::Year) => PRICES.cny.annual_per_seat_month,
    };
    price as u64 * 100
}

/// Price for one seat for a whole interval (month or year), in minor units.
pub const fn team_term_price(currency: Currency, interval: Interval) -> u64 {
    team_price(currency, interval) * interval.months()
}

/// Total charge for `seats` on `currency` / `interval`, in minor units.
pub const fn team_total(currency: Currency, interval: Interval, seats: u32) -> u64 {
    team_term_price(currency, interval) * seats as u64
}

/// Alipay subscriptions are capped at ¥1,600 per charge (minor units).
pub const ALIPAY_SUBSCRIPTION_CAP_MINOR: u64 = ALIPAY_RENEWAL_CAP_CNY as u64 * 100;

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

/// Format a non-negative integer with thousands separators (`20000` →
/// `20,000`). Used for rendered limits; the grouping is locale-independent.
pub fn format_thousands(value: u32) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    grouped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_currency_tags() {
        assert_eq!(Currency::parse("USD"), Some(Currency::Usd));
        assert_eq!(Currency::parse("cny"), Some(Currency::Cny));
        assert_eq!(Currency::parse("eur"), None);
    }

    #[test]
    fn zh_locale_defaults_to_cny() {
        assert_eq!(Currency::default_for_locale("zh-CN"), Currency::Cny);
        assert_eq!(Currency::default_for_locale("en-US"), Currency::Usd);
    }

    #[test]
    fn prices_match_the_decision_log() {
        assert_eq!(PRICES.usd.annual_per_seat_month, 9);
        assert_eq!(PRICES.usd.monthly_per_seat_month, 12);
        assert_eq!(PRICES.cny.annual_per_seat_month, 39);
        assert_eq!(PRICES.cny.monthly_per_seat_month, 49);
        assert_eq!(
            PRICES.for_currency(Currency::Cny),
            TeamPrice {
                annual_per_seat_month: 39,
                monthly_per_seat_month: 49,
            }
        );
    }

    #[test]
    fn groups_thousands() {
        assert_eq!(format_thousands(0), "0");
        assert_eq!(format_thousands(60), "60");
        assert_eq!(format_thousands(5_000), "5,000");
        assert_eq!(format_thousands(20_000), "20,000");
        assert_eq!(format_thousands(1_600), "1,600");
    }

    #[test]
    fn team_prices_match_the_product_sheet_in_minor_units() {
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
