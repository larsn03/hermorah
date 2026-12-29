use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("memory I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub directory: Option<PathBuf>,
}

/// Local instruction and memory discovery. Skill instructions remain lazy;
/// these files are explicit project/user context rather than hidden state.
pub fn system_prompt(workspace: Option<&Path>, config: &MemoryConfig) -> String {
    let mut sections = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    if let Some(workspace) = workspace {
        for ancestor in workspace.ancestors() {
            for name in ["AGENTS.md", "CLAUDE.md"] {
                let path = ancestor.join(name);
                if seen.insert(path.clone()) {
                    if let Ok(text) = std::fs::read_to_string(path) {
                        sections.push(format!("{name} in {}", ancestor.display()));
                        sections.push(text);
                    }
                }
            }
            let rules = ancestor.join(".hermorah/rules");
            if let Ok(entries) = std::fs::read_dir(rules) {
                let mut paths: Vec<_> = entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .collect();
                paths.sort();
                for path in paths {
                    if path.extension().and_then(|extension| extension.to_str()) == Some("md") {
                        if let Ok(text) = std::fs::read_to_string(&path) {
                            sections.push(format!("Project rule: {}", path.display()));
                            sections.push(text);
                        }
                    }
                }
            }
        }
    }
    if config.enabled {
        let directory = config
            .directory
            .clone()
            .unwrap_or_else(|| crate::state::state_dir().join("memory"));
        if let Ok(entries) = std::fs::read_dir(directory) {
            let mut paths: Vec<_> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .collect();
            paths.sort();
            for path in paths {
                if path.extension().and_then(|extension| extension.to_str()) == Some("md") {
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        sections.push(format!("Automatic memory: {}", path.display()));
                        sections.push(text);
                    }
                }
            }
        }
    }
    if sections.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nLocal instructions and memory:\n{}",
            sections.join("\n\n")
        )
    }
}

pub fn append_note(config: &MemoryConfig, note: &str) -> Result<PathBuf, MemoryError> {
    if note.trim().is_empty() {
        return Err(MemoryError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "memory note cannot be empty",
        )));
    }
    let directory = config
        .directory
        .clone()
        .unwrap_or_else(|| crate::state::state_dir().join("memory"));
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!("note-{}.md", chrono::Utc::now().timestamp_millis()));
    std::fs::write(&path, format!("{}\n", note.trim()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_project_instructions_and_memory() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("AGENTS.md"), "project instructions").unwrap();
        let memory = tempfile::tempdir().unwrap();
        std::fs::write(memory.path().join("auto.md"), "remember this").unwrap();
        let config = MemoryConfig {
            enabled: true,
            directory: Some(memory.path().to_path_buf()),
        };
        let prompt = system_prompt(Some(temp.path()), &config);
        assert!(prompt.contains("project instructions"));
        assert!(prompt.contains("remember this"));
    }

    #[test]
    fn appends_a_local_memory_note() {
        let temp = tempfile::tempdir().unwrap();
        let config = MemoryConfig {
            enabled: true,
            directory: Some(temp.path().to_path_buf()),
        };
        let path = append_note(&config, "a fact").unwrap();
        assert!(std::fs::read_to_string(path).unwrap().contains("a fact"));
    }
}
