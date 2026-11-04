//! DashScope OpenAI-compatible embedding adapter and a deterministic fake.
//!
//! The request shape, query instruction prefix, batching, response ordering and
//! L2 normalization mirror the v1 client (`code/rust/ma3/src/embedding.rs`).

use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::ports::{Embedder, PortResult};

/// Model used by the SaaS deployment.
pub const DEFAULT_MODEL: &str = "qwen3.7-text-embedding-flash";
/// Vector dimensions of the model.
pub const DIMENSIONS: usize = 1024;
/// Query-side instruction prefix measured for the Flash model.
pub const QUERY_INSTRUCTION: &str = "Instruct: Given a technical troubleshooting question, retrieve passages that explain the relevant cause or solution.";
/// Maximum inputs per embeddings request.
pub const MAX_BATCH: usize = 10;
/// Default retry count for 429/5xx responses.
pub const DEFAULT_RETRIES: u32 = 3;

/// DashScope (OpenAI-compatible) embeddings client.
pub struct DashScopeEmbedder {
    http: reqwest::Client,
    endpoint: Url,
    api_key: String,
    model: String,
    dimensions: usize,
    retries: u32,
}

impl DashScopeEmbedder {
    /// Build a client from the provider base URL (e.g. `https://dashscope.../compatible-mode/v1/`).
    pub fn new(
        base_url: &str,
        api_key: impl Into<String>,
        model: impl Into<String>,
        dimensions: usize,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(dimensions > 0, "embedding dimensions must be positive");
        let mut base = Url::parse(base_url)?;
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let endpoint = base.join("embeddings")?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("ma3/2.0")
            .build()?;
        Ok(Self {
            http,
            endpoint,
            api_key: api_key.into(),
            model: model.into(),
            dimensions,
            retries: DEFAULT_RETRIES,
        })
    }

    /// Override the retry count (tests).
    pub fn with_retries(mut self, retries: u32) -> Self {
        self.retries = retries;
        self
    }

    async fn embed_batch(&self, inputs: &[String]) -> PortResult<Vec<Vec<f32>>> {
        let body = json!({
            "model": self.model,
            "input": inputs,
            "dimensions": self.dimensions,
            "encoding_format": "float",
        });

        let mut attempt = 0u32;
        loop {
            let response = self
                .http
                .post(self.endpoint.clone())
                .bearer_auth(&self.api_key)
                .json(&body)
                .send()
                .await;

            match response {
                Ok(response) => {
                    let status = response.status();
                    if status.is_success() {
                        let value: Value = response.json().await?;
                        return parse_response(&value, inputs.len(), self.dimensions);
                    }
                    if retryable(status) && attempt < self.retries {
                        attempt += 1;
                        backoff(attempt).await;
                        continue;
                    }
                    anyhow::bail!("embedding API returned HTTP {}", status.as_u16());
                }
                Err(error) => {
                    if attempt < self.retries && (error.is_timeout() || error.is_connect()) {
                        attempt += 1;
                        backoff(attempt).await;
                        continue;
                    }
                    return Err(error.into());
                }
            }
        }
    }
}

fn retryable(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

async fn backoff(attempt: u32) {
    let millis = 100u64.saturating_mul(1u64 << attempt.min(4));
    tokio::time::sleep(Duration::from_millis(millis.min(2_000))).await;
}

fn parse_response(value: &Value, expected: usize, dimensions: usize) -> PortResult<Vec<Vec<f32>>> {
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("embedding response has no data array"))?;
    anyhow::ensure!(
        data.len() == expected,
        "embedding response returned {} vectors for {expected} inputs",
        data.len()
    );

    let mut ordered: Vec<Option<Vec<f32>>> = vec![None; expected];
    for item in data {
        let index = item
            .get("index")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow::anyhow!("embedding item has no index"))?
            as usize;
        anyhow::ensure!(index < expected, "embedding index out of range");
        let raw = item
            .get("embedding")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow::anyhow!("embedding item has no embedding array"))?;
        anyhow::ensure!(
            raw.len() == dimensions,
            "embedding dimension {} does not match {dimensions}",
            raw.len()
        );
        let mut vector = Vec::with_capacity(dimensions);
        for value in raw {
            let number = value
                .as_f64()
                .ok_or_else(|| anyhow::anyhow!("embedding value is not numeric"))?;
            anyhow::ensure!(number.is_finite(), "embedding contains a non-finite value");
            vector.push(number as f32);
        }
        anyhow::ensure!(ordered[index].is_none(), "duplicate embedding index");
        ordered[index] = Some(normalize_checked(vector)?);
    }

    ordered
        .into_iter()
        .map(|item| item.ok_or_else(|| anyhow::anyhow!("embedding response missing an index")))
        .collect()
}

