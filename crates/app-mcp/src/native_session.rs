//! Dedicated stdio sessions for stateful MCPs. Keep native JSON-RPC payloads,
//! instructions, resource methods and tool names intact across the HTTP bridge.
use crate::{client_stdio::StdioMcpClient, GatewayHandle, McpServerConfig};
use anyhow::{anyhow, Context, Result};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::post,
    Json, Router,
};
use futures_util::stream;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{broadcast, mpsc, oneshot, Mutex};
use uuid::Uuid;

type Reply = oneshot::Sender<Value>;
struct Outgoing {
    msg: Value,
    reply: Option<Reply>,
}
#[derive(Clone)]
struct Pipe(mpsc::Sender<Outgoing>);

impl Pipe {
    fn open(cfg: &McpServerConfig, events: broadcast::Sender<String>) -> Result<Self> {
        let mut client = StdioMcpClient::spawn(cfg)?;
        let (tx, mut rx) = mpsc::channel::<Outgoing>(32);
        tokio::spawn(async move {
            let mut pending = HashMap::new();
            loop {
                tokio::select! {
                    out = rx.recv() => {
                        let Some(out) = out else { break };
                        if let Some(reply) = out.reply {
                            pending.insert(out.msg["id"].to_string(), reply);
                        }
                        if client.write_message(&out.msg).await.is_err() { break; }
                    }
                    response = client.read_message() => {
                        let Ok(msg) = response else { break };
                        if msg.get("method").is_none() {
                            if let Some(reply) = pending.remove(&msg["id"].to_string()) {
                                let _ = reply.send(msg);
                            }
                        } else {
                            let _ = events.send(msg.to_string());
                        }
                    }
                }
            }
        });
        Ok(Self(tx))
    }

    async fn send(&self, msg: Value) -> Result<Option<Value>> {
        let request = msg.get("method").is_some() && msg.get("id").is_some();
        let (tx, rx) = oneshot::channel();
        self.0
            .send(Outgoing {
                msg,
                reply: request.then_some(tx),
            })
            .await
            .map_err(|_| anyhow!("MCP session closed"))?;
        if request {
            Ok(Some(rx.await.context("MCP process exited during request")?))
        } else {
            Ok(None)
        }
    }

    async fn initialize(
        cfg: &McpServerConfig,
        init: &Value,
        events: broadcast::Sender<String>,
    ) -> Result<(Self, Value)> {
        let pipe = Self::open(cfg, events)?;
        let reply = tokio::time::timeout(Duration::from_secs(20), pipe.send(init.clone()))
            .await??
            .context("missing initialize response")?;
        if reply.get("result").is_some() {
            pipe.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
                .await?;
        }
        Ok((pipe, reply))
    }
}

