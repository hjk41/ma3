//! Paddle Billing adapter (architecture §9.3, decision L8-7).
//!
//! The adapter owns the HTTP shape only; business rules (seat minimums, order
//! bookkeeping, retries) live in `crate::billing`. `base_url` is injectable so
//! tests can point it at a local fake server.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use http::HeaderMap;
use serde_json::{Value, json};
use sha2::Sha256;
use url::Url;

use crate::ports::{
    CheckoutSession, Currency, Interval, Org, PaymentOrder, PaymentOrderKind, PaymentProvider,
    Plan, PortResult, RemoteSubscription, RemoteTransaction, Subscription, WebhookEvent,
};

/// Maximum allowed clock skew for webhook signatures.
pub const WEBHOOK_TOLERANCE_SECS: i64 = 300;

/// Paddle credentials, price ids and endpoint overrides.
#[derive(Debug, Clone)]
pub struct PaddleOptions {
    pub api_key: String,
    pub webhook_secret: String,
    pub client_token: String,
    /// `sandbox` or `live`.
    pub environment: String,
    /// Override for tests; defaults to the sandbox/live API host.
    pub base_url: Option<String>,
    pub product_id: Option<String>,
    pub team_usd_month: Option<String>,
    pub team_usd_year: Option<String>,
    pub team_cny_month: Option<String>,
    pub team_cny_year: Option<String>,
    pub prepaid_cny_month: Option<String>,
    pub prepaid_cny_year: Option<String>,
}

impl PaddleOptions {
    fn api_base(&self) -> &str {
        self.base_url
            .as_deref()
            .unwrap_or(match self.environment.as_str() {
                "live" | "production" => "https://api.paddle.com",
                _ => "https://sandbox-api.paddle.com",
            })
    }

    fn price(&self, currency: Currency, interval: Interval) -> Option<&str> {
        match (currency, interval) {
            (Currency::Usd, Interval::Month) => self.team_usd_month.as_deref(),
            (Currency::Usd, Interval::Year) => self.team_usd_year.as_deref(),
            (Currency::Cny, Interval::Month) => self.team_cny_month.as_deref(),
            (Currency::Cny, Interval::Year) => self.team_cny_year.as_deref(),
        }
    }

    fn prepaid_price(&self, interval: Interval) -> Option<&str> {
        match interval {
            Interval::Month => self.prepaid_cny_month.as_deref(),
            Interval::Year => self.prepaid_cny_year.as_deref(),
        }
    }

    fn interval_for_price(&self, price_id: &str) -> Option<Interval> {
        let year = [
            self.team_usd_year.as_deref(),
            self.team_cny_year.as_deref(),
            self.prepaid_cny_year.as_deref(),
        ];
        let month = [
            self.team_usd_month.as_deref(),
            self.team_cny_month.as_deref(),
            self.prepaid_cny_month.as_deref(),
        ];
        if year.iter().flatten().any(|id| *id == price_id) {
            return Some(Interval::Year);
        }
        if month.iter().flatten().any(|id| *id == price_id) {
            return Some(Interval::Month);
        }
        None
    }
}

/// Paddle Billing API client.
pub struct PaddleProvider {
    options: PaddleOptions,
    http: reqwest::Client,
}

impl PaddleProvider {
    pub fn new(options: PaddleOptions) -> anyhow::Result<Self> {
        anyhow::ensure!(!options.api_key.is_empty(), "Paddle API key is empty");
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("ma3/2.0")
            .build()?;
        Ok(Self { options, http })
    }

    fn url(&self, path: &str) -> PortResult<Url> {
        let base = self.options.api_base().trim_end_matches('/');
        Ok(Url::parse(&format!("{base}{path}"))?)
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> PortResult<Value> {
        let mut request = self
            .http
            .request(method, self.url(path)?)
            .bearer_auth(&self.options.api_key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await?;
        let status = response.status();
        let value: Value = response.json().await.unwrap_or_else(|_| json!({}));
        if !status.is_success() {
            let detail = value
                .pointer("/error/detail")
                .and_then(Value::as_str)
                .unwrap_or("Paddle API request failed");
            anyhow::bail!("Paddle API HTTP {}: {detail}", status.as_u16());
        }
        Ok(value)
    }

    async fn transaction(&self, body: Value) -> PortResult<CheckoutSession> {
        let response = self
            .request(reqwest::Method::POST, "/transactions", Some(body))
            .await?;
        let id = response
            .pointer("/data/id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Paddle transaction response has no data.id"))?;
        Ok(CheckoutSession {
            transaction_id: id.to_owned(),
            url: None,
        })
    }
}

#[async_trait]
impl PaymentProvider for PaddleProvider {
    fn client_token(&self) -> &str {
        &self.options.client_token
    }

