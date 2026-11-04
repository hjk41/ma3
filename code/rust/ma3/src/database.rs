use anyhow::{Context, Result};
use secrecy::{ExposeSecret, SecretString};
use sqlx::{AnyPool, Executor, any::AnyPoolOptions};
use std::{path::PathBuf, str::FromStr, sync::Once, time::Duration};

static DRIVERS: Once = Once::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Sqlite,
    Postgres,
}

#[derive(Clone)]
pub struct Database {
    pub pool: AnyPool,
    pub backend: Backend,
}

/// Python's SQLAlchemy-style SQLite URLs differ from SQLx's:
///
/// * `sqlite:///./data/ma3.db` means the *relative* path `./data/ma3.db`.
/// * `sqlite:////var/lib/ma3.db` means the *absolute* path `/var/lib/ma3.db`.
///
/// SQLx strips `sqlite://` and treats whatever follows literally, so the first
/// form would become the absolute path `/./data/ma3.db`. Normalize both while
/// preserving any query parameters and the in-memory special case.
pub fn normalize_sqlite_url(raw: &str) -> (String, Option<PathBuf>) {
    if raw.contains(":memory:") || raw.starts_with("sqlite://?mode=memory") {
        let url = if raw.contains(":memory:") {
            "sqlite::memory:".to_owned()
        } else {
            raw.to_owned()
        };
        return (url, None);
    }

    let (base, query) = match raw.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (raw, None),
    };

    let (sqlx_base, path) = if let Some(rest) = base.strip_prefix("sqlite:////") {
        // Python absolute URL: sqlite:////var/lib/ma3.db
        let path = PathBuf::from(format!("/{rest}"));
        (format!("sqlite:///{rest}"), Some(path))
    } else if let Some(rest) = base.strip_prefix("sqlite:///") {
        // Python relative URL: sqlite:///./data/ma3.db
        let path = PathBuf::from(rest);
        (format!("sqlite://{rest}"), Some(path))
    } else if let Some(rest) = base.strip_prefix("sqlite://") {
        // Native SQLx relative form.
        let path = PathBuf::from(rest);
        if rest.is_empty() {
            (base.to_owned(), None)
        } else {
            (base.to_owned(), Some(path))
        }
    } else {
        return (raw.to_owned(), None);
    };

    let mut url = sqlx_base;
    match query {
        Some(query) => {
            url.push('?');
            url.push_str(query);
            if !query.split('&').any(|p| p == "mode=rwc" || p.starts_with("mode=")) {
                url.push_str("&mode=rwc");
            }
        }
        None => url.push_str("?mode=rwc"),
    }
    (url, path)
}

impl Database {
    pub async fn connect(url: &SecretString) -> Result<Self> {
        DRIVERS.call_once(sqlx::any::install_default_drivers);
        let raw = url.expose_secret();
        let backend = if raw.starts_with("sqlite:") {
            Backend::Sqlite
        } else {
            Backend::Postgres
        };

        let normalized = if backend == Backend::Sqlite {
            let (normalized, path) = normalize_sqlite_url(raw);
            if let Some(parent) = path
                .as_deref()
                .and_then(std::path::Path::parent)
                .filter(|p| !p.as_os_str().is_empty())
            {
                tokio::fs::create_dir_all(parent).await.with_context(|| {
                    format!("cannot create database directory {}", parent.display())
                })?;
            }
            normalized
        } else {
            raw.to_owned()
        };

        let options = sqlx::any::AnyConnectOptions::from_str(&normalized)
            .context("invalid database connection options")?;
        let max_connections = if normalized.contains(":memory:") || normalized.contains("mode=memory") {
            1
        } else {
            8
        };

        let pool = AnyPoolOptions::new()
            .max_connections(max_connections)
            .acquire_timeout(Duration::from_secs(10))
            .after_connect(move |conn, _meta| {
                Box::pin(async move {
                    if backend == Backend::Sqlite {
                        // Applies to every pooled connection, not just the first.
                        conn.execute("PRAGMA busy_timeout=10000").await?;
                        conn.execute("PRAGMA foreign_keys=ON").await?;
                    }
                    Ok(())
                })
            })
            .connect_with(options)
            .await
            .context("database connection failed")?;

        if backend == Backend::Sqlite && !normalized.contains(":memory:") {
            sqlx::query("PRAGMA journal_mode=WAL")
                .execute(&pool)
                .await
                .context("cannot enable SQLite WAL mode")?;
            sqlx::query("PRAGMA synchronous=NORMAL").execute(&pool).await?;
        }

        Ok(Self { pool, backend })
    }

