//! Check npm for a newer build, download it, and hand the installer to a helper that
//! outlives this process.
//!
//! # Why npm is the channel
//!
//! The two ways to install this app — the NSIS setup package from `release/`, and
//! `npm i -g multi-terminals` — end in the same place. The npm package is a delivery
//! vehicle: its tarball carries one installer, and its CLI runs it
//! (`npm/bin/multi-terminals.mjs`). So the registry is also the one address every
//! installation can ask "what is the newest version", with no separate release feed to
//! keep in step and no update to find if the package was never published.
//!
//! # Why the installation does not happen here
//!
//! `/S /UPDATE` replaces the files the installer owns *in place*, and Windows will not
//! overwrite a file that is executing. The running app is one of those files. The NSIS
//! template answers that by closing the app under `/S` — so the process that starts the
//! installer cannot be the process being replaced. This module writes a PowerShell
//! command line, launches it detached, and exits: the helper sleeps past our shutdown,
//! runs the setup with `/S /UPDATE`, and starts the freshly installed exe again.
//!
//! Nothing about that loses the user's work. Terminals belong to the daemon, which runs
//! from `<data dir>\runtime\<version>\` rather than from the install directory
//! (`runtime.rs`), and the renderer's state is flushed to `workspace.json` before the
//! window goes. The reopened window reattaches the same ptys.
//!
//! # What this does not do
//!
//! No signatures and no automatic checks. The only thing between the registry and an
//! executed installer is `dist.integrity` (the sha512 npm itself publishes) and TLS —
//! which makes the trust boundary "whoever can publish to the `multi-terminals` npm
//! package", the same boundary the CLI's `npx` path already has. A startup check would
//! also mean a network request nobody asked for, so the check is a menu row.

use base64::Engine as _;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::log;
use crate::paths;

/// `/latest` is the dist-tag resolved into one version's manifest. The full packument is
/// every version ever published — two orders of magnitude more bytes for one number.
const REGISTRY: &str = "https://registry.npmjs.org/multi-terminals/latest";

/// The installer inside the tarball, as Tauri's NSIS bundler names it:
/// `<productName>_<version>_<arch>-setup.exe`.
const INSTALLER: &str = "MultiTerminals_{version}_x64-setup.exe";

/// Where the release notes are read from, per version.
///
/// The registry cannot serve a file: `/latest` strips every field it does not know
/// (measured — `productName` and `files` are gone from the published manifest, and so is
/// `browserslist` from `autoprefixer`), and the full packument only carries README, which
/// is the wrong home for notes that grow one section per release. So the notes ship
/// INSIDE the tarball (`npm/CHANGELOG.md`, listed in its `files`) and are fetched from a
/// CDN that unpacks it on demand. jsdelivr rather than unpkg because it was measured
/// 561 ms against 1236 ms from here and it mirrors into China, which is where this app's
/// users are. A failed fetch costs the notes, never the update.
const NOTES: &str = "https://cdn.jsdelivr.net/npm/multi-terminals@{version}/CHANGELOG.md";

/// How much of the changelog a dialog is ever handed. Six releases of prose fit; a
/// pathological file does not turn a confirmation into a scroll marathon.
const NOTES_LIMIT: usize = 4000;

/// The NSIS uninstaller. Its presence is what distinguishes an installation from a
/// `cargo build` output, and therefore what makes replacing this copy legitimate.
const UNINSTALLER: &str = "uninstall.exe";

/// The directory under `%TEMP%` that downloads land in. Versioned inside so a failed
/// attempt at 0.7.5 cannot be mistaken for a good one at 0.7.6.
const STAGING: &str = "MultiTerminals-update";

/// A real setup package is about 3.7 MB. Anything under this is a truncated download or
/// a package built without the artifact, and either way must not be executed.
const MIN_INSTALLER_BYTES: u64 = 1_000_000;

/// What the settings menu needs to know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub current: String,
    pub latest: String,
    pub state: State,
    /// What changed between `current` and `latest`, newest first — empty when there is
    /// no update, and also empty when the CDN could not be reached. The dialog treats
    /// both the same way: it says a new version exists and shows no bullets.
    pub notes: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// The running build is the newest published one.
    Latest,
    /// A newer one exists and has not been downloaded yet.
    Available,
    /// A newer one is already unpacked under `STAGING`, so a click installs without
    /// waiting for the network again.
    Ready,
}

