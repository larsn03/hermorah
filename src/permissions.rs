use crate::config::{Config, PermissionMode};
use crate::types::ToolCall;
use glob::Pattern;
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PermissionError {
    #[error("invalid permission rule {rule}: {message}")]
    InvalidRule { rule: String, message: String },
    #[error("workspace is required for the {0} tool")]
    WorkspaceRequired(String),
    #[error("path escapes the workspace: {0}")]
    PathEscape(String),
    #[error("could not resolve path: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleKind {
    Bash,
    Read,
    Write,
    Edit,
    Glob,
    Grep,
    WebSearch,
    WebFetch,
    Todo,
    Skill,
    Mcp,
}

impl RuleKind {
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "bash" => Some(Self::Bash),
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            "edit" => Some(Self::Edit),
            "glob" => Some(Self::Glob),
            "grep" => Some(Self::Grep),
            "websearch" => Some(Self::WebSearch),
            "webfetch" => Some(Self::WebFetch),
            "todo" => Some(Self::Todo),
            "skill" => Some(Self::Skill),
            "mcp" => Some(Self::Mcp),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Bash => "Bash",
            Self::Read => "Read",
            Self::Write => "Write",
            Self::Edit => "Edit",
            Self::Glob => "Glob",
            Self::Grep => "Grep",
            Self::WebSearch => "WebSearch",
            Self::WebFetch => "WebFetch",
            Self::Todo => "Todo",
            Self::Skill => "Skill",
            Self::Mcp => "Mcp",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRule {
    pub kind: RuleKind,
    pub pattern: String,
}

impl PermissionRule {
    pub fn parse(spec: &str) -> Result<Self, PermissionError> {
        let Some(open) = spec.find('(') else {
            return Err(PermissionError::InvalidRule {
                rule: spec.into(),
                message: "expected Tool(pattern)".into(),
            });
        };
        if !spec.ends_with(')') {
            return Err(PermissionError::InvalidRule {
                rule: spec.into(),
                message: "expected a closing parenthesis".into(),
            });
        }
        let kind = RuleKind::parse(&spec[..open]).ok_or_else(|| PermissionError::InvalidRule {
            rule: spec.into(),
            message: "unknown tool".into(),
        })?;
        let pattern = spec[open + 1..spec.len() - 1].to_string();
        Pattern::new(&pattern).map_err(|error| PermissionError::InvalidRule {
            rule: spec.into(),
            message: error.to_string(),
        })?;
        Ok(Self { kind, pattern })
    }

    pub fn spec(&self) -> String {
        format!("{}({})", self.kind.as_str(), self.pattern)
    }