    pub fn s(&self) -> &'static str {
        match self.backend {
            Backend::Sqlite => "sqlite",
            Backend::Postgres => "postgresql",
        }
    }

    /// Convert `?` placeholders to `$1..$n` for PostgreSQL while leaving string
    /// literals, quoted identifiers and doubled quotes untouched.
    pub fn sql(&self, query: &str) -> String {
        if self.backend == Backend::Sqlite {
            return query.into();
        }
        let mut output = String::with_capacity(query.len() + 8);
        let mut quote = None;
        let mut index = 0;
        let mut chars = query.chars().peekable();
        while let Some(c) = chars.next() {
            if let Some(q) = quote {
                output.push(c);
                if c == q {
                    if chars.peek() == Some(&q) {
                        output.push(chars.next().unwrap());
                    } else {
                        quote = None;
                    }
                }
            } else if c == '\'' || c == '"' {
                quote = Some(c);
                output.push(c);
            } else if c == '?' {
                index += 1;
                output.push('$');
                output.push_str(&index.to_string());
            } else {
                output.push(c);
            }
        }
        output
    }

    pub fn clock_ms_sql(&self) -> &'static str {
        match self.backend {
            Backend::Postgres => {
                "SELECT CAST(FLOOR(EXTRACT(EPOCH FROM clock_timestamp()) * 1000) AS BIGINT)"
            }
            Backend::Sqlite => "SELECT CAST((julianday('now') - 2440587.5) * 86400000 AS BIGINT)",
        }
    }

    pub fn blob_type(&self) -> &'static str {
        match self.backend {
            Backend::Sqlite => "BLOB NOT NULL",
            Backend::Postgres => "BYTEA NOT NULL",
        }
    }

    pub fn json_type(&self) -> &'static str {
        match self.backend {
            Backend::Sqlite => "TEXT NOT NULL",
            Backend::Postgres => "JSONB NOT NULL",
        }
    }

    pub async fn column_exists(&self, table: &str, column: &str) -> Result<bool> {
        match self.backend {
            Backend::Sqlite => {
                let rows = sqlx::query(&self.sql(&format!("PRAGMA table_info({table})")))
                    .fetch_all(&self.pool)
                    .await?;
                use sqlx::Row;
                Ok(rows.iter().any(|row| {
                    matches!(row.try_get::<String, _>("name"), Ok(name) if name == column)
                }))
            }
            Backend::Postgres => {
                let exists: Option<i64> = sqlx::query_scalar(
                    "SELECT 1 FROM information_schema.columns \
                     WHERE table_schema = current_schema() AND table_name = $1 AND column_name = $2",
                )
                .bind(table)
                .bind(column)
                .fetch_optional(&self.pool)
                .await?;
                Ok(exists.is_some())
            }
        }
    }

    pub async fn add_column_if_missing(
        &self,
        table: &str,
        column: &str,
        definition: &str,
    ) -> Result<()> {
        if !self.column_exists(table, column).await? {
            sqlx::query(&format!(
                "ALTER TABLE {table} ADD COLUMN {column} {definition}"
            ))
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_sqlite_relative_url_is_normalized() {
        let (url, path) = normalize_sqlite_url("sqlite:///./data/ma3.db");
        assert_eq!(url, "sqlite://./data/ma3.db?mode=rwc");
        assert_eq!(path.unwrap(), PathBuf::from("./data/ma3.db"));
    }

    #[test]
    fn python_sqlite_absolute_url_is_normalized() {
        let (url, path) = normalize_sqlite_url("sqlite:////var/lib/ma3.db");
        assert_eq!(url, "sqlite:///var/lib/ma3.db?mode=rwc");
        assert_eq!(path.unwrap(), PathBuf::from("/var/lib/ma3.db"));
    }

    #[test]
    fn sqlite_memory_is_preserved() {
        let (url, path) = normalize_sqlite_url("sqlite:///:memory:");
        assert_eq!(url, "sqlite::memory:");
        assert!(path.is_none());
    }

    #[tokio::test]
    async fn sqlite_relative_url_opens_python_compatible_path() {
        let directory = tempfile::tempdir().unwrap();
        let previous = std::env::current_dir().unwrap();
        // Keep CWD manipulation in a single test to avoid cross-test races.
        std::env::set_current_dir(directory.path()).unwrap();
        let db = Database::connect(&SecretString::from("sqlite:///./nested/ma3.db".to_owned()))
            .await
            .unwrap();
        assert!(directory.path().join("nested/ma3.db").exists());
        sqlx::query("CREATE TABLE probe (id INTEGER)").execute(&db.pool).await.unwrap();
        std::env::set_current_dir(previous).unwrap();
    }

    #[tokio::test]
    async fn busy_timeout_applies_to_every_pooled_connection() {
        let directory = tempfile::tempdir().unwrap();
        let url = SecretString::from(format!(
            "sqlite:///{}",
            directory.path().join("busy.db").display()
        ));
        let db = Database::connect(&url).await.unwrap();
        let mut connections = Vec::new();
        for _ in 0..4 {
            let mut conn = db.pool.acquire().await.unwrap();
            let timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
            assert_eq!(timeout, 10000);
            connections.push(conn);
        }
    }

    #[tokio::test]
    async fn postgres_parameter_markers_preserve_quoted_values() {
        let mut db = Database::connect(&SecretString::from("sqlite::memory:".to_owned()))
            .await
            .unwrap();
        db.backend = Backend::Postgres;
        assert_eq!(
            db.sql("SELECT '?', ?, 'it''s?', \"?\", ?"),
            "SELECT '?', $1, 'it''s?', \"?\", $2"
        );
    }
}
