//! CLI exit-status coverage for `ma3 eval` (phase 3).

use std::process::Command;

use sqlx::PgPool;

async fn database_url(pool: &PgPool) -> String {
    let name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(pool)
        .await
        .unwrap();
    let base = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let mut url = url::Url::parse(&base).expect("valid DATABASE_URL");
    url.set_path(&format!("/{name}"));
    url.to_string()
}

fn run_eval(database_url: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ma3"))
        .arg("eval")
        .args(args)
        .env("DATABASE_URL", database_url)
        .env_remove("MA3_DATABASE_URL")
        .output()
        .expect("run ma3 eval")
}

async fn seed_case(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO users (id, public_id, display_name) \
         VALUES ('user:cli', 'u_cli', 'cli') ON CONFLICT (id) DO NOTHING",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO records \
         (id, space_id, author_id, status, title, summary, outcome, size_bytes, \
          content_hash, search_text, published_at) \
         VALUES ('vk_cli_record', 'commons', 'user:cli', 'published', \
                 'alpha beta gamma record', 'alpha beta gamma conclusion', 'resolved', 64, \
                 'hash-cli', 'alpha beta gamma record alpha beta gamma conclusion', now())",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO search_lab_cases (id, query, expectation, created_by) \
         VALUES ('case_cli', 'alpha beta gamma', 'match', 'user:cli')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO search_judgments \
         (id, case_id, query, record_id, relevance, created_by) \
         VALUES ('judg_cli', 'case_cli', 'alpha beta gamma', 'vk_cli_record', 3, 'user:cli')",
    )
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = false)]
async fn empty_dataset_exits_nonzero(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let url = database_url(&pool).await;
    let output = run_eval(&url, &["--json"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("empty"), "{stderr}");
}

#[sqlx::test(migrations = false)]
async fn valid_report_round_trips_and_old_or_regressed_baselines_fail(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    seed_case(&pool).await;
    let url = database_url(&pool).await;

    let output = run_eval(&url, &["--json"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let run: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(run["format_version"], 1);
    assert!(run["report"]["hit_rate"].as_f64().unwrap() > 0.0);
    let dir = std::env::temp_dir();
    let path = dir.join(format!("ma3-cli-eval-{}.json", std::process::id()));
    std::fs::write(&path, &stdout).unwrap();

    let same = run_eval(&url, &["--baseline", path.to_str().unwrap()]);
    assert!(same.status.success(), "{same:?}");

    // An old bare EvalReport is not a versioned report.
    let old = dir.join(format!("ma3-cli-old-{}.json", std::process::id()));
    std::fs::write(&old, r#"{"mean_ndcg5":1.0,"hit_rate":1.0}"#).unwrap();
    let old_output = run_eval(&url, &["--baseline", old.to_str().unwrap()]);
    assert!(!old_output.status.success());
    let stderr = String::from_utf8_lossy(&old_output.stderr);
    assert!(stderr.contains("rebuild the baseline"), "{stderr}");

    // A real, deterministic regression on unchanged data: turning off the
    // trigram channel leaves this lowercase query with no retrieval channel.
    let regressed_output = run_eval(
        &url,
        &["--baseline", path.to_str().unwrap(), "--trigram", "false"],
    );
    assert_eq!(
        regressed_output.status.code(),
        Some(2),
        "{regressed_output:?}"
    );
    let stderr = String::from_utf8_lossy(&regressed_output.stderr);
    assert!(stderr.contains("regression:"), "{stderr}");

    // Malformed metrics are rejected separately, without pretending that a
    // 1.5 metric is a legitimate ranking regression.
    let mut malformed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    malformed["report"]["mean_ndcg5"] = serde_json::json!(1.5);
    let malformed_path = dir.join(format!("ma3-cli-malformed-{}.json", std::process::id()));
    std::fs::write(&malformed_path, serde_json::to_vec(&malformed).unwrap()).unwrap();
    let malformed_output = run_eval(&url, &["--baseline", malformed_path.to_str().unwrap()]);
    assert_eq!(
        malformed_output.status.code(),
        Some(2),
        "{malformed_output:?}"
    );
    let stderr = String::from_utf8_lossy(&malformed_output.stderr);
    assert!(stderr.contains("invalid comparison"), "{stderr}");
    assert!(stderr.contains("[0, 1]"), "{stderr}");

    // A truncated baseline that keeps complete=true must not pass just from
    // the retained flags.
    let mut truncated: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    truncated["report"]["queries"] = serde_json::json!([]);
    let truncated_path = dir.join(format!("ma3-cli-truncated-{}.json", std::process::id()));
    std::fs::write(&truncated_path, serde_json::to_vec(&truncated).unwrap()).unwrap();
    let truncated_output = run_eval(&url, &["--baseline", truncated_path.to_str().unwrap()]);
    assert_eq!(
        truncated_output.status.code(),
        Some(2),
        "{truncated_output:?}"
    );
    let stderr = String::from_utf8_lossy(&truncated_output.stderr);
    assert!(stderr.contains("invalid comparison"), "{stderr}");
    assert!(stderr.contains("case count"), "{stderr}");

    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(old);
    let _ = std::fs::remove_file(malformed_path);
    let _ = std::fs::remove_file(truncated_path);
}
