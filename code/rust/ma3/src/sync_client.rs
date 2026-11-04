//! Rust client sync/runtime preserving the Scheme B manifest/state contract.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const DEFAULTS: &[(&str, &str)] = &[
    ("agent-onboarding.md", "ma3-agent-onboarding.md"),
    ("connect.md", "connect.md"),
    ("templates/ma3-agent-policy.mdc", "policy/ma3-agent-policy.mdc"),
    ("templates/ma3-client.env.example", "templates/ma3-client.env.example"),
    ("skills/ma3/SKILL.md", "skills/ma3/SKILL.md"),
    ("mcp-tools.json", "mcp-tools.json"),
    ("scripts/sync_ma3_client.sh", "bin/sync_ma3_client.sh"),
    ("scripts/sync_ma3_client.py", "bin/sync_ma3_client.py"),
    ("lib/ma3_sync_core.py", "lib/ma3_sync_core.py"),
];

fn state_path(install_dir: &Path, override_path: Option<&Path>) -> PathBuf {
    override_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| install_dir.join("ma3-client.json"))
}

fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn destination(install_dir: &Path, manifest_path: &str) -> Result<PathBuf> {
    let relative = Path::new(manifest_path);
    ensure!(
        !relative.is_absolute()
            && !relative
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_))),
        "manifest path escapes installation directory: {manifest_path}"
    );
    let dest = DEFAULTS
        .iter()
        .find(|(path, _)| *path == manifest_path)
        .map(|(_, dest)| install_dir.join(dest))
        .unwrap_or_else(|| install_dir.join(relative));
    ensure!(
        dest.components().all(|part| !matches!(part, std::path::Component::ParentDir)),
        "manifest destination escapes installation directory: {manifest_path}"
    );
    Ok(dest)
}

async fn fetch(base: &str, path: &str) -> Result<Vec<u8>> {
    const MAX_ASSET: usize = 16 * 1024 * 1024;
    ensure!(
        path.starts_with('/') && !path.contains("..") && !path.contains('\\'),
        "manifest URL must be a same-origin absolute path: {path}"
    );
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let response = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .get(&url)
        .send()
        .await
        .with_context(|| format!("GET {path} failed"))?;
    ensure!(response.status().is_success(), "GET {path} returned HTTP {}", response.status().as_u16());
    if response.content_length().is_some_and(|length| length > MAX_ASSET as u64) {
        bail!("asset {path} exceeds size limit");
    }
    let bytes = response.bytes().await?;
    ensure!(bytes.len() <= MAX_ASSET, "asset {path} exceeds size limit");
    Ok(bytes.to_vec())
}

fn expand_value(value: &str, env: &BTreeMap<String, String>) -> String {
    let mut fallback = env.clone();
    if !fallback.contains_key("HOME") {
        if let Ok(home) = std::env::var("HOME") {
            fallback.insert("HOME".to_owned(), home);
        }
    }
    let value = value.trim().trim_matches('"').trim_matches('\'');
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '$' {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        let mut cursor = index + 1;
        let braced = chars.get(cursor) == Some(&'{');
        if braced {
            cursor += 1;
        }
        let name_start = cursor;
        while cursor < chars.len() && (chars[cursor].is_ascii_alphanumeric() || chars[cursor] == '_') {
            cursor += 1;
        }
        let name: String = chars[name_start..cursor].iter().collect();
        if braced {
            if chars.get(cursor) == Some(&'}') {
                cursor += 1;
            } else {
                out.push('$');
                index += 1;
                continue;
            }
        }
        match fallback.get(&name) {
            Some(replacement) if !name.is_empty() => out.push_str(replacement),
            _ => out.extend(&chars[index..cursor]),
        }
        index = cursor;
    }
    out
}

pub fn load_env() -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    let config = std::env::var("MA3_CLIENT_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(env.get("HOME").cloned().unwrap_or_default()).join(".ma3/ma3-client.env")
        });
    if let Ok(text) = std::fs::read_to_string(config) {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || !line.contains('=') {
                continue;
            }
            let (key, value) = line.split_once('=').unwrap();
            let key = key.trim();
            if key.is_empty() || env.contains_key(key) {
                continue;
            }
            env.insert(key.to_owned(), expand_value(value, &env));
        }
    }
    env
}

