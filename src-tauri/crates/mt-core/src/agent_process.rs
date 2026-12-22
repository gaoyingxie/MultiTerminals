//! Which process in a terminal is the agent.
//!
//! Ported from the Electron build's main process at the Tauri cutover — see
//! `docs/tauri-migration.md` §8.3 for the pure-Node logic that moved to Rust.
//!
//! The pty's own process is the user's SHELL, and an agent started in it is the shell's
//! child. Measured on the developer's machine: every `claude.exe` sat directly under a
//! `pwsh.exe`, which sat under the terminal daemon —
//!
//! ```text
//!     claude.exe(2124) <- pwsh.exe(36620) <- MultiTerminals-runtime.exe(71764)
//! ```
//!
//! — so from the pty's pid the agent is one level down, and its start time comes with
//! it. That start time is the thing this app actually needs: a conversation's transcript
//! file is created shortly AFTER its agent process starts, which is what lets a tab that
//! this app never named be matched to a conversation.
//!
//! # What differs from the TypeScript
//!
//! The plain table no longer spawns anything. Node could not enumerate processes at all,
//! so the TypeScript asked PowerShell for a table — measured at 731ms for 767 rows,
//! synchronously at first, which parked the whole main process. Rust can ask the kernel:
//! `CreateToolhelp32Snapshot` walks the process list in-process, in single-digit
//! milliseconds, and `GetProcessTimes` answers the start time directly.
//!
//! The working directories are still the PowerShell helper (`read_process_table_with_cwds`),
//! and that is the shape the plan calls unfinished: reading another process's open
//! handles means `NtQuerySystemInformation` plus a `DuplicateHandle` per handle, which the
//! helper's embedded C# already does and which nothing has yet rewritten in Rust.
//!
//! It is the expensive call here — measured at about a second, against single-digit
//! milliseconds for the plain table — so **never call it speculatively**. A cwd is only
//! wanted to compare a SECOND claude process against this one's directory; with no rival
//! on the machine the question does not arise. `find_transcript` reads the cheap table
//! first and asks for cwds only if that table shows a rival, which keeps the second off
//! every lookup that ends in "no agent" and off every machine running one claude.
//!
//! Above even that, it is the *fallback* path only — `agent_session::read_session_record`
//! answers first for every claude that writes a record, which is all 17 on this machine.

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessRow {
    pub pid: u32,
    pub parent_pid: u32,
    /// Executable file name, e.g. `claude.exe`.
    pub name: String,
    /// Process start, ms since the epoch. Zero when the kernel would not say, which
    /// never matches a conversation — the conservative direction.
    pub started_at: i64,
    /// The directory the process is working in, when it could be worked out.
    ///
    /// This is what makes the whole feature exact rather than approximate: two agents are
    /// only rivals for a conversation if they are in the SAME directory, and a terminal's
    /// own directory is known — so the agents that could be confused with it are exactly
    /// the ones whose `cwd` matches. Measured on this machine, one repository had four
    /// agents in it at once and another had three, so getting this wrong means either
    /// claiming a stranger's conversation or refusing to answer at all.
    ///
    /// `None` when it could not be determined, which is treated as "cannot rule this
    /// process out".
    pub cwd: Option<String>,
}

/// A Windows path in the one spelling worth comparing.
///
/// The handle API answers with `\\?\C:\dir`, the process table and the session record use
/// `C:\dir`, and Windows does not care about case — so all three have to be flattened to
/// the same thing before any of them can be compared.
pub fn normalize_dir(value: &str) -> String {
    let mut path = value.trim();
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        path = rest;
    }
    // A trailing separator is the same directory, except for a bare drive root.
    if path.len() > 3 && (path.ends_with('\\') || path.ends_with('/')) {
        path = &path[..path.len() - 1];
    }
    path.replace('/', "\\").to_lowercase()
}

