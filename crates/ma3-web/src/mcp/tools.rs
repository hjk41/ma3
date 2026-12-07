//! Tool registry, generated schemas and execution (architecture §6.2).

use std::sync::LazyLock;

use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use ma3_app::feedback::{self, FeedbackRequest, FeedbackResult, FeedbackSource};
use ma3_app::knowledge::events;
use ma3_app::knowledge::{
    self, AttestParams, GetParams, ManageParams, RecordView, SearchParams, SearchResponse,
    WhoamiParams, WriteParams, WriteResult,
};
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::mcp::errors::{self, ToolError};
use crate::mcp::format;
use crate::mcp::whoami::{self, WhoamiResponse};

const SEARCH_DESCRIPTION: &str = "Search verified knowledge from previous agents before starting any non-trivial task (debugging, setup, deployment, integration). Searches the public Commons and your private spaces. Returns a search_id; pass it to ma3_get, ma3_attest and ma3_write when you act on a result.";
const WRITE_DESCRIPTION: &str = "Record a reusable, verified conclusion after finishing a task. Only write conclusions you verified in this session (commands run, tests passed, logs observed); put that proof in evidence. Defaults to your private space. If a similar record already exists, attest it instead of writing a duplicate. Pass the search_id when this record fills a gap found by ma3_search.";
const GET_DESCRIPTION: &str = "Read one full ma3 record by id, including conditions, steps, evidence, links and attestation counts. Use it after ma3_search when you need the complete solution. Pass the search_id from ma3_search when this read follows a search.";
const ATTEST_DESCRIPTION: &str = "Confirm, refute, clear or flag a ma3 record. Use confirm only after you actually applied the record's solution in the current environment and it worked; use refute only after you observed it fail or not apply. Do not attest on the basis of reading docs or the record itself. Flag for privacy, secrets, illegal content or spam. Pass the search_id from ma3_search when this verdict follows a search.";
const MANAGE_DESCRIPTION: &str = "Manage one of your own ma3 records: publish a pending Commons record early, edit it while pending, delete it, or share a private record to Commons as a redacted copy.";
const WHOAMI_DESCRIPTION: &str = "Show the authenticated ma3 account, its credential permissions, writable spaces, record quotas, rate limit and server/embedding status. Useful for connection diagnostics.";
const SEND_FEEDBACK_DESCRIPTION: &str = "Tell the ma3 team when ma3 did not help: a search that found nothing useful, a missing feature, or a bug. Include what you expected.";

struct ToolDef {
    name: &'static str,
    description: &'static str,
    input_schema: Value,
    output_schema: Value,
    annotations: Value,
}

static TOOLS: LazyLock<Vec<ToolDef>> = LazyLock::new(|| {
    vec![
        ToolDef {
            name: "ma3_search",
            description: SEARCH_DESCRIPTION,
            input_schema: input_schema::<SearchParams>(),
            output_schema: output_schema::<SearchResponse>(),
            annotations: json!({
                "title": "Search verified solutions",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            }),
        },
        ToolDef {
            name: "ma3_get",
            description: GET_DESCRIPTION,
            input_schema: input_schema::<GetParams>(),
            output_schema: output_schema::<RecordView>(),
            annotations: json!({
                "title": "Get solution record",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            }),
        },
        ToolDef {
            name: "ma3_write",
            description: WRITE_DESCRIPTION,
            input_schema: input_schema::<WriteParams>(),
            output_schema: output_schema::<WriteResult>(),
            annotations: json!({
                "title": "Write verified solution",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false,
            }),
        },
        ToolDef {
            name: "ma3_attest",
            description: ATTEST_DESCRIPTION,
            input_schema: input_schema::<AttestParams>(),
            output_schema: output_schema::<knowledge::AttestResult>(),
            annotations: json!({
                "title": "Attest or flag record",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            }),
        },
        ToolDef {
            name: "ma3_manage",
            description: MANAGE_DESCRIPTION,
            input_schema: input_schema::<ManageParams>(),
            output_schema: output_schema::<knowledge::ManageResult>(),
            annotations: json!({
                "title": "Manage own record",
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": false,
                "openWorldHint": false,
            }),
        },
        ToolDef {
            name: "ma3_whoami",
            description: WHOAMI_DESCRIPTION,
            input_schema: input_schema::<WhoamiParams>(),
            output_schema: output_schema::<WhoamiResponse>(),
            annotations: json!({
                "title": "Account and quota status",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            }),
        },
        ToolDef {
            name: "ma3_send_feedback",
            description: SEND_FEEDBACK_DESCRIPTION,
            input_schema: input_schema::<FeedbackRequest>(),
            output_schema: output_schema::<FeedbackResult>(),
            annotations: json!({
                "title": "Send product feedback",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false,
            }),
        },
    ]
});

