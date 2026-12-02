//! Runtime-only project services. One desktop owns all jobs. Nothing is added to launch-items.json.
use crate::commands::launcher::LaunchItem;
use anyhow::{ensure, Context, Result};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
use uuid::Uuid;

#[derive(Clone, Serialize)]
pub struct Service {
    id: String,
    name: String,
    project: PathBuf,
    cwd: PathBuf,
    #[serde(skip_serializing)]
    command: String,
    #[serde(skip_serializing)]
    args: Vec<String>,
}
impl Service {
    #[cfg(windows)]
    fn launch_item(&self) -> LaunchItem {
        LaunchItem {
            id: self.id.clone(),
            name: self.name.clone(),
            workdir: Some(self.cwd.to_string_lossy().into_owned()),
            command: self.command.clone(),
            args: self.args.clone(),
            managed_test: true,
            enabled: true,
            ..Default::default()
        }
    }
}
#[derive(Deserialize)]
pub struct Start {
    project: PathBuf,
    cwd: Option<PathBuf>,
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
}
#[derive(Serialize)]
pub struct Started {
    started: bool,
    service: Service,
}
static RUNS: LazyLock<Mutex<Vec<Service>>> = LazyLock::new(Default::default);
fn runs() -> std::sync::MutexGuard<'static, Vec<Service>> {
    RUNS.lock().unwrap_or_else(|e| e.into_inner())
}
fn project_dir(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute() && path.is_dir(), "请提供当前项目的绝对目录");
    Ok(dunce::canonicalize(path)?)
}
#[cfg(windows)]
fn start(input: Start) -> Result<Started> {
    let project = project_dir(&input.project)?;
    let cwd = dunce::canonicalize(project.join(input.cwd.as_deref().unwrap_or(Path::new(""))))?;
    ensure!(cwd.is_dir() && cwd.starts_with(&project), "工作目录须位于当前项目内");
    let name = input.name.trim();
    let command = input.command.trim();
    ensure!(!name.is_empty() && !command.is_empty(), "请提供服务名和启动命令");
    let mut active = runs();
    if let Some(row) = active.iter().find(|r| r.project == project && r.name == name) {
        ensure!(
            row.cwd == cwd && row.command == command && row.args == input.args,
            "同名服务正在运行，但启动参数不同"
        );
        return Ok(Started {
            started: false,
            service: row.clone(),
        });
    }
    let service = Service {
        id: Uuid::new_v4().to_string(),
        name: name.into(),
        project,
        cwd,
        command: command.into(),
        args: input.args,
    };
    let run = crate::managed_test::Run::start(&service.launch_item())?;
    let id = service.id.clone();
    std::thread::Builder::new()
        .name("myapp-test-wait".into())
        .spawn(move || {
            let _ = run.wait();
            runs().retain(|s| s.id != id);
        })?;
    active.push(service.clone());
    Ok(Started { started: true, service })
}
#[cfg(not(windows))]
fn start(_: Start) -> Result<Started> {
    anyhow::bail!("测试服务目前支持 Windows 桌面端")
}
#[cfg(windows)]
pub(crate) fn active_items() -> Vec<LaunchItem> {
    runs().iter().map(Service::launch_item).collect()
}
fn stop(id: &str, project: Option<&Path>) -> Result<()> {
    let mut active = runs();
    let Some(i) = active
        .iter()
        .position(|r| r.id == id && project.is_none_or(|p| r.project == p))
    else {
        anyhow::bail!("当前范围内没有这次运行，服务可能已退出");
    };
    #[cfg(windows)]
    crate::managed_test::stop(&active[i].id)?;
    active.remove(i);
    Ok(())
}
#[tauri::command(async)]
pub fn list_test_runs() -> Vec<Service> {
    runs().clone()
}
#[tauri::command(async)]
pub fn stop_test_run(id: String) -> Result<(), String> {
    stop(&id, None).map_err(|e| e.to_string())
}

