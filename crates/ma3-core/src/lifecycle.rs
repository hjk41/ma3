//! Record state machine and buffer-period calculation.
//!
//! Time is always supplied by the caller so this module stays pure.

use chrono::{DateTime, Duration, Utc};

use crate::model::{RecordStatus, SpaceKind};
use crate::policy::Denied;

/// New records in the Commons start pending; private spaces publish immediately.
pub fn initial_status(kind: SpaceKind) -> RecordStatus {
    match kind {
        SpaceKind::Commons => RecordStatus::Pending,
        SpaceKind::Personal | SpaceKind::Org => RecordStatus::Published,
    }
}

/// Buffer period before a Commons record becomes visible to everyone.
///
/// New, low-reputation accounts get three days; everyone else gets one day.
pub fn buffer_hours(reputation: u32, account_created: DateTime<Utc>, now: DateTime<Utc>) -> i64 {
    let age = now.signed_duration_since(account_created);
    if reputation < 1 && age < Duration::days(7) {
        72
    } else {
        24
    }
}

/// Compute the absolute time at which a pending record should publish.
pub fn publish_at(now: DateTime<Utc>, hours: i64) -> DateTime<Utc> {
    now + Duration::hours(hours)
}

/// Pending -> Published.
pub fn publish(status: RecordStatus) -> Result<RecordStatus, Denied> {
    match status {
        RecordStatus::Pending => Ok(RecordStatus::Published),
        RecordStatus::Published | RecordStatus::Hidden => Err(Denied::InvalidState),
    }
}

/// Pending -> Pending (editing resets the buffer; the caller recomputes `publish_at`).
pub fn edit(status: RecordStatus) -> Result<RecordStatus, Denied> {
    match status {
        RecordStatus::Pending => Ok(RecordStatus::Pending),
        RecordStatus::Published | RecordStatus::Hidden => Err(Denied::InvalidState),
    }
}

/// Published -> Hidden.
pub fn hide(status: RecordStatus) -> Result<RecordStatus, Denied> {
    match status {
        RecordStatus::Published => Ok(RecordStatus::Hidden),
        RecordStatus::Pending | RecordStatus::Hidden => Err(Denied::InvalidState),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(seconds, 0).expect("valid timestamp")
    }

    #[test]
    fn commons_starts_pending_others_publish() {
        assert_eq!(initial_status(SpaceKind::Commons), RecordStatus::Pending);
        assert_eq!(initial_status(SpaceKind::Personal), RecordStatus::Published);
        assert_eq!(initial_status(SpaceKind::Org), RecordStatus::Published);
    }

    #[test]
    fn buffer_hours_boundaries() {
        let created = at(0);
        let seven_days = Duration::days(7);
        assert_eq!(buffer_hours(0, created, created), 72);
        assert_eq!(
            buffer_hours(0, created, created + seven_days - Duration::seconds(1)),
            72
        );
        assert_eq!(buffer_hours(0, created, created + seven_days), 24);
        assert_eq!(buffer_hours(1, created, created), 24);
        assert_eq!(buffer_hours(0, created, created - Duration::days(1)), 72);
    }

    #[test]
    fn publish_at_adds_hours() {
        assert_eq!(publish_at(at(0), 24), at(24 * 3600));
        assert_eq!(publish_at(at(0), 72), at(72 * 3600));
    }

    #[test]
    fn transitions() {
        assert_eq!(publish(RecordStatus::Pending), Ok(RecordStatus::Published));
        assert_eq!(publish(RecordStatus::Published), Err(Denied::InvalidState));
        assert_eq!(edit(RecordStatus::Pending), Ok(RecordStatus::Pending));
        assert_eq!(edit(RecordStatus::Published), Err(Denied::InvalidState));
        assert_eq!(hide(RecordStatus::Published), Ok(RecordStatus::Hidden));
        assert_eq!(hide(RecordStatus::Hidden), Err(Denied::InvalidState));
        assert_eq!(hide(RecordStatus::Pending), Err(Denied::InvalidState));
    }
}
