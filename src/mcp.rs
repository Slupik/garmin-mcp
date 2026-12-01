use crate::tools::Tools;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashMap, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::oneshot,
    task::JoinSet,
};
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
    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32022,"message":"Unsupported protocol version",
        "data":{"requested":version,"supported":[LATEST,LEGACY[0],LEGACY[1]]}}})
}

fn body_version(request: &Value) -> Option<&str> {
    request["params"]["_meta"][VERSION_META].as_str()
}

fn valid_request(request: &Value) -> bool {
    request["jsonrpc"] == "2.0"
        && request["method"].is_string()
        && request
            .get("id")
            .is_none_or(|id| id.is_string() || id.is_i64() || id.is_u64())
        && request.get("params").is_none_or(Value::is_object)
}

async fn dispatch(server: &Server, request: Value) -> Option<Value> {
    if !valid_request(&request) {
        return Some(error(&Value::Null, -32600, "Invalid Request"));
    }
    let id = request.get("id")?;
    let method = request["method"].as_str().unwrap();
    let params = &request["params"];
    let version = body_version(&request);
    if let Some(version) = version
        && ![LATEST, LEGACY[0], LEGACY[1]].contains(&version)
    {
        return Some(unsupported(id, version));
    }
    let modern = version == Some(LATEST);
    let mut result = match method {
        "server/discover" => {
            json!({"resultType":"complete","supportedVersions":[LATEST],"capabilities":{"tools":{}},
            "_meta":{"io.modelcontextprotocol/serverInfo":server_info()}})
        }
        "initialize" if !modern => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|v| LEGACY.contains(v))
                .unwrap_or(LEGACY[0]);
            json!({"protocolVersion": version,"capabilities":{"tools":{}},"serverInfo":server_info()})
        }
        "ping" => json!({}),
        "tools/list" => {
            if params.get("cursor").is_some() {
                return Some(error(id, -32602, "The Garmin tool catalog has one page."));
            }
            json!({"tools":server.tools.catalog()})
        }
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
    if modern && matches!(method, "tools/list" | "tools/call") {
        result["resultType"] = json!("complete");
    }
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

async fn read_frame(
    input: &mut BufReader<tokio::io::Stdin>,
) -> std::io::Result<Option<Result<Value, Value>>> {
    let mut frame = Vec::new();
    if input
        .take((BODY_LIMIT + 1) as u64)
        .read_until(b'\n', &mut frame)
        .await?
        == 0
    {
        return Ok(None);
    }
    if frame.len() <= BODY_LIMIT {
        return Ok(Some(
            serde_json::from_slice(&frame).map_err(|_| error(&Value::Null, -32700, "Parse error")),
        ));
    }
    while frame.last() != Some(&b'\n') {
        frame.clear();
        if input
            .take((BODY_LIMIT + 1) as u64)
            .read_until(b'\n', &mut frame)
            .await?
            == 0
        {
            break;
        }
    }
    Ok(Some(Err(error(&Value::Null, -32600, "Request too large"))))
}

pub async fn stdio(server: Arc<Server>) -> std::io::Result<()> {
    let (writer, mut frames) = tokio::sync::mpsc::channel(4);
    let reader = tokio::spawn(async move {
        let mut input = BufReader::new(tokio::io::stdin());
        while let Some(frame) = read_frame(&mut input).await? {
            if writer.send(frame).await.is_err() {
                break;
            }
        }
        Ok::<_, std::io::Error>(())
    });
    let mut output = tokio::io::stdout();
    let mut tasks = JoinSet::new();
    let mut cancellations = HashMap::<String, Option<oneshot::Sender<()>>>::new();
    let mut eof = false;
    while !eof || !tasks.is_empty() {
        let reply = tokio::select! {
            frame = frames.recv(), if !eof => match frame {
                None => { eof = true; None }
                Some(Err(reply)) => Some(reply),
                Some(Ok(request)) if !valid_request(&request) => Some(error(&Value::Null,-32600,"Invalid Request")),
                Some(Ok(request)) if request.get("id").is_none() => {
                    if request["method"] == "notifications/cancelled"
                        && let Some(id) = request["params"].get("requestId")
                        && let Some(cancel) = cancellations.get_mut(&id.to_string()).and_then(Option::take) {
                        let _ = cancel.send(());
                    }
                    None
                }
                Some(Ok(request)) => {
                    let id = request["id"].to_string();
                    if cancellations.len() >= 4 || cancellations.contains_key(&id) {
                        Some(error(&request["id"],-32603,"Too many requests or duplicate active id. Retry after an in-flight call completes."))
                    } else {
                        let (cancel,mut cancelled) = oneshot::channel();
                        cancellations.insert(id.clone(),Some(cancel));
                        let server = server.clone();
                        tasks.spawn(async move {
                            let reply = tokio::select! {
                                biased;
                                _ = &mut cancelled => None,
                                reply = dispatch(&server,request) => reply,
                            };
                            (id,reply)
                        });
                        None
                    }
                }
            },
            result = tasks.join_next(), if !tasks.is_empty() => {
                match result {
                    Some(Ok((id,reply))) => {
                        if cancellations.remove(&id).flatten().is_some() { reply } else { None }
                    }
                    Some(Err(error)) => return Err(std::io::Error::other(error)),
                    None => None,
                }
            },
        };
        if let Some(reply) = reply {
            output.write_all(reply.to_string().as_bytes()).await?;
            output.write_all(b"\n").await?;
            output.flush().await?;
        }
    }
    reader.await.map_err(std::io::Error::other)?
}