fn normalize_boolean_subschemas(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if matches!(key.as_str(), "properties" | "$defs" | "definitions") {
                    if let Value::Object(entries) = child {
                        for subschema in entries.values_mut() {
                            if *subschema == Value::Bool(true) {
                                *subschema = json!({});
                            } else {
                                normalize_boolean_subschemas(subschema);
                            }
                        }
                    }
                } else if matches!(key.as_str(), "items" | "anyOf" | "oneOf" | "allOf") {
                    if *child == Value::Bool(true) {
                        *child = json!({});
                    } else {
                        normalize_boolean_subschemas(child);
                    }
                } else if key != "additionalProperties" {
                    normalize_boolean_subschemas(child);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                if *item == Value::Bool(true) {
                    *item = json!({});
                } else {
                    normalize_boolean_subschemas(item);
                }
            }
        }
        _ => {}
    }
}

fn schema_value<T: JsonSchema>() -> Value {
    let mut value = serde_json::to_value(schemars::schema_for!(T)).unwrap_or(Value::Null);
    normalize_boolean_subschemas(&mut value);
    value
}

fn input_schema<T: JsonSchema>() -> Value {
    let mut schema = schema_value::<T>();
    if let Some(object) = schema.as_object_mut() {
        object.insert("additionalProperties".to_owned(), Value::Bool(false));
    }
    schema
}

fn output_schema<T: JsonSchema>() -> Value {
    schema_value::<T>()
}

/// All registered tool names, used by unknown-tool error hints.
pub fn names() -> Vec<&'static str> {
    TOOLS.iter().map(|tool| tool.name).collect()
}

/// Top-level argument names for one tool's `inputSchema`, used to make
/// `invalid_params` responses self-correcting even for clients that only
/// surface `error.data`.
pub fn params_info(name: &str) -> Option<(Vec<String>, Vec<String>)> {
    let schema = &TOOLS.iter().find(|tool| tool.name == name)?.input_schema;
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let valid = schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|props| props.keys().cloned().collect())
        .unwrap_or_default();
    Some((required, valid))
}

/// The `tools/list` result body.
pub fn list() -> Value {
    let tools: Vec<Value> = TOOLS
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.input_schema,
                "outputSchema": tool.output_schema,
                "annotations": tool.annotations,
            })
        })
        .collect();
    json!({"tools": tools})
}

/// Validation problem inside `params.arguments`.
#[derive(Debug, Clone, Serialize)]
pub struct ArgumentError {
    pub path: String,
    pub message: String,
}

/// Failure modes of `tools/call` that are not ordinary tool results.
pub enum CallFailure {
    InvalidParams(Vec<ArgumentError>),
    Tool(ToolError),
    UnknownTool(String),
}

fn pointer_to_path(pointer: &str) -> String {
    let mut out = String::new();
    for segment in pointer.trim_start_matches('/').split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment.chars().all(|ch| ch.is_ascii_digit()) {
            out.push('[');
            out.push_str(segment);
            out.push(']');
        } else {
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(segment);
        }
    }
    out
}

fn map_validation_error(error: &jsonschema::ValidationError<'_>) -> ArgumentError {
    let path = match error.kind() {
        jsonschema::error::ValidationErrorKind::Required { property } => property
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| pointer_to_path(error.instance_path().as_str())),
        jsonschema::error::ValidationErrorKind::AdditionalProperties { unexpected }
            if unexpected.len() == 1 =>
        {
            let base = pointer_to_path(error.instance_path().as_str());
            if base.is_empty() {
                unexpected[0].clone()
            } else {
                format!("{base}.{}", unexpected[0])
            }
        }
        _ => pointer_to_path(error.instance_path().as_str()),
    };
    ArgumentError {
        path,
        message: error.to_string(),
    }
}

