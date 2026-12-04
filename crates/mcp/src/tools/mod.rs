//! The MCP tools: the eleven read tools (`read`) and the eleven write tools (`write`), their
//! parameter parsing and dispatch. Each module holds a table of its tools; the definitions,
//! the dispatch and the write list come from those tables. JSON shaping is in `format`,
//! logging in `server`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use mailbrain_core::access::Grants;
use mailbrain_core::actions::service::ActionOutcome;
use mailbrain_core::db::accounts;
use mailbrain_core::i18n::message::UiMessage;
use mailbrain_core::i18n::Lang;
use mailbrain_core::query::read::folder_account;
use mailbrain_core::style::Register;
use mailbrain_core::Db;
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use rmcp::schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::format::{self, Entity, ToolError};
use crate::McpDeps;

/// A `run` entry for a tool function that takes the parsed parameters and the caller.
macro_rules! with_params {
    ($f:path) => {
        |deps, args, caller| {
            Box::pin(async move {
                match $crate::tools::parse(args) {
                    Ok(p) => $f(deps, p, caller).await,
                    Err(e) => Err(e),
                }
            })
        }
    };
}

/// A `run` entry for a tool function without parameters; the arguments are ignored.
macro_rules! without_params {
    ($f:path) => {
        |deps, _args, caller| Box::pin($f(deps, caller))
    };
}

mod read;
mod write;

/// A successful call: the result JSON and the short result for the log; write tools
/// add the account and mail the action touched and its undo data.
pub(crate) struct Done {
    pub body: Value,
    pub summary: UiMessage,
    pub account_id: Option<i64>,
    pub message_id: Option<i64>,
    pub undo: Option<Value>,
}

impl Done {
    fn read(body: Value, summary: UiMessage) -> Done {
        Done {
            body,
            summary,
            account_id: None,
            message_id: None,
            undo: None,
        }
    }

    /// The tool answer gets the sentence and the outcome's `result` (as JSON); the undo data
    /// (with IMAP UIDs and the Message-ID header) goes into the log only.
    fn written<R: serde::Serialize>(message: String, o: ActionOutcome<R>) -> Done {
        Done {
            body: format::write_result(
                message,
                &serde_json::to_value(&o.result).unwrap_or_default(),
            ),
            summary: o.summary,
            account_id: Some(o.account_id),
            message_id: o.message_id,
            undo: o.undo,
        }
    }
}

pub(crate) type Outcome = Result<Done, ToolError>;

/// Who is calling: the agent's name (for the log and the processed mark) and its grants,
/// resolved once per call. Every tool works inside these grants.
pub(crate) struct Caller {
    pub name: String,
    pub grants: Grants,
}

/// Parses the arguments and runs a tool for the caller.
pub(crate) type Run = for<'a> fn(
    &'a McpDeps,
    &'a Value,
    &'a Caller,
) -> Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;

/// What a tool may do; it decides the annotations and the log kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Access {
    Read,
    Write { destructive: bool, open_world: bool },
}

/// One tool: what `tools/list` shows of it and how a call runs it.
pub(crate) struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub access: Access,
    pub schema: fn() -> Arc<JsonObject>,
    /// Parses the arguments and runs the tool for the caller.
    pub run: Run,
}

impl ToolSpec {
    /// The tool as `tools/list` shows it.
    pub(crate) fn definition(&self) -> Tool {
        let annotations = match self.access {
            Access::Read => ToolAnnotations::new()
                .read_only(true)
                .destructive(false)
                .open_world(false),
            Access::Write {
                destructive,
                open_world,
            } => ToolAnnotations::new()
                .read_only(false)
                .destructive(destructive)
                .open_world(open_world),
        };
        Tool::new(self.name, self.description, (self.schema)()).with_annotations(annotations)
    }
}

/// The read tools, then the write tools, in a stable order.
pub(crate) fn tools() -> impl Iterator<Item = &'static ToolSpec> {
    read::TOOLS.iter().chain(write::TOOLS.iter())
}

/// The tool definitions, in the order of `tools`.
pub(crate) fn definitions() -> Vec<Tool> {
    tools().map(ToolSpec::definition).collect()
}

/// Whether `name` is a write tool; its calls are logged with kind `write`, and the stdio
/// bridge never repeats one that may have reached the app.
pub fn is_write_tool(name: &str) -> bool {
    tools().any(|t| t.name == name && t.access != Access::Read)
}

/// Runs the named tool for the caller; `None` for an unknown name.
pub(crate) async fn dispatch(
    deps: &McpDeps,
    name: &str,
    args: &Value,
    caller: &Caller,
) -> Option<Outcome> {
    let tool = tools().find(|t| t.name == name)?;
    Some((tool.run)(deps, args, caller).await)
}

/// Blocking database work off the async executor.
async fn blocking<T: Send + 'static>(
    deps: &McpDeps,
    f: impl FnOnce(&Db) -> Result<T, ToolError> + Send + 'static,
) -> Result<T, ToolError> {
    deps.db
        .off_thread(f)
        .await
        .map_err(|_| ToolError::Internal)?
}

