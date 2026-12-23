//! This app's pi extensions: every part, and the single `-e` entry that loads them.
//!
//! # Why one entry
//!
//! A pi chat process used to carry up to six `-e <path>` pairs — the title, the
//! background-subagent roster, orchestration guidance, inline-visual guidance, the
//! bot identity prompt and the read-only gate. Each part is a separate file because
//! each is worth reading on its own, but six flags read like six unrelated hacks and
//! six separate chances to forget a file.
//!
//! So the parts stay separate files and one generated entry imports the ones a
//! surface needs, calls each factory, and rides the command line as a single `-e`.
//! Pi resolves the relative imports against the entry's own directory, so nothing is
//! written to the user's pi configuration (`~/.pi`) — the same rule the parts always
//! had. A `pi` the user typed by hand runs exactly as before.
//!
//! # The two surfaces
//!
//! - **Terminal tabs** ([`TAB_PARTS`]): the title, because a tab whose pi session is
//!   unnamed otherwise reads `MultiTerminals` six times over, and the journal the
//!   chat view reads. Pi's own TUI already draws the subagent widget there, and a
//!   second writer on the same session would be pure waste.
//! - **RPC chat** ([`CHAT_PARTS`]): the title and the roster (RPC mode drops the
//!   subagent widget, so the roster is the chat surface's only window into it), plus
//!   the guidance and gate parts. Those last four are inert unless the launch
//!   exported their variables (`MT_ORCH_ROLE`, `MT_CHAT_VISUALS_DIR`, `MT_BOT_ID`
//!   with `MT_BOT_HOME`, `MT_BOT_EXEC_POLICY`), which is why the chat entry is one
//!   fixed file: `chat_process` clears the variables a chat did not ask for instead
//!   of rewriting the entry per launch.
//!
//! # Failure
//!
//! The entry imports its parts by name, so a part that cannot be written would make
//! pi drop the whole entry. The first failed write therefore returns `None` and the
//! caller starts the agent without extensions: the tab falls back to the folder
//! name, the chat keeps working without its extras. A command line pointing at a
//! missing file would instead make pi refuse to start.

use std::fs;
use std::path::{Path, PathBuf};

use crate::fs_atomic::atomic_write;
use crate::paths;

/// Every extension this app ships: its file name in `<user data>/`, then its source.
///
/// `include_str!` keeps each extension inside the binary — one artifact, no resource
/// plumbing, and the same behaviour in dev builds as in the installer.
const PARTS: &[(&str, &str)] = &[
    ("pi-title.ts", include_str!("../../../extensions/pi-title.ts")),
    ("pi-chat.ts", include_str!("../../../extensions/pi-chat.ts")),
    ("pi-subagents.ts", include_str!("../../../extensions/pi-subagents.ts")),
    ("pi-orch.ts", include_str!("../../../extensions/pi-orch.ts")),
    ("pi-browser.ts", include_str!("../../../extensions/pi-browser.ts")),
    ("pi-visuals.ts", include_str!("../../../extensions/pi-visuals.ts")),
    ("pi-bot.ts", include_str!("../../../extensions/pi-bot.ts")),
    ("pi-readonly-gate.ts", include_str!("../../../extensions/pi-readonly-gate.ts")),
];

/// The parts a terminal tab loads, in the order the entry calls them.
const TAB_PARTS: &[&str] = &["pi-title.ts", "pi-chat.ts"];

/// The parts an RPC chat loads, in the order the entry calls them.
const CHAT_PARTS: &[&str] = &[
    "pi-title.ts",
    "pi-subagents.ts",
    "pi-orch.ts",
    "pi-browser.ts",
    "pi-visuals.ts",
    "pi-bot.ts",
    "pi-readonly-gate.ts",
];

/// Entry file names in `<user data>/`. One per surface, so a tab launch and a chat
/// launch never rewrite each other's imports while pi is loading them.
const TAB_ENTRY: &str = "mt-ext-tab.ts";
const CHAT_ENTRY: &str = "mt-ext-chat.ts";

/// The entry a terminal tab loads: every part it needs on disk, then its path.
///
/// One flag, so quoting is the only thing left to get right: the path is typed into
/// the user's shell like a handoff document's and follows the same rule
/// (`pi_title::compose`).
pub(crate) fn tab_extension() -> Option<PathBuf> {
    entry_path(&paths::user_data_dir(), TAB_ENTRY, TAB_PARTS)
}

/// The argv entries an RPC chat process adds for pi; empty when the entry could not
/// be written.
pub(crate) fn chat_args() -> Vec<String> {
    args_for(entry_path(&paths::user_data_dir(), CHAT_ENTRY, CHAT_PARTS))
}

fn args_for(path: Option<PathBuf>) -> Vec<String> {
    path.map(|path| {
        vec![
            "-e".to_string(),
            path.to_string_lossy().into_owned(),
        ]
    })
    .unwrap_or_default()
}

