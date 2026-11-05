use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use ma3_app::context::{AppConfig, AppCtx};
use sqlx::PgPool;
use tower::ServiceExt;

const MERCHANT_OF_RECORD: &str = "Our order process is conducted by our online reseller Paddle.com. \
Paddle.com is the Merchant of Record for all our orders. Paddle provides all customer service \
inquiries and handles returns.";

async fn send(app: &axum::Router, uri: &str) -> axum::response::Response {
    app.clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn text(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn body(app: &axum::Router, uri: &str) -> String {
    let response = send(app, uri).await;
    assert_eq!(response.status(), StatusCode::OK, "{uri}");
    text(response).await
}

#[sqlx::test(migrations = false)]
async fn anonymous_pages_render_in_both_locales(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3_web::router(AppCtx::new(pool));

    for uri in ["/pricing", "/terms", "/privacy", "/refund"] {
        assert_eq!(send(&app, uri).await.status(), StatusCode::OK, "{uri}");
        let zh = format!("{uri}?lang=zh-CN");
        assert_eq!(send(&app, &zh).await.status(), StatusCode::OK, "{zh}");
    }

    let en = body(&app, "/pricing?lang=en-US").await;
    assert!(en.contains("Pricing"));
    assert!(en.contains("Free"));
    assert!(en.contains("Team"));
    assert!(!en.contains("Enterprise"));
    assert!(en.contains("manual Team billing") || en.contains("Team billing manually"));
    let zh = body(&app, "/pricing?lang=zh-CN").await;
    assert!(zh.contains("价格"));
    assert!(zh.contains("免费版"));
    assert!(zh.contains("团队版"));
    assert!(!zh.contains("企业版"));
    assert!(zh.contains("人工开通"));

    let en = body(&app, "/terms?lang=en-US").await;
    assert!(en.contains("Terms of Service"));
    assert!(en.contains("Draft — pending legal review"));
    let zh = body(&app, "/terms?lang=zh-CN").await;
    assert!(zh.contains("服务条款"));
    assert!(zh.contains("草案 — 待法务审核"));

    let en = body(&app, "/privacy?lang=en-US").await;
    assert!(en.contains("Privacy Policy"));
    assert!(en.contains("Authing"));
    let zh = body(&app, "/privacy?lang=zh-CN").await;
    assert!(zh.contains("隐私政策"));

    let en = body(&app, "/refund?lang=en-US").await;
    assert!(en.contains("Refund Policy"));
    let zh = body(&app, "/refund?lang=zh-CN").await;
    assert!(zh.contains("退款政策"));
}

#[sqlx::test(migrations = false)]
async fn pricing_shows_team_prices_and_merchant_notice(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3_web::router(AppCtx::new(pool));

    let html = body(&app, "/pricing?lang=en-US").await;
    for price in ["$9", "$12", "¥39", "¥49"] {
        assert!(html.contains(price), "missing Team price {price}");
    }
    for phrase in [
        "Paddle",
        "Cards, Apple Pay and Google Pay",
        "Alipay",
        "WeChat Pay",
        "What counts as a seat?",
        "What happens when the trial ends?",
        "How do refunds work?",
    ] {
        assert!(html.contains(phrase), "pricing missing {phrase:?}");
    }
    assert!(
        html.contains(MERCHANT_OF_RECORD),
        "Merchant of Record notice is missing"
    );

    let html = body(&app, "/pricing?lang=zh-CN").await;
    assert!(html.contains("Paddle.com 是我们所有订单的记录商户"));
    assert!(html.contains("¥1,600"));
    assert!(!html.contains("¥20,000"));
    assert!(html.contains("5,000"));
}

#[sqlx::test(migrations = false)]
async fn currency_toggle_is_server_side(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3_web::router(AppCtx::new(pool));

    let en_default = body(&app, "/pricing?lang=en-US").await;
    assert!(en_default.contains("data-currency=\"usd\""));
    let zh_default = body(&app, "/pricing?lang=zh-CN").await;
    assert!(zh_default.contains("data-currency=\"cny\""));

    let usd = body(&app, "/pricing?lang=zh-CN&currency=usd").await;
    assert!(usd.contains("data-currency=\"usd\""));
    let cny = body(&app, "/pricing?lang=en-US&currency=cny").await;
    assert!(cny.contains("data-currency=\"cny\""));

    assert!(cny.contains("currency=cny"));
    assert!(cny.contains("currency=usd"));

    // Only Free and Team are offered publicly (L6-23).
    for html in [&en_default, &zh_default, &usd, &cny] {
        assert!(!html.contains("$25") && !html.contains("¥20,000"));
    }
}

#[sqlx::test(migrations = false)]
async fn draft_banner_follows_config(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();

    let draft_app = ma3_web::router(AppCtx::new(pool.clone()));
    for uri in ["/terms", "/privacy", "/refund"] {
        let html = body(&draft_app, &format!("{uri}?lang=en-US")).await;
        assert!(html.contains("Draft — pending legal review"), "{uri}");
    }

    let mut config = AppConfig::for_tests();
    config.legal_draft = false;
    let final_app = ma3_web::router(AppCtx::new(pool).with_config(config));
    for uri in ["/terms", "/privacy", "/refund"] {
        let html = body(&final_app, &format!("{uri}?lang=en-US")).await;
        assert!(
            !html.contains("Draft — pending legal review"),
            "{uri} should not show the draft banner"
        );
    }
}

#[sqlx::test(migrations = false)]
async fn operator_contact_and_effective_date_render(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut config = AppConfig::for_tests();
    config.legal_operator_name = "Acme Ops".to_owned();
    config.contact_email = "legal@acme.test".to_owned();
    config.legal_effective_date = "2027-01-02".to_owned();
    config.legal_draft = false;
    let app = ma3_web::router(AppCtx::new(pool).with_config(config));

    for uri in ["/terms", "/privacy", "/refund"] {
        for lang in ["en-US", "zh-CN"] {
            let html = body(&app, &format!("{uri}?lang={lang}")).await;
            assert!(html.contains("Acme Ops"), "{uri} {lang} operator");
            assert!(html.contains("legal@acme.test"), "{uri} {lang} contact");
            assert!(html.contains("2027-01-02"), "{uri} {lang} date");
        }
    }

    let html = body(&app, "/pricing?lang=en-US").await;
    assert!(html.contains("legal@acme.test"));
    assert!(html.contains("Acme Ops"));

    let landing = body(&app, "/?lang=en-US").await;
    assert!(landing.contains("legal@acme.test"));
}

#[sqlx::test(migrations = false)]
async fn footer_links_are_on_every_page(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3_web::router(AppCtx::new(pool));

    let html = body(&app, "/?lang=en-US").await;
    for href in ["/pricing", "/terms", "/privacy", "/refund"] {
        assert!(html.contains(&format!("href=\"{href}\"")), "missing {href}");
    }
    assert!(html.contains("mailto:support@ma3.io"));

    let zh = body(&app, "/?lang=zh-CN").await;
    for label in ["价格", "服务条款", "隐私政策", "退款政策"] {
        assert!(zh.contains(label), "missing footer label {label}");
    }
}
