//! HTTP routes: REST, MCP, the Telegram webhook, health, and OpenAPI.

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use rmcp::model::{ErrorData, ProtocolVersion};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{IntoParams, Modify, OpenApi};
use utoipa_swagger_ui::SwaggerUi;

use crate::config::{Secret, ServeConfig};
use crate::error::{AppError, ErrorBody};
use crate::mcp::BotServer;
use crate::models::{
    AckInboxRequest, AckResponse, BotStatus, DeliveryStatusRequest, DeliveryStatusResponse,
    InboxResponse, ListInboxRequest, ListUsersRequest, ListUsersResponse, SendMessageRequest,
    SendMessageResponse, decode,
};
use crate::service::Service;

const WEBHOOK_SECRET_HEADER: &str = "x-telegram-bot-api-secret-token";
const MCP_VERSION_HEADER: &str = "mcp-protocol-version";

#[derive(Clone)]
struct AppState {
    service: Service,
    webhook_secret: Option<Secret>,
}

pub fn router(config: &ServeConfig, service: Service) -> Router {
    let mcp_server = BotServer::local(service.clone());
    let mcp = StreamableHttpService::new(
        move || Ok(mcp_server.clone()),
        Arc::new(NeverSessionManager::default()),
        mcp_config(&config.public_hosts),
    );
    let protected = Router::new()
        .route("/api/v1/status", get(status))
        .route("/api/v1/messages", post(send_message))
        .route("/api/v1/deliveries/{key}", get(delivery_status))
        .route("/api/v1/inbox", get(list_inbox))
        .route("/api/v1/inbox/{update_id}/ack", post(ack_inbox))
        .route("/api/v1/users", get(list_users))
        .merge(
            Router::new()
                .route_service("/mcp", mcp)
                .layer(middleware::from_fn(explain_unsupported_version)),
        )
        .route_layer(middleware::from_fn_with_state(
            config.auth_token.clone(),
            require_bearer,
        ));
    Router::new()
        .route("/health", get(health))
        .route("/telegram/webhook", post(webhook))
        .merge(protected)
        .merge(SwaggerUi::new("/swagger-ui").url("/api-docs/openapi.json", ApiDoc::openapi()))
        .with_state(AppState {
            service,
            webhook_secret: config.webhook_secret.clone(),
        })
}

/// Every request stands alone, and no browser page may call the endpoint.
fn mcp_config(public_hosts: &[String]) -> StreamableHttpServerConfig {
    let mut config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .enforce_origin_validation();
    config.allowed_hosts.extend_from_slice(public_hosts);
    config
}

fn same_secret(expected: &Secret, actual: &[u8]) -> bool {
    expected.expose().as_bytes().ct_eq(actual).into()
}

async fn require_bearer(State(expected): State<Secret>, request: Request, next: Next) -> Response {
    let authorized = request
        .headers()
        .get(header::AUTHORIZATION)
        .map(|value| value.as_bytes())
        .and_then(|value| value.split_at_checked("Bearer ".len()))
        .is_some_and(|(scheme, token)| {
            scheme.eq_ignore_ascii_case(b"Bearer ") && same_secret(&expected, token)
        });
    if authorized {
        next.run(request).await
    } else {
        AppError::Unauthorized.into_response()
    }
}

/// `rmcp` answers an unsupported version with plain text when only the header
/// names it. Clients need the JSON-RPC error to choose another version.
async fn explain_unsupported_version(headers: HeaderMap, request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    let Some(requested) = headers
        .get(MCP_VERSION_HEADER)
        .and_then(|value| value.to_str().ok())
    else {
        return response;
    };
    let supported = ProtocolVersion::KNOWN_VERSIONS;
    let is_json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"application/json"));
    if response.status() != StatusCode::BAD_REQUEST
        || is_json
        || supported
            .iter()
            .any(|version| version.as_str() == requested)
    {
        return response;
    }
    let error = ErrorData::new(
        rmcp::model::ErrorCode::UNSUPPORTED_PROTOCOL_VERSION,
        "Unsupported protocol version",
        Some(json!({ "requested": requested, "supported": supported })),
    );
    let body = json!({ "jsonrpc": "2.0", "id": null, "error": error });
    (StatusCode::BAD_REQUEST, axum::Json(body)).into_response()
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut response = (status, axum::Json(self.body())).into_response();
        if self == Self::Unauthorized {
            let challenge = header::HeaderValue::from_static("Bearer");
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, challenge);
        }
        response
    }
}

/// A JSON body decoded exactly like MCP tool arguments, errors included.
struct JsonBody<T>(T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for JsonBody<T> {
    type Rejection = AppError;

    async fn from_request(request: Request, state: &S) -> Result<Self, AppError> {
        let bytes = Bytes::from_request(request, state)
            .await
            .map_err(|error: BytesRejection| AppError::InvalidRequest(error.body_text()))?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|error| AppError::InvalidRequest(error.to_string()))?;
        decode(value).map(Self)
    }
}

type PathResult<T> = Result<Path<T>, PathRejection>;
type QueryResult<T> = Result<Query<T>, QueryRejection>;

impl From<PathRejection> for AppError {
    fn from(rejection: PathRejection) -> Self {
        Self::InvalidRequest(rejection.body_text())
    }
}

impl From<QueryRejection> for AppError {
    fn from(rejection: QueryRejection) -> Self {
        Self::InvalidRequest(rejection.body_text())
    }
}

/// Proves that the request came from Telegram, before its body is read.
struct FromTelegram;

impl FromRequestParts<AppState> for FromTelegram {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        let actual = parts.headers.get(WEBHOOK_SECRET_HEADER);
        match (&state.webhook_secret, actual) {
            (Some(expected), Some(actual)) if same_secret(expected, actual.as_bytes()) => Ok(Self),
            _ => Err(AppError::Unauthorized),
        }
    }
}