    fn environment(&self) -> &str {
        match self.options.environment.as_str() {
            "live" | "production" => "production",
            _ => "sandbox",
        }
    }

    async fn create_subscription_checkout(
        &self,
        org: &Org,
        plan: Plan,
        interval: Interval,
        seats: u32,
        currency: Currency,
    ) -> PortResult<CheckoutSession> {
        if plan != Plan::Team {
            anyhow::bail!("only the Team plan is sold through Paddle");
        }
        let price_id = self.options.price(currency, interval).ok_or_else(|| {
            anyhow::anyhow!("Paddle price id is not configured for {currency:?}/{interval:?}")
        })?;
        self.transaction(json!({
            "items": [{"price_id": price_id, "quantity": seats}],
            "custom_data": {
                "org_id": org.id,
                "kind": "subscription",
                "plan": "team",
                "interval": interval.as_str(),
                "currency": currency.code(),
            },
            "collection_mode": "automatic",
        }))
        .await
    }

    async fn create_one_time_checkout(
        &self,
        org: &Org,
        order: &PaymentOrder,
    ) -> PortResult<CheckoutSession> {
        let custom_data = json!({
            "org_id": org.id,
            "kind": order.kind.as_str(),
            "order_id": order.id,
        });
        let body = match order.kind {
            PaymentOrderKind::PrepaidTerm => {
                let interval = order.interval.unwrap_or(Interval::Month);
                let price_id = order
                    .provider_price_id
                    .as_deref()
                    .or_else(|| self.options.prepaid_price(interval))
                    .ok_or_else(|| anyhow::anyhow!("Paddle prepaid price id is not configured"))?;
                json!({
                    "items": [{"price_id": price_id, "quantity": order.seats}],
                    "custom_data": custom_data,
                    "collection_mode": "automatic",
                })
            }
            PaymentOrderKind::SeatTopup => {
                let product_id = self.options.product_id.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("MA3_PADDLE_PRODUCT_ID is required for seat top-ups")
                })?;
                let description = order
                    .description
                    .clone()
                    .unwrap_or_else(|| "Additional team seats".to_owned());
                json!({
                    "items": [{
                        "quantity": 1,
                        "price": {
                            "description": description,
                            "unit_price": {
                                "amount": order.amount_minor.to_string(),
                                "currency_code": order.currency.code(),
                            },
                            "product_id": product_id,
                        }
                    }],
                    "custom_data": custom_data,
                    "collection_mode": "automatic",
                })
            }
        };
        self.transaction(body).await
    }

    async fn customer_portal_url(&self, sub: &Subscription) -> PortResult<Url> {
        let customer_id = sub
            .provider_customer_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("subscription has no Paddle customer id"))?;
        let subscription_id = sub
            .provider_subscription_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("subscription has no Paddle subscription id"))?;
        let response = self
            .request(
                reqwest::Method::POST,
                &format!("/customers/{customer_id}/portal-sessions"),
                Some(json!({"subscription_ids": [subscription_id]})),
            )
            .await?;
        let url = response
            .pointer("/data/urls/general/overview")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Paddle portal response has no overview URL"))?;
        Ok(Url::parse(url)?)
    }

    async fn update_seats(&self, sub: &Subscription, seats: u32) -> PortResult<()> {
        let subscription_id = sub
            .provider_subscription_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("subscription has no Paddle subscription id"))?;
        let interval = sub
            .interval
            .ok_or_else(|| anyhow::anyhow!("subscription has no billing interval"))?;
        let currency = sub
            .currency
            .ok_or_else(|| anyhow::anyhow!("subscription has no currency"))?;
        let price_id = self
            .options
            .price(currency, interval)
            .ok_or_else(|| anyhow::anyhow!("Paddle price id is not configured"))?;
        self.request(
            reqwest::Method::PATCH,
            &format!("/subscriptions/{subscription_id}"),
            Some(json!({
                "items": [{"price_id": price_id, "quantity": seats}],
                "proration_billing_mode": "prorated_immediately",
                // A declined proration charge must not block the seat change:
                // the subscription goes past_due and dunning takes over (L6-8).
                "on_payment_failure": "apply_change",
            })),
        )
        .await?;
        Ok(())
    }

    async fn fetch_subscription(
        &self,
        provider_subscription_id: &str,
    ) -> PortResult<RemoteSubscription> {
        let response = self
            .request(
                reqwest::Method::GET,
                &format!("/subscriptions/{provider_subscription_id}"),
                None,
            )
            .await?;
        parse_subscription(&response, &self.options)
    }

    async fn fetch_transaction(&self, provider_txn_id: &str) -> PortResult<RemoteTransaction> {
        let response = self
            .request(
                reqwest::Method::GET,
                &format!("/transactions/{provider_txn_id}"),
                None,
            )
            .await?;
        parse_transaction(&response)
    }

    fn verify_webhook(&self, headers: &HeaderMap, body: &[u8]) -> PortResult<WebhookEvent> {
        anyhow::ensure!(
            !self.options.webhook_secret.is_empty(),
            "Paddle webhook secret is not configured"
        );
        let signature = headers
            .get("Paddle-Signature")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| anyhow::anyhow!("missing Paddle-Signature header"))?;
        verify_signature(
            &self.options.webhook_secret,
            signature,
            body,
            Utc::now().timestamp(),
        )?;

        let payload: Value = serde_json::from_slice(body)?;
        let id = payload
            .get("event_id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("webhook has no event_id"))?;
        let event_type = payload
            .get("event_type")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("webhook has no event_type"))?;
        Ok(WebhookEvent {
            id: id.to_owned(),
            event_type: event_type.to_owned(),
            payload,
        })
    }
}

