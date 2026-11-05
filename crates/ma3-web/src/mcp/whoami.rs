//! `ma3_whoami`: identity, spaces, limits and server diagnostics (architecture §6.2).

use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use ma3_app::context::AppCtx;
use ma3_app::error::AppResult;
use ma3_app::knowledge;
use ma3_app::{account, actor::Credential, spaces};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use crate::mcp::format;
use ma3_app::spaces::DefaultSpaceSource;

/// One line the credential can be identified by.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WhoamiCredential {
    /// `api_key`, `oauth` or `session`.
    #[serde(rename = "type")]
    pub kind: String,
    pub read_only: bool,
    /// `"all"` or the space handles this credential is restricted to.
    pub spaces: Value,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WhoamiUser {
    pub public_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WhoamiLimits {
    pub rpm: u32,
    pub commons_reads_today: knowledge::UsageCount,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmbeddingStatus {
    Ok,
    Degraded,
    Disabled,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WhoamiServer {
    pub version: String,
    pub embedding: EmbeddingStatus,
    pub time: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WhoamiDefaultWriteSpace {
    pub name: String,
    pub handle: Option<String>,
    pub source: DefaultSpaceSource,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WhoamiResponse {
    pub user: WhoamiUser,
    pub credential: WhoamiCredential,
    pub default_write_space: WhoamiDefaultWriteSpace,
    pub spaces: Vec<knowledge::UsageSpace>,
    pub limits: WhoamiLimits,
    pub server: WhoamiServer,
}

static EMBEDDING_CACHE: LazyLock<Mutex<Option<(usize, Instant, EmbeddingStatus)>>> =
    LazyLock::new(|| Mutex::new(None));

const CACHE_TTL: Duration = Duration::from_secs(60);
const EMBEDDING_TIMEOUT: Duration = Duration::from_secs(2);

async fn embedding_status(ctx: &AppCtx) -> EmbeddingStatus {
    if ctx.embedder.is_none() {
        return EmbeddingStatus::Disabled;
    }
    let embedder = ctx.embedder.as_ref();
    let key = embedder
        .map(|embedder| Arc::as_ptr(embedder) as *const () as usize)
        .unwrap_or(0);
    if let Ok(cache) = EMBEDDING_CACHE.lock()
        && let Some((cached_key, at, status)) = *cache
        && cached_key == key
        && at.elapsed() < CACHE_TTL
    {
        return status;
    }
    let status = match embedder {
        Some(embedder) => {
            match tokio::time::timeout(EMBEDDING_TIMEOUT, embedder.embed_query("ma3")).await {
                Ok(Ok(_)) => EmbeddingStatus::Ok,
                _ => EmbeddingStatus::Degraded,
            }
        }
        None => EmbeddingStatus::Disabled,
    };
    if let Ok(mut cache) = EMBEDDING_CACHE.lock() {
        *cache = Some((key, Instant::now(), status));
    }
    status
}

fn credential_kind(credential: &Credential) -> &'static str {
    match credential {
        Credential::ApiKey { .. } => "api_key",
        Credential::OAuth { .. } => "oauth",
        Credential::Session { .. } => "session",
    }
}

/// Build the `ma3_whoami` response for the authenticated caller.
pub async fn build(ctx: &AppCtx, who: &ma3_app::actor::RequestActor) -> AppResult<WhoamiResponse> {
    let usage = knowledge::usage(ctx, who).await?;
    let (public_id, display_name) = account::profile(ctx, who.user_id())
        .await
        .unwrap_or_else(|_| ("unknown".to_owned(), "unknown".to_owned()));
    let user = WhoamiUser {
        public_id,
        display_name,
    };

    let restricted = who
        .actor
        .restriction
        .as_ref()
        .and_then(|restriction| restriction.spaces.clone());
    let space_handles = match &restricted {
        None => Value::String("all".to_owned()),
        Some(allowed) => {
            let allowed: Vec<&str> = allowed.iter().map(|id| id.as_str()).collect();
            let readable = spaces::readable_spaces(ctx, who).await?;
            let handles: Vec<String> = readable
                .into_iter()
                .filter(|space| allowed.contains(&space.ctx.id.as_str()))
                .map(|space| space.handle.unwrap_or(space.display_name))
                .collect();
            serde_json::to_value(handles).unwrap_or(Value::String("all".to_owned()))
        }
    };

    let expires_at = match &who.credential {
        Credential::ApiKey { key_id } => account::key_expires_at(ctx, key_id).await?,
        _ => None,
    };

    let read_only = who
        .actor
        .restriction
        .as_ref()
        .is_some_and(|restriction| restriction.read_only);

    let default = spaces::resolve_default_write_target(ctx, who).await?;

    Ok(WhoamiResponse {
        user,
        credential: WhoamiCredential {
            kind: credential_kind(&who.credential).to_owned(),
            read_only,
            spaces: space_handles,
            expires_at,
        },
        default_write_space: WhoamiDefaultWriteSpace {
            name: default.space.display_name,
            handle: default.space.handle,
            source: default.source,
        },
        spaces: usage.spaces,
        limits: WhoamiLimits {
            rpm: usage.rpm,
            commons_reads_today: usage.commons_reads_today,
        },
        server: WhoamiServer {
            version: ctx
                .config
                .service_version
                .clone()
                .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned()),
            embedding: embedding_status(ctx).await,
            time: ctx.clock.now(),
        },
    })
}

/// One- or two-line compact text for the whoami result.
pub fn text(response: &WhoamiResponse) -> String {
    let writeable = response
        .spaces
        .iter()
        .filter(|space| space.can_write)
        .map(|space| match space.kind.as_str() {
            "commons" => "Commons".to_owned(),
            "personal" => "personal".to_owned(),
            _ => space.slug.clone().unwrap_or_else(|| space.name.clone()),
        })
        .collect::<Vec<_>>();
    let mut line = format!(
        "{} ({}) · credential={}{} · writable spaces: {}",
        response.user.display_name,
        response.user.public_id,
        response.credential.kind,
        if response.credential.read_only {
            " (read-only)"
        } else {
            ""
        },
        writeable.join(", ")
    );
    let records = response
        .spaces
        .iter()
        .map(|space| {
            let limit = space
                .records
                .limit
                .map(|limit| limit.to_string())
                .unwrap_or_else(|| "∞".to_owned());
            format!("{}/{limit}", space.records.used)
        })
        .collect::<Vec<_>>()
        .join(", ");
    line.push_str(&format!(
        " · default write: {} ({}) · records: {records} · rpm {} · server {} · embedding {} · {}",
        response.default_write_space.name,
        match response.default_write_space.source {
            DefaultSpaceSource::Credential => "credential",
            DefaultSpaceSource::User => "user",
            DefaultSpaceSource::Fallback => "fallback",
        },
        response.limits.rpm,
        response.server.version,
        match response.server.embedding {
            EmbeddingStatus::Ok => "ok",
            EmbeddingStatus::Degraded => "degraded",
            EmbeddingStatus::Disabled => "disabled",
        },
        response.server.time.to_rfc3339()
    ));
    format::one_line(&line)
}