/// One version's manifest, cut down to the two fields this module reads.
#[derive(Debug, Deserialize)]
struct Latest {
    version: String,
    dist: Dist,
}

#[derive(Debug, Deserialize)]
struct Dist {
    tarball: String,
    /// `sha512-<base64>`, sometimes with other algorithms after it. Absent on very old
    /// packages — and with nothing to verify the bytes against, the update is refused
    /// rather than trusted.
    integrity: Option<String>,
}

/// Ask the registry what the newest version is, and whether this build already has it.
pub fn check() -> Result<UpdateStatus, String> {
    let current = env!("CARGO_PKG_VERSION");
    let latest = fetch()?;
    let ours = canonical_version(current)?;
    let newest = canonical_version(&latest.version)?;

    if newest <= ours {
        return Ok(UpdateStatus {
            current: current.to_string(),
            latest: latest.version,
            state: State::Latest,
            notes: String::new(),
        });
    }

    let state = match installer_for(&newest) {
        Some(path) => {
            log::log("update", "an installer was already downloaded", Some(&path.display().to_string()));
            State::Ready
        }
        None => State::Available,
    };
    Ok(UpdateStatus {
        current: current.to_string(),
        latest: latest.version,
        state,
        // Fetched after the state is known, so a slow CDN cannot delay "you are up to
        // date" — and never blocks the answer, because an empty string is a valid one.
        notes: fetch_notes(&ours, &newest),
    })
}

/// Download the newest version and unpack its installer, if that has not happened yet.
pub fn download() -> Result<UpdateStatus, String> {
    let current = env!("CARGO_PKG_VERSION");
    let latest = fetch()?;
    let ours = canonical_version(current)?;
    let newest = canonical_version(&latest.version)?;

    if newest <= ours {
        return Ok(UpdateStatus {
            current: current.to_string(),
            latest: latest.version,
            state: State::Latest,
            notes: String::new(),
        });
    }

    // Anything staged for an earlier version is garbage the moment a newer one is the
    // target: only this version's installer can run. The helper deletes its own copy
    // after a successful install (`helper_script`), so a leftover here is an install
    // that failed, or a download the user backed out of — and those would otherwise
    // accumulate one 4 MB exe per abandoned attempt.
    prune_staging(Some(&newest));

    let dir = staging_dir(&newest)?;
    let exe = dir.join(installer_name(&newest));

    if !is_installer(&exe) {
        // A clean directory per attempt: a half-written tarball from a broken network
        // must not be picked up as this version's installer.
        if dir.exists() {
            fs::remove_dir_all(&dir)
                .map_err(|e| format!("could not clear the old download at {}: {e}", dir.display()))?;
        }
        fs::create_dir_all(&dir)
            .map_err(|e| format!("could not create the download directory at {}: {e}", dir.display()))?;

        let integrity = latest.dist.integrity.as_deref().ok_or_else(|| {
            format!(
                "npm published {} without an integrity hash, so the download could not be verified; \
                 install it with `npx multi-terminals@latest` instead",
                latest.version
            )
        })?;

        let tgz = dir.join("package.tgz");
        download_verified(&latest.dist.tarball, integrity, &tgz)?;
        extract_installer(&tgz, &exe, &installer_name(&newest))?;
        let _ = fs::remove_file(&tgz);
    }

    if !is_installer(&exe) {
        return Err(format!(
            "the {} package did not carry a usable installer ({} is missing or too small)",
            latest.version,
            exe.display()
        ));
    }

    log::log("update", "installer downloaded", Some(&exe.display().to_string()));
    Ok(UpdateStatus {
        current: current.to_string(),
        latest: latest.version,
        state: State::Ready,
        // The download answer is about bytes, not about prose: `check` already asked the
        // CDN and the dialog is still showing what it said.
        notes: String::new(),
    })
}