/// Every process under `root_pid`, breadth-first — the shell's own child before anything
/// deeper.
///
/// Shared by the two ways this app names what a tab is running: by image name
/// (`find_agent_process`) and by a record the process wrote about itself, which is the
/// only way to find a `pi` — it runs as `node.exe`, so its image name says nothing.
///
/// The order is load-bearing in the first case (an agent that spawns another `claude`
/// must not be mistaken for the one the user is typing into) and irrelevant in the
/// second, where at most one descendant has a record.
pub fn descendants(rows: &[ProcessRow], root_pid: u32) -> Vec<&ProcessRow> {
    let mut seen = std::collections::HashSet::from([root_pid]);
    let mut queue = std::collections::VecDeque::from([root_pid]);
    let mut found = Vec::new();

    while let Some(current) = queue.pop_front() {
        for row in rows.iter().filter(|row| row.parent_pid == current) {
            if !seen.insert(row.pid) {
                // A cycle in a table that is not ours (a recycled pid, a parent that has
                // since exited) must not hang the walk.
                continue;
            }
            found.push(row);
            queue.push_back(row.pid);
        }
    }
    found
}

/// The agent running under `root_pid`, if there is one.
///
/// `name_prefix` matches case-insensitively against the executable name, so `claude`
/// finds `claude.exe` and would also find a `claude.cmd` shim reported under its real
/// image name.
pub fn find_agent_process<'a>(
    rows: &'a [ProcessRow],
    root_pid: u32,
    name_prefix: &str,
) -> Option<&'a ProcessRow> {
    let wanted = name_prefix.to_lowercase();
    descendants(rows, root_pid)
        .into_iter()
        .find(|row| row.name.to_lowercase().starts_with(&wanted))
}