fn parse_subscription(response: &Value, options: &PaddleOptions) -> PortResult<RemoteSubscription> {
    let data = response
        .get("data")
        .ok_or_else(|| anyhow::anyhow!("Paddle subscription response has no data"))?;
    let id = data
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Paddle subscription has no id"))?;
    let status = data
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Paddle subscription has no status"))?;
    let items = data.get("items").and_then(Value::as_array);
    let first = items.and_then(|items| items.first());
    let seats = first
        .and_then(|item| item.get("quantity"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let price_id = first
        .and_then(|item| item.pointer("/price/id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let interval = price_id
        .as_deref()
        .and_then(|id| options.interval_for_price(id))
        .or_else(|| {
            data.pointer("/custom_data/interval")
                .and_then(Value::as_str)
                .and_then(Interval::parse)
        });
    let currency = data
        .get("currency_code")
        .and_then(Value::as_str)
        .and_then(Currency::parse)
        .or_else(|| {
            first
                .and_then(|item| item.pointer("/price/currency_code"))
                .and_then(Value::as_str)
                .and_then(Currency::parse)
        });
    let current_period_end = data
        .pointer("/current_billing_period/ends_at")
        .and_then(Value::as_str)
        .and_then(parse_time);
    let cancel_at_period_end = data
        .pointer("/scheduled_change/action")
        .and_then(Value::as_str)
        .is_some_and(|action| action == "cancel");
    let org_id = data
        .pointer("/custom_data/org_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Ok(RemoteSubscription {
        id: id.to_owned(),
        status: status.to_owned(),
        seats,
        current_period_end,
        cancel_at_period_end,
        customer_id: data
            .get("customer_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        currency,
        interval,
        price_id,
        org_id,
    })
}

fn parse_transaction(response: &Value) -> PortResult<RemoteTransaction> {
    let data = response
        .get("data")
        .ok_or_else(|| anyhow::anyhow!("Paddle transaction response has no data"))?;
    let id = data
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Paddle transaction has no id"))?;
    let status = data
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Paddle transaction has no status"))?;
    let amount_minor = data
        .pointer("/details/totals/grand_total")
        .and_then(value_as_i64)
        .unwrap_or(0);
    let currency = data
        .get("currency_code")
        .and_then(Value::as_str)
        .and_then(Currency::parse);
    Ok(RemoteTransaction {
        id: id.to_owned(),
        status: status.to_owned(),
        amount_minor,
        currency,
        subscription_id: data
            .get("subscription_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        customer_id: data
            .get("customer_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        org_id: data
            .pointer("/custom_data/org_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        kind: data
            .pointer("/custom_data/kind")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        order_id: data
            .pointer("/custom_data/order_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        origin: data
            .get("origin")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        quantity: data.get("items").and_then(Value::as_array).map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("quantity").and_then(Value::as_u64))
                .map(|q| u32::try_from(q).unwrap_or(u32::MAX))
                .fold(0u32, u32::saturating_add)
        }),
    })
}

fn value_as_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|raw| raw.parse().ok()))
}

fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|value| value.with_timezone(&Utc))
}

