//! Editable playbook document model with live sanitization validation and atomic save
//! (`history playbook`, `FR-14`, `FR-15`, `Core Invariant #10`).

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::project::sanitize::{
    MAX_DESC_BYTES, MAX_TAG_BYTES, SanitizeError, sanitize_command, sanitize_rel_dir,
    sanitize_single_line,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditableCommand {
    pub cmd: String,
    pub desc: String,
    pub dir: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditableWorkflow {
    pub name: String,
    pub steps: Vec<String>,
    pub on_fail: Vec<String>,
    pub dir: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditableTransition {
    pub prev: String,
    pub next: String,
    pub weight: f64,
    pub on_fail: bool,
}

#[derive(Debug, Clone, Default)]
pub struct PlaybookDocument {
    pub commands: Vec<EditableCommand>,
    pub workflows: Vec<EditableWorkflow>,
    pub transitions: Vec<EditableTransition>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDoc {
    #[serde(default)]
    commands: Vec<RawDocCommand>,
    #[serde(default)]
    workflows: Vec<RawDocWorkflow>,
    #[serde(default)]
    transitions: Vec<RawDocTransition>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDocCommand {
    cmd: String,
    #[serde(default)]
    desc: Option<String>,
    #[serde(default)]
    dir: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDocWorkflow {
    name: String,
    #[serde(default)]
    steps: Vec<String>,
    #[serde(default)]
    on_fail: Vec<String>,
    #[serde(default)]
    dir: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDocTransition {
    prev: String,
    next: String,
    #[serde(default)]
    weight: Option<f64>,
    #[serde(default)]
    on_fail: bool,
}

impl EditableCommand {
    pub fn validate(&self) -> Result<Self, String> {
        let cmd = sanitize_command(&self.cmd).map_err(|e| format!("command: {e}"))?;
        let desc = if self.desc.trim().is_empty() {
            String::new()
        } else {
            sanitize_single_line(&self.desc, MAX_DESC_BYTES)
                .map_err(|e| format!("description: {e}"))?
        };
        let dir = sanitize_rel_dir(&self.dir).map_err(|e| format!("dir: {e}"))?;
        let mut tags = Vec::new();
        for t in &self.tags {
            if t.trim().is_empty() {
                continue;
            }
            let clean = sanitize_single_line(t, MAX_TAG_BYTES).map_err(|e| format!("tag: {e}"))?;
            if !tags.contains(&clean) {
                tags.push(clean);
            }
        }
        Ok(Self {
            cmd,
            desc,
            dir,
            tags,
        })
    }
}

impl EditableWorkflow {
    pub fn validate(&self) -> Result<Self, String> {
        let name =
            sanitize_single_line(&self.name, MAX_TAG_BYTES).map_err(|e| format!("name: {e}"))?;
        let dir = sanitize_rel_dir(&self.dir).map_err(|e| format!("dir: {e}"))?;
        let mut steps = Vec::new();
        for (i, s) in self.steps.iter().enumerate() {
            if s.trim().is_empty() {
                continue;
            }
            let clean =
                sanitize_command(s).map_err(|e| format!("step {}: {e}", i + 1))?;
            steps.push(clean);
        }
        if steps.len() < 2 {
            return Err("workflow requires at least 2 non-empty steps".to_string());
        }
        let mut on_fail = Vec::new();
        for (i, s) in self.on_fail.iter().enumerate() {
            if s.trim().is_empty() {
                continue;
            }
            let clean =
                sanitize_command(s).map_err(|e| format!("on_fail {}: {e}", i + 1))?;
            on_fail.push(clean);
        }
        Ok(Self {
            name,
            steps,
            on_fail,
            dir,
        })
    }
}

impl EditableTransition {
    pub fn validate(&self) -> Result<Self, String> {
        let prev = sanitize_command(&self.prev).map_err(|e| format!("prev: {e}"))?;
        let next = sanitize_command(&self.next).map_err(|e| format!("next: {e}"))?;
        if !(self.weight.is_finite() && (0.1..=5.0).contains(&self.weight)) {
            return Err("weight must be between 0.1 and 5.0".to_string());
        }
        Ok(Self {
            prev,
            next,
            weight: self.weight,
            on_fail: self.on_fail,
        })
    }
}

impl PlaybookDocument {
    /// Load an existing TOML playbook file, or return an empty document if the file does not exist.
    pub fn load_or_empty(path: &Path) -> Result<(Self, Vec<String>), String> {
        if !path.exists() {
            return Ok((Self::default(), Vec::new()));
        }
        let text =
            fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let raw: RawDoc = toml::from_str(&text)
            .map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;

        let mut doc = Self::default();
        let mut warnings = Vec::new();

        for (i, c) in raw.commands.into_iter().enumerate() {
            let candidate = EditableCommand {
                cmd: c.cmd,
                desc: c.desc.unwrap_or_default(),
                dir: c.dir.unwrap_or_default(),
                tags: c.tags,
            };
            match candidate.validate() {
                Ok(v) => doc.commands.push(v),
                Err(e) => warnings.push(format!("skipped commands[{i}]: {e}")),
            }
        }
        for (i, w) in raw.workflows.into_iter().enumerate() {
            let candidate = EditableWorkflow {
                name: w.name,
                steps: w.steps,
                on_fail: w.on_fail,
                dir: w.dir.unwrap_or_default(),
            };
            match candidate.validate() {
                Ok(v) => doc.workflows.push(v),
                Err(e) => warnings.push(format!("skipped workflows[{i}]: {e}")),
            }
        }
        for (i, t) in raw.transitions.into_iter().enumerate() {
            let candidate = EditableTransition {
                prev: t.prev,
                next: t.next,
                weight: t.weight.unwrap_or(1.0).clamp(0.1, 5.0),
                on_fail: t.on_fail,
            };
            match candidate.validate() {
                Ok(v) => doc.transitions.push(v),
                Err(e) => warnings.push(format!("skipped transitions[{i}]: {e}")),
            }
        }

        Ok((doc, warnings))
    }

    /// Render the validated document to clean, human-editable TOML.
    pub fn to_toml_string(&self) -> Result<String, String> {
        let mut out = String::new();
        out.push_str("# Playbook for `shell` (declarative & read-only — never auto-executed)\n\n");

        for cmd in &self.commands {
            let v = cmd.validate()?;
            out.push_str("[[commands]]\n");
            out.push_str(&format!("cmd = {}\n", toml_quote(&v.cmd)));
            if !v.desc.is_empty() {
                out.push_str(&format!("desc = {}\n", toml_quote(&v.desc)));
            }
            if !v.dir.is_empty() {
                out.push_str(&format!("dir = {}\n", toml_quote(&v.dir)));
            }
            if !v.tags.is_empty() {
                let list: Vec<String> = v.tags.iter().map(|t| toml_quote(t)).collect();
                out.push_str(&format!("tags = [{}]\n", list.join(", ")));
            }
            out.push('\n');
        }

        for wf in &self.workflows {
            let v = wf.validate()?;
            out.push_str("[[workflows]]\n");
            out.push_str(&format!("name = {}\n", toml_quote(&v.name)));
            if !v.dir.is_empty() {
                out.push_str(&format!("dir = {}\n", toml_quote(&v.dir)));
            }
            out.push_str("steps = [\n");
            for step in &v.steps {
                out.push_str(&format!("  {},\n", toml_quote(step)));
            }
            out.push_str("]\n");
            if !v.on_fail.is_empty() {
                let list: Vec<String> = v.on_fail.iter().map(|s| toml_quote(s)).collect();
                out.push_str(&format!("on_fail = [{}]\n", list.join(", ")));
            }
            out.push('\n');
        }

        for tr in &self.transitions {
            let v = tr.validate()?;
            out.push_str("[[transitions]]\n");
            out.push_str(&format!("prev = {}\n", toml_quote(&v.prev)));
            out.push_str(&format!("next = {}\n", toml_quote(&v.next)));
            out.push_str(&format!("weight = {:.2}\n", v.weight));
            if v.on_fail {
                out.push_str("on_fail = true\n");
            }
            out.push('\n');
        }

        Ok(out)
    }

    /// Atomically write the validated TOML playbook via temp sibling file + rename.
    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        let rendered = self.to_toml_string()?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
        }
        let tmp_path = temp_sibling_path(path);
        fs::write(&tmp_path, rendered.as_bytes())
            .map_err(|e| format!("failed to write temp file {}: {e}", tmp_path.display()))?;
        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("failed to rename into {}: {e}", path.display()));
        }
        Ok(())
    }
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("commands.toml");
    let tmp_name = format!(".{fname}.tmp.{}", std::process::id());
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

fn toml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    let _ = SanitizeError::Empty;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn roundtrips_validated_playbook_atomically_and_rejects_control_chars() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join(".shell").join("commands.toml");

        let mut doc = PlaybookDocument::default();
        doc.commands.push(EditableCommand {
            cmd: "cargo test".into(),
            desc: "Run tests".into(),
            dir: "crates/core".into(),
            tags: vec!["rust".into(), "test".into()],
        });
        doc.workflows.push(EditableWorkflow {
            name: "ci".into(),
            steps: vec!["cargo fmt --check".into(), "cargo test".into()],
            on_fail: vec!["git diff".into()],
            dir: String::new(),
        });
        doc.transitions.push(EditableTransition {
            prev: "git add .".into(),
            next: "git commit".into(),
            weight: 2.0,
            on_fail: false,
        });

        doc.save_atomic(&file).unwrap();
        let (reloaded, warns) = PlaybookDocument::load_or_empty(&file).unwrap();
        assert!(warns.is_empty());
        assert_eq!(reloaded.commands, doc.commands);
        assert_eq!(reloaded.workflows, doc.workflows);
        assert_eq!(reloaded.transitions, doc.transitions);

        // Sanitizer blocks hostile control characters before save.
        let bad = EditableCommand {
            cmd: "echo safe\x1b[31m".into(),
            desc: String::new(),
            dir: String::new(),
            tags: vec![],
        };
        assert!(bad.validate().is_err());
    }
}
