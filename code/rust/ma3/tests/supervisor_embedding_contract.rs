//! Independent acceptance checks owned by the supervising reviewer.
//! Expected text is copied from the executed benchmark, not the implementation.
use axum::{Json, Router, http::{StatusCode, header}, routing::post};
use ma3::{config::Config, embedding::{EmbeddingClient, parse_embeddings, query_text}};
use secrecy::SecretString;
use serde_json::{Value, json};
use std::time::Duration;

#[test]
fn query_matches_the_executed_production_benchmark() {
    assert_eq!(query_text("磁盘满了怎么排查？"),
        "Instruct: Given a technical troubleshooting question, retrieve passages that explain the relevant cause or solution.\nQuery: 磁盘满了怎么排查？");
}

#[test]
fn malformed_vectors_cannot_enter_the_index() {
    for vector in [json!([0.0, 0.0]), json!([1.0e300, 1.0])] {
        let response = json!({"data": [{"index": 0, "embedding": vector}]});
        assert!(parse_embeddings(&response, 1, 2).is_err(),
            "zero or non-finite f32 vectors must be rejected");
    }
}

#[test]
fn batch_mapping_requires_explicit_indices() {
    let response = json!({"data": [{"embedding": [1.0, 0.0]}]});
    assert!(parse_embeddings(&response, 1, 2).is_err(),
        "provider output without an index cannot be trusted for a batch mapping");
}

async fn client_for(router: Router) -> (EmbeddingClient, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap(); });
    let mut config = Config::from_env().unwrap();
    config.embedding_api_key = Some(SecretString::from("test-key-never-log-this".to_owned()));
    config.embedding_base_url = format!("http://{address}/").parse().unwrap();
    config.embedding_timeout = Duration::from_secs(1);
    config.embedding_max_retries = 0;
    config.disable_embeddings = false;
    (EmbeddingClient::new(&config).unwrap(), server)
}

#[tokio::test]
async fn upstream_error_bodies_do_not_disclose_credentials_or_private_text() {
    let router = Router::new().route("/embeddings", post(|| async {
        (StatusCode::BAD_REQUEST, Json(json!({"error": {
            "code": "invalid_request_error",
            "message": "test-key-never-log-this PRIVATE-DOCUMENT-CONTENT"
        }})))
    }));
    let (client, server) = client_for(router).await;
    let error = client.embed_query("PRIVATE-DOCUMENT-CONTENT").await.unwrap_err();
    server.abort();
    let message = format!("{error:#}");
    assert!(!message.contains("test-key-never-log-this"));
    assert!(!message.contains("PRIVATE-DOCUMENT-CONTENT"));
}

#[tokio::test]
async fn redirects_do_not_forward_documents_to_an_unapproved_path() {
    let router = Router::new()
        .route("/embeddings", post(|| async {
            (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, "/unapproved")])
        }))
        .route("/unapproved", post(|| async {
            let mut vector = vec![0.0; 1024];
            vector[0] = 1.0;
            Json::<Value>(json!({"model":"qwen3.7-text-embedding-flash", "data":[{"index":0,"embedding":vector}]}))
        }));
    let (client, server) = client_for(router).await;
    let result = client.embed_query("PRIVATE-DOCUMENT-CONTENT").await;
    server.abort();
    assert!(result.is_err(), "embedding requests must not follow redirects");
}

#[tokio::test]
async fn interactive_query_retries_have_a_small_overall_deadline() {
    let router=Router::new().route("/embeddings",post(||async {
        (StatusCode::TOO_MANY_REQUESTS,Json(json!({"error":{"code":"rate_limited"}})))
    }));
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address=listener.local_addr().unwrap();
    let server=tokio::spawn(async move {axum::serve(listener,router).await.unwrap();});
    let mut config=Config::from_env().unwrap();
    config.embedding_api_key=Some(SecretString::from("test-key-never-log-this".to_owned()));
    config.embedding_base_url=format!("http://{address}/").parse().unwrap();
    config.embedding_timeout=Duration::from_secs(15);
    config.embedding_max_retries=2;
    config.disable_embeddings=false;
    let client=EmbeddingClient::new(&config).unwrap();
    // One second of scheduling tolerance around the five-second interactive budget.
    let settled=tokio::time::timeout(Duration::from_secs(6),client.embed_query("interactive query")).await;
    server.abort();
    assert!(settled.is_ok(),"interactive retries must have a bounded overall budget so lexical fallback can respond");
    assert!(settled.unwrap().is_err());
}
