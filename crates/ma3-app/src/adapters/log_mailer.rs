//! Development/self-host mailer: logs only the subject and recipients.
//!
//! Bodies may contain single-use links, tokens or account details, so they are
//! deliberately never written to the log.

use async_trait::async_trait;

use crate::ports::{Email, Mailer, PortResult};

/// A [`Mailer`] that discards messages and logs metadata only.
#[derive(Debug, Clone, Copy, Default)]
pub struct LogMailer;

impl LogMailer {
    /// Create the logger mailer.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Mailer for LogMailer {
    async fn send(&self, msg: Email) -> PortResult<()> {
        let recipients = msg.to.join(",");
        tracing::info!(to = %recipients, subject = %msg.subject, "mail (log provider)");
        Ok(())
    }

    fn is_configured(&self) -> bool {
        false
    }
}
