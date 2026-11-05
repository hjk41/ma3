use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use hmac::{Hmac, Mac};
use ma3_app::adapters::{PaddleOptions, PaddleProvider};
use ma3_app::ports::{Currency, Interval, Org, PaymentProvider, Plan, Subscription};
use serde_json::{Value, json};
use sha2::Sha256;

async fn fake_server() -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/transactions",
            post(|| async { Json(json!({"data": {"id": "txn_http"}})) }),
        )
        .route(
            "/transactions/{id}",
            get(|Path(id): Path<String>| async move {
                Json(json!({
                    "data": {
                        "id": id,
                        "status": "completed",
                        "currency_code": "CNY",
                        "subscription_id": "sub_http",
                        "custom_data": {"org_id": "org_http", "kind": "prepaid_term", "order_id": "ord_http"},
                        "items": [{"quantity": 2, "price": {"id": "pri_a"}}, {"quantity": 1, "price": {"id": "pri_b"}}],
                        "details": {"totals": {"grand_total": "4900"}}
                    }
                }))
            }),
        )
        .route(
            "/subscriptions/{id}",
            get(|Path(id): Path<String>| async move {
                Json(json!({
                    "data": {
                        "id": id,
                        "status": "active",
                        "customer_id": "ctm_http",
                        "currency_code": "CNY",
                        "custom_data": {"org_id": "org_http"},
                        "current_billing_period": {"ends_at": "2027-01-01T00:00:00Z"},
                        "scheduled_change": {"action": "cancel"},
                        "items": [{"quantity": 5, "price": {"id": "pri_cny_month"}}]
                    }
                }))
            })
            .patch(|Path(id): Path<String>, Json(body): Json<Value>| async move {
                if body.pointer("/proration_billing_mode").and_then(Value::as_str)
                    != Some("prorated_immediately")
                    || body.pointer("/on_payment_failure").and_then(Value::as_str)
                        != Some("apply_change")
                {
                    return (StatusCode::BAD_REQUEST, "missing proration").into_response();
                }
                Json(json!({"data": {"id": id}})).into_response()
            }),
        )
        .route(
            "/customers/{id}/portal-sessions",
            post(|Path(_id): Path<String>| async {
                Json(json!({
                    "data": {"urls": {"general": {"overview": "https://portal.paddle.test/overview"}}}
                }))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), task)
}

fn provider(base_url: String) -> PaddleProvider {
    PaddleProvider::new(PaddleOptions {
        api_key: "pdl_test_key".to_owned(),
        webhook_secret: "whsec_test".to_owned(),
        client_token: "test_client_token".to_owned(),
        environment: "sandbox".to_owned(),
        base_url: Some(base_url),
        product_id: Some("pro_http".to_owned()),
        team_usd_month: Some("pri_usd_month".to_owned()),
        team_usd_year: Some("pri_usd_year".to_owned()),
        team_cny_month: Some("pri_cny_month".to_owned()),
        team_cny_year: Some("pri_cny_year".to_owned()),
        prepaid_cny_month: Some("pri_prepaid_month".to_owned()),
        prepaid_cny_year: Some("pri_prepaid_year".to_owned()),
    })
    .unwrap()
}

#[tokio::test]
async fn paddle_adapter_calls_the_expected_endpoints() {
    let (base, server) = fake_server().await;
    let provider = provider(base);
    let org = Org {
        id: "org_http".to_owned(),
        name: "HTTP Org".to_owned(),
    };

    let checkout = provider
        .create_subscription_checkout(&org, Plan::Team, Interval::Month, 2, Currency::Cny)
        .await
        .unwrap();
    assert_eq!(checkout.transaction_id, "txn_http");

    let remote = provider.fetch_subscription("sub_http").await.unwrap();
    assert_eq!(remote.status, "active");
    assert_eq!(remote.seats, 5);
    assert_eq!(remote.interval, Some(Interval::Month));
    assert_eq!(remote.currency, Some(Currency::Cny));
    assert!(remote.cancel_at_period_end);
    assert_eq!(remote.org_id.as_deref(), Some("org_http"));

    let txn = provider.fetch_transaction("txn_http").await.unwrap();
    assert_eq!(txn.status, "completed");
    assert_eq!(txn.amount_minor, 4_900);
    assert_eq!(txn.order_id.as_deref(), Some("ord_http"));
    assert_eq!(txn.quantity, Some(3));

    let sub = Subscription {
        org_id: "org_http".to_owned(),
        provider_subscription_id: Some("sub_http".to_owned()),
        provider_customer_id: Some("ctm_http".to_owned()),
        interval: Some(Interval::Month),
        currency: Some(Currency::Cny),
        seats: 5,
        status: "active".to_owned(),
        current_period_end: None,
        cancel_at_period_end: false,
    };
    provider.update_seats(&sub, 7).await.unwrap();
    let portal = provider.customer_portal_url(&sub).await.unwrap();
    assert_eq!(portal.as_str(), "https://portal.paddle.test/overview");

    server.abort();
}

fn sign(secret: &str, ts: i64, body: &[u8]) -> String {
    let mut signed = Vec::new();
    signed.extend_from_slice(ts.to_string().as_bytes());
    signed.push(b':');
    signed.extend_from_slice(body);
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(&signed);
    hex::encode(mac.finalize().into_bytes())
}

#[tokio::test]
async fn paddle_adapter_verifies_webhooks() {
    let (base, server) = fake_server().await;
    let provider = provider(base);
    let body =
        br#"{"event_id":"evt_http","event_type":"subscription.updated","data":{"id":"sub_http"}}"#;
    let ts = Utc::now().timestamp();

    let mut headers = HeaderMap::new();
    headers.insert(
        "Paddle-Signature",
        format!("ts={ts};h1={}", sign("whsec_test", ts, body))
            .parse()
            .unwrap(),
    );
    let event = provider.verify_webhook(&headers, body).unwrap();
    assert_eq!(event.id, "evt_http");
    assert_eq!(event.event_type, "subscription.updated");
    assert_eq!(
        event.payload.pointer("/data/id").and_then(Value::as_str),
        Some("sub_http")
    );

    let mut bad = HeaderMap::new();
    bad.insert(
        "Paddle-Signature",
        format!("ts={ts};h1={}", "0".repeat(64)).parse().unwrap(),
    );
    assert!(provider.verify_webhook(&bad, body).is_err());

    server.abort();
}
