//! OAuth client identification: URL client ids (CIMD) and dynamic client
//! registration (RFC 7591).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A resolved client and the redirect URIs it declared.
#[derive(Debug, Clone)]
pub struct ClientInfo {
    pub client_id: String,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RegisteredClient {
    redirect_uris: Vec<String>,
    #[serde(default)]
    client_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RegistrationRequest {
    pub redirect_uris: Vec<String>,
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub token_endpoint_auth_method: Option<String>,
    #[serde(default)]
    pub grant_types: Option<Vec<String>>,
    #[serde(default)]
    pub response_types: Option<Vec<String>>,
}

static CIMD_CACHE: OnceLock<Mutex<HashMap<String, (Instant, ClientInfo)>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<String, (Instant, ClientInfo)>> {
    CIMD_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Resolve a client id and verify it declared `redirect_uri`.
pub async fn resolve(client_id: &str, redirect_uri: &str) -> Result<ClientInfo, String> {
    if let Some(payload) = client_id.strip_prefix("dcr_") {
        let bytes = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| "invalid dynamic client id".to_owned())?;
        let client: RegisteredClient =
            serde_json::from_slice(&bytes).map_err(|_| "invalid dynamic client id".to_owned())?;
        if !client
            .redirect_uris
            .iter()
            .any(|declared| redirect_matches(declared, redirect_uri))
        {
            return Err("redirect_uri is not registered for this client".to_owned());
        }
        return Ok(ClientInfo {
            client_id: client_id.to_owned(),
            client_name: client
                .client_name
                .unwrap_or_else(|| "OAuth client".to_owned()),
            redirect_uris: client.redirect_uris,
        });
    }

    if client_id.starts_with("https://") || client_id.starts_with("http://") {
        return resolve_cimd(client_id, redirect_uri).await;
    }

    Err("unknown client_id".to_owned())
}

async fn resolve_cimd(client_id: &str, redirect_uri: &str) -> Result<ClientInfo, String> {
    if let Ok(cache) = cache().lock()
        && let Some((expires, info)) = cache.get(client_id)
        && *expires > Instant::now()
    {
        if info
            .redirect_uris
            .iter()
            .any(|declared| redirect_matches(declared, redirect_uri))
        {
            return Ok(info.clone());
        }
        return Err("redirect_uri is not registered for this client".to_owned());
    }

    let url = url::Url::parse(client_id).map_err(|_| "client_id is not a URL".to_owned())?;
    let scheme_allowed =
        url.scheme() == "https" || (url.scheme() == "http" && url.host_str().is_some_and(loopback));
    if !scheme_allowed
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none()
    {
        return Err("client_id metadata URL is not allowed".to_owned());
    }

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| format!("client metadata client: {error}"))?;
    let response = http
        .get(client_id)
        .send()
        .await
        .map_err(|error| format!("client metadata fetch failed: {error}"))?;
    if !response.status().is_success() {
        return Err("client metadata fetch failed".to_owned());
    }
    if !response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("application/json"))
    {
        return Err("client metadata is not JSON".to_owned());
    }
    let body = response
        .bytes()
        .await
        .map_err(|error| format!("client metadata read failed: {error}"))?;
    if body.len() > 64 * 1024 {
        return Err("client metadata is too large".to_owned());
    }
    let metadata: Value =
        serde_json::from_slice(&body).map_err(|_| "client metadata is not JSON".to_owned())?;
    if metadata.get("client_id").and_then(Value::as_str) != Some(client_id) {
        return Err("client metadata client_id mismatch".to_owned());
    }

