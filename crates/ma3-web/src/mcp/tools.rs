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
}

static TOOLS: LazyLock<Vec<ToolDef>> = LazyLock::new(|| {
    vec![
        ToolDef {
            name: "ma3_search",
            description: SEARCH_DESCRIPTION,
            input_schema: input_schema::<SearchParams>(),
            output_schema: output_schema::<SearchResponse>(),
        },
        ToolDef {
            name: "ma3_get",
            description: GET_DESCRIPTION,
            input_schema: input_schema::<GetParams>(),
            output_schema: output_schema::<RecordView>(),
        },
        ToolDef {
            name: "ma3_write",
            description: WRITE_DESCRIPTION,
            input_schema: input_schema::<WriteParams>(),
            output_schema: output_schema::<WriteResult>(),
        },
        ToolDef {
            name: "ma3_attest",
            description: ATTEST_DESCRIPTION,
            input_schema: input_schema::<AttestParams>(),
            output_schema: output_schema::<knowledge::AttestResult>(),
        },
        ToolDef {
            name: "ma3_manage",
            description: MANAGE_DESCRIPTION,
            input_schema: input_schema::<ManageParams>(),
            output_schema: output_schema::<knowledge::ManageResult>(),
        },
        ToolDef {
            name: "ma3_whoami",
            description: WHOAMI_DESCRIPTION,
            input_schema: input_schema::<WhoamiParams>(),
            output_schema: output_schema::<WhoamiResponse>(),
        },
        ToolDef {
            name: "ma3_send_feedback",
            description: SEND_FEEDBACK_DESCRIPTION,
            input_schema: input_schema::<FeedbackRequest>(),
            output_schema: output_schema::<FeedbackResult>(),
        },
    ]
});

fn schema_value<T: JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or(Value::Null)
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
        events::record_tool_error(ctx, who, name, "tool_renamed").await;
        return Ok(error.into_result());
    }

    if let Err(error) = who.ensure_active() {
        events::record_tool_error(ctx, who, name, error.code()).await;
        return Ok(ToolError::from(error).into_result());
    }

    let outcome = execute(ctx, who, name, arguments).await;
    if let Err(failure) = &outcome {
        let code = match failure {
            CallFailure::InvalidParams(_) => "invalid_params",
            CallFailure::Tool(error) => error.code.as_str(),
            CallFailure::UnknownTool(_) => "unknown_tool",
        };
        events::record_tool_error(ctx, who, name, code).await;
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