async fn health() -> axum::Json<Value> {
    axum::Json(json!({ "status": "ok" }))
}

async fn webhook(
    _: FromTelegram,
    State(state): State<AppState>,
    body: Bytes,
) -> Result<StatusCode, AppError> {
    state.service.handle_update(&body).await?;
    Ok(StatusCode::OK)
}

/// Report mode, storage health, waiting inbox messages, and registered users.
#[utoipa::path(
    get, path = "/api/v1/status", security(("bearer" = [])),
    responses((status = 200, body = BotStatus), (status = 401, body = ErrorBody))
)]
async fn status(State(state): State<AppState>) -> axum::Json<BotStatus> {
    axum::Json(state.service.status().await)
}

/// Post a message to an allowlisted or registered chat, at most once per idempotency key.
#[utoipa::path(
    post, path = "/api/v1/messages", security(("bearer" = [])),
    request_body = SendMessageRequest,
    responses(
        (status = 200, body = SendMessageResponse),
        (status = 400, body = ErrorBody, description = "invalid_request"),
        (status = 401, body = ErrorBody, description = "unauthorized"),
        (status = 403, body = ErrorBody, description = "chat_not_allowed"),
        (status = 409, body = ErrorBody, description = "delivery_in_progress or delivery_unknown"),
        (status = 502, body = ErrorBody, description = "telegram_rejected or telegram_unreachable"),
        (status = 503, body = ErrorBody, description = "storage_unavailable"),
        (status = 504, body = ErrorBody, description = "delivery_unknown: may have been posted"),
    )
)]
async fn send_message(
    State(state): State<AppState>,
    JsonBody(request): JsonBody<SendMessageRequest>,
) -> Result<axum::Json<SendMessageResponse>, AppError> {
    state.service.send_message(request).await.map(axum::Json)
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct DeliveryQuery {
    /// Defaults to the configured chat.
    chat_id: Option<i64>,
}

/// Look up what happened to an idempotency key.
#[utoipa::path(
    get, path = "/api/v1/deliveries/{key}", security(("bearer" = [])),
    params(("key" = String, Path, description = "idempotency_key, percent-encoded"), DeliveryQuery),
    responses(
        (status = 200, body = DeliveryStatusResponse),
        (status = 400, body = ErrorBody, description = "invalid_request"),
        (status = 401, body = ErrorBody, description = "unauthorized"),
        (status = 503, body = ErrorBody, description = "storage_unavailable"),
    )
)]
async fn delivery_status(
    State(state): State<AppState>,
    key: PathResult<String>,
    query: QueryResult<DeliveryQuery>,
) -> Result<axum::Json<DeliveryStatusResponse>, AppError> {
    let request = DeliveryStatusRequest {
        idempotency_key: key?.0,
        chat_id: query?.0.chat_id,
    };
    state.service.delivery_status(request).await.map(axum::Json)
}

/// List messages sent to the bot, oldest first. Text with `allowlisted: false` comes from the public.
#[utoipa::path(
    get, path = "/api/v1/inbox", security(("bearer" = [])),
    params(ListInboxRequest),
    responses(
        (status = 200, body = InboxResponse),
        (status = 400, body = ErrorBody, description = "invalid_request"),
        (status = 401, body = ErrorBody, description = "unauthorized"),
        (status = 503, body = ErrorBody, description = "storage_unavailable"),
    )
)]
async fn list_inbox(
    State(state): State<AppState>,
    query: QueryResult<ListInboxRequest>,
) -> Result<axum::Json<InboxResponse>, AppError> {
    state.service.list_inbox(query?.0).await.map(axum::Json)
}

/// List users who registered with the bot, ordered by `chat_id`.
#[utoipa::path(
    get, path = "/api/v1/users", security(("bearer" = [])),
    params(ListUsersRequest),
    responses(
        (status = 200, body = ListUsersResponse),
        (status = 400, body = ErrorBody, description = "invalid_request"),
        (status = 401, body = ErrorBody, description = "unauthorized"),
        (status = 503, body = ErrorBody, description = "storage_unavailable"),
    )
)]
async fn list_users(
    State(state): State<AppState>,
    query: QueryResult<ListUsersRequest>,
) -> Result<axum::Json<ListUsersResponse>, AppError> {
    state.service.list_users(query?.0).await.map(axum::Json)
}

/// Mark an inbox message as handled.
#[utoipa::path(
    post, path = "/api/v1/inbox/{update_id}/ack", security(("bearer" = [])),
    params(("update_id" = i64, Path)),
    responses(
        (status = 200, body = AckResponse),
        (status = 400, body = ErrorBody, description = "invalid_request"),
        (status = 401, body = ErrorBody, description = "unauthorized"),
        (status = 404, body = ErrorBody, description = "not_found"),
        (status = 503, body = ErrorBody, description = "storage_unavailable"),
    )
)]
async fn ack_inbox(
    State(state): State<AppState>,
    update_id: PathResult<i64>,
) -> Result<axum::Json<AckResponse>, AppError> {
    let request = AckInboxRequest {
        update_id: update_id?.0,
    };
    state.service.ack_inbox(request).await.map(axum::Json)
}

#[derive(OpenApi)]
#[openapi(
    paths(status, send_message, delivery_status, list_inbox, ack_inbox, list_users),
    modifiers(&BearerAuth)
)]
struct ApiDoc;

struct BearerAuth;

impl Modify for BearerAuth {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let scheme = HttpBuilder::new().scheme(HttpAuthScheme::Bearer).build();
        openapi
            .components
            .get_or_insert_default()
            .add_security_scheme("bearer", SecurityScheme::Http(scheme));
    }
}
