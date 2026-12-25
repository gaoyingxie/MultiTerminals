//! Versioned renamed-copy runner for `--agent-host`.
//!
//! A background host must survive both Windows' executable image lock and the
//! installer's `taskkill /IM "MultiTerminals.exe" /F`. It therefore runs from a
//! private, versioned, *renamed* copy (`mt-agent-host.exe`), exactly like the
//! terminal daemon does for its own executable, and records its pid in
//! `in-use.json` so older copies are pruned only once their host has exited.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use mt_host::fs_atomic::atomic_write;

use super::flag_env_enabled;
use super::protocol::{self, DiscoveryRecord};

pub const AGENT_HOST_EXE: &str = "mt-agent-host.exe";
pub const FORCE_COPY_ENV: &str = "MT_AGENT_HOST_FORCE_COPY";

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHostRuntime {
    pub exe: PathBuf,
    in_use: Option<PathBuf>,
    copied: bool,
}

impl AgentHostRuntime {
    /// Record which pid is running from this private copy. No-op for the
    /// development path, which nothing prunes.
    pub fn mark_in_use(&self, pid: u32) {
        let Some(path) = &self.in_use else {
            return;
        };
        let body = format!("{{\"pid\":{pid}}}");
        if let Err(error) = atomic_write(path, body.as_bytes()) {
            crate::log::log(
                "agent-host",
                "could not record which agent host is in use",
                Some(&error),
            );
        }
    }

    pub fn is_copied(&self) -> bool {
        self.copied
    }
}

/// Resolve the binary to launch. Installed builds use a versioned renamed copy
/// under `%LOCALAPPDATA%\MultiTerminals\agent-host`; dev and `MT_USER_DATA_DIR`
/// runs use `current_exe()` in place unless `MT_AGENT_HOST_FORCE_COPY=1`.
pub fn resolve(data_dir: &Path) -> Result<AgentHostRuntime, String> {
    let source = std::env::current_exe()
        .map_err(|e| format!("could not locate the current executable: {e}"))?;
    let force_copy = flag_env_enabled(FORCE_COPY_ENV);
    let dev_mode = mt_host::paths::override_dir().is_some() || is_dev_binary(&source);
    if !force_copy && dev_mode {
        return Ok(AgentHostRuntime {
            exe: source,
            in_use: None,
            copied: false,
        });
    }
    let root = if force_copy {
        data_dir.join("agent-host-bin")
    } else {
        install_root()
    };
    copy_host_binary(&source, &root, env!("CARGO_PKG_VERSION"))
}

pub fn install_root() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| mt_host::paths::user_data_dir());
    base.join("MultiTerminals").join("agent-host")
}

/// A project's `target/{debug,release}` build tree is a development run: it is
/// never installed into `$INSTDIR`, so no private copy is needed.
pub(super) fn is_dev_binary(exe: &Path) -> bool {
    let flattened = exe.to_string_lossy().to_ascii_lowercase().replace('\\', "/");
    flattened.contains("/target/debug/") || flattened.contains("/target/release/")
}

/// 8 lowercase hex characters derived from `(file_len, mtime_secs)`, so a
/// same-version hotfix with different size/mtime gets its own directory.
pub(super) fn fingerprint(file_len: u64, mtime_secs: u64) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in file_len
        .to_le_bytes()
        .into_iter()
        .chain(mtime_secs.to_le_bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:08x}", hash as u32)
}

pub(super) fn versioned_dir_name(version: &str, fp8: &str) -> String {
    format!("{version}-{fp8}")
}

fn source_fingerprint(path: &Path) -> Result<String, String> {
    let metadata = std::fs::metadata(path)
        .map_err(|e| format!("could not read metadata for {}: {e}", path.display()))?;
    let mtime_secs = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    Ok(fingerprint(metadata.len(), mtime_secs))
}

/// Copy `source` into `root/<version>-<fp8>/mt-agent-host.exe` atomically and
/// return the runtime handle for that copy.
pub(crate) fn copy_host_binary(
    source: &Path,
    root: &Path,
    version: &str,
) -> Result<AgentHostRuntime, String> {
    let fp8 = source_fingerprint(source)?;
    let dir = root.join(versioned_dir_name(version, &fp8));
    let exe = dir.join(AGENT_HOST_EXE);
    if !exe.exists() {
        copy_file_once(source, &exe)?;
    }
    Ok(AgentHostRuntime {
        exe,
        in_use: Some(dir.join("in-use.json")),
        copied: true,
    })
}

fn copy_file_once(source: &Path, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "could not create agent host directory {}: {e}",
                parent.display()
            )
        })?;
    }
    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging = dest.with_file_name(format!(
        "{AGENT_HOST_EXE}.{}.{}.part",
        std::process::id(),
        seq
    ));
    std::fs::copy(source, &staging).map_err(|e| {
        let _ = std::fs::remove_file(&staging);
        format!(
            "could not stage agent host copy at {}: {e}",
            staging.display()
        )
    })?;
    match std::fs::rename(&staging, dest) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&staging);
            if dest.exists() {
                Ok(())
            } else {
                Err(format!(
                    "could not move agent host copy into place at {}: {error}",
                    dest.display()
                ))
            }
        }
    }
}

