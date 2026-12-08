//! Generic OIDC identity provider (Authing is just an issuer).
//!
//! Discovery documents are cached in memory. Authorization uses PKCE S256,
//! `state` and `nonce`; code exchange prefers the userinfo endpoint and falls
//! back to ID-token claims.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use tokio::sync::RwLock;
use url::Url;

use crate::ports::{ExternalIdentity, IdentityProvider, PortResult};

/// OIDC provider configured against a single issuer.
#[derive(Clone)]
pub struct OidcProvider {
    issuer: String,
    client_id: String,
    client_secret: String,
    provider: String,
    http: reqwest::Client,
    discovery: Arc<RwLock<Option<Value>>>,
}

impl OidcProvider {
    /// Build a provider for `issuer` (`authing` or `oidc`).
    pub fn new(
        issuer: &str,
        client_id: &str,
        client_secret: &str,
        provider: &str,
    ) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("ma3/2")
            .build()?;
        Ok(Self {
            issuer: issuer.trim_end_matches('/').to_owned(),
            client_id: client_id.to_owned(),
            client_secret: client_secret.to_owned(),
            provider: provider.to_owned(),
            http,
            discovery: Arc::new(RwLock::new(None)),
        })
    }

    async fn discovery(&self) -> PortResult<Value> {
        if let Some(value) = self.discovery.read().await.as_ref() {
            return Ok(value.clone());
        }
        let url = format!("{}/.well-known/openid-configuration", self.issuer);
        let response = self.http.get(&url).send().await?;
        anyhow::ensure!(
            response.status().is_success(),
            "OIDC discovery returned HTTP {}",
            response.status().as_u16()
        );
        let value: Value = response.json().await?;
        anyhow::ensure!(
            value
                .get("authorization_endpoint")
                .and_then(Value::as_str)
                .is_some()
                && value
                    .get("token_endpoint")
                    .and_then(Value::as_str)
                    .is_some(),
            "OIDC discovery is missing endpoints"
        );
        *self.discovery.write().await = Some(value.clone());
        Ok(value)
    }

    async fn authorize_url_inner(
        &self,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
        nonce: &str,
    ) -> PortResult<Url> {
        let discovery = self.discovery().await?;
        let endpoint = discovery
            .get("authorization_endpoint")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("missing authorization_endpoint"))?;
        let mut url = Url::parse(endpoint)?;
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("response_type", "code")
            .append_pair("scope", "openid profile email")
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state)
            .append_pair("nonce", nonce)
            .append_pair("code_challenge", code_challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(url)
    }

    async fn exchange_inner(
        &self,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
        nonce: Option<&str>,
    ) -> PortResult<ExternalIdentity> {
        let discovery = self.discovery().await?;
        let endpoint = discovery
            .get("token_endpoint")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("missing token_endpoint"))?;
        let response = self
            .http
            .post(endpoint)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("client_id", &self.client_id),
                ("client_secret", &self.client_secret),
                ("code_verifier", code_verifier),
            ])
            .send()
            .await?;
        anyhow::ensure!(
            response.status().is_success(),
            "OIDC token exchange returned HTTP {}",
            response.status().as_u16()
        );
        let tokens: Value = response.json().await?;
        let id_claims = tokens
            .get("id_token")
            .and_then(Value::as_str)
            .and_then(decode_jwt_payload);

        if let (Some(nonce), Some(claims)) = (nonce, id_claims.as_ref())
            && let Some(token_nonce) = claims.get("nonce").and_then(Value::as_str)
            && token_nonce != nonce
        {
            anyhow::bail!("ID token nonce mismatch");
        }

        let userinfo = match tokens.get("access_token").and_then(Value::as_str) {
            Some(access_token) => self.fetch_userinfo(&discovery, access_token).await.ok(),
            None => None,
        };

        let mut identity = userinfo
            .as_ref()
            .and_then(|claims| identity_from_claims(&self.provider, claims))
            .or_else(|| {
                id_claims
                    .as_ref()
                    .and_then(|claims| identity_from_claims(&self.provider, claims))
            })
            .ok_or_else(|| anyhow::anyhow!("OIDC response contains no usable claims"))?;

        // If userinfo omitted `email_verified` while id_token attested the same email, honor it.
        if !identity.email_verified
            && let (Some(email), Some(id_c)) = (identity.email.as_deref(), id_claims.as_ref())
            && claim_str(id_c, &["email"])
                .is_some_and(|id_email| id_email.eq_ignore_ascii_case(email))
            && claim_bool(id_c, &["email_verified", "emailVerified"]) == Some(true)
        {
            identity.email_verified = true;
        }
        Ok(identity)
    }

    async fn fetch_userinfo(&self, discovery: &Value, access_token: &str) -> PortResult<Value> {
        let endpoint = discovery
            .get("userinfo_endpoint")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("missing userinfo_endpoint"))?;
        let response = self
            .http
            .get(endpoint)
            .bearer_auth(access_token)
            .send()
            .await?;
        anyhow::ensure!(
            response.status().is_success(),
            "OIDC userinfo returned HTTP {}",
            response.status().as_u16()
        );
        Ok(response.json().await?)
    }
}

