//! Plan, quota and organization-state derivation.

use chrono::{DateTime, Duration, Utc};

use crate::model::{BillingMode, OrgState, Plan, SubscriptionStatus};

/// Maximum number of records in a personal space.
pub const PERSONAL_RECORD_LIMIT: u64 = 5_000;
/// Records included per paid seat in an organization.
pub const ORG_RECORDS_PER_SEAT: u64 = 20_000;
/// Minimum number of seats on the Team plan.
pub const TEAM_MIN_SEATS: u32 = 2;
/// Requests per minute on the Free plan.
pub const RPM_FREE: u32 = 60;
/// Requests per minute on the Team plan.
pub const RPM_TEAM: u32 = 300;
/// Grace period after a prepaid term ends.
pub const PREPAID_GRACE_DAYS: i64 = 7;
/// Length of the organization trial.
pub const TRIAL_DAYS: i64 = 14;

/// The subset of a subscription projection needed to derive organization state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubscriptionView {
    pub plan: Plan,
    pub billing_mode: BillingMode,
    pub status: SubscriptionStatus,
    pub current_period_end: Option<DateTime<Utc>>,
}

/// Derive the effective organization state from the trial and subscription.
///
/// * No subscription: trialing until `trial_ends_at`, then read-only.
/// * `auto` / `manual`: active, past-due, or read-only per subscription status.
/// * `prepaid`: active inside the paid period, past-due during the grace period
///   after it, read-only afterwards.
pub fn org_state(
    trial_ends_at: Option<DateTime<Utc>>,
    sub: Option<&SubscriptionView>,
    now: DateTime<Utc>,
) -> OrgState {
    let Some(sub) = sub else {
        return match trial_ends_at {
            Some(end) if now < end => OrgState::Trialing,
            Some(_) | None => OrgState::ReadOnly,
        };
    };

    match sub.billing_mode {
        BillingMode::Auto | BillingMode::Manual => match sub.status {
            SubscriptionStatus::Active => OrgState::Active,
            SubscriptionStatus::PastDue => OrgState::PastDue,
            SubscriptionStatus::Canceled | SubscriptionStatus::Expired => OrgState::ReadOnly,
        },
        BillingMode::Prepaid => {
            let Some(period_end) = sub.current_period_end else {
                return OrgState::ReadOnly;
            };
            if now <= period_end {
                OrgState::Active
            } else if now <= period_end + Duration::days(PREPAID_GRACE_DAYS) {
                OrgState::PastDue
            } else {
                OrgState::ReadOnly
            }
        }
    }
}

/// Daily limit on the number of Commons records returned to an account.
pub fn commons_daily_read_limit(reputation: u32, account_age_days: u32) -> u32 {
    if reputation == 0 && account_age_days < 30 {
        200
    } else if reputation >= 10 {
        5_000
    } else {
        1_000
    }
}

/// Daily limit on Commons writes, if one applies.
pub fn commons_daily_write_limit(reputation: u32, account_age_days: u32) -> Option<u32> {
    if reputation == 0 && account_age_days < 7 {
        Some(20)
    } else {
        None
    }
}

/// Record capacity for an organization with `seats` paid seats.
pub fn org_record_limit(seats: u32) -> u64 {
    u64::from(seats) * ORG_RECORDS_PER_SEAT
}

/// Record capacity for a personal space.
pub fn personal_record_limit() -> u64 {
    PERSONAL_RECORD_LIMIT
}

/// Requests-per-minute limit for a plan.
pub fn rpm_limit(plan: Plan) -> u32 {
    match plan {
        Plan::Free => RPM_FREE,
        Plan::Team | Plan::Enterprise => RPM_TEAM,
    }
}