    fn matches(&self, call: &ToolCall, workspace: Option<&Path>) -> bool {
        let target = match self.kind {
            RuleKind::Bash => argument_string(call, "command"),
            RuleKind::Read | RuleKind::Write | RuleKind::Edit => argument_string(call, "path"),
            RuleKind::Glob | RuleKind::Grep => {
                argument_string(call, "pattern").pipe_optional("query")
            }
            RuleKind::WebSearch => argument_string(call, "query"),
            RuleKind::WebFetch => argument_string(call, "url"),
            RuleKind::Todo => "*".into(),
            RuleKind::Skill => argument_string(call, "name").pipe_optional("*"),
            RuleKind::Mcp => call.name.clone(),
        };
        let Ok(pattern) = Pattern::new(&self.pattern) else {
            return false;
        };
        if pattern.matches(&target) {
            return true;
        }
        if matches!(self.kind, RuleKind::Read | RuleKind::Write | RuleKind::Edit) {
            if let (Some(workspace), Some(raw_path)) = (
                workspace,
                call.arguments.get("path").and_then(Value::as_str),
            ) {
                if let Ok(resolved) = resolve_path(workspace, raw_path) {
                    if let Ok(relative) = resolved.strip_prefix(
                        workspace
                            .canonicalize()
                            .unwrap_or_else(|_| workspace.to_path_buf()),
                    ) {
                        return pattern.matches(&relative.to_string_lossy());
                    }
                }
            }
        }
        false
    }
}

// A tiny helper keeps the glob/grep argument selection readable without
// introducing another public argument type.
trait OptionalArgument {
    fn pipe_optional(self, fallback: &str) -> String;
}
impl OptionalArgument for String {
    fn pipe_optional(self, fallback: &str) -> String {
        if self.is_empty() {
            fallback.into()
        } else {
            self
        }
    }
}

fn argument_string(call: &ToolCall, key: &str) -> String {
    call.arguments
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub fn rule_for_call(call: &ToolCall) -> String {
    let (kind, pattern) = match call.name.as_str() {
        "bash" | "background" => (RuleKind::Bash, argument_string(call, "command")),
        "read" => (RuleKind::Read, argument_string(call, "path")),
        "write" => (RuleKind::Write, argument_string(call, "path")),
        "edit" => (RuleKind::Edit, argument_string(call, "path")),
        "glob" => (RuleKind::Glob, argument_string(call, "pattern")),
        "grep" => (RuleKind::Grep, argument_string(call, "query")),
        "web_search" => (RuleKind::WebSearch, argument_string(call, "query")),
        "web_fetch" => (RuleKind::WebFetch, argument_string(call, "url")),
        "todo" => (RuleKind::Todo, "*".into()),
        "skill_list" | "skill_read" => (
            RuleKind::Skill,
            argument_string(call, "name").pipe_optional("*"),
        ),
        _ if call.name.starts_with("mcp__") => (RuleKind::Mcp, call.name.clone()),
        _ => (RuleKind::Todo, "*".into()),
    };
    PermissionRule { kind, pattern }.spec()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    Allow,
    Ask(String),
    Deny(String),
}

pub fn evaluate(
    config: &Config,
    call: &ToolCall,
    workspace: Option<&Path>,
    plan_mode: bool,
) -> Result<GateDecision, PermissionError> {
    evaluate_with_mode(
        config,
        call,
        workspace,
        &[],
        if plan_mode {
            PermissionMode::Plan
        } else {
            PermissionMode::Manual
        },
    )
}

/// Evaluate the same gate with additional workspace roots and an optional
/// user-selectable permission mode. Deny rules always win, including in
/// dont-ask and bypass modes.
pub fn evaluate_with_mode(
    config: &Config,
    call: &ToolCall,
    workspace: Option<&Path>,
    additional: &[PathBuf],
    mode: PermissionMode,
) -> Result<GateDecision, PermissionError> {
    let roots: Vec<&Path> = workspace
        .into_iter()
        .chain(additional.iter().map(PathBuf::as_path))
        .collect();
    check_confinement_multi(call, &roots)?;
    if mode == PermissionMode::Plan {
        if matches!(call.name.as_str(), "write" | "edit") {
            return Ok(GateDecision::Deny(
                "planning is read-only; write tools are disabled".into(),
            ));
        }
        if call.name == "bash" && !is_read_only_command(&argument_string(call, "command")) {
            return Ok(GateDecision::Deny(
                "planning allows only read-only shell commands".into(),
            ));
        }
        if call.name.starts_with("mcp__") {
            return Ok(GateDecision::Deny(
                "planning disables MCP tools because their write behavior is not annotated".into(),
            ));
        }
    }

    if let Some(rule) = matching_rule(&config.permissions.deny, call, &roots)? {
        return Ok(GateDecision::Deny(format!("denied by rule {rule}")));
    }
    if mode != PermissionMode::DontAsk && mode != PermissionMode::Bypass {
        if let Some(rule) = matching_rule(&config.permissions.ask, call, &roots)? {
            return Ok(GateDecision::Ask(format!("matched ask rule {rule}")));
        }
    }
    if matching_rule(&config.permissions.allow, call, &roots)?.is_some() {
        return Ok(GateDecision::Allow);
    }
    if matches!(mode, PermissionMode::DontAsk | PermissionMode::Bypass) {
        return Ok(GateDecision::Allow);
    }
    if mode == PermissionMode::AcceptEdits && matches!(call.name.as_str(), "write" | "edit") {
        return Ok(GateDecision::Allow);
    }
    if mode == PermissionMode::Auto && is_safe_call(call) {
        return Ok(GateDecision::Allow);
    }
    if mode == PermissionMode::Auto {
        return Ok(GateDecision::Ask(format!(
            "auto mode requires confirmation for {}",
            call.name
        )));
    }
    Ok(match config.permissions.default {
        crate::config::PermissionDecision::Allow => GateDecision::Allow,
        crate::config::PermissionDecision::Ask => {
            GateDecision::Ask("no matching allow rule; default is ask".into())
        }
        crate::config::PermissionDecision::Deny => {
            GateDecision::Deny("no matching allow rule; default is deny".into())
        }
    })
}

fn is_safe_call(call: &ToolCall) -> bool {
    matches!(
        call.name.as_str(),
        "read" | "glob" | "grep" | "web_search" | "web_fetch" | "todo" | "skill_list"
    )
}

fn matching_rule(
    rules: &[String],
    call: &ToolCall,
    roots: &[&Path],
) -> Result<Option<String>, PermissionError> {
    for spec in rules {
        let rule = PermissionRule::parse(spec)?;
        let matched = if roots.is_empty() {
            rule.matches(call, None)
        } else {
            roots.iter().any(|root| rule.matches(call, Some(root)))
        };
        if matched {
            return Ok(Some(rule.spec()));
        }
    }
    Ok(None)
}

pub fn check_confinement(call: &ToolCall, workspace: Option<&Path>) -> Result<(), PermissionError> {
    let roots: Vec<&Path> = workspace.into_iter().collect();
    check_confinement_multi(call, &roots)
}

pub fn check_confinement_multi(call: &ToolCall, roots: &[&Path]) -> Result<(), PermissionError> {
    let project_tool = matches!(
        call.name.as_str(),
        "read" | "write" | "edit" | "bash" | "glob" | "grep"
    );
    if project_tool && roots.is_empty() {
        return Err(PermissionError::WorkspaceRequired(call.name.clone()));
    }
    match call.name.as_str() {
        "read" | "write" | "edit" => {
            let path = call
                .arguments
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| PermissionError::InvalidRule {
                    rule: call.name.clone(),
                    message: "path argument is required".into(),
                })?;
            resolve_path_any(roots, path)?;
        }
        "glob" | "grep" => {
            if let Some(path) = call.arguments.get("path").and_then(Value::as_str) {
                resolve_path_any(roots, path)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn resolve_path_any(roots: &[&Path], raw: &str) -> Result<PathBuf, PermissionError> {
    let mut last_error = None;
    for root in roots {
        match resolve_path(root, raw) {
            Ok(path) => return Ok(path),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| PermissionError::WorkspaceRequired("path".into())))
}

pub fn resolve_path(workspace: &Path, raw: &str) -> Result<PathBuf, PermissionError> {
    if raw.is_empty() {
        return Err(PermissionError::InvalidRule {
            rule: raw.into(),
            message: "path cannot be empty".into(),
        });
    }
    let base = workspace.canonicalize()?;
    let joined = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        base.join(raw)
    };
    let resolved = canonicalize_allow_missing(&joined)?;
    if !resolved.starts_with(&base) {
        return Err(PermissionError::PathEscape(resolved.display().to_string()));
    }
    Ok(resolved)
}

fn canonicalize_allow_missing(path: &Path) -> Result<PathBuf, PermissionError> {
    let normalized = normalize_path(path);
    let mut ancestor = normalized.clone();
    let mut suffix: Vec<OsString> = Vec::new();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else {
            return Err(PermissionError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("cannot find an existing parent for {}", path.display()),
            )));
        };
        suffix.push(name.to_os_string());
        if !ancestor.pop() {
            break;
        }
    }
    let mut resolved = ancestor.canonicalize()?;
    for component in suffix.iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

fn is_read_only_command(command: &str) -> bool {
    let Some(first) = command.split_whitespace().next() else {
        return false;
    };
    matches!(
        first,
        "git" | "ls" | "pwd" | "cat" | "grep" | "find" | "echo" | "cd"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deny_wins_over_ask_and_allow() {
        let mut config = Config::default();
        config.permissions.allow = vec!["Bash(git *)".into()];
        config.permissions.ask = vec!["Bash(git *)".into()];
        config.permissions.deny = vec!["Bash(rm -rf *)".into()];
        let call = ToolCall::new("1", "bash", json!({"command": "rm -rf /tmp/x"}));
        assert!(matches!(
            evaluate(&config, &call, Some(Path::new("/tmp")), false),
            Ok(GateDecision::Deny(_))
        ));
    }

    #[test]
    fn ask_rule_requests_confirmation() {
        let mut config = Config::default();
        config.permissions.ask = vec!["Bash(git *)".into()];
        let call = ToolCall::new("1", "bash", json!({"command": "git status"}));
        assert!(matches!(
            evaluate(&config, &call, Some(Path::new("/tmp")), false),
            Ok(GateDecision::Ask(_))
        ));
    }

    #[test]
    fn path_escape_is_blocked() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let call = ToolCall::new(
            "1",
            "read",
            json!({"path": outside.path().to_string_lossy()}),
        );
        assert!(check_confinement(&call, Some(temp.path())).is_err());
    }

    #[test]
    fn symlink_escape_is_blocked_for_missing_file() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), temp.path().join("link")).unwrap();
            assert!(resolve_path(temp.path(), "link/new.txt").is_err());
        }
    }
}
