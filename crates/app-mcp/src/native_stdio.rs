//! Codex stdio entry for native sessions requiring the caller's workspace and
//! environment. Use a transient native probe for discovery, then forward all
//! JSON-RPC messages on one dedicated native connection until the caller exits.
use crate::{client_stdio::StdioMcpClient, config::load_config, McpServerConfig};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::{
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn reply(client: &mut StdioMcpClient, req: &Value) -> Result<Value> {
    client.write_message(req).await?;
    loop {
        let msg = client.read_message().await?;
        if msg.get("method").is_none() && msg.get("id") == req.get("id") {
            return Ok(msg);
        }
        write(&msg).await?;
    }
}
async fn write(msg: &Value) -> Result<()> {
    let mut out = tokio::io::stdout();
    out.write_all(&serde_json::to_vec(msg)?).await?;
    out.write_all(b"\n").await?;
    out.flush().await?;
    Ok(())
}
async fn connect(cfg: &McpServerConfig, init: &Value, initialized: Option<&Value>) -> Result<StdioMcpClient> {
    let mut client = StdioMcpClient::spawn(cfg)?;
    let response = reply(&mut client, init).await?;
    if response.get("error").is_some() {
        bail!("native session initialization failed")
    }
    if let Some(n) = initialized {
        client.write_message(n).await?;
    }
    Ok(client)
}
// Cache only explicitly configured, project-independent discovery. The native
// executable version, desktop mode and original client handshake partition entries.
async fn discovery_dir(cfg: &McpServerConfig, root: &Path, params: &Value) -> Option<PathBuf> {
    if !cfg.replay_discovery {
        return None;
    }
    let exe = std::fs::metadata(cfg.command.as_ref()?).ok()?;
    let modified = exe.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    let gui = match &cfg.auto_start {
        Some(app) => crate::app_launcher::app_ready(app).await,
        None => false,
    };
    let mut key = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_vec(cfg).ok()?.hash(&mut key);
    serde_json::to_vec(params).ok()?.hash(&mut key);
    (exe.len(), modified, gui).hash(&mut key);
    Some(root.join("native-discovery-v1").join(format!("{:016x}", key.finish())))
}
fn entry(dir: Option<&Path>, req: &Value) -> Option<PathBuf> {
    let method = req["method"].as_str()?;
    if method != "initialize" {
        // Forward pagination, filters and extension parameters to the actual server.
        if let Some(params) = req.get("params").filter(|p| !p.is_null()) {
            for (k, v) in params.as_object()? {
                if k != "_meta" || v.as_object()?.keys().any(|x| x != "progressToken") {
                    return None;
                }
            }
        }
    }
    Some(dir?.join(format!("{}.json", method.replace('/', "-"))))
}
async fn cached(path: Option<&Path>, msg: &Value) -> Option<Value> {
    let bytes = tokio::fs::read(path?).await.ok()?;
    let mut value: Value = serde_json::from_slice(&bytes).ok()?;
    value.as_object_mut()?.insert("id".into(), msg.get("id")?.clone());
    Some(value)
}
async fn store(path: Option<&Path>, reply: &Value) {
    let Some(path) = path else { return };
    if reply.get("result").is_none() && reply["error"]["code"].as_i64() != Some(-32601) {
        return;
    }
    let Some(parent) = path.parent() else { return };
    if tokio::fs::create_dir_all(parent).await.is_err() {
        return;
    }
    let tmp = parent.join(uuid::Uuid::new_v4().to_string());
    if let Ok(bytes) = serde_json::to_vec(reply) {
        if tokio::fs::write(&tmp, bytes).await.is_ok() {
            let _ = tokio::fs::rename(&tmp, path).await;
        }
        let _ = tokio::fs::remove_file(tmp).await;
    }
}
pub fn run(name: &str) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(run_async(name))
}
async fn run_async(name: &str) -> Result<()> {
    let dir = std::env::var_os("MYAPP_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("com.myapp.app")))
        .context("missing myAPP data directory")?;
    let registry = load_config(&dir.join("mcp-servers.json"))?;
    let mut url = reqwest::Url::parse(&format!("http://127.0.0.1:{}/mcp/native", registry.effective_port()))?;
    url.path_segments_mut()
        .map_err(|_| anyhow::anyhow!("invalid gateway URL"))?
        .push(name);
    let token = tokio::fs::read_to_string(dir.join("mcp-native-token")).await?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(3))
        .build()?;
    let allowed = || http.head(url.clone()).bearer_auth(token.trim()).send();
    allowed()
        .await
        .context("myAPP gateway is unavailable")?
        .error_for_status()?;
    let cfg = registry
        .servers
        .into_iter()
        .find(|s| s.name == name && s.native_session && s.enabled && s.transport == "stdio")
        .context("native stdio entry missing or disabled")?;
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let mut init = None;
    let mut initialized = None;
    let mut discovery = None;
    while let Some(line) = input.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = serde_json::from_str(&line)?;
        match msg["method"].as_str().unwrap_or("") {
            "initialize" => {
                discovery = discovery_dir(&cfg, &dir, &msg["params"]).await;
                let path = entry(discovery.as_deref(), &msg);
                let response = if let Some(value) = cached(path.as_deref(), &msg).await {
                    value
                } else {
                    let mut probe = StdioMcpClient::spawn(&cfg)?;
                    let response = reply(&mut probe, &msg).await?;
                    store(path.as_deref(), &response).await;
                    response
                };
                write(&response).await?;
                if response.get("error").is_some() {
                    return Ok(());
                }
                init = Some(msg);
            }
            "notifications/initialized" => initialized = Some(msg),
            "ping" => write(&serde_json::json!({"jsonrpc":"2.0","id":msg["id"],"result":{}})).await?,
            "tools/list" | "resources/list" | "resources/templates/list" | "prompts/list" => {
                let path = entry(discovery.as_deref(), &msg);
                if let Some(cached) = cached(path.as_deref(), &msg).await {
                    write(&cached).await?;
                    continue;
                }
                let mut probe = connect(
                    &cfg,
                    init.as_ref().context("expected initialize")?,
                    initialized.as_ref(),
                )
                .await?;
                let response = reply(&mut probe, &msg).await?;
                store(path.as_deref(), &response).await;
                write(&response).await?;
            }
            _ => {
                allowed().await?.error_for_status()?;
                let mut client = connect(
                    &cfg,
                    init.as_ref().context("expected initialize")?,
                    initialized.as_ref(),
                )
                .await?;
                client.write_message(&msg).await?;
                // Both directions stay live during long calls, progress, and cancellation.
                loop {
                    tokio::select! {
                        next=input.next_line()=>match next?{
                            Some(s) if !s.trim().is_empty()=>{
                                let msg:Value=serde_json::from_str(&s)?;
                                if msg.get("id").is_some() && msg.get("method").is_some() && !allowed().await.is_ok_and(|r|r.status().is_success()) {
                                    write(&serde_json::json!({"jsonrpc":"2.0","id":msg["id"],"error":{"code":-32603,"message":"myAPP gateway unavailable or backend disabled"}})).await?;
                                } else {client.write_message(&msg).await?;}
                            },
                            Some(_)=>continue,
                            None=>return Ok(()),
                        },
                        next=client.read_message()=>write(&next?).await?,
                    }
                }
            }
        }
    }
    Ok(())
}