pub async fn sync_from_env(
    base_override: Option<&str>,
    install_override: Option<&str>,
    state_override: Option<&str>,
    force: bool,
) -> Result<Value> {
    let env = load_env();
    let install = install_override
        .map(PathBuf::from)
        .or_else(|| env.get("MA3_CLIENT_INSTALL_DIR").map(PathBuf::from))
        .unwrap_or_else(|| {
            PathBuf::from(env.get("HOME").cloned().unwrap_or_default()).join(".ma3")
        });
    let state = state_override
        .map(PathBuf::from)
        .or_else(|| env.get("MA3_CLIENT_STATE").map(PathBuf::from))
        .unwrap_or_else(|| install.join("ma3-client.json"));
    let base = base_override
        .map(str::to_owned)
        .or_else(|| env.get("MA3_BASE_URL").cloned())
        .or_else(|| env.get("MA3_PUBLIC_BASE_URL").cloned())
        .unwrap_or_else(|| "http://127.0.0.1:8000".to_owned());
    let mut overrides = BTreeMap::new();
    for (manifest, env_key) in [
        ("agent-onboarding.md", "MA3_ONBOARDING_REL"),
        ("templates/ma3-agent-policy.mdc", "MA3_POLICY_REL"),
        ("skills/ma3/SKILL.md", "MA3_SKILL_REL"),
        ("mcp-tools.json", "MA3_MCP_TOOLS_REL"),
    ] {
        if let Some(value) = env.get(env_key) {
            overrides.insert(manifest.to_owned(), value.clone());
        }
    }
    sync_internal(&base, &install, Some(&state), force, &overrides).await
}

pub async fn check_from_env(
    base_override: Option<&str>,
    install_override: Option<&str>,
    state_override: Option<&str>,
) -> Result<Value> {
    let env = load_env();
    let install = install_override
        .map(PathBuf::from)
        .or_else(|| env.get("MA3_CLIENT_INSTALL_DIR").map(PathBuf::from))
        .unwrap_or_else(|| {
            PathBuf::from(env.get("HOME").cloned().unwrap_or_default()).join(".ma3")
        });
    let state = state_override
        .map(PathBuf::from)
        .or_else(|| env.get("MA3_CLIENT_STATE").map(PathBuf::from))
        .unwrap_or_else(|| install.join("ma3-client.json"));
    let base = base_override
        .map(str::to_owned)
        .or_else(|| env.get("MA3_BASE_URL").cloned())
        .or_else(|| env.get("MA3_PUBLIC_BASE_URL").cloned())
        .unwrap_or_else(|| "http://127.0.0.1:8000".to_owned());
    check(&base, &install, Some(&state)).await
}

pub async fn sync(
    base: &str,
    install_dir: &Path,
    state_override: Option<&Path>,
    force: bool,
) -> Result<Value> {
    sync_internal(base, install_dir, state_override, force, &BTreeMap::new()).await
}

async fn sync_internal(
    base: &str,
    install_dir: &Path,
    state_override: Option<&Path>,
    force: bool,
    overrides: &BTreeMap<String, String>,
) -> Result<Value> {
    let manifest: Value = serde_json::from_slice(&fetch(base, "/client/manifest.json").await?)
        .context("manifest is not JSON")?;
    let state_file = state_path(install_dir, state_override);
    let old_state: Option<Value> = std::fs::read(&state_file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let old_hashes: BTreeMap<String, String> = old_state
        .as_ref()
        .and_then(|state| state.get("files"))
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let mut files = serde_json::Map::new();
    let mut updated = Vec::new();
    let mut mcp_hash_changed = old_state.is_none();
    for item in manifest.get("files").and_then(Value::as_array).cloned().unwrap_or_default() {
        let Some(path) = item.get("path").and_then(Value::as_str) else { continue };
        let Some(url) = item.get("url").and_then(Value::as_str) else { continue };
        let expected = item
            .get("sha256")
            .and_then(Value::as_str)
            .context("manifest file missing sha256")?;
        files.insert(path.to_owned(), json!(expected));
        if !force && old_hashes.get(path) == Some(&expected.to_owned()) {
            continue;
        }
        let bytes = fetch(base, url).await?;
        let actual = sha256(&bytes);
        ensure!(actual == expected, "sha256 mismatch for {path}");
        if path == "mcp-tools.json" && old_hashes.get(path) != Some(&expected.to_owned()) {
            mcp_hash_changed = true;
        }
        let dest = if let Some(relative) = overrides.get(path) {
            destination(install_dir, relative)?
        } else {
            destination(install_dir, path)?
        };
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&dest, &bytes).await?;
        if path.ends_with(".sh") {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut permissions = tokio::fs::metadata(&dest).await?.permissions();
                permissions.set_mode(permissions.mode() | 0o111);
                tokio::fs::set_permissions(&dest, permissions).await?;
            }
        }
        updated.push(path.to_owned());
    }
    let state = json!({
        "base_url": base,
        "skill_bundle_version": manifest.get("skill_bundle_version").cloned().unwrap_or(json!("1.6.1")),
        "tool_schema_version": manifest.get("tool_schema_version").cloned().unwrap_or(json!("ma3.mcp.v2")),
        "sync_tooling_version": manifest.get("sync_tooling_version").cloned().unwrap_or(json!("1.0.0")),
        "synced_at": chrono::Utc::now().to_rfc3339(),
        "files": files,
        "mcp_reload_required": mcp_hash_changed,
    });
    if let Some(parent) = state_file.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&state_file, format!("{}\n", serde_json::to_string_pretty(&state)?)).await?;
    Ok(json!({
        "state_path": state_file,
        "updated": updated,
        "skill_bundle_version": state["skill_bundle_version"],
        "tool_schema_version": state["tool_schema_version"],
    }))
}

