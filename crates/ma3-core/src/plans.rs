//! Public plan catalogue: prices, limits and trials (decisions L6-2, L6-14, L6-15).
//!
//! Amounts are integer major units (USD dollars, CNY yuan) per seat per month,
//! except where a constant name says otherwise. The web pricing page and the
//! Paddle integration (M3-C) both render from this module so the two can never
//! drift apart.

/// Billing currency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
}