/// When an organization created at `created_at` stops trialing.
pub fn trial_ends_at(created_at: DateTime<Utc>) -> DateTime<Utc> {
    created_at + Duration::days(TRIAL_DAYS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(seconds, 0).expect("valid timestamp")
    }

    fn subscription(
        billing_mode: BillingMode,
        status: SubscriptionStatus,
        current_period_end: Option<DateTime<Utc>>,
    ) -> SubscriptionView {
        SubscriptionView {
            plan: Plan::Team,
            billing_mode,
            status,
            current_period_end,
        }
    }

    #[test]
    fn trial_boundaries() {
        let now = at(1_000);
        assert_eq!(org_state(Some(at(1_001)), None, now), OrgState::Trialing);
        assert_eq!(org_state(Some(at(1_000)), None, now), OrgState::ReadOnly);
        assert_eq!(org_state(Some(at(999)), None, now), OrgState::ReadOnly);
        assert_eq!(org_state(None, None, now), OrgState::ReadOnly);
    }

    #[test]
    fn auto_and_manual_statuses() {
        let now = at(0);
        for mode in [BillingMode::Auto, BillingMode::Manual] {
            assert_eq!(
                org_state(
                    None,
                    Some(&subscription(mode, SubscriptionStatus::Active, None)),
                    now
                ),
                OrgState::Active
            );
            assert_eq!(
                org_state(
                    None,
                    Some(&subscription(mode, SubscriptionStatus::PastDue, None)),
                    now
                ),
                OrgState::PastDue
            );
            assert_eq!(
                org_state(
                    None,
                    Some(&subscription(mode, SubscriptionStatus::Canceled, None)),
                    now
                ),
                OrgState::ReadOnly
            );
            assert_eq!(
                org_state(
                    None,
                    Some(&subscription(mode, SubscriptionStatus::Expired, None)),
                    now
                ),
                OrgState::ReadOnly
            );
        }
    }

    #[test]
    fn prepaid_period_and_grace_boundaries() {
        let period_end = at(1_000_000);
        let sub = subscription(
            BillingMode::Prepaid,
            SubscriptionStatus::Active,
            Some(period_end),
        );

        assert_eq!(org_state(None, Some(&sub), period_end), OrgState::Active);
        assert_eq!(
            org_state(None, Some(&sub), period_end + Duration::seconds(1)),
            OrgState::PastDue
        );
        assert_eq!(
            org_state(
                None,
                Some(&sub),
                period_end + Duration::days(PREPAID_GRACE_DAYS)
            ),
            OrgState::PastDue
        );
        assert_eq!(
            org_state(
                None,
                Some(&sub),
                period_end + Duration::days(PREPAID_GRACE_DAYS) + Duration::seconds(1)
            ),
            OrgState::ReadOnly
        );

        let no_end = subscription(BillingMode::Prepaid, SubscriptionStatus::Active, None);
        assert_eq!(org_state(None, Some(&no_end), at(0)), OrgState::ReadOnly);
    }

    #[test]
    fn commons_read_limit_boundaries() {
        assert_eq!(commons_daily_read_limit(0, 0), 200);
        assert_eq!(commons_daily_read_limit(0, 29), 200);
        assert_eq!(commons_daily_read_limit(0, 30), 1_000);
        assert_eq!(commons_daily_read_limit(1, 0), 1_000);
        assert_eq!(commons_daily_read_limit(9, 0), 1_000);
        assert_eq!(commons_daily_read_limit(10, 0), 5_000);
        assert_eq!(commons_daily_read_limit(10, 30), 5_000);
    }

    #[test]
    fn commons_write_limit_boundaries() {
        assert_eq!(commons_daily_write_limit(0, 0), Some(20));
        assert_eq!(commons_daily_write_limit(0, 6), Some(20));
        assert_eq!(commons_daily_write_limit(0, 7), None);
        assert_eq!(commons_daily_write_limit(1, 0), None);
    }

    #[test]
    fn record_limits_and_plan_limits() {
        assert_eq!(personal_record_limit(), 5_000);
        assert_eq!(org_record_limit(0), 0);
        assert_eq!(org_record_limit(2), 40_000);
        assert_eq!(org_record_limit(10), 200_000);
        assert_eq!(TEAM_MIN_SEATS, 2);
        assert_eq!(rpm_limit(Plan::Free), 60);
        assert_eq!(rpm_limit(Plan::Team), 300);
        assert_eq!(rpm_limit(Plan::Enterprise), 300);
    }

    #[test]
    fn trial_end_is_fourteen_days() {
        assert_eq!(trial_ends_at(at(0)), at(TRIAL_DAYS * 86_400));
    }
}