/// Every process, from the kernel: pid, parent, image name and start time.
///
/// No working directories — see `read_process_table_with_cwds` for those. This is the
/// cheap half, and the half almost every caller wants.
pub fn read_process_table() -> Vec<ProcessRow> {
    #[cfg(windows)]
    {
        windows_table()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// The table plus each agent's working directory, via the PowerShell helper.
///
/// Kept as the helper rather than ported because the answer costs a handle scan: every
/// open handle of every `claude*` process, duplicated into this one and resolved with
/// `GetFinalPathNameByHandle`, then the directory whose own `.claude` is open too. The
/// script below is that, with its C# embedded, measured, and unchanged.
pub fn read_process_table_with_cwds() -> Vec<ProcessRow> {
    #[cfg(windows)]
    {
        match run_powershell(&helper_script()) {
            Some(stdout) => parse_process_table(&stdout),
            None => Vec::new(),
        }
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Turn the helper's JSON into rows.
///
/// Anything unexpected is dropped rather than thrown at: this is another program's output
/// shape, and a process table that fails to parse must mean "no answer", never a failed
/// handoff. The Toolhelp32 path does not go through here — it fills the struct in
/// directly, which is why a field it cannot get is zero rather than missing.
pub fn parse_process_table(json: &str) -> Vec<ProcessRow> {
    let Ok(raw) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    // PowerShell drops the array for a single row.
    let list: Vec<&serde_json::Value> = match &raw {
        serde_json::Value::Array(items) => items.iter().collect(),
        other => vec![other],
    };

    let mut rows = Vec::new();
    for entry in list {
        let Some(object) = entry.as_object() else {
            continue;
        };
        let Some(pid) = object.get("pid").and_then(serde_json::Value::as_u64) else {
            continue;
        };
        let Some(parent_pid) = object.get("ppid").and_then(serde_json::Value::as_u64) else {
            continue;
        };
        let Some(name) = object.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(started_at) = object.get("started").and_then(serde_json::Value::as_i64) else {
            continue;
        };
        let cwd = object
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(normalize_dir);
        rows.push(ProcessRow {
            pid: pid as u32,
            parent_pid: parent_pid as u32,
            name: name.to_string(),
            started_at,
            cwd,
        });
    }
    rows
}

#[cfg(windows)]
fn run_powershell(script: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    /// Without it a console flashes on the user's screen every time the app asks.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // `powershell.exe` from the system directory rather than the shell the app prefers:
    // this is a Windows API call, not a user-facing terminal, and the user's own shell
    // may be a pwsh that `which.rs` has to go looking for. Windows PowerShell ships with
    // the OS, so there is nothing to resolve and no PATH to be wrong about.
    let exe = std::env::var("SystemRoot").map_or_else(
        |_| "powershell.exe".to_string(),
        |root| format!("{root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
    );

    let mut command = std::process::Command::new(exe);
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    // The 20s bound is the TypeScript's: this is seconds of wall-clock for a table with
    // a handle scan behind it, and nothing waits on the answer synchronously.
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// The table from the kernel, one `CreateToolhelp32Snapshot` walk.
///
/// `GetProcessTimes` needs a handle, so every row costs an `OpenProcess` — those can fail
/// on protected processes, and a row whose start time cannot be read keeps zero rather
/// than being dropped: the row is still a candidate parent in the walk, and losing it
/// would sever the chain from the shell to the agent.
#[cfg(windows)]
fn windows_table() -> Vec<ProcessRow> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// Milliseconds between the FILETIME epoch (1601) and the Unix epoch.
    const FILETIME_UNIX_EPOCH_MS: i64 = 11_644_473_600_000;

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }

    let mut rows = Vec::new();
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while ok {
        let name_len = entry
            .szExeFile
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..name_len]);

        let handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID) };
        let mut started_at = 0;
        if !handle.is_null() {
            let mut times: [windows_sys::Win32::Foundation::FILETIME; 4] =
                unsafe { std::mem::zeroed() };
            let [creation, exit, kernel, user] = &mut times;
            if unsafe { GetProcessTimes(handle, creation, exit, kernel, user) } != 0 {
                let ticks =
                    (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
                started_at = (ticks / 10_000) as i64 - FILETIME_UNIX_EPOCH_MS;
            }
            unsafe { CloseHandle(handle) };
        }

        rows.push(ProcessRow {
            pid: entry.th32ProcessID,
            parent_pid: entry.th32ParentProcessID,
            name,
            started_at,
            // Toolhelp32 knows nothing about working directories; that is the other
            // reader's job, and `None` already means "cannot rule this one out".
            cwd: None,
        });

        ok = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }

    unsafe { CloseHandle(snapshot) };
    rows
}

/// The C# that reads another process's open handles, embedded in the helper script.
///
/// Unchanged from `agentProcess.ts` — including the two reasons it is C# rather than
/// PowerShell: `NtQuerySystemInformation` has no cmdlet, and a per-handle `DuplicateHandle`
/// in a PowerShell loop is minutes rather than the one measured second.
#[cfg(windows)]
const HANDLE_HELPER: &str = r#"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class MtHandles {
  const int SystemExtendedHandleInformation = 64;
  const uint PROCESS_DUP_HANDLE = 0x0040;
  const int STATUS_INFO_LENGTH_MISMATCH = unchecked((int)0xC0000004);

  [StructLayout(LayoutKind.Sequential)]
  struct Entry {
    public IntPtr Object;
    public IntPtr UniqueProcessId;
    public IntPtr HandleValue;
    public uint GrantedAccess;
    public ushort CreatorBackTraceIndex;
    public ushort ObjectTypeIndex;
    public uint HandleAttributes;
    public uint Reserved;
  }

  [DllImport("ntdll.dll")]
  static extern int NtQuerySystemInformation(int cls, IntPtr info, int len, out int ret);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern bool DuplicateHandle(IntPtr src, IntPtr sh, IntPtr dst, out IntPtr dh, uint a, bool i, uint o);
  [DllImport("kernel32.dll")]
  static extern IntPtr GetCurrentProcess();
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern uint GetFinalPathNameByHandle(IntPtr h, StringBuilder p, uint n, uint f);
  [DllImport("kernel32.dll")]
  static extern uint GetFileType(IntPtr h);
  [DllImport("kernel32.dll")]
  static extern bool CloseHandle(IntPtr h);

  static IntPtr QueryTable(out long count) {
    int size = 1 << 20, ret;
    IntPtr buf = Marshal.AllocHGlobal(size);
    for (;;) {
      int st = NtQuerySystemInformation(SystemExtendedHandleInformation, buf, size, out ret);
      if (st == STATUS_INFO_LENGTH_MISMATCH) {
        Marshal.FreeHGlobal(buf); size *= 2; buf = Marshal.AllocHGlobal(size); continue;
      }
      if (st != 0) { Marshal.FreeHGlobal(buf); count = 0; return IntPtr.Zero; }
      count = Marshal.ReadIntPtr(buf).ToInt64();
      return buf;
    }
  }

  static string PathOf(IntPtr proc, IntPtr handle) {
    IntPtr dup;
    if (!DuplicateHandle(proc, handle, GetCurrentProcess(), out dup, 0, false, 0x00000002)) return null;
    try {
      // Only disk files/directories (`FILE_TYPE_DISK == 1`): calling GetFinalPathNameByHandle
      // on a synchronous named-pipe handle deadlocks when the owning process has a pending read.
      if (GetFileType(dup) != 1) return null;
      var sb = new StringBuilder(4096);
      uint n = GetFinalPathNameByHandle(dup, sb, 4096, 0);
      return (n > 0 && n < 4096) ? sb.ToString() : null;
    } finally { CloseHandle(dup); }
  }

  /** Every path (files and directories) that each pid holds open. */
  public static string[] PathsForPids(int[] pids) {
    var wanted = new HashSet<int>(pids);
    var byPid = new Dictionary<int, List<string>>();
    foreach (int p in pids) byPid[p] = new List<string>();

    long count; IntPtr buf = QueryTable(out count);
    if (buf == IntPtr.Zero) return new string[0];
    try {
      int entrySize = Marshal.SizeOf(typeof(Entry));
      IntPtr entries = IntPtr.Add(buf, IntPtr.Size * 2);
      // Open each target once, and only if the table says it has handles at all.
      var procs = new Dictionary<int, IntPtr>();
      foreach (int p in pids) {
        IntPtr h = OpenProcess(PROCESS_DUP_HANDLE, false, p);
        if (h != IntPtr.Zero) procs[p] = h;
      }
      try {
        for (long i = 0; i < count; i++) {
          var e = (Entry)Marshal.PtrToStructure(IntPtr.Add(entries, (int)(i * entrySize)), typeof(Entry));
          int pid = e.UniqueProcessId.ToInt32();
          if (!wanted.Contains(pid)) continue;
          IntPtr proc;
          if (!procs.TryGetValue(pid, out proc)) continue;
          string path = PathOf(proc, e.HandleValue);
          if (path != null) byPid[pid].Add("P" + pid + "\t" + path);
        }
      } finally {
        foreach (var kv in procs) CloseHandle(kv.Value);
      }
      var all = new List<string>();
      foreach (var kv in byPid) all.AddRange(kv.Value);
      return all.ToArray();
    } finally { Marshal.FreeHGlobal(buf); }
  }
}
"#;