/// L2 normalize, rejecting empty/zero/non-finite vectors.
pub fn normalize_checked(mut vector: Vec<f32>) -> PortResult<Vec<f32>> {
    anyhow::ensure!(!vector.is_empty(), "embedding vector is empty");
    anyhow::ensure!(
        vector.iter().all(|value| value.is_finite()),
        "embedding contains a non-finite value"
    );
    let norm = vector
        .iter()
        .map(|value| f64::from(*value) * f64::from(*value))
        .sum::<f64>()
        .sqrt();
    anyhow::ensure!(
        norm.is_finite() && norm > 0.0,
        "embedding vector has zero norm"
    );
    for value in &mut vector {
        *value = (f64::from(*value) / norm) as f32;
    }
    Ok(vector)
}

#[async_trait]
impl Embedder for DashScopeEmbedder {
    fn model(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    async fn embed_query(&self, query: &str) -> PortResult<Vec<f32>> {
        let text = format!("{QUERY_INSTRUCTION}\nQuery: {query}");
        let mut vectors = self.embed_documents(&[text]).await?;
        anyhow::ensure!(vectors.len() == 1, "embedding response count mismatch");
        Ok(vectors.remove(0))
    }

    async fn embed_documents(&self, documents: &[String]) -> PortResult<Vec<Vec<f32>>> {
        anyhow::ensure!(!documents.is_empty(), "no embedding inputs supplied");
        let mut out = Vec::with_capacity(documents.len());
        for chunk in documents.chunks(MAX_BATCH) {
            match self.embed_batch(chunk).await {
                Ok(vectors) => out.extend(vectors),
                Err(error) => {
                    crate::metrics::embedding_error();
                    return Err(error);
                }
            }
        }
        Ok(out)
    }
}

/// Deterministic embedder for tests.
///
/// Tokens are hashed into dimensions with a sign; the resulting sparse vector is
/// L2-normalized. Identical token sets therefore produce identical vectors and
/// overlapping text produces a positive cosine.
#[derive(Debug, Clone)]
pub struct FakeEmbedder {
    dimensions: usize,
}

impl Default for FakeEmbedder {
    fn default() -> Self {
        Self {
            dimensions: DIMENSIONS,
        }
    }
}

impl FakeEmbedder {
    /// Create a fake embedder with the default dimensions.
    pub fn new() -> Self {
        Self::default()
    }