/// Verify a `Paddle-Signature` header against the raw body.
///
/// `now_ts` is injectable for tests. Accepts any matching `h1` (secret
/// rotation) and compares in constant time.
pub fn verify_signature(
    secret: &str,
    header: &str,
    body: &[u8],
    now_ts: i64,
) -> anyhow::Result<()> {
    let mut ts: Option<i64> = None;
    let mut candidates: Vec<String> = Vec::new();
    for part in header.split(';') {
        let part = part.trim();
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        match key.trim() {
            "ts" => ts = value.trim().parse::<i64>().ok(),
            "h1" => candidates.push(value.trim().to_ascii_lowercase()),
            _ => {}
        }
    }
    let ts = ts.ok_or_else(|| anyhow::anyhow!("Paddle-Signature has no timestamp"))?;
    if (now_ts - ts).abs() > WEBHOOK_TOLERANCE_SECS {
        anyhow::bail!("Paddle webhook timestamp is outside the allowed window");
    }
    if candidates.is_empty() {
        anyhow::bail!("Paddle-Signature has no h1 digest");
    }

    let mut signed = Vec::with_capacity(20 + body.len());
    signed.extend_from_slice(ts.to_string().as_bytes());
    signed.push(b':');
    signed.extend_from_slice(body);

    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())?;
    mac.update(&signed);
    let expected = hex::encode(mac.finalize().into_bytes());
    if candidates
        .iter()
        .any(|candidate| constant_time_eq(candidate.as_bytes(), expected.as_bytes()))
    {
        Ok(())
    } else {
        anyhow::bail!("Paddle webhook signature does not match")
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use hmac::Mac;

    fn sign(secret: &str, ts: i64, body: &[u8]) -> String {
        let mut signed = Vec::new();
        signed.extend_from_slice(ts.to_string().as_bytes());
        signed.push(b':');
        signed.extend_from_slice(body);
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(&signed);
        hex::encode(mac.finalize().into_bytes())
    }

    #[test]
    fn accepts_a_valid_signature() {
        let body = br#"{"event_id":"evt_1","event_type":"subscription.updated","data":{}}"#;
        let ts = 1_700_000_000;
        let header = format!("ts={ts};h1={}", sign("secret", ts, body));
        assert!(verify_signature("secret", &header, body, ts).is_ok());
    }

    #[test]
    fn rejects_a_bad_signature() {
        let body = b"{}";
        let header = "ts=100;h1=deadbeef";
        assert!(verify_signature("secret", header, body, 100).is_err());
    }

    #[test]
    fn rejects_an_expired_timestamp() {
        let body = b"{}";
        let ts = 1_700_000_000;
        let header = format!("ts={ts};h1={}", sign("secret", ts, body));
        assert!(verify_signature("secret", &header, body, ts + 301).is_err());
    }

    #[test]
    fn accepts_any_h1_during_rotation() {
        let body = b"{}";
        let ts = 1_700_000_000;
        let header = format!(
            "ts={ts};h1={};h1={}",
            "0".repeat(64),
            sign("secret", ts, body)
        );
        assert!(verify_signature("secret", &header, body, ts).is_ok());
    }
}
