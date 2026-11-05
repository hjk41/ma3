//! Resend transactional mail adapter (architecture §9.7).
//!
//! Only the HTTP shape lives here. `base_url` is injectable so tests can point
//! it at a local fake server.

use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;

use crate::ports::{Email, MailError, Mailer, PortResult};

/// Default Resend API endpoint.
pub const RESEND_API_URL: &str = "https://api.resend.com";

/// Resend `POST /emails` client.
pub struct ResendMailer {
    api_key: String,
    from: String,
    base_url: String,
    http: reqwest::Client,
}

impl ResendMailer {
    /// Build a client. `base_url` defaults to [`RESEND_API_URL`].
    pub fn new(
        api_key: impl Into<String>,
        from: impl Into<String>,
        base_url: Option<String>,
    ) -> anyhow::Result<Self> {
        let api_key = api_key.into();
        anyhow::ensure!(!api_key.is_empty(), "Resend API key is empty");
        let from = from.into();
        anyhow::ensure!(!from.is_empty(), "MA3_MAIL_FROM is empty");
        let base_url = base_url
            .unwrap_or_else(|| RESEND_API_URL.to_owned())
            .trim_end_matches('/')
            .to_owned();
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("ma3/2.0")
            .build()?;
        Ok(Self {
            api_key,
            from,
            base_url,
            http,
        })
    }

    fn url(&self) -> String {
        format!("{}/emails", self.base_url)
    }
}

#[async_trait]
impl Mailer for ResendMailer {
    async fn send(&self, msg: Email) -> PortResult<()> {
        let mut body = json!({
            "from": self.from,
            "to": msg.to,
            "subject": msg.subject,
            "text": msg.text,
        });
        if let Some(html) = msg.html {
            body["html"] = json!(html);
        }

        let response = self
            .http
            .post(self.url())
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|error| {
                anyhow::Error::new(MailError::Retryable(format!(
                    "Resend request failed: {error}"
                )))
            })?;

        let status = response.status();
        if status.is_success() {
            return Ok(());
        }

        let detail = response
            .text()
            .await
            .unwrap_or_else(|_| String::from("<unreadable body>"));
        if status.as_u16() == 429 || status.is_server_error() {
            Err(anyhow::Error::new(MailError::Retryable(format!(
                "Resend returned {status}: {detail}"
            ))))
        } else {
            Err(anyhow::Error::new(MailError::Permanent(format!(
                "Resend returned {status}: {detail}"
            ))))
        }
    }
}