/// Hand a downloaded installer to a detached helper, which installs it after this
/// process exits. The caller flushes state and then ends the app.
pub fn apply(version: &str) -> Result<(), String> {
    let newest = canonical_version(version)?;
    let dir = staging_dir(&newest)?;
    let setup = dir.join(installer_name(&newest));
    if !is_installer(&setup) {
        return Err(format!(
            "there is no downloaded installer for {newest}, so there is nothing to install"
        ));
    }

    let (install_dir, app_exe) = installed_exe()?;
    let log_path = paths::user_data_dir().join("update.log");
    let script = helper_script(&setup, &app_exe, &log_path, &dir, std::process::id());
    run_detached(&script)?;

    log::log(
        "update",
        &format!("{newest} handed to the installer; this window is exiting"),
        Some(&install_dir.display().to_string()),
    );
    Ok(())
}

/// Where a downloaded installer for this version lives, if it is already there.
fn installer_for(version: &Version) -> Option<PathBuf> {
    let path = staging_dir(version).ok()?.join(installer_name(version));
    is_installer(&path).then_some(path)
}

fn installed_exe() -> Result<(PathBuf, PathBuf), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("could not locate this executable: {e}"))?;
    let exe = strip_extended(&exe);
    let dir = exe
        .parent()
        .ok_or_else(|| "this executable has no directory".to_string())?
        .to_path_buf();

    // An installation is the only copy this may replace. A `cargo build --release`
    // output has no uninstaller beside it, and replacing that with a downloaded setup
    // would quietly install over a developer's build directory.
    if !dir.join(UNINSTALLER).exists() {
        return Err(format!(
            "this copy was not installed by the setup package (no {UNINSTALLER} in {}), \
             so it will not replace itself -- install the new version from npm instead",
            dir.display()
        ));
    }
    Ok((dir, exe))
}

/// Everything a PowerShell helper needs, as one `-EncodedCommand` argument.
/// Single quotes are literal except `'` (doubled), so paths need no other quoting.
fn helper_script(setup: &Path, app_exe: &Path, log_path: &Path, staging: &Path, pid: u32) -> String {
    let setup = quote_ps(setup);
    let app = quote_ps(app_exe);
    let log_path = quote_ps(log_path);
    let staging = quote_ps(staging);
    format!(
        r#"$ErrorActionPreference = 'Stop'
Start-Transcript -Path {log_path} -Append | Out-Null
$ok = $false
try {{
  # Wait for this app to exit: a crash dump can hold the exe for several seconds.
  Wait-Process -Id {pid} -Timeout 30 -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 800
  $p = Start-Process -FilePath {setup} -ArgumentList '/S','/UPDATE' -Wait -PassThru
  "installer exit code: $($p.ExitCode)"
  $ok = $p.ExitCode -eq 0
  if (-not $ok) {{ "installer failed with exit code $($p.ExitCode); keeping staged installer" }}
}} catch {{
  "FAILED: $_"
}} finally {{
  if ($ok) {{
    Remove-Item -LiteralPath {staging} -Recurse -Force -ErrorAction SilentlyContinue
  }}
  # The finish page is skipped under /S, so starting the app again is this script's job.
  Start-Sleep -Milliseconds 800
  try {{ Start-Process -FilePath {app} }} catch {{ "restart failed: $_" }}
  Stop-Transcript | Out-Null
}}
"#
    )
}

fn quote_ps(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "''"))
}

/// Start the helper with no console, no inherited handles and no parent to wait for.
///
/// `-EncodedCommand` is base64(UTF-16LE) on purpose: it is the only form that does not
/// pass through the console code page or a command line's quoting rules. A user name in
/// Chinese would otherwise be mangled before PowerShell ever saw it.
fn run_detached(script: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let encoded = {
        let mut bytes = Vec::with_capacity(script.len() * 2);
        for unit in script.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        base64::engine::general_purpose::STANDARD.encode(&bytes)
    };

    let mut command = Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
            &encoded,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: the helper gets a console nobody can see. Not
        // DETACHED_PROCESS, which is the textbook answer for "outlive the parent" and was
        // what this used at first — measured, `powershell.exe` started detached exits
        // without running a single line of `-EncodedCommand` (a probe that should have
        // written a marker file wrote nothing; the same probe with a hidden console works
        // and so does an unhidden one). Its own console is where PowerShell reports
        // startup failures; without one it gives up silently, which would have looked like
        // an update that installs nothing.
        // CREATE_NEW_PROCESS_GROUP: a Ctrl+C aimed at a terminal this app opened does not
        // travel to the installer.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }

    command
        .spawn()
        .map_err(|e| format!("could not start the installer helper: {e}"))?;
    Ok(())
}