/// Write `<base_dir>/<entry>` with one import per part, and that part's factory call,
/// so pi loads the whole surface from a single path.
///
/// The imports are relative (`./pi-title.ts`), which is what lets the entry live next
/// to the parts in this app's data directory instead of in the user's pi config.
fn entry_source(parts: &[&str]) -> String {
    let mut source = String::from(
        "// Generated by MultiTerminals; edit extensions/pi-*.ts and pi_ext.rs instead.\n\
         // One `-e` entry for the parts this surface needs (see pi_ext.rs).\n",
    );
    for (index, part) in parts.iter().enumerate() {
        source.push_str(&format!("import part{index} from './{part}'\n"));
    }
    source.push_str("\nexport default function (pi: any): void {\n");
    for index in 0..parts.len() {
        source.push_str(&format!("  part{index}(pi)\n"));
    }
    source.push_str("}\n");
    source
}

/// The entry's path once it and every part it imports are on disk and current.
///
/// Every deploy is skip-if-unchanged and written through a temporary file, so a
/// second launch costs one small read per part and a concurrent launch never sees a
/// half-written file.
fn entry_path(base_dir: &Path, entry: &str, parts: &[&str]) -> Option<PathBuf> {
    for (file, source) in PARTS {
        if parts.contains(file) {
            ensure_file(base_dir, file, source, "pi")?;
        }
    }
    ensure_file(base_dir, entry, &entry_source(parts), "pi")
}

/// Write `content` to `<base_dir>/<file_name>` unless it is already there, and return
/// the path. `None` means the write failed and whatever needed the file stays off.
pub(crate) fn ensure_file(
    base_dir: &Path,
    file_name: &str,
    content: &str,
    log_target: &str,
) -> Option<PathBuf> {
    let path = base_dir.join(file_name);
    if fs::read_to_string(&path).ok().as_deref() == Some(content) {
        return Some(path);
    }
    match atomic_write(&path, content.as_bytes()) {
        Ok(()) => Some(path),
        Err(err) => {
            crate::log::log(
                log_target,
                &format!("could not write {file_name}; that feature stays off"),
                Some(&err),
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "mt-pi-ext-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn every_named_part_ships_an_embedded_source() {
        for part in TAB_PARTS.iter().chain(CHAT_PARTS.iter()) {
            assert!(
                PARTS.iter().any(|(file, source)| file == part && !source.is_empty()),
                "{part} is named by a surface but not shipped"
            );
        }
    }

    #[test]
    fn the_chat_entry_imports_each_part_once_in_call_order() {
        let source = entry_source(CHAT_PARTS);
        for (index, part) in CHAT_PARTS.iter().enumerate() {
            assert!(source.contains(&format!("import part{index} from './{part}'\n")));
            assert!(source.contains(&format!("  part{index}(pi)\n")));
        }
        assert_eq!(source.matches("import part").count(), CHAT_PARTS.len());
        assert_eq!(source.matches("(pi)\n").count(), CHAT_PARTS.len());
    }

    #[test]
    fn the_tab_entry_leaves_the_rpc_only_parts_out() {
        let source = entry_source(TAB_PARTS);
        assert!(source.contains("./pi-title.ts"));
        assert!(source.contains("./pi-chat.ts"));
        for rpc_only in [
            "pi-subagents.ts",
            "pi-orch.ts",
            "pi-browser.ts",
            "pi-visuals.ts",
            "pi-bot.ts",
            "pi-readonly-gate.ts",
        ] {
            assert!(!source.contains(rpc_only), "{rpc_only} is rpc-only");
        }
    }

    #[test]
    fn a_launch_adds_exactly_one_extension_flag() {
        let path = PathBuf::from(r"C:\Users\me\AppData\Roaming\MultiTerminals\mt-ext-chat.ts");
        assert_eq!(
            args_for(Some(path.clone())),
            vec!["-e".to_string(), path.to_string_lossy().into_owned()]
        );
        assert!(args_for(None).is_empty());
    }

    #[test]
    fn the_entry_and_its_parts_land_next_to_each_other() {
        let root = temp_root("deploy");
        let entry = entry_path(&root, CHAT_ENTRY, CHAT_PARTS).expect("entry deployed");
        assert_eq!(entry, root.join(CHAT_ENTRY));
        for part in CHAT_PARTS {
            assert!(root.join(part).is_file(), "{part} deployed");
        }
        // The RPC-only surface does not deploy the tab's journal writer.
        assert!(!root.join("pi-chat.ts").exists());
        assert_eq!(
            fs::read_to_string(&entry).unwrap(),
            entry_source(CHAT_PARTS)
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_second_deploy_reuses_the_files_and_repairs_a_stale_one() {
        let root = temp_root("reuse");
        let entry = entry_path(&root, TAB_ENTRY, TAB_PARTS).expect("entry deployed");
        fs::write(root.join("pi-title.ts"), "stale").unwrap();
        let again = entry_path(&root, TAB_ENTRY, TAB_PARTS).expect("entry reused");
        assert_eq!(again, entry);
        assert_ne!(fs::read_to_string(root.join("pi-title.ts")).unwrap(), "stale");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unwritable_directory_leaves_no_entry_behind() {
        let root = temp_root("blocked");
        // A file where the directory has to be: every write inside it fails.
        let blocked = root.join("blocked");
        fs::write(&blocked, "not a directory").unwrap();
        assert!(entry_path(&blocked, CHAT_ENTRY, CHAT_PARTS).is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