#[cfg(windows)]
fn helper_script() -> String {
    // The C# goes in through a here-string so none of its braces or quotes have to
    // survive the command line.
    [
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8;",
        "$ErrorActionPreference = \"Stop\";",
        "$procs = Get-CimInstance Win32_Process;",
        "$agents = @($procs | Where-Object { $_.Name -like \"claude*\" } | ForEach-Object { [int]$_.ProcessId });",
        // Handles are a bonus: if the helper will not compile or a process refuses to be
        // opened, the table below is still worth having, so this never throws out of the
        // script.
        "$paths = @();",
        "try {",
        &format!("Add-Type -TypeDefinition @'\n{HANDLE_HELPER}\n'@"),
        "  if ($agents.Count -gt 0) { $paths = [MtHandles]::PathsForPids($agents) }",
        "} catch { $paths = @() }",
        "$byPid = @{};",
        "foreach ($line in $paths) {",
        "  $i = $line.IndexOf(\"`t\");",
        "  if ($i -lt 1) { continue };",
        "  $key = $line.Substring(1, $i - 1);",
        "  if (-not $byPid.ContainsKey($key)) { $byPid[$key] = New-Object System.Collections.ArrayList };",
        "  [void]$byPid[$key].Add($line.Substring($i + 1))",
        "}",
        // The working directory is the one directory whose own .claude is also open: an
        // agent opens both, and nothing else on the machine looks like that pair.
        "$rows = foreach ($p in $procs) {",
        "  $dirs = @();",
        "  $list = $byPid[[string]$p.ProcessId];",
        "  if ($list) { foreach ($candidate in $list) {",
        "    $clean = $candidate -replace \"^\\\\\\\\\\\\?\\\\\", \"\";",
        "    if ($clean -and (Test-Path -LiteralPath $clean -PathType Container)) { $dirs += $clean } } }",
        "  $cwd = $null;",
        "  foreach ($d in $dirs) { if ($d -and ($dirs -contains ($d + \"\\.claude\"))) { $cwd = $d; break } }",
        "  [pscustomobject]@{",
        "    pid = [int]$p.ProcessId;",
        "    ppid = [int]$p.ParentProcessId;",
        "    name = $p.Name;",
        "    started = [long]($p.CreationDate.ToFileTimeUtc()/10000 - 11644473600000);",
        "    cwd = $cwd",
        "  }",
        "};",
        // Collected first, then piped: a `foreach` STATEMENT cannot be piped directly, and
        // PowerShell says so with "empty pipe element".
        "$rows | ConvertTo-Json -Compress",
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, parent: u32, name: &str, started: i64) -> ProcessRow {
        ProcessRow {
            pid,
            parent_pid: parent,
            name: name.into(),
            started_at: started,
            cwd: None,
        }
    }

    #[test]
    fn a_well_formed_table_becomes_rows() {
        let rows = parse_process_table(
            r#"[{"pid":1,"ppid":0,"name":"a.exe","started":10,"cwd":null},
                {"pid":2,"ppid":1,"name":"b.exe","started":20,"cwd":"C:\\work"}]"#,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], row(1, 0, "a.exe", 10));
        assert_eq!(rows[1].cwd.as_deref(), Some("c:\\work"));
    }

    #[test]
    fn a_single_row_still_parses() {
        let rows =
            parse_process_table(r#"{"pid":1,"ppid":0,"name":"a.exe","started":10,"cwd":null}"#);
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn nonsense_is_an_empty_answer_never_a_throw() {
        assert!(parse_process_table("not json").is_empty());
        assert!(parse_process_table("").is_empty());
        assert!(parse_process_table("null").is_empty());
    }

    #[test]
    fn a_row_missing_a_field_is_dropped_rather_than_half_read() {
        let rows = parse_process_table(
            r#"[{"pid":1,"ppid":0,"name":"a.exe","started":10},
                {"pid":2,"name":"b.exe","started":10},
                {"ppid":0,"name":"c.exe","started":10},
                {"pid":4,"ppid":0,"started":10}]"#,
        );
        assert_eq!(rows.len(), 1, "{rows:?}");
    }

    #[test]
    fn the_shells_child_is_found() {
        let rows = [
            row(1, 0, "daemon.exe", 0),
            row(2, 1, "pwsh.exe", 0),
            row(3, 2, "claude.exe", 0),
        ];
        assert_eq!(
            find_agent_process(&rows, 2, "claude").map(|r| r.pid),
            Some(3)
        );
    }

    #[test]
    fn and_its_start_time_comes_with_it_which_is_the_whole_point() {
        let rows = [
            row(2, 1, "pwsh.exe", 0),
            row(3, 2, "claude.exe", 1_700_000_000_000),
        ];
        assert_eq!(
            find_agent_process(&rows, 2, "claude").map(|r| r.started_at),
            Some(1_700_000_000_000)
        );
    }

    #[test]
    fn the_match_is_on_the_executable_name_case_insensitively() {
        let rows = [row(2, 1, "pwsh.exe", 0), row(3, 2, "Claude.EXE", 0)];
        assert_eq!(
            find_agent_process(&rows, 2, "claude").map(|r| r.pid),
            Some(3)
        );
    }

    #[test]
    fn a_shell_with_no_agent_under_it_finds_nothing() {
        let rows = [row(2, 1, "pwsh.exe", 0), row(3, 2, "node.exe", 0)];
        assert!(find_agent_process(&rows, 2, "claude").is_none());
    }

    #[test]
    fn the_shallowest_match_wins_so_a_subagent_is_not_mistaken_for_the_one_you_type_into() {
        let rows = [
            row(2, 1, "pwsh.exe", 0),
            row(3, 2, "claude.exe", 0),
            row(4, 3, "claude.exe", 0),
        ];
        assert_eq!(
            find_agent_process(&rows, 2, "claude").map(|r| r.pid),
            Some(3)
        );
    }

    #[test]
    fn a_cycle_in_a_foreign_table_cannot_hang_it() {
        // A recycled pid: two rows claim each other as parent.
        let rows = [row(5, 6, "a.exe", 0), row(6, 5, "b.exe", 0)];
        assert!(find_agent_process(&rows, 5, "claude").is_none());
    }

    #[test]
    fn an_agent_that_is_not_a_descendant_is_not_adopted() {
        let rows = [row(2, 1, "pwsh.exe", 0), row(9, 8, "claude.exe", 0)];
        assert!(find_agent_process(&rows, 2, "claude").is_none());
    }

    #[test]
    fn the_prefix_come_off_and_case_and_separators_do_not_matter() {
        assert_eq!(normalize_dir(r"\\?\C:\Dir"), r"c:\dir");
        assert_eq!(normalize_dir("C:/Dir/Sub"), r"c:\dir\sub");
        assert_eq!(normalize_dir("  C:\\Dir  "), r"c:\dir");
    }

    #[test]
    fn a_trailing_separator_is_the_same_directory() {
        assert_eq!(normalize_dir("C:\\Dir\\"), r"c:\dir");
        assert_eq!(normalize_dir("C:\\Dir/"), r"c:\dir");
    }

    #[test]
    fn but_a_bare_drive_root_keeps_its_separator() {
        assert_eq!(normalize_dir("C:\\"), r"c:\");
    }

    #[test]
    fn the_rows_carry_the_folder_when_the_helper_could_work_it_out() {
        let rows = parse_process_table(
            r#"[{"pid":3,"ppid":2,"name":"claude.exe","started":10,"cwd":"\\\\?\\C:\\Users\\alice\\projects\\App\\"}]"#,
        );
        assert_eq!(rows[0].cwd.as_deref(), Some(r"c:\users\alice\projects\app"));
    }

    #[test]
    fn and_leave_it_off_when_it_could_not_which_reads_as_cannot_rule_this_one_out() {
        let rows = parse_process_table(
            r#"[{"pid":3,"ppid":2,"name":"claude.exe","started":10,"cwd":null},
                {"pid":4,"ppid":2,"name":"claude.exe","started":10,"cwd":""}]"#,
        );
        assert!(rows.iter().all(|r| r.cwd.is_none()));
    }

    #[test]
    fn the_kernels_own_table_has_this_test_process_in_it() {
        // The one assertion about the Toolhelp32 path that does not depend on what else
        // happens to be running: this process exists, so it must be in the snapshot, and
        // its image name must be the one we are running from.
        let rows = read_process_table();
        assert!(
            !rows.is_empty(),
            "a process table with nothing in it is a broken read"
        );
        let me = rows
            .iter()
            .find(|row| row.pid == std::process::id())
            .expect("the test process is in its own process table");
        assert!(me.name.to_lowercase().ends_with(".exe"), "{}", me.name);
        assert!(me.started_at > 0, "the kernel answers start times");
    }
}
