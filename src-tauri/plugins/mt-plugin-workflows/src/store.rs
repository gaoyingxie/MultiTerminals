//! Atomic JSON persistence (`mt_host::json_store`) and safe artifact file I/O for workflows.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use mt_host::fs_atomic::atomic_write;
use mt_host::json_store::{set_aside_corrupt, JsonStore, LockedStore};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::templates::is_valid_step_id;
use crate::types::{WorkflowArtifactContent, WorkflowArtifactEntry, WorkflowRun, WorkflowTemplate};

const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

fn deserialize_tolerant_templates<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<WorkflowTemplate>, D::Error> {
    Ok(Vec::<Value>::deserialize(d)?
        .into_iter()
        .filter_map(|v| serde_json::from_value::<WorkflowTemplate>(v).ok())
        .collect())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct TemplatesEnvelope {
    pub version: u32,
    #[serde(deserialize_with = "deserialize_tolerant_templates")]
    pub templates: Vec<WorkflowTemplate>,
}

impl Default for TemplatesEnvelope {
    fn default() -> Self {
        Self { version: 1, templates: Vec::new() }
    }
}

#[derive(Debug, Clone)]
pub struct WorkflowStore {
    root: PathBuf,
}

impl WorkflowStore {
    pub fn new(data_dir: &Path) -> Self { Self { root: data_dir.join("workflows") } }
    pub fn templates_path(&self) -> PathBuf { self.root.join("templates.json") }
    pub fn runs_root(&self) -> PathBuf { self.root.join("runs") }
    pub fn run_dir(&self, run_id: &str) -> PathBuf { self.runs_root().join(run_id) }
    pub fn run_file(&self, run_id: &str) -> PathBuf { self.run_dir(run_id).join("run.json") }
    pub fn brief_path(&self, run_id: &str) -> PathBuf { self.run_dir(run_id).join("brief.md") }
    pub fn artifacts_root(&self, run_id: &str) -> PathBuf { self.run_dir(run_id).join("artifacts") }
    pub fn worktrees_root(&self, run_id: &str) -> PathBuf { self.run_dir(run_id).join("worktrees") }

    fn templates_store(&self) -> JsonStore<TemplatesEnvelope> {
        JsonStore::new(self.templates_path(), "workflows.templates")
    }

    pub(crate) fn open_templates_store(&self, builtins: Vec<WorkflowTemplate>) -> LockedStore<TemplatesEnvelope> {
        let store = self.templates_store();
        let mut env = store.load();
        env.version = 1;
        for builtin in builtins {
            if !env.templates.iter().any(|t| t.id == builtin.id) {
                env.templates.push(builtin);
            }
        }
        LockedStore::from_store(store, env)
    }

    pub fn step_artifacts_dir(&self, run_id: &str, step_id: &str) -> Result<PathBuf, String> {
        if !is_valid_step_id(step_id) {
            return Err(format!("Invalid step id '{step_id}'"));
        }
        Ok(self.artifacts_root(run_id).join(step_id))
    }

    pub fn validate_artifact_name(name: &str) -> Result<PathBuf, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 120 {
            return Err("Artifact name must be 1-120 characters".to_string());
        }
        let mut clean = PathBuf::new();
        for comp in Path::new(trimmed).components() {
            match comp {
                Component::Normal(part) => {
                    let stem = Path::new(part.to_string_lossy().as_ref())
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if RESERVED_WINDOWS_NAMES.contains(&stem.as_str()) {
                        return Err(format!("Artifact name '{name}' uses a reserved filename"));
                    }
                    clean.push(part);
                }
                _ => {
                    return Err(format!(
                        "Artifact name '{name}' must be a simple relative path without '..' or drive prefixes"
                    ));
                }
            }
        }
        if clean.as_os_str().is_empty() {
            return Err("Artifact name cannot be empty".to_string());
        }
        Ok(clean)
    }

    pub fn artifact_path(&self, run_id: &str, step_id: &str, name: &str) -> Result<PathBuf, String> {
        Ok(self.step_artifacts_dir(run_id, step_id)?.join(Self::validate_artifact_name(name)?))
    }

    pub fn load_templates(&self) -> Vec<WorkflowTemplate> {
        self.templates_store().load().templates
    }

    pub fn save_templates(&self, templates: &[WorkflowTemplate]) -> Result<(), String> {
        self.templates_store().save(&TemplatesEnvelope { version: 1, templates: templates.to_vec() })
    }

    pub fn load_runs(&self) -> Vec<WorkflowRun> {
        let Ok(entries) = fs::read_dir(self.runs_root()) else { return Vec::new(); };
        let mut runs = Vec::new();
        for entry in entries.flatten() {
            let store = JsonStore::<WorkflowRun>::new(entry.path().join("run.json"), "workflows.run");
            match store.load_strict() {
                Ok(Some(run)) => runs.push(run),
                Err(_) if store.exists() => { let _ = set_aside_corrupt(store.path(), store.label()); }
                _ => {}
            }
        }
        runs.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
        runs
    }

    pub fn save_run(&self, run: &WorkflowRun) -> Result<(), String> {
        JsonStore::new(self.run_file(&run.id), "workflows.run").save(run)
    }

    pub fn write_brief(&self, run_id: &str, brief: &str) -> Result<PathBuf, String> {
        let path = self.brief_path(run_id);
        atomic_write(&path, brief.as_bytes()).map_err(|e| format!("Failed to write workflow brief: {e}"))?;
        Ok(path)
    }

    pub fn ensure_step_artifact_dir(&self, run_id: &str, step_id: &str) -> Result<PathBuf, String> {
        let dir = self.step_artifacts_dir(run_id, step_id)?;
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create step artifact dir '{}': {e}", dir.display()))?;
        Ok(dir)
    }

    pub fn delete_run_dir(&self, run_id: &str) -> Result<(), String> {
        let dir = self.run_dir(run_id);
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| format!("Failed to remove workflow run dir: {e}"))?;
        }
        Ok(())
    }

    pub fn list_step_artifact_names(&self, run_id: &str, step_id: &str) -> Vec<String> {
        let Ok(dir) = self.step_artifacts_dir(run_id, step_id) else { return Vec::new(); };
        let mut names = Vec::new();
        collect_relative_files(&dir, &dir, &mut names);
        names.sort();
        names
    }

    pub fn list_run_artifacts(&self, run_id: &str) -> Vec<WorkflowArtifactEntry> {
        let Ok(step_dirs) = fs::read_dir(self.artifacts_root(run_id)) else { return Vec::new(); };
        let mut out = Vec::new();
        for step_entry in step_dirs.flatten() {
            let step_path = step_entry.path();
            if !step_path.is_dir() { continue; }
            let step_id = step_entry.file_name().to_string_lossy().to_string();
            let mut rels = Vec::new();
            collect_relative_files(&step_path, &step_path, &mut rels);
            for name in rels {
                let full = step_path.join(&name);
                let meta = fs::metadata(&full).ok();
                let updated_at = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as u64);
                out.push(WorkflowArtifactEntry {
                    step_id: step_id.clone(),
                    name,
                    path: normalize_slashes(&full),
                    size_bytes: meta.as_ref().map_or(0, |m| m.len()),
                    updated_at,
                });
            }
        }
        out.sort_by(|a, b| a.step_id.cmp(&b.step_id).then_with(|| a.name.cmp(&b.name)));
        out
    }

    pub fn read_artifact(&self, run_id: &str, step_id: &str, name: &str) -> Result<WorkflowArtifactContent, String> {
        let path = self.artifact_path(run_id, step_id, name)?;
        let content = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read artifact '{step_id}:{name}': {e}"))?;
        Ok(WorkflowArtifactContent { step_id: step_id.into(), name: name.into(), path: normalize_slashes(&path), content })
    }

    pub fn write_artifact(&self, run_id: &str, step_id: &str, name: &str, content: &str) -> Result<WorkflowArtifactContent, String> {
        let path = self.artifact_path(run_id, step_id, name)?;
        atomic_write(&path, content.as_bytes())
            .map_err(|e| format!("Failed to write artifact '{step_id}:{name}': {e}"))?;
        Ok(WorkflowArtifactContent {
            step_id: step_id.into(),
            name: name.into(),
            path: normalize_slashes(&path),
            content: content.into(),
        })
    }

    pub fn delete_artifact(&self, run_id: &str, step_id: &str, name: &str) -> Result<(), String> {
        let path = self.artifact_path(run_id, step_id, name)?;
        if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("Failed to delete artifact '{step_id}:{name}': {e}"))?;
        }
        Ok(())
    }
}

fn collect_relative_files(base: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else { return; };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_relative_files(base, &path, out);
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(base) {
                out.push(normalize_slashes(rel));
            }
        }
    }
}

pub fn normalize_slashes(path: &Path) -> String { path.to_string_lossy().replace('\\', "/") }

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
