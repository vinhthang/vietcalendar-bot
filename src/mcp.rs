//! The five operations as MCP tools.

use std::sync::Arc;

use rmcp::handler::server::tool::schema_for_type;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, JsonObject,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};

use crate::error::ErrorBody;
use crate::models::{
    AckInboxRequest, DeliveryStatusRequest, ListInboxRequest, NoArguments, SendMessageRequest,
    ToolCall, ToolCallError,
};
use crate::remote::Remote;
use crate::service::Service;

#[derive(Clone)]
enum Backend {
    /// Inside `serve`.
    Local(Service),
    /// Inside `mcp`, which forwards to a running `serve`.
    Remote(Remote),
}

#[derive(Clone)]
pub struct BotServer {
    backend: Backend,
}

impl BotServer {
    pub fn local(service: Service) -> Self {
        Self {
            backend: Backend::Local(service),
        }
    }

    pub fn remote(remote: Remote) -> Self {
        Self {
            backend: Backend::Remote(remote),
        }
    }

    async fn execute(&self, call: ToolCall) -> Result<Value, ErrorBody> {
        match &self.backend {
            Backend::Local(service) => service.call(call).await.map_err(|error| error.body()),
            Backend::Remote(remote) => remote.call(&call).await,
        }
    }
}

impl ServerHandler for BotServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "Posts messages to allowlisted Telegram chats and reads messages sent to the \
                 bot. Give every scheduled post an idempotency_key so that a retry cannot post \
                 it twice.",
            )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tools()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let outcome = match ToolCall::parse(&request.name, arguments) {
            Ok(call) => self.execute(call).await,
            Err(ToolCallError::InvalidArguments(error)) => Err(error.body()),
            Err(ToolCallError::UnknownTool) => {
                let message = format!("unknown tool: {}", request.name);
                return Err(ErrorData::invalid_params(message, None));
            }
        };
        // Failures are tool results, so the model can read and act on them.
        let result = match outcome {
            Ok(body) => CallToolResult::structured(body),
            Err(error) => CallToolResult::structured_error(json!(error)),
        };
        Ok(result.into())
    }
}

fn tools() -> Vec<Tool> {
    let tool = |name: &'static str, description: &'static str, schema: Arc<JsonObject>| {
        Tool::new(name, description, schema)
    };
    vec![
        tool(
            "get_bot_status",
            "Reports whether the bot is live or in dry_run mode, whether its storage works, and \
             how many inbox messages are waiting.",
            schema_for_type::<NoArguments>(),
        ),
        tool(
            "send_message",
            "Posts a message to an allowlisted Telegram chat. With an idempotency_key, a repeated \
             call returns already_delivered instead of posting again. The error delivery_unknown \
             means the message may have been posted: check the chat before using force.",
            schema_for_type::<SendMessageRequest>(),
        ),
        tool(
            "get_delivery_status",
            "Looks up an idempotency_key: delivered, sending, unknown, or not_found.",
            schema_for_type::<DeliveryStatusRequest>(),
        ),
        tool(
            "list_inbox",
            "Lists messages that people sent to the bot, oldest first. Up to 100 are kept.",
            schema_for_type::<ListInboxRequest>(),
        ),
        tool(
            "ack_inbox",
            "Marks an inbox message as handled, so list_inbox no longer returns it by default.",
            schema_for_type::<AckInboxRequest>(),
        ),
    ]
}