/// The changelog sections for `current < version <= latest`, or nothing at all.
///
/// Every failure is the same answer — no notes — because notes are a courtesy riding on
/// an update that has to work without them: an unreachable CDN, a version published
/// before this file existed, a timeout on a train. None of those may change what the
/// dialog offers to do.
fn fetch_notes(current: &Version, latest: &Version) -> String {
    let url = NOTES.replace("{version}", &latest.to_string());
    let request = client().and_then(|client| {
        client
            .get(&url)
            // Shorter than the download's 120 s: the user is looking at a dialog that is
            // waiting for this, and "no notes" is a fine answer after a few seconds.
            .timeout(Duration::from_secs(8))
            .send()
            .map_err(|e| format!("{e}"))
    });
    let text = match request {
        Ok(response) if response.status().is_success() => match response.text() {
            Ok(text) => text,
            Err(e) => {
                log::log("update", &format!("notes could not be read: {e}"), None);
                return String::new();
            }
        },
        Ok(response) => {
            log::log("update", &format!("no notes at {url}: {}", response.status()), None);
            return String::new();
        }
        Err(e) => {
            log::log("update", &format!("no notes at {url}: {e}"), None);
            return String::new();
        }
    };
    notes_between(current, latest, &text).unwrap_or_default()
}

/// Cut the changelog down to the versions this update crosses, newest first.
///
/// The file is hand-written markdown with one `## <version>` section per release, in
/// descending order. Only the headings are read structurally — the body is handed to the
/// dialog as text, because the dialog is not a markdown viewer. Anything that does not
/// parse as a version is skipped rather than treated as the end of the file: a stray
/// `## 更新日志` heading (this file has one) or a `### 细节` subheading must not stop the
/// search.
fn notes_between(current: &Version, latest: &Version, text: &str) -> Option<String> {
    let mut sections: Vec<(Version, Vec<&str>)> = Vec::new();
    let mut open: Option<(Version, Vec<&str>)> = None;

    for line in text.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            if let Some(done) = open.take() {
                sections.push(done);
            }
            // A heading we cannot read is a section we do not show, but the headings
            // after it still open their own sections.
            open = heading_version(heading).map(|version| (version, Vec::new()));
            continue;
        }
        if let Some((_, body)) = open.as_mut() {
            body.push(line);
        }
    }
    if let Some(done) = open.take() {
        sections.push(done);
    }

    let mut out = String::new();
    for (version, body) in sections {
        if version <= *current || version > *latest {
            continue;
        }
        let body = plain_markdown(&body.join("\n"));
        if body.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("{version}\n{body}"));
    }

    let out = out.trim().to_string();
    if out.is_empty() {
        return None;
    }
    Some(cut_at_line(&out, NOTES_LIMIT))
}

/// `0.7.5`, or `[0.7.5] - 2026-11-24`, or `0.7.5 — 2026-11-24`: the version is the first
/// word, and a bracketed one ends at its bracket.
fn heading_version(heading: &str) -> Option<Version> {
    let heading = heading.trim();
    let token = match heading.strip_prefix('[') {
        Some(rest) => rest.split(']').next()?.trim(),
        None => heading.split_whitespace().next()?,
    };
    Version::parse(token).ok()
}

/// Strip the markdown a plain-text dialog would otherwise show literally.
///
/// The changelog is written for both audiences — the README on npm renders it — so the
/// emphasis is real there and noise here. Only the two marks that survive as visible
/// punctuation are removed; bullets and line breaks are kept, since those are the shape
/// of the list.
fn plain_markdown(body: &str) -> String {
    let mut lines: Vec<String> = body
        .trim()
        .lines()
        .map(|line| line.replace("**", "").replace('`', "").trim_end().to_string())
        .collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// Truncate at a line boundary, so a cut never lands mid-word (or mid-character).
fn cut_at_line(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = &text[..end];
    let cut = match cut.rfind('\n') {
        Some(index) if index > limit / 2 => &cut[..index],
        _ => cut,
    };
    format!("{}\n…", cut.trim_end())
}
fn fetch() -> Result<Latest, String> {
    let response = client()?
        .get(REGISTRY)
        .header("Accept", "application/json")
        .send()
        .map_err(|e| format!("could not reach the npm registry: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "the npm registry answered {} for the latest version",
            response.status()
        ));
    }
    response
        .json::<Latest>()
        .map_err(|e| format!("the npm registry sent a manifest this build cannot read: {e}"))
}

