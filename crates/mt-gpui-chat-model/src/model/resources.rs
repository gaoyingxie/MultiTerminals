//! Pi resource/extension labels and update notices.

use serde_json::Value;

fn slashes(path: &str) -> String { path.replace('\\', "/") }
fn same_path(a: &str, b: &str) -> bool { a.eq_ignore_ascii_case(b) }

pub fn is_within(parent: &str, child: &str) -> bool {
    let p = slashes(parent);
    let p = p.trim_end_matches('/');
    let c = slashes(child);
    same_path(p, &c) || (c.len() > p.len() && same_path(&c[..p.len() + 1], &format!("{p}/")))
}

pub fn display_path(path: &str, home: &str) -> String {
    let h = slashes(home);
    let h = h.trim_end_matches('/');
    if h.is_empty() || !is_within(h, path) { return path.into(); }
    let sep = if path.contains('\\') { '\\' } else { '/' };
    let rel = path.get(h.len()..).unwrap_or("").trim_start_matches(['/', '\\']);
    if rel.is_empty() { "~".into() } else { format!("~{sep}{rel}") }
}

pub fn relative_path(from: &str, to: &str) -> String {
    let (fs, ts) = (slashes(from), slashes(to));
    let fp: Vec<&str> = fs.split('/').filter(|p| !p.is_empty()).collect();
    let tp: Vec<&str> = ts.split('/').filter(|p| !p.is_empty()).collect();
    let common = fp.iter().zip(&tp).take_while(|(a, b)| same_path(a, b)).count();
    let mut out: Vec<&str> = vec![".."; fp.len() - common];
    out.extend_from_slice(&tp[common..]);
    out.join("/")
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadedExtension { pub path: String, pub source: String, pub base_dir: Option<String> }

fn is_pkg(source: &str) -> bool { source.starts_with("npm:") || source.starts_with("git:") }

fn short_path(ext: &LoadedExtension, home: &str) -> String {
    let full = slashes(&ext.path);
    if let Some(base) = ext.base_dir.as_deref().filter(|b| !b.is_empty() && is_pkg(&ext.source)) {
        let inside = relative_path(slashes(base).trim_end_matches('/'), &full);
        if !inside.is_empty() && inside != "." && !inside.starts_with("..") && !inside.starts_with('/') { return inside; }
    }
    if ext.source.starts_with("npm:") {
        if let Some(i) = full.find("node_modules/") {
            let mut parts = full[i + "node_modules/".len()..].split('/');
            if parts.next().is_some_and(|p| p.starts_with('@')) { let _ = parts.next(); }
            return parts.collect::<Vec<_>>().join("/");
        }
    }
    if ext.source.starts_with("git:") {
        let parts: Vec<&str> = full.split('/').collect();
        if let Some(gi) = parts.iter().position(|p| *p == "git") {
            if parts.len() > gi + 3 { return parts[gi + 3..].join("/"); }
        }
    }
    display_path(&ext.path, home)
}

fn package_source_label(source: &str) -> String {
    if let Some(rest) = source.strip_prefix("npm:") { return if rest.is_empty() { source } else { rest }.into(); }
    if let Some(rest) = source.strip_prefix("git:") {
        let clean = rest.split(['#', '?']).next().unwrap_or(rest);
        let tail = clean.rsplit('/').find(|p| !p.is_empty()).unwrap_or("");
        let name = tail.strip_suffix(".git").unwrap_or(tail);
        return if name.is_empty() { source } else { name }.into();
    }
    source.into()
}

fn compact_path_label(path: &str, home: &str) -> String {
    let shown = slashes(&display_path(path, home));
    shown.split('/').rfind(|s| !s.is_empty() && *s != "~").map(str::to_string).unwrap_or_else(|| display_path(path, home))
}

fn package_label(ext: &LoadedExtension, home: &str) -> String {
    let (source, path) = (package_source_label(&ext.source), short_path(ext, home));
    let pkg = path.strip_prefix("extensions/").unwrap_or(&path);
    let (dir, name) = pkg.rfind('/').map_or(("", pkg), |i| (&pkg[..i], &pkg[i + 1..]));
    if matches!(name, "index.ts" | "index.js") {
        if dir.is_empty() || dir == "." { source } else { format!("{source}:{dir}") }
    } else {
        format!("{source}:{pkg}")
    }
}

pub fn extension_labels(extensions: &[LoadedExtension], home: &str) -> Vec<String> {
    let local: Vec<(&str, Vec<String>)> = extensions.iter().filter(|e| !is_pkg(&e.source)).map(|e| {
        let mut segs: Vec<String> = slashes(&display_path(&e.path, home))
            .split('/').filter(|s| !s.is_empty() && *s != "~").map(str::to_string).collect();
        if segs.len() > 1 && segs.last().is_some_and(|l| matches!(l.as_str(), "index.ts" | "index.js")) { segs.pop(); }
        (e.path.as_str(), segs)
    }).collect();
    extensions.iter().map(|ext| {
        if is_pkg(&ext.source) { return package_label(ext, home); }
        let Some(idx) = local.iter().position(|(p, _)| *p == ext.path) else { return compact_path_label(&ext.path, home); };
        let segs = &local[idx].1;
        if segs.is_empty() { return compact_path_label(&ext.path, home); }
        for n in 1..=segs.len() {
            let cand = segs[segs.len() - n..].join("/");
            if local.iter().enumerate().all(|(o, (_, s))| o == idx || s.len() < n || s[s.len() - n..].join("/") != cand) {
                return cand;
            }
        }
        segs.join("/")
    }).collect()
}

pub fn context_label(path: &str, cwd: &str, home: &str) -> String {
    if is_within(cwd, path) { relative_path(cwd, path) } else { display_path(path, home) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceGroup { pub title: String, pub names: Vec<String> }

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadedResources {
    pub cwd: String, pub home: String, pub context: Vec<String>, pub skills: Vec<String>,
    pub prompts: Vec<String>, pub extensions: Vec<LoadedExtension>, pub mcp_servers: Vec<String>,
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|l| l.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

impl LoadedResources {
    pub fn from_value(value: &Value) -> Self {
        let get = |k: &str| value.as_object().and_then(|o| o.get(k));
        let extensions = get("extensions").and_then(Value::as_array).map(|l| l.iter().filter_map(|item| {
            let o = item.as_object()?;
            let path = o.get("path").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_string();
            Some(LoadedExtension {
                path,
                source: o.get("source").and_then(Value::as_str).unwrap_or("local").into(),
                base_dir: o.get("baseDir").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
            })
        }).collect()).unwrap_or_default();
        let mut mcp_servers = Vec::new();
        if let Some(list) = get("mcpServers").and_then(Value::as_array) {
            for s in list {
                let name = s.get("name").and_then(Value::as_str).map(str::trim).unwrap_or("");
                if !name.is_empty() && !mcp_servers.iter().any(|n: &String| n == name) { mcp_servers.push(name.into()); }
            }
        }
        Self {
            cwd: get("cwd").and_then(Value::as_str).unwrap_or("").into(),
            home: get("home").and_then(Value::as_str).unwrap_or("").into(),
            context: str_list(get("context")),
            skills: str_list(get("skills")),
            prompts: str_list(get("prompts")),
            extensions,
            mcp_servers,
        }
    }
}

fn sorted(names: &[String]) -> Vec<String> {
    let mut out = names.to_vec();
    out.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b)));
    out
}

pub fn resource_sections(r: &LoadedResources) -> Vec<ResourceGroup> {
    let context: Vec<String> = r.context.iter().map(|p| context_label(p, &r.cwd, &r.home)).collect();
    let prompts: Vec<String> = r.prompts.iter().map(|n| format!("/{n}")).collect();
    let mut mcp = Vec::new();
    for n in &r.mcp_servers {
        let t = n.trim();
        if !t.is_empty() && !mcp.iter().any(|e: &String| e == t) { mcp.push(t.into()); }
    }
    [
        ("Context", context),
        ("Skills", sorted(&r.skills)),
        ("Prompts", sorted(&prompts)),
        ("Extensions", sorted(&extension_labels(&r.extensions, &r.home))),
        ("MCP", sorted(&mcp)),
    ].into_iter()
        .filter(|(_, names)| !names.is_empty())
        .map(|(title, names)| ResourceGroup { title: title.into(), names })
        .collect()
}

pub const CHANGELOG_URL: &str = "https://pi.dev/changelog";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateBox { pub title: String, pub before: String, pub command: String, pub items: Vec<String>, pub link: String }

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackageUpdate { pub name: String, pub kind: String, pub scope: String }

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PiUpdates { pub version: String, pub latest: Option<String>, pub packages: Vec<PackageUpdate> }

impl PiUpdates {
    pub fn from_value(v: &Value) -> Self {
        let packages = v.get("packages").and_then(Value::as_array).map(|l| l.iter().filter_map(|i| {
            let name = i.get("name").and_then(Value::as_str)?.trim();
            (!name.is_empty()).then(|| PackageUpdate {
                name: name.into(),
                kind: i.get("type").and_then(Value::as_str).unwrap_or("").into(),
                scope: i.get("scope").and_then(Value::as_str).unwrap_or("").into(),
            })
        }).collect()).unwrap_or_default();
        Self {
            version: v.get("version").and_then(Value::as_str).unwrap_or("").into(),
            latest: v.get("latest").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
            packages,
        }
    }
}

pub fn update_boxes(updates: Option<&PiUpdates>) -> Vec<UpdateBox> {
    let Some(u) = updates else { return Vec::new(); };
    let mut boxes = Vec::new();
    if let Some(latest) = u.latest.as_deref().filter(|l| !l.is_empty()) {
        boxes.push(UpdateBox {
            title: "Update Available".into(), before: format!("New version {latest} is available. Run"),
            command: "pi update".into(), items: Vec::new(), link: CHANGELOG_URL.into(),
        });
    }
    if !u.packages.is_empty() {
        boxes.push(UpdateBox {
            title: "Package Updates Available".into(), before: "Package updates are available. Run".into(),
            command: "pi update --extensions".into(),
            items: u.packages.iter().map(|p| p.name.clone()).collect(), link: String::new(),
        });
    }
    boxes
}

pub fn update_boxes_for_version(updates: Option<&PiUpdates>, installed_version: Option<&str>) -> Vec<UpdateBox> {
    let Some(u) = updates else { return Vec::new(); };
    if let (Some(inst), Some(probed)) = (
        installed_version.map(str::trim).filter(|s| !s.is_empty()),
        Some(u.version.trim()).filter(|s| !s.is_empty()),
    ) {
        if inst != probed { return Vec::new(); }
    }
    update_boxes(Some(u))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HOME: &str = r"C:\Users\me";

    fn ext(path: &str, source: &str) -> LoadedExtension {
        LoadedExtension { path: path.into(), source: source.into(), base_dir: None }
    }

    #[test]
    fn display_path_shortens_only_paths_under_home() {
        assert_eq!(display_path(r"C:\Users\me\.pi\agent", HOME), r"~\.pi\agent");
        assert_eq!(display_path("/Users/other/.pi", "/Users/me"), "/Users/other/.pi");
        assert_eq!(display_path("/Users/me", "/Users/me"), "~");
        assert_eq!(display_path("/Users/me/x", "/Users/me/"), "~/x");
        assert_eq!(display_path("/a", ""), "/a");
        assert_eq!(display_path("/Users/mex/file", "/Users/me"), "/Users/mex/file");
    }

    #[test]
    fn relative_and_within_helpers() {
        assert_eq!(relative_path("/a/b", "/a/b/c/d"), "c/d");
        assert_eq!(relative_path("/a/b/c", "/a/d"), "../../d");
        assert_eq!(relative_path("/a/b", "/a/b"), "");
        assert!(is_within("/a/b", "/a/b"));
        assert!(is_within("/a/b", "/a/b/c"));
        assert!(!is_within("/a/b", "/a/bc"));
        assert!(!is_within("/a/b", "/x"));
    }

    #[test]
    fn context_label_relative_inside_cwd_home_outside() {
        assert_eq!(context_label("/work/repo/AGENTS.md", "/work/repo", "/home/me"), "AGENTS.md");
        assert_eq!(context_label("/home/me/.pi/AGENTS.md", "/work/repo", "/home/me"), "~/.pi/AGENTS.md");
    }

    #[test]
    fn package_extension_label_uses_source_and_relative_path() {
        let extension = LoadedExtension {
            path: "/npm/node_modules/@scope/pkg/extensions/foo.ts".into(),
            source: "npm:@scope/pkg".into(),
            base_dir: Some("/npm/node_modules/@scope/pkg".into()),
        };
        let labels = extension_labels(&[extension], HOME);
        assert_eq!(labels, vec!["@scope/pkg:foo.ts"]);
    }

    #[test]
    fn package_index_collapses_to_directory_name() {
        let extension = LoadedExtension {
            path: "/npm/node_modules/pkg/extensions/index.ts".into(),
            source: "npm:pkg".into(),
            base_dir: Some("/npm/node_modules/pkg".into()),
        };
        assert_eq!(extension_labels(&[extension], HOME), vec!["pkg"]);
        let bare = LoadedExtension {
            path: "/npm/node_modules/pkg/extensions/docs.ts".into(),
            source: "npm:pkg".into(),
            base_dir: Some("/npm/node_modules/pkg".into()),
        };
        assert_eq!(extension_labels(&[bare], HOME), vec!["pkg:docs.ts"]);
    }

    #[test]
    fn git_source_label_uses_last_path_component() {
        let extension = LoadedExtension {
            path: "/home/.pi/git/github.com/user/repo/extensions/a.ts".into(),
            source: "git:https://github.com/user/repo.git".into(),
            base_dir: None,
        };
        let labels = extension_labels(&[extension], HOME);
        assert_eq!(labels, vec!["repo:repo/extensions/a.ts"]);
        assert_eq!(package_source_label("git:https://x/y.git#v1"), "y");
        assert_eq!(package_source_label("npm:"), "npm:");
        assert_eq!(package_source_label("local"), "local");
    }

    #[test]
    fn local_extensions_use_shortest_unique_tail() {
        let home = "/home/me";
        let a = ext("/home/me/.pi/extensions/git-rewind.ts", "local");
        let b = ext("/home/me/.pi/extensions/other.ts", "local");
        assert_eq!(
            extension_labels(&[a, b], home),
            vec!["git-rewind.ts", "other.ts"]
        );
        let c = ext("/home/me/a/tool.ts", "local");
        let d = ext("/home/me/b/tool.ts", "local");
        assert_eq!(
            extension_labels(&[c, d], home),
            vec!["a/tool.ts", "b/tool.ts"]
        );
    }

    #[test]
    fn local_index_ts_collapses_to_directory_and_disambiguates() {
        let home = "/home/me";
        let a = ext("/home/me/ext/alpha/index.ts", "local");
        let b = ext("/home/me/ext/beta/index.ts", "local");
        assert_eq!(extension_labels(&[a, b], home), vec!["alpha", "beta"]);
    }

    #[test]
    fn resource_sections_drop_empty_groups_and_sort_names() {
        let resources = LoadedResources {
            cwd: "/work/repo".into(),
            home: "/home/me".into(),
            context: vec!["/work/repo/AGENTS.md".into()],
            skills: vec!["zeta".into(), "alpha".into()],
            prompts: vec!["review".into(), "commit".into()],
            extensions: vec![ext("/home/me/.pi/ext/b.ts", "local")],
            mcp_servers: vec!["server-b".into(), "server-a".into(), "server-a".into()],
        };
        let sections = resource_sections(&resources);
        let titles: Vec<&str> = sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, vec!["Context", "Skills", "Prompts", "Extensions", "MCP"]);
        assert_eq!(sections[0].names, vec!["AGENTS.md"]);
        assert_eq!(sections[1].names, vec!["alpha", "zeta"]);
        assert_eq!(sections[2].names, vec!["/commit", "/review"]);
        assert_eq!(sections[3].names, vec!["b.ts"]);
        assert_eq!(sections[4].names, vec!["server-a", "server-b"]);
        let empty = LoadedResources::default();
        assert!(resource_sections(&empty).is_empty());
    }

    #[test]
    fn loaded_resources_parse_missing_fields_leniently() {
        let parsed = LoadedResources::from_value(&json!({
            "cwd": "/w", "home": "/h",
            "context": ["/w/a", 7],
            "skills": ["s"],
            "extensions": [{"path": "/p/a.ts", "source": "local"}, {"source": "npm:x"}, {"path": ""}],
            "mcpServers": [{"name": " s1 "}, {"name": "s1"}, {"name": ""}, "bad", null]
        }));
        assert_eq!(parsed.context, vec!["/w/a"]);
        assert_eq!(parsed.prompts, Vec::<String>::new());
        assert_eq!(parsed.extensions.len(), 1);
        assert_eq!(parsed.extensions[0].source, "local");
        assert!(parsed.extensions[0].base_dir.is_none());
        assert_eq!(parsed.mcp_servers, vec!["s1"]);
        let junk = LoadedResources::from_value(&json!("nope"));
        assert!(junk.skills.is_empty() && junk.mcp_servers.is_empty());
    }

    #[test]
    fn update_boxes_render_version_and_package_boxes() {
        let updates = PiUpdates {
            version: "1.0.0".into(),
            latest: Some("1.1.0".into()),
            packages: vec![
                PackageUpdate { name: "first".into(), kind: "npm".into(), scope: "project".into() },
                PackageUpdate { name: "second".into(), kind: "git".into(), scope: "user".into() },
            ],
        };
        let boxes = update_boxes(Some(&updates));
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].title, "Update Available");
        assert_eq!(boxes[0].before, "New version 1.1.0 is available. Run");
        assert_eq!(boxes[0].command, "pi update");
        assert_eq!(boxes[0].link, "https://pi.dev/changelog");
        assert!(boxes[0].items.is_empty());
        assert_eq!(boxes[1].title, "Package Updates Available");
        assert_eq!(boxes[1].command, "pi update --extensions");
        assert_eq!(boxes[1].items, vec!["first", "second"]);
        assert!(boxes[1].link.is_empty());
    }

    #[test]
    fn update_boxes_quiet_or_null_are_empty() {
        assert!(update_boxes(None).is_empty());
        let quiet = PiUpdates { version: "1.0.0".into(), latest: None, packages: Vec::new() };
        assert!(update_boxes(Some(&quiet)).is_empty());
        let empty_latest = PiUpdates { latest: Some(String::new()), ..quiet.clone() };
        assert!(update_boxes(Some(&empty_latest)).is_empty());
        let only_packages = PiUpdates {
            packages: vec![PackageUpdate { name: "pkg".into(), kind: String::new(), scope: String::new() }],
            ..quiet
        };
        assert_eq!(update_boxes(Some(&only_packages)).len(), 1);
    }

    #[test]
    fn pi_updates_parse_leniently() {
        let parsed = PiUpdates::from_value(&json!({
            "version": "2.0", "latest": "", 
            "packages": [{"name": "a", "type": "npm", "scope": "user"}, {"name": "  "}, "bad"]
        }));
        assert_eq!(parsed.version, "2.0");
        assert_eq!(parsed.latest, None);
        assert_eq!(parsed.packages.len(), 1);
        assert_eq!(parsed.packages[0].name, "a");
        let none = PiUpdates::from_value(&json!(null));
        assert_eq!(none, PiUpdates::default());
    }
}
