//! In-memory `PaymentProvider` for integration tests (no network).

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use http::HeaderMap;
use serde_json::Value;
use url::Url;

use crate::ports::{
    CheckoutSession, Currency, Interval, Org, PaymentOrder, PaymentOrderKind, PaymentProvider,
    Plan, PortResult, RemoteSubscription, RemoteTransaction, Subscription, WebhookEvent,
};

/// A call recorded by the fake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeCall {
    CreateSubscription {
        org_id: String,
        interval: Interval,
        seats: u32,
        currency: Currency,
    },
    CreateOneTime {
        org_id: String,
        order_id: String,
        kind: PaymentOrderKind,
        amount_minor: u64,
    },
    UpdateSeats {
        subscription_id: String,
        seats: u32,
    },
    Portal {
        subscription_id: String,
    },
}

#[derive(Default)]
struct FakeState {
    next: u64,
    subscriptions: HashMap<String, RemoteSubscription>,
    transactions: HashMap<String, RemoteTransaction>,
    portals: HashMap<String, Url>,
    calls: Vec<FakeCall>,
}

/// Deterministic in-memory payment provider.
#[derive(Default)]
pub struct FakePaymentProvider {
    state: Mutex<FakeState>,
    sandbox: bool,
}

impl FakePaymentProvider {
    /// A fake that behaves like a live (production) provider.
    pub fn new() -> Self {
        Self::default()
    }

    /// A fake that reports the sandbox environment.
    pub fn sandbox() -> Self {
        Self {
            sandbox: true,
            ..Self::default()
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_subscription(&self, subscription: RemoteSubscription) {
        self.state()
            .subscriptions
            .insert(subscription.id.clone(), subscription);
    }

    pub fn set_transaction(&self, transaction: RemoteTransaction) {
        self.state()
            .transactions
            .insert(transaction.id.clone(), transaction);
    }

    pub fn set_portal_url(&self, customer_id: &str, url: Url) {
        self.state().portals.insert(customer_id.to_owned(), url);
    }

    pub fn calls(&self) -> Vec<FakeCall> {
        self.state().calls.clone()
    }

    pub fn update_seats_calls(&self) -> Vec<(String, u32)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                FakeCall::UpdateSeats {
                    subscription_id,
                    seats,
                } => Some((subscription_id, seats)),
                _ => None,
            })
            .collect()
    }

    pub fn checkout_count(&self) -> usize {
        self.calls()
            .iter()
            .filter(|call| {
                matches!(
                    call,
                    FakeCall::CreateSubscription { .. } | FakeCall::CreateOneTime { .. }
                )
            })
            .count()
    }

    fn next_id(&self, prefix: &str) -> String {
        let mut state = self.state();
        state.next += 1;
        format!("{prefix}_test_{}", state.next)
    }
}

#[async_trait]
impl PaymentProvider for FakePaymentProvider {
    fn client_token(&self) -> &str {
        "test_client_token"
    }

    fn environment(&self) -> &str {
        if self.sandbox {
            "sandbox"
        } else {
            "production"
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
        let _ = plan;
        let id = self.next_id("txn");
        self.state().calls.push(FakeCall::CreateSubscription {
            org_id: org.id.clone(),
            interval,
            seats,
            currency,
        });
        Ok(CheckoutSession {
            transaction_id: id,
            url: None,
        })
    }

    async fn create_one_time_checkout(
        &self,
        org: &Org,
        order: &PaymentOrder,
    ) -> PortResult<CheckoutSession> {
        let id = self.next_id("txn");
        self.state().calls.push(FakeCall::CreateOneTime {
            org_id: org.id.clone(),
            order_id: order.id.clone(),
            kind: order.kind,
            amount_minor: order.amount_minor,
        });
        Ok(CheckoutSession {
            transaction_id: id,
            url: None,
        })
    }

    async fn customer_portal_url(&self, sub: &Subscription) -> PortResult<Url> {
        let id = sub
            .provider_subscription_id
            .clone()
            .unwrap_or_else(|| "sub_unknown".to_owned());
        let customer = sub
            .provider_customer_id
            .clone()
            .unwrap_or_else(|| "ctm_test".to_owned());
        let mut state = self.state();
        state.calls.push(FakeCall::Portal {
            subscription_id: id,
        });
        state
            .portals
            .get(&customer)
            .cloned()
            .or_else(|| Url::parse("https://portal.paddle.test/overview").ok())
            .ok_or_else(|| anyhow::anyhow!("invalid fake portal URL"))
    }

    async fn update_seats(&self, sub: &Subscription, seats: u32) -> PortResult<()> {
        let id = sub
            .provider_subscription_id
            .clone()
            .unwrap_or_else(|| "sub_unknown".to_owned());
        self.state().calls.push(FakeCall::UpdateSeats {
            subscription_id: id,
            seats,
        });
        Ok(())
    }

    async fn fetch_subscription(
        &self,
        provider_subscription_id: &str,
    ) -> PortResult<RemoteSubscription> {
        self.state()
            .subscriptions
            .get(provider_subscription_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("fake subscription not found"))
    }

    async fn fetch_transaction(&self, provider_txn_id: &str) -> PortResult<RemoteTransaction> {
        self.state()
            .transactions
            .get(provider_txn_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("fake transaction not found"))
    }

    fn verify_webhook(&self, _headers: &HeaderMap, body: &[u8]) -> PortResult<WebhookEvent> {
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
