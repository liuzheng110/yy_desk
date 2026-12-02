//! A named, kill-on-close Windows job binds a registered test run to its own
//! descendants. The desktop and CLI use the same job for status and stop.
use crate::commands::launcher::{item_command, LaunchItem};
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::Child,
};
use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, FILETIME, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JobObjectExtendedLimitInformation,
            OpenJobObjectW, SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        SystemServices::{JOB_OBJECT_QUERY, JOB_OBJECT_TERMINATE},
        Threading::{
            GetProcessTimes, OpenProcess, OpenThread, ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED,
            PROCESS_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
        },
    },
};

fn name(id: &str) -> Vec<u16> {
    let root = std::env::var_os("MYAPP_DATA_DIR")
        .or_else(|| std::env::var_os("APPDATA"))
        .unwrap_or_default();
    let key = Sha256::digest(format!("{}\0{}", Path::new(&root).display(), id).as_bytes());
    format!("Local\\myapp-test-{key:x}")
        .encode_utf16()
        .chain(Some(0))
        .collect()
}
fn handle(raw: windows_sys::Win32::Foundation::HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // Every caller passes a newly acquired kernel handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}
fn open(id: &str, access: u32) -> io::Result<OwnedHandle> {
    handle(unsafe { OpenJobObjectW(access, 0, name(id).as_ptr()) })
}
pub fn running(id: &str) -> bool {
    open(id, JOB_OBJECT_QUERY).is_ok()
}
/// Check job membership against the same process incarnation seen by the port scan.
pub fn owns_process(id: &str, pid: u32, started_at: &str) -> bool {
    let Ok(created) = started_at.parse::<u64>() else {
        return false;
    };
    let Ok(job) = open(id, JOB_OBJECT_QUERY) else {
        return false;
    };
    unsafe {
        let Ok(process) = handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)) else {
            return false;
        };
        let mut member = 0;
        if IsProcessInJob(process.as_raw_handle(), job.as_raw_handle(), &mut member) == 0 || member == 0 {
            return false;
        }
        let mut times: [FILETIME; 4] = std::mem::zeroed();
        GetProcessTimes(
            process.as_raw_handle(),
            &mut times[0],
            &mut times[1],
            &mut times[2],
            &mut times[3],
        ) != 0
            && ((u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime)) == created
    }
}
pub fn stop(id: &str) -> Result<()> {
    let job = match open(id, JOB_OBJECT_TERMINATE) {
        Ok(job) => job,
        Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if unsafe { TerminateJobObject(job.as_raw_handle(), 1) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
fn resume_primary(child: &Child) -> Result<()> {
    // std::process::Child owns the process handle. Its initial thread is the
    // only thread before CREATE_SUSPENDED is resumed.
    unsafe {
        let snapshot = handle(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0))?;
        let mut row: THREADENTRY32 = std::mem::zeroed();
        row.dwSize = std::mem::size_of_val(&row) as u32;
        let mut found = Thread32First(snapshot.as_raw_handle(), &mut row);
        while found != 0 {
            if row.th32OwnerProcessID == child.id() {
                let thread = handle(OpenThread(THREAD_SUSPEND_RESUME, 0, row.th32ThreadID))?;
                if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                    return Err(io::Error::last_os_error().into());
                }
                return Ok(());
            }
            found = Thread32Next(snapshot.as_raw_handle(), &mut row);
        }
    }
    bail!("找不到测试进程的初始线程")
}
pub struct Run {
    child: Child,
    _job: OwnedHandle,
}
impl Run {
    pub fn start(item: &LaunchItem) -> Result<Self> {
        let job = unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), name(&item.id).as_ptr());
            let existing = GetLastError() == ERROR_ALREADY_EXISTS;
            let job = handle(raw)?;
            if existing {
                bail!("这项测试已在运行")
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&info) as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            job
        };
        let mut command = item_command(item);
        let mut child = command
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
            .spawn()
            .context("启动测试命令失败")?;
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.into());
        }
        resume_primary(&child)?;
        Ok(Self { child, _job: job })
    }
    pub fn wait(mut self) -> Result<i32> {
        Ok(self.child.wait()?.code().unwrap_or(1))
    }
}

pub fn cli(action: &str, id: &str) -> Result<i32> {
    let default =
        std::path::PathBuf::from(std::env::var_os("APPDATA").context("APPDATA unavailable")?).join("com.myapp.app");
    let cfg = crate::data_dir::resolve_data_dir_with_mode(default)
        .data_dir
        .join("launch-items.json");
    let items: Vec<LaunchItem> = serde_json::from_slice(&std::fs::read(cfg)?)?;
    let item = items
        .iter()
        .find(|i| i.id == id && i.managed_test)
        .context("未登记的测试启动项")?;
    match action {
        "--test-run" if item.enabled => Run::start(item)?.wait(),
        "--test-stop" => {
            stop(id)?;
            Ok(0)
        }
        "--test-status" => Ok(if running(id) { 0 } else { 1 }),
        _ => bail!("测试启动项已禁用或操作无效"),
    }
}
