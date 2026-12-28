use crate::state;
use crate::types::{ToolCall, ToolResult};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// A skill is a directory containing SKILL.md. Only its name, description,
/// and path are put in the system prompt; the full instructions are loaded by
/// the skill_read tool when the model chooses to use the skill.
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub content: String,
    pub disable_model_invocation: bool,
}

#[derive(Debug, Default, Clone)]
pub struct SkillRegistry {
    skills: Vec<Skill>,
}

impl SkillRegistry {
    pub fn discover(workspace: Option<&Path>) -> Self {
        let mut roots = Vec::<PathBuf>::new();
        if let Some(workspace) = workspace {
            roots.push(workspace.join(".hermorah/skills"));
            roots.push(workspace.join(".pi/skills"));
            for ancestor in workspace.ancestors() {
                roots.push(ancestor.join(".agents/skills"));
            }
        }
        if let Some(home) = dirs::home_dir() {
            roots.push(home.join(".hermorah/skills"));
            roots.push(home.join(".agents/skills"));
            roots.push(home.join(".pi/agent/skills"));
        }
        roots.push(state::state_dir().join("skills"));

        let mut seen_roots = HashSet::new();
        let mut skills = BTreeMap::<String, Skill>::new();
        for root in roots {
            let key = root.canonicalize().unwrap_or_else(|_| root.clone());
            if !seen_roots.insert(key) {
                continue;
            }
            for entry in WalkDir::new(&root)
                .follow_links(false)
                .into_iter()
                .filter_map(|entry| entry.ok())
            {
                if !entry.file_type().is_file() || entry.file_name() != "SKILL.md" {
                    continue;
                }
                if let Some(skill) = parse_skill(entry.path()) {
                    // Project skills are discovered before user skills, so a
                    // project can deliberately override a same-named skill.
                    skills.entry(skill.name.clone()).or_insert(skill);
                }
            }
        }
        Self {
            skills: skills.into_values().collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    pub fn schemas(&self) -> Vec<Value> {
        if self.skills.is_empty() {
            return Vec::new();
        }
        vec![
            json!({"name":"skill_list","description":"List installed Agent Skills and their routing descriptions.","input_schema":{"type":"object","properties":{}}}),
            json!({"name":"skill_read","description":"Read the complete instructions for an installed skill.","input_schema":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}}),
        ]
    }

    pub fn execute(&self, call: &ToolCall) -> ToolResult {
        match call.name.as_str() {
            "skill_list" => {
                if self.skills.is_empty() {
                    return ToolResult::new(call, true, "No skills found.");
                }
                let mut content = String::from("Installed skills:\n");
                for skill in &self.skills {
                    content.push_str(&format!(
                        "- {} — {} ({}){}\n",
                        skill.name,
                        skill.description,
                        skill.path.display(),
                        if skill.disable_model_invocation {
                            " [explicit only]"
                        } else {
                            ""
                        }
                    ));
                }
                ToolResult::new(call, true, content)
            }
            "skill_read" => {
                let Some(name) = call.arguments.get("name").and_then(Value::as_str) else {
                    return ToolResult::error(call, "skill_read requires a name argument");
                };
                let Some(skill) = self.skills.iter().find(|skill| skill.name == name) else {
                    return ToolResult::error(call, format!("Unknown skill: {name}"));
                };
                ToolResult::new(
                    call,
                    true,
                    format!(
                        "Skill: {}\nPath: {}\n\n{}",
                        skill.name,
                        skill.path.display(),
                        skill.content
                    ),
                )
            }
            _ => ToolResult::error(call, format!("Unknown skill tool: {}", call.name)),
        }
    }

    pub fn system_prompt(&self) -> String {
        if self.skills.is_empty() {
            return String::new();
        }
        let mut prompt = String::from(
            "\n\nAvailable Agent Skills (call skill_list or skill_read before following one):",
        );
        for skill in &self.skills {
            if !skill.disable_model_invocation {
                prompt.push_str(&format!(
                    "\n- {} — {} (path: {})",
                    skill.name,
                    skill.description,
                    skill.path.display()
                ));
            }
        }
        prompt
    }

    pub fn summary(&self) -> String {
        if self.skills.is_empty() {
            return "No skills found.".into();
        }
        self.skills
            .iter()
            .map(|skill| format!("{} — {}", skill.name, skill.description))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn parse_skill(path: &Path) -> Option<Skill> {
    let content = std::fs::read_to_string(path).ok()?;
    let (frontmatter, has_frontmatter) = split_frontmatter(&content);
    let mut name = None;
    let mut description = None;
    let mut disable_model_invocation = false;
    if has_frontmatter {
        let values: BTreeMap<String, serde_yaml::Value> =
            serde_yaml::from_str(&frontmatter).ok()?;
        name = values
            .get("name")
            .and_then(serde_yaml::Value::as_str)
            .map(str::to_owned);
        description = values
            .get("description")
            .and_then(serde_yaml::Value::as_str)
            .map(str::to_owned);
        disable_model_invocation = values
            .get("disable-model-invocation")
            .and_then(serde_yaml::Value::as_bool)
            .unwrap_or(false);
        if description.as_deref().unwrap_or_default().trim().is_empty() {
            return None;
        }
    }
    let directory_name = path
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "skill".into());
    name = name
        .filter(|name| !name.trim().is_empty())
        .or(Some(directory_name));
    description = description.or_else(|| Some(format!("Instructions from {path:?}")));
    Some(Skill {
        name: name.unwrap(),
        description: description.unwrap(),
        path: path.to_path_buf(),
        content,
        disable_model_invocation,
    })
}

fn split_frontmatter(content: &str) -> (String, bool) {
    let mut lines = content.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (String::new(), false);
    }
    let mut frontmatter = String::new();
    for line in lines {
        if line.trim() == "---" {
            return (frontmatter, true);
        }
        frontmatter.push_str(line);
        frontmatter.push('\n');
    }
    (String::new(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_skill_frontmatter_and_reads_instructions() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("example");
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("SKILL.md");
        std::fs::write(
            &path,
            "---\nname: example\ndescription: Use for examples.\n---\n# Example\nDo the work.\n",
        )
        .unwrap();
        let skill = parse_skill(&path).unwrap();
        assert_eq!(skill.name, "example");
        assert_eq!(skill.description, "Use for examples.");
        let call = ToolCall::new("call-1", "skill_read", json!({"name": "example"}));
        let registry = SkillRegistry {
            skills: vec![skill],
        };
        assert!(registry.execute(&call).content.contains("Do the work."));
    }

    #[test]
    fn frontmatter_without_description_is_not_loaded() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("SKILL.md");
        std::fs::write(&path, "---\nname: bad\n---\ntext").unwrap();
        assert!(parse_skill(&path).is_none());
    }
}
