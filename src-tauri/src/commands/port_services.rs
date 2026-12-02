use super::PortProcess;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tauri::Manager;

type Keys = BTreeSet<String>;

fn config_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    Ok(crate::data_dir::resolve_data_dir_with_mode(dir)
        .data_dir
        .join("port-services.json"))
}

fn read(path: &Path) -> anyhow::Result<Keys> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Keys::new()),
        Err(e) => Err(e.into()),
    }
}

fn update(path: &Path, keys: Vec<String>, added: bool) -> anyhow::Result<()> {
    static WRITER: Mutex<()> = Mutex::new(());
    let _guard = WRITER.lock().map_err(|_| anyhow::anyhow!("标签文件正在更新"))?;
    let mut current = read(path)?;
    for key in keys {
        anyhow::ensure!(
            key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()),
            "无效的服务标识"
        );
        if added {
            current.insert(key);
        } else {
            current.remove(&key);
        }
    }
    let dir = path.parent().ok_or_else(|| anyhow::anyhow!("找不到标签目录"))?;
    std::fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut tmp, &current)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

#[tauri::command]
pub fn set_my_port_services(app: tauri::AppHandle, keys: Vec<String>, added: bool) -> Result<(), String> {
    update(&config_path(&app)?, keys, added).map_err(|e| format!("保存服务标签失败：{e}"))
}

fn shared_host(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let stem = name.trim_end_matches(".exe");
    matches!(
        stem,
        "node"
            | "bun"
            | "deno"
            | "pythonw"
            | "java"
            | "javaw"
            | "dotnet"
            | "php"
            | "ruby"
            | "uvicorn"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "svchost"
            | "rundll32"
            | "wsl"
            | "electron"
            | "iisexpress"
            | "w3wp"
    ) || stem
        .strip_prefix("python")
        .is_some_and(|v| v.bytes().all(|c| c.is_ascii_digit() || c == b'.'))
}

fn service_key(row: &PortProcess, cwd: Option<&Path>) -> Option<String> {
    let exe = row.executable.trim().replace('/', "\\").to_lowercase();
    let identity = if !row.service_names.is_empty() {
        let names: BTreeSet<_> = row.service_names.iter().map(|s| s.to_lowercase()).collect();
        json!(["windows-services", names])
    } else if row.pid == 4 && row.name.eq_ignore_ascii_case("System") {
        json!(["windows-kernel"])
    } else if exe.is_empty() {
        return None;
    } else if shared_host(&row.name) {
        // A relative invocation such as "node server.js" can occur in unrelated projects.
        let cwd = cwd.map(|p| p.to_string_lossy().to_lowercase());
        let (_, args) = split_program(row.command_line.trim())?;
        if cwd.is_none() && row.project_path.is_none() {
            return None;
        }
        json!([
            "host",
            exe,
            cwd.or_else(|| row.project_path.as_ref().map(|p| p.to_lowercase())),
            args
        ])
    } else {
        json!(["application", exe])
    };
    Some(format!("{:x}", Sha256::digest(identity.to_string().as_bytes())))
}

fn split_program(line: &str) -> Option<(&str, &str)> {
    if line.is_empty() {
        return None;
    }
    let end = if let Some(quoted) = line.strip_prefix('"') {
        quoted.find('"')? + 2
    } else {
        line.find(char::is_whitespace).unwrap_or(line.len())
    };
    Some((&line[..end], line[end..].trim()))
}

pub(super) fn classify(app: &tauri::AppHandle, rows: &mut [PortProcess]) -> Result<(), String> {
    let saved = read(&config_path(app)?).map_err(|e| format!("读取服务标签失败：{e}"))?;
    let hosts: Vec<_> = rows
        .iter()
        .filter(|r| shared_host(&r.name) && r.service_names.is_empty())
        .map(|r| Pid::from_u32(r.pid))
        .collect();
    let mut system = System::new();
    if !hosts.is_empty() {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&hosts),
            true,
            ProcessRefreshKind::new().with_cwd(UpdateKind::Always),
        );
    }
    for row in rows {
        row.service_key = service_key(row, system.process(Pid::from_u32(row.pid)).and_then(|p| p.cwd()));
        row.my_service = row.service_key.as_ref().is_some_and(|k| saved.contains(k));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_tags_survive_restart_and_keep_projects_separate() {
        let mut row = super::super::tests::process();
        row.executable = r"C:\bin\node.exe".into();
        row.command_line = r#""C:\bin\node.exe" server.js"#.into();
        let cwd = Some(Path::new(r"C:\projects\one"));
        let key = service_key(&row, cwd).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("services.json");
        update(&file, vec![key.clone()], true).unwrap();
        row.pid += 1;
        row.started_at = "99999".into();
        row.endpoints[0].port += 1;
        assert!(read(&file).unwrap().contains(&service_key(&row, cwd).unwrap()));
        assert_ne!(
            service_key(&row, Some(Path::new(r"C:\projects\two"))).as_ref(),
            Some(&key)
        );
        row.command_line.push_str(" --other");
        assert_ne!(service_key(&row, cwd).as_ref(), Some(&key));
        update(&file, vec![key], false).unwrap();
        assert!(read(&file).unwrap().is_empty());
    }
}