pub async fn check(
    base: &str,
    install_dir: &Path,
    state_override: Option<&Path>,
) -> Result<Value> {
    let manifest: Value = serde_json::from_slice(&fetch(base, "/client/manifest.json").await?)
        .context("manifest is not JSON")?;
    let state_file = state_path(install_dir, state_override);
    let state: Option<Value> = std::fs::read(&state_file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let Some(state) = state else {
        return Ok(json!({"state_path": state_file, "update_required": true, "reason": "missing_state"}));
    };
    let remote_skill = manifest.get("skill_bundle_version").and_then(Value::as_str).unwrap_or("0.0.0");
    let remote_tool = manifest.get("tool_schema_version").and_then(Value::as_str).unwrap_or("ma3.mcp.v0");
    let local_skill = state.get("skill_bundle_version").and_then(Value::as_str).unwrap_or("0.0.0");
    let local_tool = state.get("tool_schema_version").and_then(Value::as_str).unwrap_or("ma3.mcp.v0");
    let remote_files = manifest
        .get("files")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| Some((item.get("path")?.as_str()?.to_owned(), item.get("sha256")?.as_str()?.to_owned())))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    let local_files = state
        .get("files")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    const TOOLING_PATHS: &[&str] = &[
        "scripts/sync_ma3_client.sh",
        "scripts/sync_ma3_client.py",
        "lib/ma3_sync_core.py",
    ];
    let bundle_changed = remote_files.iter().any(|(path, sha)| {
        path != "mcp-tools.json"
            && !TOOLING_PATHS.contains(&path.as_str())
            && !path.ends_with("ma3-client.env.example")
            && local_files.get(path) != Some(sha)
    });
    let tool_hash_changed = remote_files.get("mcp-tools.json") != local_files.get("mcp-tools.json");
    let tooling_update = TOOLING_PATHS
        .iter()
        .any(|path| remote_files.get(*path) != local_files.get(*path));
    let policy_refresh = local_skill != remote_skill || bundle_changed;
    let mcp_reload = local_tool != remote_tool || tool_hash_changed;
    Ok(json!({
        "state_path": state_file,
        "policy_refresh_required": policy_refresh,
        "mcp_reload_required": mcp_reload,
        "tooling_update_required": tooling_update,
        "update_required": policy_refresh || mcp_reload || tooling_update,
        "local": {"skill_bundle_version": local_skill, "tool_schema_version": local_tool},
        "remote": {"skill_bundle_version": remote_skill, "tool_schema_version": remote_tool},
    }))
}

// ------------------------------------------------------------- gate runtime

fn gate_state_path(session: &str, state_dir: &Path) -> PathBuf {
    let safe: String = session
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') { ch } else { '_' })
        .collect();
    state_dir.join(format!("{safe}.json"))
}

fn gate_log(entry: Value) {
    use std::io::Write;
    let path = std::env::var("MA3_HOOK_LOG")
        .ok()
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default())
                .join(".ma3/logs/hooks.jsonl")
        });
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{}", entry);
    }
}

fn gate_is_read_only(command: &str) -> bool {
    const READ_ONLY: &[&str] = &[
        "ls", "cat", "head", "tail", "find", "tree", "git status", "git diff", "grep",
        "pwd", "echo", "python3 -c", "wc ", "stat ",
    ];
    let cmd = command.trim().to_ascii_lowercase();
    READ_ONLY.iter().any(|prefix| {
        cmd.strip_prefix(prefix).is_some_and(|rest| {
            rest.chars()
                .next()
                .is_none_or(|next| !next.is_ascii_alphanumeric() && next != '_')
        })
    })
}

fn gate_is_mutating(command: &str) -> bool {
    let cmd = command.trim();
    if cmd.is_empty() {
        return false;
    }
    !gate_is_read_only(cmd)
}

fn gate_preview(command: &str) -> String {
    const LIMIT: usize = 200;
    if command.len() <= LIMIT {
        return command.to_owned();
    }
    let mut end = LIMIT;
    while end > 0 && !command.is_char_boundary(end) {
        end -= 1;
    }
    command[..end].to_owned()
}