/// Fails with `NotFound` for an account the grants do not see or that does not exist, and
/// for a folder that does not exist or whose account the grants do not see: an ungranted
/// mailbox answers exactly like a missing one.
fn ensure_visible(
    db: &Db,
    grants: &Grants,
    account_id: Option<i64>,
    folder_id: Option<i64>,
) -> Result<(), ToolError> {
    db.read(|c| {
        if let Some(a) = account_id {
            if !grants.sees(a) {
                return Ok(Err(ToolError::NotFound(Entity::Account, a)));
            }
            match accounts::get(c, a) {
                Err(mailbrain_core::Error::NotFound) => {
                    return Ok(Err(ToolError::NotFound(Entity::Account, a)))
                }
                other => {
                    other?;
                }
            }
        }
        if let Some(f) = folder_id {
            if !folder_account(c, f)?.is_some_and(|a| grants.sees(a)) {
                return Ok(Err(ToolError::NotFound(Entity::Folder, f)));
            }
        }
        Ok(Ok(()))
    })?
}

const DATE_EXPECTED: &str = "YYYY-MM-DD";
const SINCE_EXPECTED: &str = "YYYY-MM-DD, RFC 3339 or unix seconds";
const CURSOR_EXPECTED: &str = "a next_cursor value from an earlier result";
const REGISTER_EXPECTED: &str = "\"formal\" or \"personal\"";
const LANGUAGE_EXPECTED: &str = "\"de\" or \"en\"";
const SIGNATURE_EXPECTED: &str = "\"default\", \"none\" or a signature id from list_accounts";

/// The `register` parameter: `formal` or `personal`.
fn parse_register(s: &str) -> Result<Register, ToolError> {
    Register::parse(s).ok_or(ToolError::Invalid {
        name: "register".into(),
        expected: REGISTER_EXPECTED,
    })
}

/// The optional `language` parameter: `de` or `en`.
fn parse_language(s: Option<&str>) -> Result<Option<Lang>, ToolError> {
    s.map(|s| {
        Lang::parse(s).ok_or(ToolError::Invalid {
            name: "language".into(),
            expected: LANGUAGE_EXPECTED,
        })
    })
    .transpose()
}

/// Deserializes the arguments; a missing or mistyped parameter becomes a readable error
/// naming the parameter (taken from the schema, never from the client's text).
fn parse<P: DeserializeOwned + JsonSchema + 'static>(args: &Value) -> Result<P, ToolError> {
    let schema = schema_for_type::<P>();
    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            if args.get(name).is_none_or(Value::is_null) {
                return Err(ToolError::Missing(name.to_string()));
            }
        }
    }
    serde_path_to_error::deserialize(args).map_err(|e| {
        let field = match e.path().iter().next() {
            Some(serde_path_to_error::Segment::Map { key }) => key.clone(),
            _ => String::new(),
        };
        match properties.and_then(|p| p.get(&field)) {
            Some(prop) => ToolError::Invalid {
                expected: expected(&field, prop),
                name: field,
            },
            None => ToolError::Internal,
        }
    })
}

/// What a parameter must look like, for the error sentence.
fn expected(field: &str, prop: &Value) -> &'static str {
    match field {
        "date_from" | "date_to" => return DATE_EXPECTED,
        "since" => return SINCE_EXPECTED,
        "cursor" => return CURSOR_EXPECTED,
        "signature" => return SIGNATURE_EXPECTED,
        _ => {}
    }
    let has_type = |t: &str| match prop.get("type") {
        Some(Value::String(s)) => s == t,
        Some(Value::Array(a)) => a.iter().any(|v| v == t),
        _ => false,
    };
    if has_type("integer") {
        let unsigned = prop.get("minimum").and_then(Value::as_f64) == Some(0.0);
        if unsigned {
            "a non-negative integer"
        } else {
            "an integer"
        }
    } else if has_type("boolean") {
        "true or false"
    } else if has_type("string") {
        "a string"
    } else if has_type("array") {
        "an array of strings"
    } else {
        "a valid value"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_lists_22_unique_tools_reads_first() {
        let names: Vec<&str> = tools().map(|t| t.name).collect();
        assert_eq!(names.len(), 22);
        assert_eq!(
            names
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            22
        );
        let defs: Vec<String> = definitions().iter().map(|t| t.name.to_string()).collect();
        assert_eq!(defs, names);
        let first_write = names.iter().position(|n| is_write_tool(n)).unwrap();
        assert_eq!(first_write, 11);
        assert!(names[first_write..].iter().all(|n| is_write_tool(n)));
    }

    #[test]
    fn the_write_tools_are_exactly_these() {
        let writes: Vec<&str> = tools()
            .filter(|t| t.access != Access::Read)
            .map(|t| t.name)
            .collect();
        assert_eq!(
            writes,
            [
                "create_draft",
                "reply_draft",
                "send_email",
                "move_email",
                "archive_email",
                "set_flags",
                "delete_email",
                "save_attachment",
                "forward_email",
                "mark_processed",
                "save_style_guide"
            ]
        );
        assert!(!is_write_tool("list_accounts"));
        assert!(!is_write_tool("no_such_tool"));
    }

    #[test]
    fn annotations_follow_the_access() {
        for t in definitions() {
            let a = t.annotations.clone().unwrap();
            let write = is_write_tool(&t.name);
            assert_eq!(a.read_only_hint, Some(!write), "{}", t.name);
            assert_eq!(
                a.destructive_hint,
                Some(t.name == "delete_email"),
                "{}",
                t.name
            );
            assert_eq!(
                a.open_world_hint,
                Some(t.name == "send_email" || t.name == "forward_email"),
                "{}",
                t.name
            );
        }
    }
}
