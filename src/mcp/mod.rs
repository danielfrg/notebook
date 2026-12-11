//! The MCP endpoint: JSON-RPC messages over HTTP POST, one answer per request, no sessions. It
//! answers the way the Go app's MCP SDK did, so agents see the same protocol, tools and errors.

mod schema;
pub mod tools;

use laravel::prelude::Inject;
use serde_json::{Value, json};

use crate::go::{Json, MARSHALED, TYPED, marshal, quote};
use crate::notebook::Notebook;

/// Newest first; a client that asks for one of these gets it, and any other gets the newest
/// that is final.
pub const PROTOCOL_VERSIONS: [&str; 5] = ["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-11-25";

const INVALID_PARAMS: i64 = -32602;

/// What one POST is answered with.
pub enum Answer {
    /// A JSON-RPC answer, or a list of them for a batch, already written.
    Json(String),
    /// Only notifications and answers: nothing to say.
    Accepted,
    /// A message the endpoint does not handle, with the SDK's plain-text reason.
    BadRequest(String),
}

/// Answers a POST body: one JSON-RPC message, or a batch of them.
pub async fn handle(notebook: &Inject<Notebook>, body: &[u8]) -> Answer {
    let malformed = |reason: String| Answer::BadRequest(format!("malformed payload: {reason}"));
    let message: Value = match serde_json::from_slice(body) {
        Ok(message) => message,
        Err(error) => return malformed(format!("unmarshaling jsonrpc message: {error}")),
    };
    let (messages, batch) = match message {
        Value::Array(messages) if messages.is_empty() => return malformed("empty batch".to_owned()),
        Value::Array(messages) => (messages, true),
        message => (vec![message], false),
    };
    // Every message is checked before any is answered.
    for message in &messages {
        if let Err(reason) = check(message) {
            return Answer::BadRequest(reason);
        }
    }
    let mut answers = Vec::new();
    for message in messages {
        if let Some(answer) = answer(notebook, &message).await {
            answers.push(answer);
        }
    }
    match (answers.len(), batch) {
        (0, _) => Answer::Accepted,
        (_, true) => Answer::Json(format!("[{}]", answers.join(","))),
        (_, false) => Answer::Json(answers.remove(0)),
    }
}

const REQUESTS: [&str; 8] = [
    "initialize",
    "ping",
    "logging/setLevel",
    "tools/list",
    "tools/call",
    "resources/list",
    "resources/templates/list",
    "prompts/list",
];
const NOTIFICATIONS: [&str; 4] = [
    "notifications/initialized",
    "notifications/cancelled",
    "notifications/progress",
    "notifications/roots/list_changed",
];
/// The requests that have to say what they ask for.
const NEED_PARAMS: [&str; 3] = ["initialize", "tools/call", "logging/setLevel"];

fn id_of(message: &Value) -> Option<&Value> {
    message.get("id").filter(|id| !id.is_null())
}

/// Why a message cannot be handled, in the SDK's words.
fn check(message: &Value) -> Result<(), String> {
    let Value::Object(object) = message else {
        let raw = serde_json::to_string(message).unwrap_or_default();
        return Err(format!(
            "malformed payload: unmarshaling jsonrpc message: json: cannot unmarshal {} into Go value of type jsonrpc2.wireDecode",
            quote(&raw)
        ));
    };
    let version = object.get("jsonrpc").and_then(Value::as_str).unwrap_or_default();
    if version != "2.0" {
        return Err(format!(
            "malformed payload: invalid message version tag {}; expected \"2.0\"",
            quote(version)
        ));
    }
    let Some(method) = object
        .get("method")
        .and_then(Value::as_str)
        .filter(|method| !method.is_empty())
    else {
        // An answer to something this server never asked.
        return Ok(());
    };
    if !REQUESTS.contains(&method) && !NOTIFICATIONS.contains(&method) {
        return Err(format!("JSON RPC not handled: {} unsupported", quote(method)));
    }
    if REQUESTS.contains(&method) {
        if id_of(message).is_none() {
            return Err(format!("invalid request: missing id for {}", quote(method)));
        }
        if NEED_PARAMS.contains(&method) && object.get("params").is_none_or(Value::is_null) {
            return Err("invalid request: missing required \"params\"".to_owned());
        }
    }

    Ok(())
}

/// An id as the SDK writes it back: text, or a whole number.
fn written_id(id: &Value) -> String {
    match id {
        Value::Number(number) if !number.is_i64() && !number.is_u64() => {
            format!("{}", number.as_f64().unwrap_or_default().trunc() as i64)
        }
        id => Json::from_exact(id).write(TYPED),
    }
}

/// The answer to one message; nothing for a notification.
async fn answer(notebook: &Inject<Notebook>, message: &Value) -> Option<String> {
    let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
    if !REQUESTS.contains(&method) {
        return None;
    }
    let id = written_id(id_of(message)?);
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = |result: String| Some(format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result}}}"));
    let error = |code: i64, text: &str| {
        Some(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{}}}",
            marshal(&json!({ "code": code, "message": text }))
        ))
    };
    let list = |name: &str, items: &Value| {
        format!(
            "{{\"ttlMs\":0,\"cacheScope\":\"public\",{}:{}}}",
            quote(name),
            marshal(items)
        )
    };

    match method {
        "initialize" => result(initialize(&params)),
        "ping" | "logging/setLevel" => result("{}".to_owned()),
        "tools/list" | "resources/list" | "resources/templates/list" | "prompts/list" if has_cursor(&params) => {
            error(INVALID_PARAMS, "invalid params")
        }
        "tools/list" => result(list("tools", &tools::definitions(notebook.mcp_write))),
        "resources/list" => result(list("resources", &json!([]))),
        "resources/templates/list" => result(list("resourceTemplates", &json!([]))),
        "prompts/list" => result(list("prompts", &json!([]))),
        "tools/call" => match call(notebook, &params).await {
            Ok(called) => result(called),
            Err(unknown) => error(INVALID_PARAMS, &unknown),
        },
        _ => None,
    }
}