/// Sweep old private copies whose recorded host pid is gone. The current
/// version directory and any directory with a live pid (or no valid record,
/// e.g. a copy still being staged) are left alone.
pub fn prune(data_dir: &Path) {
    let root = if mt_host::paths::override_dir().is_some() || flag_env_enabled(FORCE_COPY_ENV) {
        data_dir.join("agent-host-bin")
    } else {
        install_root()
    };
    let keep = std::env::current_exe()
        .ok()
        .and_then(|exe| source_fingerprint(&exe).ok())
        .map(|fp8| versioned_dir_name(env!("CARGO_PKG_VERSION"), &fp8));
    prune_root(&root, keep.as_deref());
}

pub(super) fn prune_root(root: &Path, keep: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let alive: Vec<u32> = crate::agent_process::read_process_table()
        .into_iter()
        .map(|row| row.pid)
        .collect();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if keep == Some(name.as_str()) || !path.is_dir() {
            continue;
        }
        let Some(pid) = in_use_pid(&path) else {
            continue;
        };
        if alive.contains(&pid) {
            continue;
        }
        if let Err(error) = std::fs::remove_dir_all(&path) {
            crate::log::log(
                "agent-host",
                "could not remove an unused agent host copy",
                Some(&error.to_string()),
            );
        }
    }
}

pub(super) fn in_use_pid(dir: &Path) -> Option<u32> {
    let raw = std::fs::read_to_string(dir.join("in-use.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let pid = value.get("pid")?.as_u64()?;
    (pid > 0 && pid <= u64::from(u32::MAX)).then_some(pid as u32)
}

/// Return a live host discovery record, spawning the detached host when none is
/// running. Uses the same boot mutex as the UI client so two callers cannot race
/// two hosts into existence for one data directory.
pub(crate) fn ensure_host_discovery(data_dir: &Path) -> Result<DiscoveryRecord, String> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let _boot = loop {
        match protocol::acquire_boot_mutex(data_dir) {
            Ok(Some(mutex)) => break mutex,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            Ok(None) => return Err("timed out waiting for the agent host boot lock".into()),
            Err(error) => return Err(error),
        }
    };
    if let Some(record) = protocol::read_discovery(data_dir) {
        if record.protocol > protocol::PROTOCOL_VERSION {
            return Err(format!(
                "agent host speaks incompatible protocol {}",
                record.protocol
            ));
        }
        if !host_pid_alive(record.pid) {
            protocol::remove_discovery_if_owned(data_dir, record.pid);
        } else if record.protocol == protocol::PROTOCOL_VERSION {
            return Ok(record);
        } else {
            super::remote_connect::retire_legacy_host(
                data_dir,
                &record,
                &format!("runtime-{}", std::process::id()),
                Duration::from_secs(3),
            );
        }
    }
    let runtime = resolve(data_dir)?;
    spawn_host(&runtime, data_dir)?;
    let spawn_deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(record) = protocol::read_discovery(data_dir) {
            if record.protocol == protocol::PROTOCOL_VERSION && host_pid_alive(record.pid) {
                return Ok(record);
            }
        }
        if Instant::now() >= spawn_deadline {
            return Err("agent host did not become ready in time".into());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn host_pid_alive(pid: u32) -> bool {
    crate::agent_process::read_process_table()
        .iter()
        .any(|row| row.pid == pid)
}

/// Spawn the resolved host detached and record its pid in `in-use.json`.
pub fn spawn_host(runtime: &AgentHostRuntime, data_dir: &Path) -> Result<u32, String> {
    let mut args = vec![OsString::from(super::AGENT_HOST_FLAG)];
    args.push(OsString::from("--data-dir"));
    args.push(OsString::from(data_dir.display().to_string()));
    let (child, breakaway) = spawn_detached(&runtime.exe, &args)?;
    let pid = child.id();
    runtime.mark_in_use(pid);
    if runtime.copied {
        if let Some(dir) = runtime.exe.parent() {
            if let (Some(root), Some(name)) = (dir.parent(), dir.file_name()) {
                // Prune copies of exited hosts after recording the new pid, never
                // touching the version directory this host was just started from.
                let keep = name.to_string_lossy().into_owned();
                prune_root(root, Some(&keep));
            }
        }
    }
    crate::log::log(
        "agent-host",
        "started the agent host",
        Some(&format!(
            "pid={pid} agent_host_detached={breakaway} exe={}",
            runtime.exe.display()
        )),
    );
    Ok(pid)
}

fn spawn_detached(exe: &Path, args: &[OsString]) -> Result<(Child, bool), String> {
    match try_spawn(exe, args, true) {
        Ok(child) => Ok((child, true)),
        Err(error) if is_access_denied(&error) => try_spawn(exe, args, false)
            .map(|child| (child, false))
            .map_err(|fallback| {
                format!(
                    "could not start agent host at {}: {fallback}",
                    exe.display()
                )
            }),
        Err(error) => Err(format!(
            "could not start agent host at {}: {error}",
            exe.display()
        )),
    }
}

fn is_access_denied(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(5)
}

#[cfg(windows)]
fn try_spawn(exe: &Path, args: &[OsString], breakaway: bool) -> std::io::Result<Child> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let mut flags = CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW;
    if breakaway {
        flags |= CREATE_BREAKAWAY_FROM_JOB;
    }
    Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(flags)
        .spawn()
}

#[cfg(not(windows))]
fn try_spawn(exe: &Path, args: &[OsString], _breakaway: bool) -> std::io::Result<Child> {
    Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}