fn token(dir: &Path) -> Result<String> {
    let path = dir.join("test-services-token");
    if !path.exists() {
        std::fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        write!(tmp, "{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())?;
        tmp.as_file().sync_all()?;
        if let Err(e) = tmp.persist_noclobber(&path) {
            if e.error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e.into());
            }
        }
    }
    let token = std::fs::read_to_string(path)?;
    ensure!(token.trim().len() >= 32, "invalid test service credential");
    Ok(format!("Bearer {}", token.trim()))
}
pub(crate) fn routes(dir: &Path) -> Router {
    match token(dir) {
        Ok(auth) => Router::new().route("/mcp/test-services", post(rpc)).with_state(auth),
        Err(e) => {
            log::error!("Test service endpoint unavailable: {e}");
            Router::new()
        }
    }
}
fn tools() -> Value {
    let project = json!({"type":"string","description":"Current project's absolute root directory; pass the same root for frontend and backend."});
    let definition = |name: &str, description: &str, properties: Value, required: Vec<&str>| {
        json!({"name":name,"description":description,
       "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}})
    };
    json!({"tools":[
        definition("list_test_services","List this project's live temporary test services and actual listening endpoints in myAPP.",json!({"project":project}),vec!["project"]),
        definition("start_test_service","Start a local project test service in myAPP. No registration needed. Wait for application readiness separately. Clean up only when started=true unless asked to keep it running.",
            json!({"project":project,"cwd":{"type":"string","description":"Optional working directory within project, e.g. frontend."},"name":{"type":"string","description":"Stable service name within project, e.g. frontend."},"command":{"type":"string","description":"Executable or script, e.g. npm.cmd or python.exe."},"args":{"type":"array","items":{"type":"string"}}}),vec!["project","name","command"]),
        definition("stop_test_service","Stop one exact run and its descendants in this project. Use its returned id.",json!({"project":project,"id":{"type":"string"}}),vec!["project","id"])
    ]})
}
async fn call(name: &str, args: Value) -> Result<Value> {
    match name {
        "start_test_service" => Ok(serde_json::to_value(start(serde_json::from_value(args)?)?)?),
        "list_test_services" | "stop_test_service" => {
            let project = project_dir(Path::new(args["project"].as_str().context("缺少项目目录")?))?;
            if name == "stop_test_service" {
                stop(args["id"].as_str().context("缺少运行 ID")?, Some(&project))?;
                return Ok(json!({"stopped":true}));
            }
            let services: Vec<_> = runs().iter().filter(|r| r.project == project).cloned().collect();
            #[cfg(windows)]
            let rows = crate::commands::ports::scan_test_ports(services.iter().map(Service::launch_item).collect())
                .await
                .map_err(anyhow::Error::msg)?;
            let mut out = Vec::new();
            for s in services {
                let mut value = serde_json::to_value(&s)?;
                #[cfg(windows)]
                {
                    value["listeners"] = serde_json::to_value(
                        rows.iter()
                            .filter(|r| r.test_id.as_deref() == Some(&s.id))
                            .map(|r| json!({"pid":r.pid,"endpoints":r.endpoints}))
                            .collect::<Vec<_>>(),
                    )?;
                }
                out.push(value);
            }
            Ok(json!({"services":out}))
        }
        _ => anyhow::bail!("unknown test service tool"),
    }
}
async fn rpc(State(auth): State<String>, headers: HeaderMap, Json(msg): Json<Value>) -> Response {
    if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some(auth.as_str()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if msg.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let result = match msg["method"].as_str() {
        Some("initialize") => server_info(),
        Some("ping") => json!({}),
        Some("tools/list") => tools(),
        Some("tools/call") => {
            match call(
                msg["params"]["name"].as_str().unwrap_or(""),
                msg["params"]["arguments"].clone(),
            )
            .await
            {
                Ok(v) => json!({"content":[{"type":"text","text":v.to_string()}]}),
                Err(e) => json!({"isError":true,"content":[{"type":"text","text":format!("{e:#}")}]}),
            }
        }
        _ => {
            return Json(json!({"jsonrpc":"2.0","id":msg["id"],"error":{"code":-32601,"message":"Method not found"}}))
                .into_response()
        }
    };
    Json(json!({"jsonrpc":"2.0","id":msg["id"],"result":result})).into_response()
}

/// Codex starts stdio servers in the chat's workspace. Bind it here once.
/// Only meaningful calls contact the desktop; discovery never starts services.
pub fn serve_workspace() -> Result<()> {
    let project = project_dir(&std::env::current_dir()?)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(workspace_loop(project))
}
async fn workspace_loop(project: PathBuf) -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let data = crate::data_dir::resolve_data_dir_with_mode(
        PathBuf::from(std::env::var_os("APPDATA").context("找不到 APPDATA")?).join("com.myapp.app"),
    )
    .data_dir;
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(45))
        .build()?;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let mut msg: Value = serde_json::from_str(&line)?;
        let Some(id) = msg.get("id").cloned() else { continue };
        let mut reply = json!({"jsonrpc":"2.0","id":id});
        match msg["method"].as_str().unwrap_or("") {
            "initialize" => reply["result"] = server_info(),
            "ping" => reply["result"] = json!({}),
            "tools/list" => {
                let mut list = tools();
                for tool in list["tools"].as_array_mut().unwrap() {
                    let schema = &mut tool["inputSchema"];
                    schema["properties"].as_object_mut().unwrap().remove("project");
                    schema["required"].as_array_mut().unwrap().retain(|k| k != "project");
                }
                reply["result"] = list;
            }
            "tools/call" => {
                let response: Result<Value> = async {
                    let args = &mut msg["params"]["arguments"];
                    if args.is_null() {
                        *args = json!({});
                    }
                    let args = args.as_object_mut().context("工具参数应为对象")?;
                    ensure!(!args.contains_key("project"), "项目由当前工作区确定");
                    args.insert("project".into(), json!(project));
                    let port = app_mcp::config::load_config(&data.join("mcp-servers.json"))?.effective_port();
                    let secret = tokio::fs::read_to_string(data.join("test-services-token"))
                        .await
                        .context("请先启动 myAPP 桌面端")?;
                    let response = http
                        .post(format!("http://127.0.0.1:{port}/mcp/test-services"))
                        .bearer_auth(secret.trim())
                        .json(&msg)
                        .send()
                        .await
                        .context("无法连接本机 myAPP 桌面端")?;
                    Ok(response.error_for_status()?.json().await?)
                }
                .await;
                match response {
                    Ok(r) => reply = r,
                    Err(e) => {
                        reply["result"] = json!({"isError":true,"content":[{"type":"text","text":format!("{e:#}")}]})
                    }
                }
            }
            _ => reply["error"] = json!({"code":-32601,"message":"Method not found"}),
        }
        out.write_all(&serde_json::to_vec(&reply)?).await?;
        out.write_all(b"\n").await?;
        out.flush().await?;
    }
    Ok(())
}

fn server_info() -> Value {
    json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"myapp-tests","version":env!("CARGO_PKG_VERSION")}})
}