fn has_cursor(params: &Value) -> bool {
    params
        .get("cursor")
        .is_some_and(|cursor| cursor.as_str().is_none_or(|cursor| !cursor.is_empty()) && !cursor.is_null())
}

fn initialize(params: &Value) -> String {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let version = PROTOCOL_VERSIONS
        .into_iter()
        .find(|version| Some(*version) == asked)
        .unwrap_or(DEFAULT_PROTOCOL_VERSION);

    crate::go::object([
        (
            "capabilities",
            crate::go::object([
                ("logging", crate::go::object([])),
                ("tools", crate::go::object([("listChanged", Json::Bool(true))])),
            ]),
        ),
        ("protocolVersion", Json::from(version)),
        (
            "serverInfo",
            crate::go::object([("name", Json::from("notebook")), ("version", Json::from("0.1.0"))]),
        ),
    ])
    .write(TYPED)
}

/// The result of calling a tool, or the name of a tool that is not there.
async fn call(notebook: &Inject<Notebook>, params: &Value) -> Result<String, String> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(arguments) => arguments.clone(),
    };
    let Some(schema) = tools::input_schema(name, notebook.mcp_write) else {
        return Err(format!("unknown tool {}", quote(name)));
    };
    if let Err(problem) = schema::validate(&schema, &arguments) {
        return Ok(failed(&format!("validating \"arguments\": {problem}")));
    }

    let (notebook, name) = (notebook.clone(), name.to_owned());
    let called = tokio::task::spawn_blocking(move || tools::call(&notebook, &name, &arguments))
        .await
        .unwrap_or_else(|_| Err(tools::UNAVAILABLE.to_owned()));

    Ok(match called {
        Ok(output) => {
            // The output is written once, as Go writes a value that went through a map, and is
            // both the text an agent reads and the structured content.
            let output = output.write(MARSHALED);
            format!(
                "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"structuredContent\":{output}}}",
                Json::from(output.as_str()).write(TYPED)
            )
        }
        Err(message) => failed(&message),
    })
}

/// A tool error the agent reads and can act on.
fn failed(message: &str) -> String {
    format!(
        "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"isError\":true}}",
        Json::from(message).write(TYPED)
    )
}