pub fn router(server: Arc<Server>) -> Router {
    Router::new().route("/mcp", any(http)).with_state(server)
}

fn trusted_host(host: &str, server: &Server) -> bool {
    host.parse::<axum::http::uri::Authority>()
        .is_ok_and(|authority| {
            ["127.0.0.1", "[::1]", "localhost"].contains(&authority.host())
                || server
                    .allowed_hosts
                    .iter()
                    .any(|allowed| authority.host().eq_ignore_ascii_case(allowed))
        })
}

fn header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut all = headers.get_all(key).iter();
    let value = all.next()?.to_str().ok()?;
    all.next().is_none().then_some(value)
}

fn decode_name(value: &str) -> Option<Cow<'_, str>> {
    if let Some(encoded) = value
        .strip_prefix("=?base64?")
        .and_then(|v| v.strip_suffix("?="))
    {
        return String::from_utf8(STANDARD.decode(encoded).ok()?)
            .ok()
            .map(Cow::Owned);
    }
    Some(Cow::Borrowed(value))
}

fn accepts_json(headers: &HeaderMap) -> bool {
    let accepts = headers.get_all("accept");
    if accepts.iter().next().is_none() {
        return true;
    }
    accepts
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|part| {
            let mut params = part.split(';').map(str::trim);
            matches!(
                params.next(),
                Some("application/json" | "application/*" | "*/*")
            ) && !params.any(|parameter| {
                parameter
                    .strip_prefix("q=")
                    .and_then(|value| value.parse::<f32>().ok())
                    == Some(0.0)
            })
        })
}

async fn http(State(server): State<Arc<Server>>, request: Request) -> Response {
    let headers = request.headers();
    let hdr = |key| header(headers, key);
    if !hdr("host").is_some_and(|host| trusted_host(host, &server))
        || (headers.contains_key("origin")
            && !hdr("origin").is_some_and(|origin| {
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
    if request.method() != Method::POST {
        return (StatusCode::METHOD_NOT_ALLOWED, [("allow", "POST")]).into_response();
    }
    if !hdr("content-type").is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
    }) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    if !accepts_json(headers) {
        return StatusCode::NOT_ACCEPTABLE.into_response();
    }
    let Ok(_permit) = server.requests.try_acquire() else {
        return (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "1")]).into_response();
    };
    let (parts, body) = request.into_parts();
    let Ok(bytes) = to_bytes(body, BODY_LIMIT).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(request) = serde_json::from_slice::<Value>(&bytes) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(error(&Value::Null, -32700, "Parse error")),
        )
            .into_response();
    };
    if !valid_request(&request) {
        return (
            StatusCode::BAD_REQUEST,
            Json(error(&Value::Null, -32600, "Invalid Request")),
        )
            .into_response();
    }
    let id = &request["id"];
    let method = request["method"].as_str().unwrap();
    let headers = &parts.headers;
    let version = header(headers, "mcp-protocol-version");
    let declared = body_version(&request);
    let modern = declared.is_some()
        || version.is_some_and(|version| !LEGACY.contains(&version))
        || method == "server/discover";
    if modern {
        let matches_name = method != "tools/call" || {
            let name = header(headers, "mcp-name").and_then(decode_name);
            name.is_some() && name.as_deref() == request["params"]["name"].as_str()
        };
        if version.is_none()
            || version != declared
            || header(headers, "mcp-method") != Some(method)
            || !matches_name
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(error(id, -32020, "HeaderMismatch")),
            )
                .into_response();
        }
        if let Some(version) = version
            && version != LATEST
        {
            return (StatusCode::BAD_REQUEST, Json(unsupported(id, version))).into_response();
        }
    } else if (headers.contains_key("mcp-protocol-version") && version.is_none())
        || (version.is_none() && method != "initialize" && method != "notifications/initialized")
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(error(
                id,
                -32020,
                "Missing or malformed MCP-Protocol-Version",
            )),
        )
            .into_response();
    }
    match dispatch(&server, request).await {
        None => StatusCode::ACCEPTED.into_response(),
        Some(response) => {
            let status = match response["error"]["code"].as_i64() {
                Some(-32601) if modern => StatusCode::NOT_FOUND,
                Some(-32600) => StatusCode::BAD_REQUEST,
                _ => StatusCode::OK,
            };
            (status, Json(response)).into_response()
        }
    }
}
