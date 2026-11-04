//! Alibaba qwen3.7-text-embedding-flash embedding client.
//!
//! Only the Flash model and its 1024-dimensional vector space are supported.
//! Sync requests and discounted Batch files share the exact same document
//! formatting, normalization and response parsing so vectors are comparable.
use crate::config::{
    Config, EMBEDDING_FORMAT, FLASH_DIMENSIONS, FLASH_MODEL, QUERY_INSTRUCTION,
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

pub const MAX_SYNC_INPUTS: usize = 10;

#[derive(Clone)]
pub struct EmbeddingClient {
    http: reqwest::Client,
    endpoint: Url,
    api_key: Option<SecretString>,
    model: String,
    dimensions: usize,
    timeout: Duration,
    total_budget: Duration,
    retries: u32,
    disabled: bool,
}

#[derive(Serialize)]
struct EmbeddingRequest<'a> {
    model: &'a str,
    input: &'a [String],
    dimensions: usize,
    encoding_format: &'static str,
}

impl EmbeddingClient {
    pub fn new(config: &Config) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(config.embedding_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(format!("ma3/{}", config.service_version))
            .build()
            .context("cannot build embedding HTTP client")?;
        Ok(Self {
            http,
            endpoint: config.embedding_base_url.join("embeddings")?,
            api_key: config.embedding_api_key.clone(),
            model: config.embedding_model.clone(),
            dimensions: config.embedding_dimensions,
            timeout: config.embedding_timeout,
            total_budget: config.embedding_total_budget,
            retries: config.embedding_max_retries,
            disabled: config.disable_embeddings,
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn dimensions(&self) -> usize {
        self.dimensions
    }

    pub fn input_format(&self) -> &'static str {
        EMBEDDING_FORMAT
    }

    pub fn enabled(&self) -> bool {
        !self.disabled && self.api_key.is_some()
    }

    pub async fn embed_query(&self, raw_query: &str) -> Result<Vec<f32>> {
        let text = query_text(raw_query);
        self.embed_one(&text).await
    }

    pub async fn embed_record(
        &self,
        problem: &str,
        outcome: &str,
        result_summary: &str,
        payload: &Value,
    ) -> Result<Vec<f32>> {
        let text = document_text(problem, outcome, result_summary, payload);
        if text.is_empty() {
            bail!("record has no embeddable text");
        }
        self.embed_one(&text).await
    }

    async fn embed_one(&self, text: &str) -> Result<Vec<f32>> {
        let mut vectors = self.embed_inputs(std::slice::from_ref(&text.to_owned())).await?;
        ensure!(vectors.len() == 1, "embedding response count mismatch");
        Ok(vectors.remove(0))
    }

    /// Embed many documents synchronously, preserving input order.
    pub async fn embed_inputs(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        ensure!(!self.disabled, "embeddings are disabled");
        let key = self
            .api_key
            .as_ref()
            .context("embedding API credential is not configured")?;
        ensure!(!inputs.is_empty(), "no embedding inputs supplied");
        let work = async {
            let mut output = Vec::with_capacity(inputs.len());
            for chunk in inputs.chunks(MAX_SYNC_INPUTS) {
                output.extend(self.embed_chunk(chunk, key).await?);
            }
            Ok::<_, anyhow::Error>(output)
        };
        tokio::time::timeout(self.total_budget, work)
            .await
            .map_err(|_| anyhow::anyhow!("embedding query budget exceeded"))?
    }

    async fn embed_chunk(&self, inputs: &[String], key: &SecretString) -> Result<Vec<Vec<f32>>> {
        let body = EmbeddingRequest {
            model: &self.model,
            input: inputs,
            dimensions: self.dimensions,
            encoding_format: "float",
        };
        let mut attempt = 0u32;
        loop {
            let response = self
                .http
                .post(self.endpoint.clone())
                .bearer_auth(key.expose_secret())
                .json(&body)
                .send()
                .await;
            match response {
                Ok(response) => {
                    let status = response.status();
                    let text = read_bounded(response).await.unwrap_or_default();
                    if status.is_success() {
                        let value: Value = serde_json::from_str(&text)
                            .context("embedding response is not valid JSON")?;
                        return parse_embeddings(&value, inputs.len(), self.dimensions);
                    }
                    if retryable(status) && attempt < self.retries {
                        attempt += 1;
                        backoff(attempt, self.timeout).await;
                        continue;
                    }
                    // Never echo upstream bodies: they can contain credentials,
                    // private document text or provider internals.
                    bail!("embedding API returned HTTP {}", status.as_u16());
                }
                Err(error) => {
                    if attempt < self.retries && (error.is_timeout() || error.is_connect()) {
                        attempt += 1;
                        backoff(attempt, self.timeout).await;
                        continue;
                    }
                    return Err(error).context("embedding API request failed");
                }
            }
        }
    }
}

async fn read_bounded(response: reqwest::Response) -> Result<String> {
    const MAX_BODY: usize = 2 * 1024 * 1024;
    if response
        .content_length()
        .is_some_and(|length| length > MAX_BODY as u64)
    {
        bail!("embedding response body exceeds size limit");
    }
    let bytes = response.bytes().await.context("embedding response body read failed")?;
    ensure!(bytes.len() <= MAX_BODY, "embedding response body exceeds size limit");
    String::from_utf8(bytes.to_vec()).context("embedding response is not UTF-8")
}

fn retryable(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

async fn backoff(attempt: u32, timeout: Duration) {
    let base = timeout.min(Duration::from_secs(2)).as_millis().max(100) as u64;
    let delay = base.saturating_mul(1u64 << attempt.min(4)).min(8_000);
    tokio::time::sleep(Duration::from_millis(delay)).await;
}

/// The query side carries the measured Flash instruction prefix.
pub fn query_text(raw_query: &str) -> String {
    format!("{QUERY_INSTRUCTION}\nQuery: {raw_query}")
}

/// Exact port of the existing Python `embed_record_text`:
/// problem, outcome and result_summary joined with ". ", plus space-joined tags.
pub fn document_text(
    problem: &str,
    outcome: &str,
    result_summary: &str,
    payload: &Value,
) -> String {
    let mut parts: Vec<String> = [problem, outcome, result_summary]
        .into_iter()
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    let tags = payload
        .get("tags")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .map(|value| match value {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|joined| !joined.is_empty());
    if let Some(tags) = tags {
        parts.push(tags);
    }
    parts.join(". ")
}

/// L2 normalization in the same numeric space used by the existing model.
pub fn normalize(mut vector: Vec<f32>) -> Vec<f32> {
    let norm = vector
        .iter()
        .map(|value| (*value as f64) * (*value as f64))
        .sum::<f64>()
        .sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value = (*value as f64 / norm) as f32;
        }
    }
    vector
}

/// Normalize only vectors that can safely enter the index. Zero-length and
/// non-finite vectors are rejected rather than silently stored.
pub fn normalize_checked(mut vector: Vec<f32>) -> Result<Vec<f32>> {
    ensure!(!vector.is_empty(), "embedding vector is empty");
    ensure!(
        vector.iter().all(|value| value.is_finite()),
        "embedding contains a non-finite value"
    );
    let norm = vector
        .iter()
        .map(|value| (*value as f64) * (*value as f64))
        .sum::<f64>()
        .sqrt();
    ensure!(norm.is_finite() && norm > 0.0, "embedding vector has zero norm");
    for value in &mut vector {
        *value = (*value as f64 / norm) as f32;
    }
    ensure!(
        vector.iter().all(|value| value.is_finite()),
        "normalized embedding is not finite"
    );
    Ok(vector)
}

pub fn serialize_f32_le(vector: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vector.len() * 4);
    for value in vector {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

pub fn deserialize_f32_le(bytes: &[u8]) -> Result<Vec<f32>> {
    ensure!(
        bytes.len() % 4 == 0,
        "embedding blob length is not a multiple of four"
    );
    Ok(bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect())
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> Result<f32> {
    ensure!(a.len() == b.len(), "embedding dimensions differ");
    ensure!(a.len() == FLASH_DIMENSIONS, "embedding is not {FLASH_DIMENSIONS}-dimensional");
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (x, y) in a.iter().zip(b) {
        dot += (*x as f64) * (*y as f64);
        na += (*x as f64) * (*x as f64);
        nb += (*y as f64) * (*y as f64);
    }
    if na == 0.0 || nb == 0.0 {
        return Ok(0.0);
    }
    Ok((dot / (na.sqrt() * nb.sqrt())) as f32)
}

/// Parse the compatible-mode embeddings payload. The API may return items out
/// of order, so responses are re-ordered by `index`.
pub fn parse_embeddings(value: &Value, expected: usize, dimensions: usize) -> Result<Vec<Vec<f32>>> {
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .context("embedding response has no data array")?;
    ensure!(
        data.len() == expected,
        "embedding response returned {} vectors for {expected} inputs",
        data.len()
    );
    let mut ordered: Vec<Option<Vec<f32>>> = vec![None; expected];
    for (position, item) in data.iter().enumerate() {
        let index = item
            .get("index")
            .and_then(Value::as_u64)
            .map(|i| i as usize)
            .with_context(|| format!("embedding response item {position} has no explicit index"))?;
        ensure!(index < expected, "embedding response index {index} out of range");
        let raw = item
            .get("embedding")
            .and_then(Value::as_array)
            .context("embedding response item has no embedding array")?;
        ensure!(
            raw.len() == dimensions,
            "embedding dimension {} does not match {dimensions}",
            raw.len()
        );
        let mut vector = Vec::with_capacity(dimensions);
        for value in raw {
            let number = value
                .as_f64()
                .context("embedding value is not numeric")?;
            ensure!(number.is_finite(), "embedding contains a non-finite value");
            let narrowed = number as f32;
            ensure!(
                narrowed.is_finite(),
                "embedding value overflows the f32 vector space"
            );
            vector.push(narrowed);
        }
        ensure!(ordered[index].is_none(), "duplicate embedding index {index}");
        ordered[index] = Some(normalize_checked(vector)?);
    }
    ordered
        .into_iter()
        .map(|item| item.context("embedding response missing an index"))
        .collect()
}

/// One JSONL line for the Batch File API. Sync and Batch share the same body.
pub fn batch_request_line(custom_id: &str, documents: &[String]) -> Value {
    json!({
        "custom_id": custom_id,
        "method": "POST",
        "url": "/v1/embeddings",
        "body": {
            "model": FLASH_MODEL,
            "input": documents,
            "dimensions": FLASH_DIMENSIONS,
            "encoding_format": "float"
        }
    })
}

pub fn content_hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_prefix_matches_the_measured_flash_path() {
        assert_eq!(
            query_text("disk full"),
            "Instruct: Given a technical troubleshooting question, retrieve passages that explain the relevant cause or solution.\nQuery: disk full"
        );
    }

    #[test]
    fn document_text_matches_python_embed_record_text() {
        let payload = json!({"tags": ["docker", "network"]});
        assert_eq!(
            document_text("Problem", "Outcome", "Summary", &payload),
            "Problem. Outcome. Summary. docker network"
        );
        assert_eq!(
            document_text("Problem", "", "Summary", &json!({"tags": []})),
            "Problem. Summary"
        );
        assert_eq!(
            document_text("", "", "", &json!({"tags": ["only-tag"]})),
            "only-tag"
        );
    }

    #[test]
    fn normalization_and_little_endian_round_trip() {
        let vector = normalize(vec![3.0, 0.0, 4.0]);
        assert!((vector[0] - 0.6).abs() < 1e-6);
        assert!((vector[2] - 0.8).abs() < 1e-6);
        let encoded = serialize_f32_le(&vector);
        assert_eq!(encoded.len(), 12);
        assert_eq!(deserialize_f32_le(&encoded).unwrap(), vector);
    }

    #[test]
    fn parses_out_of_order_indices() {
        let value = json!({"data": [
            {"index": 1, "embedding": [0.0, 1.0]},
            {"index": 0, "embedding": [1.0, 0.0]}
        ]});
        let vectors = parse_embeddings(&value, 2, 2).unwrap();
        assert_eq!(vectors[0], vec![1.0, 0.0]);
        assert_eq!(vectors[1], vec![0.0, 1.0]);
    }

    #[test]
    fn rejects_wrong_dimensions() {
        let value = json!({"data": [{"index": 0, "embedding": [1.0, 2.0]}]});
        assert!(parse_embeddings(&value, 1, 1024).is_err());
    }

    #[test]
    fn batch_line_shares_document_body() {
        let line = batch_request_line("rec_1", &["alpha".to_owned(), "beta".to_owned()]);
        assert_eq!(line["method"], "POST");
        assert_eq!(line["url"], "/v1/embeddings");
        assert_eq!(line["body"]["model"], FLASH_MODEL);
        assert_eq!(line["body"]["dimensions"], 1024);
        assert_eq!(line["body"]["input"][1], "beta");
    }
}