    /// Vector for `text`, useful in tests that need to construct neighbours.
    pub fn vector_for(&self, text: &str) -> Vec<f32> {
        fake_vector(text, self.dimensions)
    }
}

#[async_trait]
impl Embedder for FakeEmbedder {
    fn model(&self) -> &str {
        "fake-embedding"
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    async fn embed_query(&self, query: &str) -> PortResult<Vec<f32>> {
        Ok(fake_vector(query, self.dimensions))
    }

    async fn embed_documents(&self, documents: &[String]) -> PortResult<Vec<Vec<f32>>> {
        Ok(documents
            .iter()
            .map(|document| fake_vector(document, self.dimensions))
            .collect())
    }
}

fn fake_vector(text: &str, dimensions: usize) -> Vec<f32> {
    let mut vector = vec![0.0f32; dimensions];
    let mut seen = false;
    for token in text
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| !token.is_empty())
    {
        let token = token.to_lowercase();
        let digest = Sha256::digest(token.as_bytes());
        let index =
            u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) as usize % dimensions;
        let sign = if digest[4] & 1 == 0 { 1.0 } else { -1.0 };
        vector[index] += sign;
        seen = true;
    }
    if !seen {
        vector[0] = 1.0;
    }
    normalize_checked(vector).unwrap_or_else(|_| {
        let mut fallback = vec![0.0f32; dimensions];
        fallback[0] = 1.0;
        fallback
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::extract::State;
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::json;
    use tokio::sync::Mutex;

    use super::*;

    #[derive(Clone, Default)]
    struct ServerState {
        calls: Arc<AtomicUsize>,
        bodies: Arc<Mutex<Vec<Value>>>,
        auth: Arc<Mutex<Vec<String>>>,
        fail_first: usize,
    }

    async fn handler(
        State(state): State<ServerState>,
        headers: HeaderMap,
        body: String,
    ) -> impl IntoResponse {
        let call = state.calls.fetch_add(1, Ordering::SeqCst);
        state.auth.lock().await.push(
            headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned(),
        );
        let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        state.bodies.lock().await.push(value.clone());

        if call < state.fail_first {
            return (StatusCode::INTERNAL_SERVER_ERROR, "boom").into_response();
        }

        let inputs = value
            .get("input")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let data: Vec<Value> = inputs
            .iter()
            .enumerate()
            .rev()
            .map(|(index, input)| {
                let len = input.as_str().map(str::len).unwrap_or(1).max(1);
                let mut embedding = vec![0.0f64; DIMENSIONS];
                embedding[index % DIMENSIONS] = len as f64;
                json!({"index": index, "embedding": embedding})
            })
            .collect();
        Json(json!({"data": data})).into_response()
    }

    async fn start(fail_first: usize) -> (String, ServerState) {
        let state = ServerState {
            fail_first,
            ..ServerState::default()
        };
        let app = Router::new()
            .route("/embeddings", post(handler))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}/"), state)
    }

    #[tokio::test]
    async fn sends_expected_request_and_orders_by_index() {
        let (base, state) = start(0).await;
        let embedder = DashScopeEmbedder::new(&base, "secret", DEFAULT_MODEL, DIMENSIONS).unwrap();
        let docs = vec!["alpha".to_owned(), "beta".to_owned()];
        let vectors = embedder.embed_documents(&docs).await.unwrap();
        assert_eq!(vectors.len(), 2);
        assert!((vectors[0][0] - 1.0).abs() < 1e-6);
        assert!((vectors[1][1] - 1.0).abs() < 1e-6);

        let bodies = state.bodies.lock().await;
        assert_eq!(bodies[0]["model"], DEFAULT_MODEL);
        assert_eq!(bodies[0]["dimensions"], DIMENSIONS);
        assert_eq!(bodies[0]["input"], json!(["alpha", "beta"]));
        drop(bodies);
        let auth = state.auth.lock().await;
        assert_eq!(auth[0], "Bearer secret");
    }

    #[tokio::test]
    async fn query_uses_instruction_prefix() {
        let (base, state) = start(0).await;
        let embedder = DashScopeEmbedder::new(&base, "secret", DEFAULT_MODEL, DIMENSIONS).unwrap();
        embedder.embed_query("disk full").await.unwrap();
        let bodies = state.bodies.lock().await;
        let input = bodies[0]["input"][0].as_str().unwrap();
        assert_eq!(input, format!("{QUERY_INSTRUCTION}\nQuery: disk full"));
    }

    #[tokio::test]
    async fn retries_on_5xx_then_succeeds() {
        let (base, state) = start(2).await;
        let embedder = DashScopeEmbedder::new(&base, "secret", DEFAULT_MODEL, DIMENSIONS)
            .unwrap()
            .with_retries(3);
        let vectors = embedder
            .embed_documents(&["alpha".to_owned()])
            .await
            .unwrap();
        assert_eq!(vectors.len(), 1);
        assert_eq!(state.calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn fake_embedder_is_deterministic_and_normalized() {
        let fake = FakeEmbedder::new();
        let a = fake.vector_for("数据库连接超时");
        let b = fake.vector_for("数据库连接超时");
        assert_eq!(a, b);
        let norm: f32 = a.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5);
    }
}
