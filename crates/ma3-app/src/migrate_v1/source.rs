//! Read-only access to the v1 tables in schema `public`.
//!
//! v1 timestamps and JSON are TEXT/JSONB, so every row is decoded with the
//! runtime `sqlx` API. The `query!` macros cannot be used here because CI has
//! no v1 tables.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgConnection, Row};

use super::mapping::parse_ts;

#[derive(Debug, Clone)]
pub struct V1User {
    pub id: String,
    pub display_name: String,
    pub sso_user: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct V1LocalAccount {
    pub username: String,
    pub password_hash: String,
    pub principal_id: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct V1Org {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub owner_principal_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct V1OrgMember {
    pub org_id: String,
    pub principal_id: String,
    pub role: String,
    pub seat_status: String,
}

#[derive(Debug, Clone)]
pub struct V1Library {
    pub id: String,
    pub org_id: String,
    pub kind: String,
    pub owner_principal_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct V1Record {
    pub id: String,
    pub library_id: String,
    pub case_id: Option<String>,
    pub status: String,
    pub problem: String,
    pub outcome: String,
    pub result_summary: String,
    pub payload: Value,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub publish_at: Option<DateTime<Utc>>,
}

impl V1Record {
    pub fn report_kind(&self) -> Option<String> {
        self.payload
            .get("report_kind")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    pub fn target_record_id(&self) -> Option<String> {
        self.payload
            .get("target_record_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    }

    pub fn based_on_ids(&self) -> Vec<String> {
        self.payload
            .get("based_on_record_ids")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn is_attestation_record(&self) -> bool {
        matches!(self.report_kind().as_deref(), Some("verify" | "refute"))
    }

    pub fn is_migratable_status(&self) -> bool {
        matches!(self.status.as_str(), "active" | "buffered" | "draft")
    }
}

#[derive(Debug, Clone)]
pub struct V1Relation {
    pub source_id: String,
    pub target_id: String,
    pub relation_type: String,
    pub source_deleted: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct V1Feedback {
    pub record_id: String,
    pub principal_id: String,
    pub vote: i32,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct V1ApiKey {
    pub key_id: String,
    pub key_hash: String,
    pub principal_id: String,
    pub label: String,
    pub key_prefix: Option<String>,
    pub key_ciphertext: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct V1Vector {
    pub record_id: String,
    pub embedding: Vec<u8>,
}

/// All v1 rows needed by the migration, read in one consistent snapshot.
#[derive(Debug, Clone, Default)]
pub struct V1Data {
    pub users: Vec<V1User>,
    pub local_accounts: Vec<V1LocalAccount>,
    pub orgs: Vec<V1Org>,
    pub org_members: Vec<V1OrgMember>,
    pub libraries: Vec<V1Library>,
    pub records: Vec<V1Record>,
    pub relations: Vec<V1Relation>,
    pub feedback: Vec<V1Feedback>,
    pub api_keys: Vec<V1ApiKey>,
    pub vectors: Vec<V1Vector>,
    pub credentials: Vec<(String, String)>,
}

macro_rules! required_ts {
    ($row:expr, $column:literal) => {{
        let raw: String = $row.try_get($column)?;
        parse_ts(&raw).with_context(|| format!("invalid v1 timestamp in {}", $column))?
    }};
}

macro_rules! optional_ts {
    ($row:expr, $column:literal) => {{
        match $row.try_get::<Option<String>, _>($column)? {
            Some(raw) if !raw.trim().is_empty() => Some(
                parse_ts(&raw).with_context(|| format!("invalid v1 timestamp in {}", $column))?,
            ),
            _ => None,
        }
    }};
}

pub async fn load(conn: &mut PgConnection) -> Result<V1Data> {
    let mut data = V1Data::default();

    for row in sqlx::query(
        "SELECT id, display_name, sso_user, created_at \
         FROM public.principals WHERE kind = 'user' ORDER BY id",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        data.users.push(V1User {
            id: row.try_get("id")?,
            display_name: row.try_get("display_name")?,
            sso_user: row.try_get("sso_user")?,
            created_at: required_ts!(row, "created_at"),
        });
    }

    for row in sqlx::query(
        "SELECT username, password_hash, principal_id, created_at \
         FROM public.local_accounts ORDER BY username",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        data.local_accounts.push(V1LocalAccount {
            username: row.try_get("username")?,
            password_hash: row.try_get("password_hash")?,
            principal_id: row.try_get("principal_id")?,
            created_at: required_ts!(row, "created_at"),
        });
    }

    for row in sqlx::query(
        "SELECT id, name, kind, owner_principal_id \
         FROM public.organizations ORDER BY id",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        data.orgs.push(V1Org {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            kind: row.try_get("kind")?,
            owner_principal_id: row.try_get("owner_principal_id")?,
        });
    }

    for row in sqlx::query(
        "SELECT org_id, principal_id, role, seat_status \
         FROM public.org_members ORDER BY org_id, principal_id",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        data.org_members.push(V1OrgMember {
            org_id: row.try_get("org_id")?,
            principal_id: row.try_get("principal_id")?,
            role: row.try_get("role")?,
            seat_status: row.try_get("seat_status")?,
        });
    }

    for row in sqlx::query(
        "SELECT id, org_id, kind, owner_principal_id \
         FROM public.libraries ORDER BY id",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        data.libraries.push(V1Library {
            id: row.try_get("id")?,
            org_id: row.try_get("org_id")?,
            kind: row.try_get("kind")?,
            owner_principal_id: row.try_get("owner_principal_id")?,
        });
    }

    for row in sqlx::query(
        "SELECT id, library_id, case_id, status, problem, outcome, result_summary, \
                payload_json::text AS payload_json, created_by, created_at, publish_at \
         FROM public.records ORDER BY id",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        let payload_text: Option<String> = row.try_get("payload_json")?;
        let payload = match payload_text {
            Some(text) if !text.trim().is_empty() => {
                serde_json::from_str(&text).context("invalid v1 payload_json")?
            }
            _ => Value::Object(Default::default()),
        };
        data.records.push(V1Record {
            id: row.try_get("id")?,
            library_id: row.try_get("library_id")?,
            case_id: row.try_get("case_id")?,
            status: row.try_get("status")?,
            problem: row.try_get("problem")?,
            outcome: row.try_get("outcome")?,
            result_summary: row.try_get("result_summary")?,
            payload,
            created_by: row.try_get("created_by")?,
            created_at: required_ts!(row, "created_at"),
            publish_at: optional_ts!(row, "publish_at"),
        });
    }

    for row in sqlx::query(
        "SELECT source_id, target_id, relation_type, source_deleted, created_at \
         FROM public.record_relations \
         ORDER BY source_id, target_id, relation_type",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        data.relations.push(V1Relation {
            source_id: row.try_get("source_id")?,
            target_id: row.try_get("target_id")?,
            relation_type: row.try_get("relation_type")?,
            source_deleted: row.try_get::<i32, _>("source_deleted")? != 0,
            created_at: required_ts!(row, "created_at"),
        });
    }

    for row in sqlx::query(
        "SELECT record_id, principal_id, vote, updated_at \
         FROM public.record_feedback ORDER BY record_id, principal_id",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        data.feedback.push(V1Feedback {
            record_id: row.try_get("record_id")?,
            principal_id: row.try_get("principal_id")?,
            vote: row.try_get("vote")?,
            updated_at: required_ts!(row, "updated_at"),
        });
    }

    for row in sqlx::query(
        "SELECT key_id, key_hash, principal_id, label, key_prefix, key_ciphertext, \
                expires_at, last_used_at, created_at, revoked_at \
         FROM public.api_keys ORDER BY key_id",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        data.api_keys.push(V1ApiKey {
            key_id: row.try_get("key_id")?,
            key_hash: row.try_get("key_hash")?,
            principal_id: row.try_get("principal_id")?,
            label: row
                .try_get::<Option<String>, _>("label")?
                .unwrap_or_default(),
            key_prefix: row.try_get("key_prefix")?,
            key_ciphertext: row.try_get("key_ciphertext")?,
            expires_at: optional_ts!(row, "expires_at"),
            last_used_at: optional_ts!(row, "last_used_at"),
            created_at: required_ts!(row, "created_at"),
            revoked_at: optional_ts!(row, "revoked_at"),
        });
    }

    for row in sqlx::query(
        "SELECT DISTINCT ON (record_id) record_id, embedding \
         FROM public.record_embeddings_versioned \
         WHERE model = $1 AND dimensions = $2 \
         ORDER BY record_id, created_at DESC",
    )
    .bind(super::mapping::V1_EMBEDDING_MODEL)
    .bind(super::mapping::V1_EMBEDDING_DIMENSIONS)
    .fetch_all(&mut *conn)
    .await?
    {
        data.vectors.push(V1Vector {
            record_id: row.try_get("record_id")?,
            embedding: row.try_get("embedding")?,
        });
    }

    for row in sqlx::query(
        "SELECT record_id, api_key_id, created_at \
         FROM public.write_audit_log ORDER BY record_id, created_at, id",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        let record_id: String = row.try_get("record_id")?;
        let key_id: String = row.try_get("api_key_id")?;
        if !key_id.trim().is_empty()
            && !data
                .credentials
                .iter()
                .any(|(existing, _)| existing == &record_id)
        {
            data.credentials.push((record_id, key_id));
        }
    }

    Ok(data)
}