pub fn run_gate() -> i32 {
    use std::io::Read;
    let mut raw = String::new();
    if std::io::stdin().read_to_string(&mut raw).is_err() {
        println!("{}", json!({"permission":"allow"}));
        return 0;
    }
    let payload: Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(_) => {
            gate_log(json!({"event":"unknown","result":"fail_open_allow","error":"bad_json"}));
            println!("{}", json!({"permission":"allow"}));
            return 0;
        }
    };
    let event = std::env::var("CURSOR_HOOK_EVENT")
        .ok()
        .or_else(|| payload.get("hook_event_name").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    let session = ["session_id", "conversation_id", "sessionId", "conversationId"]
        .iter()
        .find_map(|key| payload.get(*key).and_then(Value::as_str))
        .unwrap_or("unknown");
    let state_dir = std::env::var("MA3_HOOK_STATE_DIR")
        .ok()
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default())
                .join(".ma3/session-state")
        });
    let state_path = gate_state_path(session, &state_dir);
    let mut state: Value = std::fs::read(&state_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| json!({"context_called": false, "denied_once": false}));
    let allow = || {
        println!("{}", json!({"permission":"allow"}));
        0
    };
    let after_mcp = event == "afterMCPExecution"
        || event == "postToolUse"
        || event.to_ascii_lowercase().contains("mcp")
        || (!payload.get("command").is_some() && payload.get("tool_name").is_some());
    if after_mcp {
        let tool = payload
            .get("tool_name")
            .or_else(|| payload.get("tool"))
            .or_else(|| payload.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if tool.to_ascii_lowercase().contains("ma3_context") {
            state["context_called"] = json!(true);
            state["updated_at"] = json!(chrono::Utc::now().timestamp());
            let _ = std::fs::create_dir_all(&state_dir);
            let _ = std::fs::write(&state_path, serde_json::to_vec(&state).unwrap_or_default());
            gate_log(json!({"event":"afterMCPExecution","session":session,"result":"context_marked","tool":tool}));
        }
        return allow();
    }
    let command = payload.get("command").and_then(Value::as_str).unwrap_or("");
    let preview = gate_preview(command);
    if state["context_called"].as_bool().unwrap_or(false) {
        gate_log(json!({"event":"beforeShellExecution","session":session,"result":"allow_context_ok","command":preview}));
        return allow();
    }
    if !gate_is_mutating(command) {
        gate_log(json!({"event":"beforeShellExecution","session":session,"result":"allow_readonly","command":preview}));
        return allow();
    }
    if state["denied_once"].as_bool().unwrap_or(false) {
        gate_log(json!({"event":"beforeShellExecution","session":session,"result":"allow_after_deny_once","command":preview}));
        return allow();
    }
    state["denied_once"] = json!(true);
    state["updated_at"] = json!(chrono::Utc::now().timestamp());
    let _ = std::fs::create_dir_all(&state_dir);
    let _ = std::fs::write(&state_path, serde_json::to_vec(&state).unwrap_or_default());
    gate_log(json!({"event":"beforeShellExecution","session":session,"result":"deny_once","command":preview}));
    println!("{}", json!({
        "permission": "deny",
        "user_message": "ma3 policy: call ma3_context before mutating commands.",
        "agent_message": "Stop: call ma3_context with a real problem/target before this mutating shell command. This is a one-time deny; after you call ma3_context, mutating commands will be allowed."
    }));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_preview_never_splits_utf8() {
        let command = format!("touch {}", "汉".repeat(100));
        let preview = gate_preview(&command);
        assert!(preview.len() <= 200);
        assert!(preview.is_char_boundary(preview.len()));
        assert!(command.starts_with(&preview));
    }

    #[test]
    fn gate_preview_keeps_short_commands_intact() {
        assert_eq!(gate_preview("ls -la"), "ls -la");
    }

    #[test]
    fn gate_classifies_read_only_and_mutating_commands() {
        assert!(!gate_is_mutating("ls -la"));
        assert!(!gate_is_mutating("git status --short"));
        assert!(!gate_is_mutating("echo hello"));
        assert!(gate_is_mutating("touch file"));
        assert!(gate_is_mutating("touch 汉子"));
        assert!(gate_is_mutating("curl https://example.invalid"));
        assert!(!gate_is_mutating(""));
    }

    #[test]
    fn expand_value_supports_bare_and_braced_variables() {
        let mut env = BTreeMap::new();
        env.insert("HOME".to_owned(), "/home/agent".to_owned());
        env.insert("MA3_CLIENT_INSTALL_DIR".to_owned(), "/home/agent/.ma3".to_owned());
        assert_eq!(
            expand_value("$MA3_CLIENT_INSTALL_DIR/bin", &env),
            "/home/agent/.ma3/bin"
        );
        assert_eq!(
            expand_value("\"${HOME}/.ma3/ma3-client.env\"", &env),
            "/home/agent/.ma3/ma3-client.env"
        );
    }
}