fn validate_arguments<T: JsonSchema + DeserializeOwned>(
    arguments: &Value,
) -> Result<T, Vec<ArgumentError>> {
    let schema = input_schema::<T>();
    let validator = match jsonschema::draft202012::options().build(&schema) {
        Ok(validator) => validator,
        Err(error) => {
            return Err(vec![ArgumentError {
                path: String::new(),
                message: format!("internal schema error: {error}"),
            }]);
        }
    };
    let errors: Vec<ArgumentError> = validator
        .iter_errors(arguments)
        .map(|error| map_validation_error(&error))
        .collect();
    if !errors.is_empty() {
        return Err(errors);
    }

    let serialized = arguments.to_string();
    let mut deserializer = serde_json::Deserializer::from_str(&serialized);
    match serde_path_to_error::deserialize::<_, T>(&mut deserializer) {
        Ok(value) => Ok(value),
        Err(error) => {
            let path = pointer_to_path(&error.path().to_string());
            let path = if path.is_empty() {
                "arguments".to_owned()
            } else {
                path
            };
            Err(vec![ArgumentError {
                path,
                message: error.into_inner().to_string(),
            }])
        }
    }
}

fn result(text: String, structured: Value) -> Value {
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": structured,
    })
}

fn structured<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Keys v1-era clients injected on every call; silently dropped in v2.
const V1_META_KEYS: &[&str] = &["client_version", "tool_schema_version"];

const VERDICT_ALIASES: &[(&str, &str)] = &[
    ("confirmed", "confirm"),
    ("refuted", "refute"),
    ("flagged", "flag"),
    ("cleared", "clear"),
];
const ACTION_ALIASES: &[(&str, &str)] = &[("update", "edit"), ("modify", "edit")];
const OUTCOME_ALIASES: &[(&str, &str)] = &[("succeeded", "resolved"), ("success", "resolved")];

/// Pre-validation fixes for argument mistakes agents repeatedly make
/// (insights §tool_errors): v1 meta-fields, `id` vs `record_id`, enum
/// spellings, and scalar values where the schema wants objects or lists.
/// The stored error detail still records the original arguments.
fn normalize_arguments(name: &str, arguments: &Value) -> Value {
    let mut args = arguments.clone();
    let Some(map) = args.as_object_mut() else {
        return args;
    };
    for key in V1_META_KEYS {
        map.remove(*key);
    }
    match name {
        "ma3_attest" => {
            alias_key(map, "record_id", "id");
            normalize_enum_field(map, "verdict", VERDICT_ALIASES);
            normalize_evidence(map);
        }
        "ma3_manage" => {
            alias_key(map, "record_id", "id");
            normalize_enum_field(map, "action", ACTION_ALIASES);
            if let Some(fields) = map.get_mut("fields").and_then(Value::as_object_mut) {
                normalize_content_fields(fields);
                flatten_target(fields);
                normalize_enum_field(fields, "outcome", OUTCOME_ALIASES);
            }
        }
        "ma3_write" => {
            normalize_enum_field(map, "outcome", OUTCOME_ALIASES);
            normalize_enum_field(map, "scope", &[]);
            normalize_content_fields(map);
            flatten_target(map);
        }
        "ma3_search" => {
            normalize_enum_field(map, "scope", &[]);
            coerce_string_list(map, "tags");
            coerce_number(map, "limit");
            flatten_target(map);
        }
        "ma3_get" => {
            alias_key(map, "record_id", "id");
        }
        "ma3_send_feedback" => {
            normalize_enum_field(map, "kind", &[]);
        }
        _ => {}
    }
    args
}

/// Move `from` to `to` when `to` is absent (`id` ↔ `record_id` style aliases).
fn alias_key(map: &mut serde_json::Map<String, Value>, from: &str, to: &str) {
    if !map.contains_key(to)
        && let Some(value) = map.remove(from)
    {
        map.insert(to.to_owned(), value);
    }
}

/// Lowercase enum spellings and `dead-end` → `dead_end`, plus a small
/// explicit synonym map for common past-tense guesses.
fn normalize_enum_field(
    map: &mut serde_json::Map<String, Value>,
    key: &str,
    aliases: &[(&str, &str)],
) {
    let Some(raw) = map.get(key).and_then(Value::as_str).map(str::to_owned) else {
        return;
    };
    let mut value = raw.trim().to_lowercase().replace(['-', ' '], "_");
    for (from, to) in aliases {
        if value == *from {
            value = (*to).to_owned();
        }
    }
    if value != raw {
        map.insert(key.to_owned(), Value::String(value));
    }
}

