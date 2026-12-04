//! The MCP handler: lists the tools, runs a call and writes its activity log row.

use std::sync::Arc;

use mailbrain_core::access::Grants;
use mailbrain_core::db::activity::{self, Kind, NewActivity};
use mailbrain_core::db::clients::Client;
use mailbrain_core::i18n::message::{Code, UiMessage};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::Value;
use tokio::sync::watch;

use crate::format::ToolError;
use crate::tools::{self, Caller};
use crate::{McpDeps, INSTRUCTIONS};
use mailbrain_core::util::unix_now;

/// Client name in the log when a call arrives without an authenticated client.
const UNKNOWN_CLIENT: &str = "unknown";
/// Longest tool name written to the log (names of unknown tools come from the client).
const TOOL_NAME_MAX: usize = 60;

/// What a call's activity row records beyond tool, client and parameters.
struct Entry {
    ok: bool,
    /// Short result, a message the window renders in its language.
    summary: UiMessage,
    account_id: Option<i64>,
    message_id: Option<i64>,
    undo: Option<Value>,
}

impl Entry {
    fn failed(summary: UiMessage) -> Entry {
        Entry {
            ok: false,
            summary,
            account_id: None,
            message_id: None,
            undo: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Handler {
    deps: McpDeps,
    tools: Arc<Vec<Tool>>,
    changes: Arc<watch::Sender<u64>>,
}

impl Handler {
    pub(crate) fn new(deps: McpDeps, changes: Arc<watch::Sender<u64>>) -> Handler {
        Handler {
            deps,
            tools: Arc::new(tools::definitions()),
            changes,
        }
    }

    /// The caller of one call with its grants, read fresh for every call so a changed level
    /// counts from the next call on. A call without an authenticated client (the auth guard
    /// lets none through) gets no mailbox at all.
    async fn caller(&self, client: Option<&Client>) -> Result<Caller, ToolError> {
        let Some(client) = client else {
            return Ok(Caller {
                name: UNKNOWN_CLIENT.into(),
                grants: Grants::none(),
            });
        };
        let id = client.id;
        let grants = self
            .deps
            .db
            .off_thread(move |db| db.read(|c| Grants::load(c, id)))
            .await
            .map_err(|_| ToolError::Internal)?
            .map_err(|_| ToolError::Internal)?;
        Ok(Caller {
            name: client.name.clone(),
            grants,
        })
    }

    /// Appends the call's activity row and bumps the change counter. A failed write is
    /// swallowed: it must not fail the call. Account and message ids come from the action
    /// when it ran, else from the parameters.
    async fn log(&self, client: Option<Client>, tool: &str, args: Value, entry: Entry) {
        let kind = if tools::is_write_tool(tool) {
            Kind::Write
        } else {
            Kind::Read
        };
        let tool: String = tool.chars().take(TOOL_NAME_MAX).collect();
        let written = self
            .deps
            .db
            .off_thread(move |db| {
                let id_param = |key: &str| args.get(key).and_then(Value::as_i64);
                db.write(|tx| {
                    activity::append(
                        tx,
                        &NewActivity {
                            ts: unix_now(),
                            client_id: client.as_ref().map(|c| c.id),
                            client_name: client.as_ref().map_or(UNKNOWN_CLIENT, |c| &c.name),
                            tool: &tool,
                            kind,
                            account_id: entry.account_id.or_else(|| id_param("account_id")),
                            message_id: entry.message_id.or_else(|| id_param("message_id")),
                            params: &args,
                            ok: entry.ok,
                            result: &entry.summary,
                            undo: entry.undo.as_ref(),
                        },
                    )
                })
            })
            .await;
        if matches!(written, Ok(Ok(_))) {
            self.changes.send_modify(|n| *n += 1);
        }
    }
}

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("mailbrain", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.tools.as_ref().clone()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools.iter().find(|t| t.name == name).cloned()
    }

    /// Every call, also an unknown tool or one with bad parameters, writes exactly one
    /// activity row after it ran.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // the auth middleware put the client into the HTTP request's extensions
        let client = context
            .extensions
            .get::<http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<Client>())
            .cloned();
        let args = Value::Object(request.arguments.unwrap_or_default());
        let outcome = match self.caller(client.as_ref()).await {
            Ok(caller) => tools::dispatch(&self.deps, &request.name, &args, &caller).await,
            Err(e) => Some(Err(e)),
        };
        let Some(outcome) = outcome else {
            let entry = Entry::failed(UiMessage::new(Code::ErrorUnknownTool));
            self.log(client, &request.name, args, entry).await;
            return Err(ErrorData::invalid_params("tool not found", None));
        };
        let (result, entry) = match outcome {
            Ok(done) => (
                CallToolResult::success(vec![ContentBlock::text(done.body.to_string())]),
                Entry {
                    ok: true,
                    summary: done.summary,
                    account_id: done.account_id,
                    message_id: done.message_id,
                    undo: done.undo,
                },
            ),
            Err(e) => (
                CallToolResult::error(vec![ContentBlock::text(e.message())]),
                Entry::failed(e.summary()),
            ),
        };
        self.log(client, &request.name, args, entry).await;
        Ok(result.into())
    }
}