/// The one client both requests share.
///
/// Timeouts are deliberate: a check has to fail in seconds or the menu looks hung, and a
/// download has to survive a slow line without surviving a dead one forever.
fn client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("MultiTerminals/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("could not start the network client: {e}"))
}

/// Stream the tarball to disk while hashing it, then compare against npm's own number.
fn download_verified(url: &str, integrity: &str, dest: &Path) -> Result<(), String> {
    let expected = expected_sha512(integrity)?;
    let mut response = client()?
        .get(url)
        .send()
        .map_err(|e| format!("could not download the update: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "the npm registry answered {} for the download",
            response.status()
        ));
    }

    let mut file = File::create(dest)
        .map_err(|e| format!("could not write the update to {}: {e}", dest.display()))?;
    let mut hasher = Sha512::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|e| format!("the update download stopped early: {e}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])
            .map_err(|e| format!("could not write the update to {}: {e}", dest.display()))?;
        total += read as u64;
    }
    file.flush()
        .map_err(|e| format!("could not finish writing {}: {e}", dest.display()))?;

    if total < MIN_INSTALLER_BYTES {
        let _ = fs::remove_file(dest);
        return Err(format!(
            "the downloaded package is only {total} bytes, which is not an installer"
        ));
    }
    if hasher.finalize().as_slice() != expected.as_slice() {
        let _ = fs::remove_file(dest);
        return Err(
            "the downloaded package does not match the integrity hash npm published; \
             it was discarded and nothing was installed"
                .to_string(),
        );
    }
    Ok(())
}

/// Pull the one file this module wants out of the tarball.
///
/// The destination name is ours, not the archive's. A tar entry may carry any path it
/// likes — absolute, `..\`, a second extension — and `unpack` would honour it. Selecting
/// by `file_name` and writing to a path built here makes a hostile archive unable to
/// land anywhere but `dest`.
fn extract_installer(tgz: &Path, dest: &Path, installer_name: &str) -> Result<(), String> {
    let file = File::open(tgz)
        .map_err(|e| format!("could not open the downloaded package: {e}"))?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let entries = archive
        .entries()
        .map_err(|e| format!("the downloaded package is not a tar archive: {e}"))?;

    for entry in entries {
        let mut entry =
            entry.map_err(|e| format!("the downloaded package is damaged: {e}"))?;
        let path = entry
            .path()
            .map_err(|e| format!("the downloaded package has an unreadable name: {e}"))?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if !name.eq_ignore_ascii_case(installer_name) {
            continue;
        }

        let mut out = File::create(dest)
            .map_err(|e| format!("could not write the installer to {}: {e}", dest.display()))?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|e| format!("could not write the installer to {}: {e}", dest.display()))?;
        return Ok(());
    }

    Err(format!(
        "the downloaded package does not contain {installer_name}"
    ))
}

fn is_installer(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.len() >= MIN_INSTALLER_BYTES)
        .unwrap_or(false)
}

/// `sha512-<base64>` out of an SRI string; other algorithms are ignored.
fn expected_sha512(integrity: &str) -> Result<Vec<u8>, String> {
    for token in integrity.split_whitespace() {
        let Some(encoded) = token.strip_prefix("sha512-") else {
            continue;
        };
        return base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|e| format!("npm's integrity hash for this release is not valid base64: {e}"));
    }
    Err(
        "the release npm published carries no sha512 integrity hash, so the download cannot \
         be verified"
            .to_string(),
    )
}

/// A version that is safe to build a path from.
///
/// This is the injection boundary for both `staging_dir` and `apply`: semver's grammar is
/// digits, dots, ASCII letters, `-` and `+`, so nothing that parses can escape the
/// directory it is joined to, and `../Windows` does not parse at all.
fn canonical_version(version: &str) -> Result<Version, String> {
    Version::parse(version)
        .map_err(|_| format!("“{version}” is not a version this build can read"))
}