    let auth_methods = metadata
        .get("token_endpoint_auth_methods_supported")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| {
            metadata
                .get("token_endpoint_auth_method")
                .and_then(Value::as_str)
                .map(|method| vec![Value::String(method.to_owned())])
        })
        .unwrap_or_default();
    if !auth_methods
        .iter()
        .any(|method| method.as_str() == Some("none"))
    {
        return Err("client must be public (token_endpoint_auth_method=none)".to_owned());
    }

    let redirect_uris: Vec<String> = metadata
        .get("redirect_uris")
        .and_then(Value::as_array)
        .map(|uris| {
            uris.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if !redirect_uris
        .iter()
        .any(|declared| redirect_matches(declared, redirect_uri))
    {
        return Err("redirect_uri is not registered for this client".to_owned());
    }

    let client_name = metadata
        .get("client_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| url.host_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "OAuth client".to_owned());
    let info = ClientInfo {
        client_id: client_id.to_owned(),
        client_name,
        redirect_uris,
    };
    if let Ok(mut cache) = cache().lock() {
        cache.insert(
            client_id.to_owned(),
            (Instant::now() + Duration::from_secs(300), info.clone()),
        );
    }
    Ok(info)
}

/// Validate a registration request and mint a self-contained client id.
pub fn register(request: &RegistrationRequest) -> Result<Value, String> {
    if request.redirect_uris.is_empty() {
        return Err("redirect_uris must not be empty".to_owned());
    }
    if let Some(method) = &request.token_endpoint_auth_method
        && method != "none"
    {
        return Err(
            "only public clients (token_endpoint_auth_method=none) are supported".to_owned(),
        );
    }
    for uri in &request.redirect_uris {
        if !redirect_uri_is_safe(uri) {
            return Err(format!("redirect_uri is not allowed: {uri}"));
        }
    }
    if let Some(grant_types) = &request.grant_types
        && grant_types
            .iter()
            .any(|kind| kind != "authorization_code" && kind != "refresh_token")
    {
        return Err("unsupported grant_type".to_owned());
    }
    if let Some(response_types) = &request.response_types
        && response_types.iter().any(|kind| kind != "code")
    {
        return Err("unsupported response_type".to_owned());
    }

    let registered = RegisteredClient {
        redirect_uris: request.redirect_uris.clone(),
        client_name: request.client_name.clone(),
    };
    let payload = serde_json::to_vec(&registered).map_err(|error| error.to_string())?;
    let client_id = format!("dcr_{}", URL_SAFE_NO_PAD.encode(payload));

    Ok(json!({
        "client_id": client_id,
        "client_id_issued_at": chrono::Utc::now().timestamp(),
        "client_name": request.client_name.clone().unwrap_or_else(|| "OAuth client".to_owned()),
        "redirect_uris": request.redirect_uris,
        "token_endpoint_auth_method": "none",
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
    }))
}

fn loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

/// Whether a redirect URI is safe to register.
pub fn redirect_uri_is_safe(raw: &str) -> bool {
    let raw = raw.trim();
    if raw.is_empty() {
        return false;
    }
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => url.host_str().is_some_and(loopback),
        _ => false,
    }
}

/// Compare a declared redirect URI with the requested one, allowing loopback
/// clients to allocate their port at runtime.
pub fn redirect_matches(declared: &str, requested: &str) -> bool {
    let (Ok(declared), Ok(requested)) = (url::Url::parse(declared), url::Url::parse(requested))
    else {
        return false;
    };
    if declared.scheme() != requested.scheme()
        || declared.host_str() != requested.host_str()
        || declared.path() != requested.path()
        || declared.query() != requested.query()
    {
        return false;
    }
    if declared.port() == requested.port() {
        return true;
    }
    declared.scheme() == "http"
        && declared.port().is_none()
        && requested.port().is_some()
        && declared.host_str().is_some_and(loopback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_port_is_flexible() {
        assert!(redirect_matches(
            "http://127.0.0.1/callback",
            "http://127.0.0.1:34567/callback"
        ));
        assert!(!redirect_matches(
            "https://app.example.com/cb",
            "https://app.example.com:8443/cb"
        ));
        assert!(!redirect_matches(
            "https://app.example.com/cb",
            "https://evil.example.com/cb"
        ));
    }

    #[test]
    fn registration_encodes_metadata_in_the_client_id() {
        let request = RegistrationRequest {
            redirect_uris: vec!["http://127.0.0.1/callback".to_owned()],
            client_name: Some("Test".to_owned()),
            token_endpoint_auth_method: Some("none".to_owned()),
            grant_types: None,
            response_types: None,
        };
        let value = register(&request).unwrap();
        let client_id = value["client_id"].as_str().unwrap();
        assert!(client_id.starts_with("dcr_"));
        let payload = client_id.strip_prefix("dcr_").unwrap();
        let bytes = URL_SAFE_NO_PAD.decode(payload).unwrap();
        let decoded: RegisteredClient = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(decoded.redirect_uris, request.redirect_uris);
    }

    #[test]
    fn unsafe_redirects_are_rejected() {
        assert!(redirect_uri_is_safe("https://app.example.com/cb"));
        assert!(redirect_uri_is_safe("http://127.0.0.1:3000/cb"));
        assert!(!redirect_uri_is_safe("http://example.com/cb"));
        assert!(!redirect_uri_is_safe("javascript:alert(1)"));
        assert!(!redirect_uri_is_safe("https://app.example.com/cb#frag"));
    }
}