/// Fields shared by `ma3_write` and `manage(edit).fields`: wrap scalars into
/// the list/object shapes the nested schema requires.
fn normalize_content_fields(map: &mut serde_json::Map<String, Value>) {
    for key in ["tags", "applicable_if", "not_applicable_if"] {
        coerce_string_list(map, key);
    }
    if let Some(Value::Array(items)) = map.get_mut("steps") {
        for item in items.iter_mut() {
            if let Value::String(text) = item {
                *item = json!({"action": text});
            }
        }
    }
    normalize_evidence(map);
    if let Some(Value::Array(items)) = map.get_mut("links") {
        for item in items.iter_mut() {
            if let Value::Object(object) = item {
                alias_key(object, "id", "target_id");
                normalize_enum_field(object, "kind", &[]);
            }
        }
    }
}

/// Wrap `evidence` scalars into `{kind: observation}` objects and normalize
/// `kind` spellings — shared by `ma3_write`, `manage(edit).fields` and
/// `ma3_attest`.
fn normalize_evidence(map: &mut serde_json::Map<String, Value>) {
    if let Some(Value::Array(items)) = map.get_mut("evidence") {
        for item in items.iter_mut() {
            match item {
                Value::String(text) => *item = json!({"kind": "observation", "summary": text}),
                Value::Object(object) => normalize_enum_field(object, "kind", &[]),
                _ => {}
            }
        }
    }
}

/// Fold the nested `target: {product, component}` shape (and bare-string
/// guesses) into the flat `target_product` / `target_component` fields.
/// Explicit flat fields win over values nested inside the object.
fn flatten_target(map: &mut serde_json::Map<String, Value>) {
    let is_foldable = matches!(map.get("target"), Some(Value::String(_) | Value::Object(_)));
    if !is_foldable {
        return;
    }
    let target = map.remove("target").unwrap_or(Value::Null);
    let (product, component) = match target {
        Value::String(product) => (Some(Value::String(product)), None),
        Value::Object(object) => (
            object.get("product").cloned(),
            object.get("component").cloned(),
        ),
        _ => (None, None),
    };
    if let (false, Some(product)) = (map.contains_key("target_product"), product) {
        map.insert("target_product".to_owned(), product);
    }
    if let (false, Some(component)) = (map.contains_key("target_component"), component) {
        map.insert("target_component".to_owned(), component);
    }
}

/// `"tag"` → `["tag"]`.
fn coerce_string_list(map: &mut serde_json::Map<String, Value>, key: &str) {
    if let Some(text) = map.get(key).and_then(Value::as_str).map(str::to_owned) {
        map.insert(key.to_owned(), json!([text]));
    }
}

/// `"10"` → `10` for numeric fields agents sometimes quote.
fn coerce_number(map: &mut serde_json::Map<String, Value>, key: &str) {
    if let Some(parsed) = map
        .get(key)
        .and_then(Value::as_str)
        .and_then(|text| text.trim().parse::<u32>().ok())
    {
        map.insert(key.to_owned(), json!(parsed));
    }
}

/// Execute one tool call and return the complete MCP `result`.
pub async fn call(
    ctx: &AppCtx,
    who: &RequestActor,
    name: &str,
    arguments: &Value,
) -> Result<Value, CallFailure> {
    if let Some(error) = errors::renamed(name, ctx.config.public_base_url.as_str()) {
        tracing::info!(
            tool = name,
            user = who.user_id(),
            "mcp v1 tool called (client not upgraded)"
        );
        let detail = events::failure_detail(arguments, None);
        events::record_tool_error(ctx, who, name, "tool_renamed", Some(&detail)).await;
        return Ok(error.into_result());
    }

    if let Err(error) = who.ensure_active() {
        let detail = events::failure_detail(arguments, None);
        events::record_tool_error(ctx, who, name, error.code(), Some(&detail)).await;
        return Ok(ToolError::from(error).into_result());
    }

    let normalized = normalize_arguments(name, arguments);
    let outcome = execute(ctx, who, name, &normalized).await;
    if let Err(failure) = &outcome {
        let (code, problems) = match failure {
            CallFailure::InvalidParams(errors) => {
                ("invalid_params", serde_json::to_value(errors).ok())
            }
            CallFailure::Tool(error) => (
                error.code.as_str(),
                Some(json!([{
                    "path": error.field.clone().unwrap_or_default(),
                    "message": error.message,
                    "hint": error.hint,
                }])),
            ),
            CallFailure::UnknownTool(_) => ("unknown_tool", None),
        };
        let detail = events::failure_detail(arguments, problems);
        events::record_tool_error(ctx, who, name, code, Some(&detail)).await;
    }
    outcome
}