#[async_trait]
impl IdentityProvider for OidcProvider {
    async fn authorize_url(
        &self,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
    ) -> PortResult<Url> {
        self.authorize_url_inner(redirect_uri, state, code_challenge, state)
            .await
    }

    async fn authorize_url_with_nonce(
        &self,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
        nonce: &str,
    ) -> PortResult<Url> {
        self.authorize_url_inner(redirect_uri, state, code_challenge, nonce)
            .await
    }

    async fn exchange_code(
        &self,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
    ) -> PortResult<ExternalIdentity> {
        self.exchange_inner(code, code_verifier, redirect_uri, None)
            .await
    }

    async fn exchange_code_with_nonce(
        &self,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
        nonce: &str,
    ) -> PortResult<ExternalIdentity> {
        self.exchange_inner(code, code_verifier, redirect_uri, Some(nonce))
            .await
    }
}

/// Decode a JWT payload without verifying its signature.
///
/// The token was received directly from the issuer over TLS during the code
/// exchange, and signature verification is delegated to the issuer's TLS
/// endpoint for this M1 scope.
fn decode_jwt_payload(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn claim_str(claims: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        claims
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    })
}

fn claim_bool(claims: &Value, keys: &[&str]) -> Option<bool> {
    keys.iter().find_map(|key| {
        let val = claims.get(*key)?;
        val.as_bool().or_else(|| match val.as_str()?.trim() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        })
    })
}

/// Map OIDC claims (`sub`, `email`, `email_verified`, `name`/`nickname`/`preferred_username`) to
/// the provider-neutral identity.
pub fn identity_from_claims(provider: &str, claims: &Value) -> Option<ExternalIdentity> {
    let subject = claim_str(claims, &["sub", "userId", "id"])?;
    let name = claim_str(
        claims,
        &["name", "nickname", "preferred_username", "username"],
    );
    let email = claim_str(claims, &["email"]);
    let email_verified =
        email.is_some() && claim_bool(claims, &["email_verified", "emailVerified"]) == Some(true);
    Some(ExternalIdentity {
        provider: provider.to_owned(),
        subject,
        email,
        email_verified,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claim_parsing_prefers_name_then_nickname() {
        let claims = json!({
            "sub": "abc",
            "email": "a@example.com",
            "email_verified": true,
            "name": "Alice",
            "nickname": "alice"
        });
        let identity = identity_from_claims("oidc", &claims).unwrap();
        assert_eq!(identity.subject, "abc");
        assert_eq!(identity.name.as_deref(), Some("Alice"));
        assert_eq!(identity.email.as_deref(), Some("a@example.com"));
        assert!(identity.email_verified);
    }

    #[test]
    fn claim_parsing_uses_preferred_username_and_requires_sub() {
        let identity = identity_from_claims(
            "authing",
            &json!({"sub": "s1", "preferred_username": "alice"}),
        )
        .unwrap();
        assert_eq!(identity.name.as_deref(), Some("alice"));
        assert!(identity_from_claims("oidc", &json!({"email": "a@b.c"})).is_none());
    }

    #[test]
    fn jwt_payload_decode_is_lenient_about_padding() {
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"abc","name":"A"}"#);
        let token = format!("header.{payload}.sig");
        let claims = decode_jwt_payload(&token).unwrap();
        assert_eq!(claims["sub"], "abc");
        assert!(decode_jwt_payload("not-a-jwt").is_none());
    }
}