fn installer_name(version: &Version) -> String {
    INSTALLER.replace("{version}", &version.to_string())
}

fn staging_dir(version: &Version) -> Result<PathBuf, String> {
    Ok(std::env::temp_dir()
        .join(STAGING)
        .join(version.to_string()))
}

/// Delete every staged installer under the temp root except `keep`'s directory.
///
/// Best-effort by design: each removal can fail (an installer that is still running holds
/// its own file open, and a Windows temp directory is not ours alone), and a failure here
/// must never be the reason an update stops. Every version has its own directory, so a
/// failure costs one stale folder rather than a wrong install.
fn prune_staging(keep: Option<&Version>) {
    prune_staging_in(&std::env::temp_dir().join(STAGING), keep);
}

/// The directory-taking half, so a test can point it at its own sandbox instead of the
/// machine's real temp.
fn prune_staging_in(root: &Path, keep: Option<&Version>) {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        // No staging directory at all is the normal state on a machine that never updated.
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if keep.is_some_and(|keep| name.to_string_lossy() == keep.to_string()) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// `std::env::current_exe` can arrive with the `\\?\` prefix. Nothing that consumes this
/// path — PowerShell, or `Command` — needs it, and stripping it keeps log lines readable.
fn strip_extended(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_names_carry_the_version() {
        let version = canonical_version("0.7.5").unwrap();
        assert_eq!(installer_name(&version), "MultiTerminals_0.7.5_x64-setup.exe");
    }

    #[test]
    fn a_version_that_is_not_semver_never_becomes_a_path() {
        // The whole point of parsing: `..` is not a number.
        assert!(canonical_version("../../Windows/System32").is_err());
        assert!(canonical_version("0.7").is_err());
        assert!(canonical_version("").is_err());
        assert!(staging_dir(&canonical_version("0.7.5").unwrap())
            .unwrap()
            .ends_with(Path::new(STAGING).join("0.7.5")));
    }

    #[test]
    fn the_first_sha512_in_an_integrity_string_is_the_one_used() {
        // npm writes `sha512-…` alone today, but the format allows several algorithms.
        let bytes = expected_sha512("sha1-abc sha512-Zm9v").unwrap();
        assert_eq!(bytes, b"foo");
    }

    #[test]
    fn an_integrity_string_without_sha512_is_refused() {
        assert!(expected_sha512("sha1-abc").is_err());
        assert!(expected_sha512("").is_err());
    }

    #[test]
    fn powershell_quoting_doubles_apostrophes() {
        assert_eq!(
            quote_ps(Path::new(r"C:\Users\o'brien\setup.exe")),
            r"'C:\Users\o''brien\setup.exe'"
        );
    }

    #[test]
    fn the_helper_quotes_every_path_it_runs() {
        let script = helper_script(
            Path::new(r"C:\Temp\MultiTerminals-update\0.7.5\setup.exe"),
            Path::new(r"C:\Apps\MultiTerminals\multiterminals.exe"),
            Path::new(r"C:\Data\update.log"),
            Path::new(r"C:\Temp\MultiTerminals-update\0.7.5"),
            4321,
        );
        // Each path is quoted on its own and lands immediately after the parameter that
        // takes it, so no path can be split into two arguments.
        assert!(script.contains(r"-FilePath 'C:\Temp\MultiTerminals-update\0.7.5\setup.exe'"));
        assert!(script.contains(r"Start-Process -FilePath 'C:\Apps\MultiTerminals\multiterminals.exe'"));
        assert!(script.contains(r"Start-Transcript -Path 'C:\Data\update.log'"));
        assert!(script.contains(r"Remove-Item -LiteralPath 'C:\Temp\MultiTerminals-update\0.7.5'"));
        assert!(script.contains("Wait-Process -Id 4321 -Timeout 30"));
        assert!(!script.contains("Start-Sleep -Milliseconds 2500"));
        assert!(script.contains("$ok = $p.ExitCode -eq 0"));
        assert!(script.contains("installer failed with exit code $($p.ExitCode); keeping staged installer"));
        assert!(script.contains(r"try { Start-Process -FilePath 'C:\Apps\MultiTerminals\multiterminals.exe' }"));
    }

    #[test]
    fn a_failed_install_never_deletes_the_staged_installer() {
        let script = helper_script(
            Path::new(r"C:\Temp\MultiTerminals-update\0.7.5\setup.exe"),
            Path::new(r"C:\Apps\MultiTerminals\multiterminals.exe"),
            Path::new(r"C:\Data\update.log"),
            Path::new(r"C:\Temp\MultiTerminals-update\0.7.5"),
            4321,
        );
        let guarded = script
            .find("if ($ok) {")
            .and_then(|open| script[open..].find("Remove-Item").map(|i| open + i));
        let remove = script.find("Remove-Item");
        assert!(guarded.is_some());
        assert_eq!(guarded, remove);
        let restart = script.find(r"Start-Process -FilePath 'C:\Apps\MultiTerminals\multiterminals.exe'");
        let finally = script.find("} finally {");
        assert!(finally.is_some());
        assert!(restart.is_some());
        assert!(finally < restart);
    }
    #[test]
    fn apply_refuses_when_nothing_was_downloaded() {
        // The staging directory is cleared before every download and named after the
        // version, so a prerelease nobody downloaded is a version with no installer.
        let err = apply("99.0.0-absent").expect_err("nothing has been downloaded");
        assert!(err.contains("nothing to install"), "{err}");
    }

    #[test]
    fn a_copy_without_an_uninstaller_refuses_to_replace_itself() {
        // The test binary runs out of target/, which no setup package has ever written
        // to; there is no uninstall.exe beside it, so this is the "a build output, not an
        // installation" branch. It is the check that keeps a self-update from quietly
        // installing over a developer's cargo build.
        let err = installed_exe().expect_err("a build output is not an installation");
        assert!(err.contains(UNINSTALLER), "{err}");
    }

    #[test]
    fn pruning_leaves_the_version_being_downloaded_and_nothing_else() {
        // A sandbox under the real temp, because the point is what happens to directories
        // there — the helper only ever removes its own version, so this is the branch that
        // keeps abandoned attempts from piling up one exe per try.
        let root = std::env::temp_dir().join(format!("mt-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for name in ["0.7.4", "0.7.5", "0.7.6"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("setup.exe"), b"not really").unwrap();
        }

        let keep = canonical_version("0.7.6").unwrap();
        prune_staging_in(&root, Some(&keep));
        let left: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(left, vec!["0.7.6".to_string()]);

        // `None` is the same sweep with nothing spared — the state a finished install
        // should leave behind.
        prune_staging_in(&root, None);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);

        // A missing root is not an error: most machines have never updated at all.
        prune_staging_in(&root, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The fixture is the real file: if the parser and the changelog ever stop agreeing,
    /// this is where it shows up, not in a dialog nobody looked at.
    const CHANGELOG: &str = include_str!("../../../../npm/CHANGELOG.md");
    /// The other half of that fixture: the npm package tells the CDN which version's
    /// file to serve, so the file has to have a section for the version being published.
    /// This is the rule that makes "remember to write the notes" checkable — the failure
    /// it prevents is a release whose dialog says "there is a new version" and lists
    /// nothing.
    const PACKAGE: &str = include_str!("../../../../npm/package.json");

    fn published_version() -> Version {
        // `npm/package.json` has exactly one `"version"` key and it is the package's own
        // (`prepack` rewrites it from the root manifest, so they cannot drift).
        for line in PACKAGE.lines() {
            if let Some(rest) = line.trim().strip_prefix("\"version\": ") {
                return Version::parse(rest.trim().trim_matches(|c: char| c == '"' || c == ','))
                    .expect("the package version is semver");
            }
        }
        panic!("npm/package.json has no version");
    }

    #[test]
    fn the_version_being_published_has_its_own_section_on_top() {
        let published = published_version();
        let notes = notes_between(&Version::new(0, 0, 0), &published, CHANGELOG)
            .unwrap_or_else(|| panic!("npm/CHANGELOG.md has no section for {published}"));
        assert!(
            notes.starts_with(&format!("{published}\n")),
            "the newest section must be {published}: {notes}"
        );
    }

    #[test]
    fn the_notes_are_the_versions_this_update_crosses() {
        // 0.7.5 never shipped: its section was renamed to 0.7.6 the day 0.7.6 was packed,
        // because nobody could install the number in between. The changelog therefore
        // skips it, and a range that stops at 0.7.5 carries 0.7.4 as its newest news.
        let notes = notes_between(
            &canonical_version("0.7.3").unwrap(),
            &canonical_version("0.7.5").unwrap(),
            CHANGELOG,
        )
        .expect("0.7.4 is the only section in that range");
        assert!(notes.starts_with("0.7.4\n"), "{notes}");
        assert!(!notes.contains("0.7.3"), "the version already installed is not news: {notes}");

        let up_to_0_7_6 = notes_between(
            &canonical_version("0.7.3").unwrap(),
            &canonical_version("0.7.6").unwrap(),
            CHANGELOG,
        )
        .expect("0.7.4 and 0.7.6 are in the changelog");
        assert!(up_to_0_7_6.starts_with("0.7.6\n"), "{up_to_0_7_6}");
        assert!(up_to_0_7_6.contains("0.7.4\n"), "{up_to_0_7_6}");
    }

    #[test]
    fn a_version_with_no_section_is_simply_absent() {
        // 0.6.0 predates this file; asking for the step before it must not fail.
        let notes = notes_between(
            &canonical_version("0.6.0").unwrap(),
            &canonical_version("0.7.4").unwrap(),
            CHANGELOG,
        )
        .expect("0.7.4 is the only section in range");
        assert!(notes.starts_with("0.7.4\n"), "{notes}");
        assert!(!notes.contains("0.7.5"), "{notes}");
    }

    #[test]
    fn a_changelog_with_nothing_in_range_has_no_notes() {
        let none = notes_between(
            &canonical_version("0.7.4").unwrap(),
            &canonical_version("0.7.5").unwrap(),
            "# 更新日志\n\n没有这一版。\n\n## 0.7.4\n\n- 旧东西\n",
        );
        assert_eq!(none, None);

        let empty = notes_between(
            &canonical_version("0.7.4").unwrap(),
            &canonical_version("0.7.5").unwrap(),
            "",
        );
        assert_eq!(empty, None);
    }

    #[test]
    fn headings_that_are_not_versions_do_not_swallow_the_sections_after_them() {
        let notes = notes_between(
            &canonical_version("0.7.4").unwrap(),
            &canonical_version("0.7.6").unwrap(),
            "# 更新日志\n\n## 未发布\n\n- 草稿\n\n## [0.7.6] - 2026-12-01\n\n- 新的\n\n### 细节\n\n- 更多\n\n## 0.7.5 — 2026-11-24\n\n- 旧的\n",
        )
        .unwrap();
        assert!(notes.contains("0.7.6\n- 新的"), "{notes}");
        assert!(!notes.contains("草稿"), "an unreadable heading is not a release: {notes}");
        // Both are in the range, newest first, and the `### 细节` subheading stays inside
        // its own section rather than starting one.
        assert!(notes.contains("0.7.5\n- 旧的"), "{notes}");
        assert!(notes.find("0.7.6").unwrap() < notes.find("0.7.5").unwrap(), "{notes}");
    }

    #[test]
    fn emphasis_that_the_dialog_would_show_literally_is_stripped() {
        let notes = notes_between(
            &canonical_version("0.7.4").unwrap(),
            &canonical_version("0.7.5").unwrap(),
            "## 0.7.5\n\n- **Check for updates** 和 `npm`\n",
        )
        .unwrap();
        assert_eq!(notes, "0.7.5\n- Check for updates 和 npm");
    }

    #[test]
    fn a_runaway_changelog_is_cut_on_a_line_boundary() {
        let long = format!("## 0.7.5\n\n{}", "- 一条很长的说明，用来把上限撑开\n".repeat(400));
        let notes = notes_between(
            &canonical_version("0.7.4").unwrap(),
            &canonical_version("0.7.5").unwrap(),
            &long,
        )
        .unwrap();
        assert!(notes.len() <= NOTES_LIMIT + 8, "{} bytes", notes.len());
        assert!(notes.ends_with('…'), "{notes}");
        assert!(!notes.contains('\u{fffd}'), "a cut through a multi-byte character: {notes}");
    }
}