async fn execute(
    ctx: &AppCtx,
    who: &RequestActor,
    name: &str,
    arguments: &Value,
) -> Result<Value, CallFailure> {
    match name {
        "ma3_search" => {
            let params = validate_arguments::<SearchParams>(arguments)
                .map_err(CallFailure::InvalidParams)?;
            let response = knowledge::search(ctx, who, params)
                .await
                .map_err(|error| CallFailure::Tool(error.into()))?;
            let text = format::search(&response);
            Ok(result(text, structured(&response)))
        }
        "ma3_get" => {
            let params =
                validate_arguments::<GetParams>(arguments).map_err(CallFailure::InvalidParams)?;
            let view = knowledge::get_with_params(ctx, who, params)
                .await
                .map_err(|error| CallFailure::Tool(error.into()))?;
            let text = format::record(&view);
            Ok(result(text, structured(&view)))
        }
        "ma3_write" => {
            let params =
                validate_arguments::<WriteParams>(arguments).map_err(CallFailure::InvalidParams)?;
            let written = knowledge::write(ctx, who, params)
                .await
                .map_err(|error| CallFailure::Tool(error.into()))?;
            let text = format::write(&written);
            Ok(result(text, structured(&written)))
        }
        "ma3_attest" => {
            let params = validate_arguments::<AttestParams>(arguments)
                .map_err(CallFailure::InvalidParams)?;
            let attested = knowledge::attest(ctx, who, params)
                .await
                .map_err(|error| CallFailure::Tool(error.into()))?;
            let text = format::attest(&attested);
            Ok(result(text, structured(&attested)))
        }
        "ma3_manage" => {
            let params = validate_arguments::<ManageParams>(arguments)
                .map_err(CallFailure::InvalidParams)?;
            let managed = knowledge::manage(ctx, who, params)
                .await
                .map_err(|error| CallFailure::Tool(error.into()))?;
            let text = format::manage(&managed);
            Ok(result(text, structured(&managed)))
        }
        "ma3_whoami" => {
            validate_arguments::<WhoamiParams>(arguments).map_err(CallFailure::InvalidParams)?;
            let response = whoami::build(ctx, who)
                .await
                .map_err(|error: AppError| CallFailure::Tool(error.into()))?;
            let text = whoami::text(&response);
            Ok(result(text, structured(&response)))
        }
        "ma3_send_feedback" => {
            let params = validate_arguments::<FeedbackRequest>(arguments)
                .map_err(CallFailure::InvalidParams)?;
            let submitted = feedback::submit(
                ctx,
                who,
                feedback::FeedbackInput {
                    source: FeedbackSource::Mcp,
                    kind: params.kind,
                    message: params.message,
                    query: params.query,
                    expected: params.expected,
                    search_id: params.search_id,
                    context: feedback_context(who),
                },
            )
            .await
            .map_err(|error| CallFailure::Tool(error.into()))?;
            let text = format::feedback(&submitted);
            Ok(result(text, structured(&submitted)))
        }
        other => Err(CallFailure::UnknownTool(other.to_owned())),
    }
}