struct Catalog {
    key: String,
    init: Value,
    tools: Value,
}
#[cfg(windows)]
fn client_process(peer: std::net::SocketAddr, server_port: u16) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::ERROR_INSUFFICIENT_BUFFER,
        NetworkManagement::IpHelper::{GetTcpTable2, MIB_TCPROW2},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE},
    };
    let std::net::IpAddr::V4(ip) = peer.ip() else {
        return None;
    };
    // GetTcpTable2 writes a DWORD count followed by naturally DWORD-aligned rows.
    unsafe {
        let mut size = 0;
        let mut table: Vec<u32> = Vec::new();
        loop {
            let ptr = if table.is_empty() {
                std::ptr::null_mut()
            } else {
                table.as_mut_ptr().cast()
            };
            match GetTcpTable2(ptr, &mut size, 0) {
                0 => break,
                ERROR_INSUFFICIENT_BUFFER => table.resize((size as usize).div_ceil(4), 0),
                _ => return None,
            }
        }
        let count = *table.first()? as usize;
        if count > (table.len() - 1) * 4 / std::mem::size_of::<MIB_TCPROW2>() {
            return None;
        }
        let rows = std::slice::from_raw_parts(table.as_ptr().add(1).cast::<MIB_TCPROW2>(), count);
        let row = rows.iter().find(|r| {
            r.dwLocalAddr.to_ne_bytes() == ip.octets()
                && r.dwRemoteAddr.to_ne_bytes() == [127, 0, 0, 1]
                && u16::from_be(r.dwLocalPort as u16) == peer.port()
                && u16::from_be(r.dwRemotePort as u16) == server_port
        })?;
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, row.dwOwningPid);
        (!handle.is_null()).then(|| OwnedHandle::from_raw_handle(handle))
    }
}
struct Session {
    server: String,
    key: String,
    init: Value,
    catalog: Arc<Catalog>,
    live: Mutex<Option<Pipe>>,
    events: broadcast::Sender<String>,
    created: Instant,
    #[cfg(windows)]
    owner: Option<std::os::windows::io::OwnedHandle>,
}
#[derive(Clone)]
struct Native {
    gateway: Arc<GatewayHandle>,
    catalogs: Arc<Mutex<HashMap<String, Arc<Catalog>>>>,
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
}
pub(crate) fn routes(gateway: Arc<GatewayHandle>) -> Router {
    let native = Native {
        gateway,
        catalogs: Default::default(),
        sessions: Default::default(),
    };
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject};
        let weak = Arc::downgrade(&native.sessions);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(3)).await;
                let Some(sessions) = weak.upgrade() else { break };
                sessions.lock().await.retain(|_, s| {
                    !s.owner
                        .as_ref()
                        .is_some_and(|h| unsafe { WaitForSingleObject(h.as_raw_handle(), 0) == WAIT_OBJECT_0 })
                });
            }
        });
    }
    Router::new()
        .route(
            "/mcp/native/{server}",
            post(post_rpc).get(listen).head(available).delete(close),
        )
        .with_state(native)
}
fn sid(headers: &HeaderMap) -> &str {
    headers
        .get("mcp-session-id")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
}
impl Native {
    async fn authorized(&self, headers: &HeaderMap) -> bool {
        let Some(token) = headers
            .get("authorization")
            .and_then(|s| s.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
        else {
            return false;
        };
        let path = self.gateway.native_token_path().await;
        tokio::fs::read_to_string(path)
            .await
            .is_ok_and(|s| s.trim().len() >= 32 && s.trim() == token)
    }
    async fn session(&self, name: &str, headers: &HeaderMap) -> Option<Arc<Session>> {
        self.sessions
            .lock()
            .await
            .get(sid(headers))
            .filter(|s| s.server == name)
            .cloned()
    }
    async fn initialize(
        &self,
        cfg: &McpServerConfig,
        key: &str,
        msg: &Value,
        _peer: std::net::SocketAddr,
    ) -> Result<Response> {
        let desktop_open = match &cfg.auto_start {
            Some(app) => crate::app_launcher::app_ready(app).await,
            None => false,
        };
        let build = match &cfg.command {
            Some(path) => tokio::fs::metadata(path).await.ok().and_then(|m| m.modified().ok()),
            None => None,
        };
        let catalog_key = format!("{key}:{desktop_open}:{build:?}:{}", msg["params"]);
        let mut catalogs = self.catalogs.lock().await;
        let catalog = match catalogs.get(&cfg.name).filter(|c| c.key == catalog_key) {
            Some(c) => c.clone(),
            None => {
                let (pipe, reply) = Pipe::initialize(cfg, msg, broadcast::channel(16).0).await?;
                if reply.get("error").is_some() {
                    return Ok(Json(reply).into_response());
                }
                let tools = tokio::time::timeout(
                    Duration::from_secs(20),
                    pipe.send(json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})),
                )
                .await??
                .context("missing tools/list response")?;
                let catalog = Arc::new(Catalog {
                    key: catalog_key,
                    init: reply,
                    tools,
                });
                catalogs.insert(cfg.name.clone(), catalog.clone());
                catalog
            }
        };
        drop(catalogs);
        let id = Uuid::new_v4().to_string();
        #[cfg(windows)]
        let owner = client_process(_peer, self.gateway.port().await);
        let mut sessions = self.sessions.lock().await;
        // Clients may drop a discovery-only connection without a DELETE.
        sessions.retain(|_, s| {
            s.created.elapsed() < Duration::from_secs(86400) || !s.live.try_lock().is_ok_and(|v| v.is_none())
        });
        let mut reply = catalog.init.clone();
        reply["id"] = msg["id"].clone();
        sessions.insert(
            id.clone(),
            Arc::new(Session {
                server: cfg.name.clone(),
                key: key.into(),
                init: msg.clone(),
                catalog,
                live: Mutex::new(None),
                events: broadcast::channel(128).0,
                created: Instant::now(),
                #[cfg(windows)]
                owner,
            }),
        );
        Ok(([("mcp-session-id", id)], Json(reply)).into_response())
    }
}
async fn post_rpc(
    State(native): State<Native>,
    Path(name): Path<String>,
    headers: HeaderMap,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(msg): Json<Value>,
) -> Response {
    if !native.authorized(&headers).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(cfg) = native.gateway.native_config(&name).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let key = serde_json::to_string(&cfg).unwrap_or_default();
    let method = msg["method"].as_str().unwrap_or("");
    let id = msg["id"].clone();
    let outcome: Result<Response> = async {
        if method == "initialize" {
            return native.initialize(&cfg, &key, &msg, peer).await;
        }
        let Some(session) = native.session(&name, &headers).await.filter(|s| s.key == key) else {
            return Ok(StatusCode::NOT_FOUND.into_response());
        };
        let mut live = session.live.lock().await;
        if live.is_none() {
            match method {
                "tools/list" if msg["params"].get("cursor").is_none() => {
                    let mut reply = session.catalog.tools.clone();
                    reply["id"] = id.clone();
                    return Ok(Json(reply).into_response());
                }
                "notifications/initialized" => return Ok(StatusCode::ACCEPTED.into_response()),
                "ping" => return Ok(Json(json!({"jsonrpc":"2.0","id":id,"result":{}})).into_response()),
                // These read-only discovery methods can enumerate a changing catalog.
                // A short-lived native client avoids reserving a design for merely listing it.
                "resources/list" | "resources/templates/list" | "prompts/list" => {
                    let (pipe, _) = Pipe::initialize(&cfg, &session.init, session.events.clone()).await?;
                    let reply = pipe.send(msg.clone()).await?.context("missing list response")?;
                    return Ok(Json(reply).into_response());
                }
                _ => {}
            }
            let (pipe, reply) = Pipe::initialize(&cfg, &session.init, session.events.clone()).await?;
            if reply.get("error").is_some() {
                anyhow::bail!("native handshake rejected");
            }
            *live = Some(pipe);
        }
        let pipe = live.as_ref().unwrap().clone();
        drop(live);
        Ok(match pipe.send(msg.clone()).await? {
            Some(reply) => Json(reply).into_response(),
            None => StatusCode::ACCEPTED.into_response(),
        })
    }
    .await;
    outcome.unwrap_or_else(|e| {
        Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":format!("{e:#}")}})).into_response()
    })
}
async fn available(State(native): State<Native>, Path(name): Path<String>, headers: HeaderMap) -> StatusCode {
    if !native.authorized(&headers).await {
        return StatusCode::UNAUTHORIZED;
    }
    if native.gateway.native_config(&name).await.is_some() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}
async fn close(State(native): State<Native>, Path(name): Path<String>, headers: HeaderMap) -> StatusCode {
    if !native.authorized(&headers).await {
        return StatusCode::UNAUTHORIZED;
    }
    let mut sessions = native.sessions.lock().await;
    if sessions.get(sid(&headers)).is_some_and(|s| s.server == name) {
        sessions.remove(sid(&headers));
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}
async fn listen(State(native): State<Native>, Path(name): Path<String>, headers: HeaderMap) -> Response {
    if !native.authorized(&headers).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(session) = native.session(&name, &headers).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let stream = stream::unfold(session.events.subscribe(), |mut rx| async move {
        let msg = rx.recv().await.ok()?;
        Some((Ok::<_, Infallible>(Event::default().event("message").data(msg)), rx))
    });
    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}
