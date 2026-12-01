use crate::tools::Tools;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use url::Url;

pub const LATEST: &str = "2026-07-28";
const LEGACY: [&str; 2] = ["2025-11-25", "2025-06-18"];
const VERSION_META: &str = "io.modelcontextprotocol/protocolVersion";
const BODY_LIMIT: usize = 64 * 1024;

pub struct Server {
    pub tools: Tools,
    pub allowed_hosts: Vec<String>,
    pub requests: tokio::sync::Semaphore,
}

fn server_info() -> Value {
    json!({"name":"garmin-mcp","version":env!("CARGO_PKG_VERSION")})
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn unsupported(id: &Value, version: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"Unsupported protocol version",
        "data":{"requestedVersion":version,"supportedVersions":[LATEST,LEGACY[0],LEGACY[1]]}}})
}

async fn dispatch(server: &Server, request: Value) -> Option<Value> {
    let id = &request["id"];
    let method = request["method"].as_str();
    if request["jsonrpc"] != "2.0"
        || method.is_none()
        || !(id.is_string() || id.is_number() || id.is_null())
        || request.get("id").is_some_and(Value::is_null)
    {
        return Some(error(&Value::Null, -32600, "Invalid Request"));
    }
    let method = method.unwrap();
    request.get("id")?;
    let params = &request["params"];
    if let Some(version) = params["_meta"][VERSION_META].as_str()
        && ![LATEST, LEGACY[0], LEGACY[1]].contains(&version)
        && method != "server/discover"
    {
        return Some(unsupported(id, version));
    }
    let result = match method {
        "server/discover" => {
            json!({"resultType":"complete","supportedVersions":[LATEST],"capabilities":{"tools":{}},
            "_meta":{"io.modelcontextprotocol/serverInfo":server_info()}})
        }
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|v| LEGACY.contains(v))
                .unwrap_or(LEGACY[0]);
            json!({"protocolVersion": version,"capabilities":{"tools":{}},"serverInfo":server_info()})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":server.tools.catalog()}),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Some(error(id, -32602, "Expected params.name"));
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let (content, is_error) = match server.tools.call(name, arguments).await {
                Ok(content) => (content, false),
                Err(failure) => (json!(failure), true),
            };
            let mut result = json!({"structuredContent":content,"content":[{"type":"text","text":content.to_string()}]});
            if is_error {
                result["isError"] = json!(true);
            }
            result
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

pub async fn stdio(server: Arc<Server>) -> std::io::Result<()> {
    let mut input = BufReader::new(tokio::io::stdin());
    let mut output = tokio::io::stdout();
    loop {
        let mut line = Vec::new();
        if (&mut input)
            .take((BODY_LIMIT + 1) as u64)
            .read_until(b'\n', &mut line)
            .await?
            == 0
        {
            break;
        }
        let result = if line.len() > BODY_LIMIT {
            while line.last() != Some(&b'\n') {
                line.clear();
                if (&mut input)
                    .take((BODY_LIMIT + 1) as u64)
                    .read_until(b'\n', &mut line)
                    .await?
                    == 0
                {
                    break;
                }
            }
            Some(error(&Value::Null, -32600, "Request too large"))
        } else if let Ok(request) = serde_json::from_slice(&line) {
            dispatch(&server, request).await
        } else {
            Some(error(&Value::Null, -32700, "Parse error"))
        };
        if let Some(value) = result {
            output.write_all(value.to_string().as_bytes()).await?;
            output.write_all(b"\n").await?;
            output.flush().await?;
        }
    }
    Ok(())
}

pub fn router(server: Arc<Server>) -> Router {
    Router::new()
        .route("/mcp", post(http))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(server)
}

fn trusted_host(host: &str, server: &Server) -> bool {
    if let Ok(authority) = host.parse::<axum::http::uri::Authority>() {
        return ["127.0.0.1", "[::1]", "localhost"].contains(&authority.host())
            || server
                .allowed_hosts
                .iter()
                .any(|allowed| authority.host().eq_ignore_ascii_case(allowed));
    }
    false
}

async fn http(State(server): State<Arc<Server>>, headers: HeaderMap, bytes: Bytes) -> Response {
    let header = |key| headers.get(key).and_then(|value| value.to_str().ok());
    if !header("host").is_some_and(|host| trusted_host(host, &server))
        || (headers.contains_key("origin")
            && !header("origin").is_some_and(|origin| {
                Url::parse(origin).is_ok_and(|url| {
                    matches!(url.scheme(), "https" | "http")
                        && url
                            .host_str()
                            .is_some_and(|host| trusted_host(host, &server))
                        && url.path() == "/"
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none()
                })
            }))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !header("content-type").is_some_and(|v| v.split(';').next() == Some("application/json")) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let Ok(request) = serde_json::from_slice::<Value>(&bytes) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(error(&Value::Null, -32700, "Parse error")),
        )
            .into_response();
    };
    let id = &request["id"];
    let method = request["method"].as_str().unwrap_or_default();
    let version = header("mcp-protocol-version");
    let body_version = request["params"]["_meta"][VERSION_META].as_str();
    if let Some(version) = version.or(body_version) {
        if ![LATEST, LEGACY[0], LEGACY[1]].contains(&version) {
            return (StatusCode::BAD_REQUEST, Json(unsupported(id, version))).into_response();
        }
        if version == LATEST
            && (header("mcp-protocol-version") != body_version
                || header("mcp-method") != Some(method)
                || (method == "tools/call"
                    && header("mcp-name") != request["params"]["name"].as_str()))
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(error(id, -32001, "HeaderMismatch")),
            )
                .into_response();
        }
    } else if method != "initialize"
        && method != "notifications/initialized"
        && method != "server/discover"
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(error(id, -32001, "Missing MCP-Protocol-Version")),
        )
            .into_response();
    }
    let Ok(_permit) = server.requests.try_acquire() else {
        return (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "1")]).into_response();
    };
    match dispatch(&server, request).await {
        None => StatusCode::ACCEPTED.into_response(),
        Some(response) => {
            let status = match response["error"]["code"].as_i64() {
                Some(-32601) if version == Some(LATEST) => StatusCode::NOT_FOUND,
                Some(-32600) => StatusCode::BAD_REQUEST,
                _ => StatusCode::OK,
            };
            (status, Json(response)).into_response()
        }
    }
}