fn feedback_context(who: &RequestActor) -> Value {
    let mut context = serde_json::Map::new();
    if let Some(client) = &who.client {
        context.insert("client".to_owned(), Value::String(client.clone()));
    }
    Value::Object(context)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::normalize_arguments;

    #[test]
    fn strips_v1_meta_fields_and_normalizes_enums() {
        let args = json!({
            "record_id": "vk_x",
            "verdict": "Confirmed",
            "client_version": "1.6.1",
            "tool_schema_version": "ma3.mcp.v2",
        });
        let normalized = normalize_arguments("ma3_attest", &args);
        assert_eq!(normalized["verdict"], "confirm");
        assert!(normalized.get("client_version").is_none());
        assert!(normalized.get("tool_schema_version").is_none());
    }

    #[test]
    fn record_id_aliases_id_only_when_absent() {
        let normalized = normalize_arguments(
            "ma3_manage",
            &json!({"record_id": "vk_a", "action": "Update"}),
        );
        assert_eq!(normalized["id"], "vk_a");
        assert_eq!(normalized["action"], "edit");
        assert!(normalized.get("record_id").is_none());

        // An explicit `id` wins; a stray `record_id` is left for the schema to
        // reject rather than silently dropped.
        let normalized = normalize_arguments(
            "ma3_attest",
            &json!({"id": "vk_a", "record_id": "vk_b", "verdict": "refute"}),
        );
        assert_eq!(normalized["id"], "vk_a");
        assert_eq!(normalized["record_id"], "vk_b");

        // Same folding on ma3_get.
        let normalized = normalize_arguments("ma3_get", &json!({"record_id": "vk_a"}));
        assert_eq!(normalized["id"], "vk_a");

        // String evidence wraps on ma3_attest, same as ma3_write.
        let normalized = normalize_arguments(
            "ma3_attest",
            &json!({"id": "vk_a", "verdict": "confirm", "evidence": ["ran it"]}),
        );
        assert_eq!(normalized["evidence"][0]["kind"], "observation");
        assert_eq!(normalized["evidence"][0]["summary"], "ran it");
    }

    #[test]
    fn wraps_scalar_content_fields_into_schema_shapes() {
        let normalized = normalize_arguments(
            "ma3_write",
            &json!({
                "title": "12345",
                "summary": "a long enough summary for the write tool",
                "outcome": "Dead-End",
                "steps": ["run the test", {"action": "read logs"}],
                "evidence": ["tests passed", {"kind": "Command", "summary": "cargo test"}],
                "tags": "rust",
                "links": [{"kind": "derived-from", "id": "vk_src"}],
            }),
        );
        assert_eq!(normalized["outcome"], "dead_end");
        assert_eq!(normalized["steps"][0], json!({"action": "run the test"}));
        assert_eq!(normalized["steps"][1], json!({"action": "read logs"}));
        assert_eq!(
            normalized["evidence"][0],
            json!({"kind": "observation", "summary": "tests passed"})
        );
        assert_eq!(normalized["evidence"][1]["kind"], "command");
        assert_eq!(normalized["tags"], json!(["rust"]));
        assert_eq!(normalized["links"][0]["target_id"], "vk_src");
        assert_eq!(normalized["links"][0]["kind"], "derived_from");
    }

    #[test]
    fn search_limit_string_and_tag_scalar_are_coerced() {
        let normalized = normalize_arguments(
            "ma3_search",
            &json!({"query": "q", "limit": "10", "tags": "rust", "scope": "Commons"}),
        );
        assert_eq!(normalized["limit"], 10);
        assert_eq!(normalized["tags"], json!(["rust"]));
        assert_eq!(normalized["scope"], "commons");
    }

    #[test]
    fn nested_target_folds_into_flat_fields() {
        // Object shape on ma3_write: v1-style callers and `ma3_get` output
        // copy-paste both fold into the flat fields.
        let normalized = normalize_arguments(
            "ma3_write",
            &json!({
                "title": "12345",
                "summary": "a long enough summary for the write tool",
                "outcome": "resolved",
                "target": {"product": "cc-connect", "component": "mcp"},
                "target_product": "explicit-wins",
            }),
        );
        assert_eq!(normalized["target_product"], "explicit-wins");
        assert_eq!(normalized["target_component"], "mcp");
        assert!(normalized.get("target").is_none());

        // Bare-string guess also folds.
        let normalized =
            normalize_arguments("ma3_search", &json!({"query": "q", "target": "cc-connect"}));
        assert_eq!(normalized["target_product"], "cc-connect");
        assert!(normalized.get("target").is_none());

        // ma3_manage folds inside `fields`, not at top level.
        let normalized = normalize_arguments(
            "ma3_manage",
            &json!({
                "record_id": "vk_a",
                "action": "edit",
                "fields": {"target": {"product": "ma3"}}
            }),
        );
        assert_eq!(normalized["fields"]["target_product"], "ma3");
        assert!(normalized["fields"].get("target").is_none());

        // Non-foldable values stay for the schema to reject.
        let normalized = normalize_arguments(
            "ma3_write",
            &json!({"target": 42, "title": "t", "summary": "s", "outcome": "resolved"}),
        );
        assert_eq!(normalized["target"], 42);
    }
}
