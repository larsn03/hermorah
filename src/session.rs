use crate::types::{Message, PermissionResponse};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum SessionError {
    #[error("session I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid session JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid session id: {0}")]
    InvalidId(String),
    #[error("session has no metadata record")]
    MissingMetadata,
    #[error("session not found: {0}")]
    NotFound(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEntry {
    pub version: u32,
    pub session_id: String,
    #[serde(flatten)]
    pub kind: SessionKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionKind {
    Session {
        workspace: Option<PathBuf>,
        model: String,
        created_at: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        parent_id: Option<String>,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        additional_workspaces: Vec<PathBuf>,
    },
    Metadata {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        parent_id: Option<String>,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        additional_workspaces: Vec<PathBuf>,
    },
    Message {
        message: Message,
    },
    Permission {
        request_id: u64,
        rule: String,
        response: String,
    },
    /// A compaction record replaces the visible history with a summary and
    /// the explicitly retained messages. It is not a size-based trim.
    Compaction {
        summary: String,
        retained: Vec<Message>,
    },
    Checkpoint {
        checkpoint_id: String,
        path: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub struct SessionData {
    pub session_id: String,
    pub workspace: Option<PathBuf>,
    pub model: String,
    pub created_at: String,
    pub name: Option<String>,
    pub parent_id: Option<String>,
    pub branch: Option<String>,
    pub status: Option<String>,
    pub additional_workspaces: Vec<PathBuf>,
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub session_id: String,
    pub workspace: Option<PathBuf>,
    pub model: String,
    pub created_at: String,
    pub updated_at: String,
    pub name: Option<String>,
    pub parent_id: Option<String>,
    pub branch: Option<String>,
    pub status: Option<String>,
    pub additional_workspaces: Vec<PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub struct SessionMetadata {
    pub name: Option<String>,
    pub parent_id: Option<String>,
    pub branch: Option<String>,
    pub status: Option<String>,
    pub additional_workspaces: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct SessionStore {
    root: PathBuf,
}

impl SessionStore {
    pub fn new(root: PathBuf) -> Result<Self, SessionError> {
        std::fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    pub fn start(
        &self,
        workspace: Option<&Path>,
        model: &str,
    ) -> Result<SessionData, SessionError> {
        self.start_with_metadata(workspace, model, SessionMetadata::default())
    }

    pub fn start_with_metadata(
        &self,
        workspace: Option<&Path>,
        model: &str,
        metadata: SessionMetadata,
    ) -> Result<SessionData, SessionError> {
        let session_id = Uuid::new_v4().to_string();
        let created_at = Utc::now().to_rfc3339();
        Ok(SessionData {
            session_id,
            workspace: workspace.map(Path::to_path_buf),
            model: model.into(),
            created_at,
            name: metadata.name,
            parent_id: metadata.parent_id,
            branch: metadata.branch,
            status: metadata.status,
            additional_workspaces: metadata.additional_workspaces,
            messages: Vec::new(),
        })
    }

    pub fn append_message(
        &self,
        data: &SessionData,
        message: &Message,
    ) -> Result<(), SessionError> {
        self.ensure_metadata(data)?;
        self.append_entry(&SessionEntry {
            version: 1,
            session_id: data.session_id.clone(),
            kind: SessionKind::Message {
                message: message.clone(),
            },
        })
    }

    pub fn append_permission(
        &self,
        data: &SessionData,
        request_id: u64,
        rule: &str,
        response: PermissionResponse,
    ) -> Result<(), SessionError> {
        self.ensure_metadata(data)?;
        let response = match response {
            PermissionResponse::Once => "once",
            PermissionResponse::Always => "always",
            PermissionResponse::Deny => "deny",
        };
        self.append_entry(&SessionEntry {
            version: 1,
            session_id: data.session_id.clone(),
            kind: SessionKind::Permission {
                request_id,
                rule: rule.into(),
                response: response.into(),
            },
        })
    }

    pub fn append_metadata(
        &self,
        data: &SessionData,
        metadata: SessionMetadata,
    ) -> Result<(), SessionError> {
        self.ensure_metadata(data)?;
        self.append_entry(&SessionEntry {
            version: 1,
            session_id: data.session_id.clone(),
            kind: SessionKind::Metadata {
                name: metadata.name,
                parent_id: metadata.parent_id,
                branch: metadata.branch,
                status: metadata.status,
                additional_workspaces: metadata.additional_workspaces,
            },
        })
    }

    pub fn append_checkpoint(
        &self,
        data: &SessionData,
        checkpoint_id: &str,
        path: &Path,
    ) -> Result<(), SessionError> {
        self.ensure_metadata(data)?;
        self.append_entry(&SessionEntry {
            version: 1,
            session_id: data.session_id.clone(),
            kind: SessionKind::Checkpoint {
                checkpoint_id: checkpoint_id.into(),
                path: path.to_path_buf(),
            },
        })
    }

    pub fn append_compaction(
        &self,
        data: &SessionData,
        summary: &str,
        retained: Vec<Message>,
    ) -> Result<(), SessionError> {
        self.ensure_metadata(data)?;
        self.append_entry(&SessionEntry {
            version: 1,
            session_id: data.session_id.clone(),
            kind: SessionKind::Compaction {
                summary: summary.into(),
                retained,
            },
        })
    }

    pub fn load(&self, session_id: &str) -> Result<SessionData, SessionError> {
        self.validate_id(session_id)?;
        let text = std::fs::read_to_string(self.path(session_id)).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                SessionError::NotFound(session_id.into())
            } else {
                SessionError::Io(error)
            }
        })?;
        let mut workspace = None;
        let mut model = None;
        let mut created_at = None;
        let mut name = None;
        let mut parent_id = None;
        let mut branch = None;
        let mut status = None;
        let mut additional_workspaces = Vec::new();
        let mut messages = Vec::new();
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let entry: SessionEntry = serde_json::from_str(line)?;
            if entry.version != 1 || entry.session_id != session_id {
                return Err(SessionError::InvalidId(format!(
                    "record does not belong to session {session_id}"
                )));
            }
            match entry.kind {
                SessionKind::Session {
                    workspace: saved_workspace,
                    model: saved_model,
                    created_at: saved_created_at,
                    name: saved_name,
                    parent_id: saved_parent_id,
                    branch: saved_branch,
                    status: saved_status,
                    additional_workspaces: saved_additional,
                } => {
                    workspace = saved_workspace;
                    model = Some(saved_model);
                    created_at = Some(saved_created_at);
                    name = saved_name;
                    parent_id = saved_parent_id;
                    branch = saved_branch;
                    status = saved_status;
                    additional_workspaces = saved_additional;
                }
                SessionKind::Metadata {
                    name: saved_name,
                    parent_id: saved_parent_id,
                    branch: saved_branch,
                    status: saved_status,
                    additional_workspaces: saved_additional,
                } => {
                    if saved_name.is_some() {
                        name = saved_name;
                    }
                    if saved_parent_id.is_some() {
                        parent_id = saved_parent_id;
                    }
                    if saved_branch.is_some() {
                        branch = saved_branch;
                    }
                    if saved_status.is_some() {
                        status = saved_status;
                    }
                    if !saved_additional.is_empty() {
                        additional_workspaces = saved_additional;
                    }
                }
                SessionKind::Message { message } => messages.push(message),
                SessionKind::Permission { .. } | SessionKind::Checkpoint { .. } => {}
                SessionKind::Compaction { summary, retained } => {
                    let mut compacted = Vec::with_capacity(retained.len() + 1);
                    compacted.push(Message::system(summary));
                    compacted.extend(retained);
                    messages = compacted;
                }
            }
        }
        Ok(SessionData {
            session_id: session_id.into(),
            workspace,
            model: model.ok_or(SessionError::MissingMetadata)?,
            created_at: created_at.ok_or(SessionError::MissingMetadata)?,
            name,
            parent_id,
            branch,
            status,
            additional_workspaces,
            messages,
        })
    }

    pub fn list(&self) -> Result<Vec<SessionSummary>, SessionError> {
        let mut sessions = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(session_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let data = self.load(session_id)?;
            let modified = entry.metadata()?.modified()?;
            sessions.push(SessionSummary {
                session_id: data.session_id,
                workspace: data.workspace,
                model: data.model,
                created_at: data.created_at,
                updated_at: chrono::DateTime::<Utc>::from(modified).to_rfc3339(),
                name: data.name,
                parent_id: data.parent_id,
                branch: data.branch,
                status: data.status,
                additional_workspaces: data.additional_workspaces,
            });
        }
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(sessions)
    }

    pub fn path(&self, session_id: &str) -> PathBuf {
        self.root.join(format!("{session_id}.jsonl"))
    }

    pub fn rename(&self, session_id: &str, name: &str) -> Result<SessionData, SessionError> {
        let mut data = self.load(session_id)?;
        data.name = Some(name.into());
        self.append_metadata(
            &data,
            SessionMetadata {
                name: Some(name.into()),
                ..SessionMetadata::default()
            },
        )?;
        Ok(data)
    }

    pub fn set_status(&self, session_id: &str, status: &str) -> Result<SessionData, SessionError> {
        let mut data = self.load(session_id)?;
        data.status = Some(status.into());
        self.append_metadata(
            &data,
            SessionMetadata {
                status: Some(status.into()),
                ..SessionMetadata::default()
            },
        )?;
        Ok(data)
    }

    pub fn fork(
        &self,
        source_id: &str,
        workspace: Option<&Path>,
        branch: Option<&str>,
    ) -> Result<SessionData, SessionError> {
        let source = self.load(source_id)?;
        let target_workspace = workspace
            .map(Path::to_path_buf)
            .or_else(|| source.workspace.clone());
        let data = self.start_with_metadata(
            target_workspace.as_deref(),
            &source.model,
            SessionMetadata {
                name: source.name.clone(),
                parent_id: Some(source_id.into()),
                branch: branch.map(str::to_string),
                status: source.status.clone(),
                additional_workspaces: source.additional_workspaces.clone(),
            },
        )?;
        for message in &source.messages {
            self.append_message(&data, message)?;
        }
        Ok(data)
    }

    pub fn clone_session(&self, source_id: &str) -> Result<SessionData, SessionError> {
        self.fork(source_id, None, None)
    }

    pub fn delete(&self, session_id: &str) -> Result<(), SessionError> {
        self.validate_id(session_id)?;
        let path = self.path(session_id);
        if !path.exists() {
            return Err(SessionError::NotFound(session_id.into()));
        }
        std::fs::remove_file(path)?;
        Ok(())
    }

    pub fn export_jsonl(&self, session_id: &str) -> Result<String, SessionError> {
        self.validate_id(session_id)?;
        let path = self.path(session_id);
        if !path.exists() {
            return Err(SessionError::NotFound(session_id.into()));
        }
        Ok(std::fs::read_to_string(path)?)
    }

    pub fn export_html(&self, session_id: &str) -> Result<String, SessionError> {
        let data = self.load(session_id)?;
        let mut body = String::new();
        for message in &data.messages {
            let role = html_escape(&message.role);
            if let Some(content) = &message.content {
                body.push_str(&format!(
                    "<p><strong>{role}</strong></p><p>{}</p>",
                    html_escape(content)
                ));
            }
            if let Some(reasoning) = &message.reasoning {
                body.push_str(&format!(
                    "<details><summary>Reasoning</summary><p>{}</p></details>",
                    html_escape(reasoning)
                ));
            }
            for call in &message.tool_calls {
                body.push_str(&format!(
                    "<p><strong>Tool:</strong> {} {}</p>",
                    html_escape(&call.name),
                    html_escape(&call.arguments.to_string())
                ));
            }
            if let Some(result) = &message.tool_result {
                body.push_str(&format!(
                    "<p><strong>Tool result:</strong> {}</p>",
                    html_escape(&result.content)
                ));
            }
        }
        let title = data
            .name
            .unwrap_or_else(|| format!("Session {}", data.session_id));
        Ok(format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title></head><body><h1>{}</h1>{}</body></html>",
            html_escape(&title), html_escape(&title), body
        ))
    }

    pub fn import_jsonl(&self, session_id: &str, text: &str) -> Result<SessionData, SessionError> {
        self.validate_id(session_id)?;
        let mut data: Option<SessionData> = None;
        let mut entries = Vec::new();
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let mut entry: SessionEntry = serde_json::from_str(line)?;
            if entry.version != 1 {
                return Err(SessionError::InvalidId(
                    "unsupported session version".into(),
                ));
            }
            entry.session_id = session_id.into();
            entries.push(entry);
        }
        if entries.is_empty() {
            return Err(SessionError::InvalidId("import is empty".into()));
        }
        for entry in entries {
            match entry.kind {
                SessionKind::Session {
                    workspace,
                    model,
                    created_at,
                    name,
                    parent_id,
                    branch,
                    status,
                    additional_workspaces,
                } => {
                    data = Some(SessionData {
                        session_id: session_id.into(),
                        workspace,
                        model,
                        created_at,
                        name,
                        parent_id,
                        branch,
                        status,
                        additional_workspaces,
                        messages: Vec::new(),
                    });
                    self.append_entry(&SessionEntry {
                        version: 1,
                        session_id: session_id.into(),
                        kind: SessionKind::Session {
                            workspace: data.as_ref().unwrap().workspace.clone(),
                            model: data.as_ref().unwrap().model.clone(),
                            created_at: data.as_ref().unwrap().created_at.clone(),
                            name: data.as_ref().unwrap().name.clone(),
                            parent_id: data.as_ref().unwrap().parent_id.clone(),
                            branch: data.as_ref().unwrap().branch.clone(),
                            status: data.as_ref().unwrap().status.clone(),
                            additional_workspaces: data
                                .as_ref()
                                .unwrap()
                                .additional_workspaces
                                .clone(),
                        },
                    })?;
                }
                SessionKind::Message { message } => {
                    let data = data.as_ref().ok_or(SessionError::MissingMetadata)?;
                    self.append_message(data, &message)?;
                }
                SessionKind::Metadata {
                    name,
                    parent_id,
                    branch,
                    status,
                    additional_workspaces,
                } => {
                    let data = data.as_ref().ok_or(SessionError::MissingMetadata)?;
                    self.append_metadata(
                        data,
                        SessionMetadata {
                            name,
                            parent_id,
                            branch,
                            status,
                            additional_workspaces,
                        },
                    )?;
                }
                SessionKind::Permission {
                    request_id,
                    rule,
                    response,
                } => {
                    self.append_entry(&SessionEntry {
                        version: 1,
                        session_id: session_id.into(),
                        kind: SessionKind::Permission {
                            request_id,
                            rule,
                            response,
                        },
                    })?;
                }
                SessionKind::Compaction { summary, retained } => {
                    let data = data.as_ref().ok_or(SessionError::MissingMetadata)?;
                    self.append_compaction(data, &summary, retained)?;
                }
                SessionKind::Checkpoint {
                    checkpoint_id,
                    path,
                } => {
                    let data = data.as_ref().ok_or(SessionError::MissingMetadata)?;
                    self.append_checkpoint(data, &checkpoint_id, &path)?;
                }
            }
        }
        data.ok_or(SessionError::MissingMetadata)
    }

    fn validate_id(&self, session_id: &str) -> Result<(), SessionError> {
        if session_id.is_empty()
            || session_id == "."
            || session_id == ".."
            || session_id.contains('/')
            || session_id.contains('\\')
        {
            return Err(SessionError::InvalidId(session_id.into()));
        }
        Ok(())
    }

    fn ensure_metadata(&self, data: &SessionData) -> Result<(), SessionError> {
        if self.path(&data.session_id).exists() {
            return Ok(());
        }
        self.append_entry(&SessionEntry {
            version: 1,
            session_id: data.session_id.clone(),
            kind: SessionKind::Session {
                workspace: data.workspace.clone(),
                model: data.model.clone(),
                created_at: data.created_at.clone(),
                name: data.name.clone(),
                parent_id: data.parent_id.clone(),
                branch: data.branch.clone(),
                status: data.status.clone(),
                additional_workspaces: data.additional_workspaces.clone(),
            },
        })
    }

    fn append_entry(&self, entry: &SessionEntry) -> Result<(), SessionError> {
        self.validate_id(&entry.session_id)?;
        let json = serde_json::to_string(entry)?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path(&entry.session_id))?;
        use std::io::Write;
        writeln!(file, "{json}")?;
        Ok(())
    }
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_are_append_only_and_resumable() {
        let temp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(temp.path().to_path_buf()).unwrap();
        let data = store.start(None, "echo/demo").unwrap();
        store
            .append_message(&data, &Message::user("hello"))
            .unwrap();
        let loaded = store.load(&data.session_id).unwrap();
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(loaded.messages[0].content.as_deref(), Some("hello"));
        assert_eq!(store.list().unwrap().len(), 1);
        let first_len = std::fs::read_to_string(store.path(&data.session_id))
            .unwrap()
            .lines()
            .count();
        store
            .append_permission(&data, 1, "Bash(*)", PermissionResponse::Always)
            .unwrap();
        let second_len = std::fs::read_to_string(store.path(&data.session_id))
            .unwrap()
            .lines()
            .count();
        assert_eq!(second_len, first_len + 1);
    }

    #[test]
    fn creating_a_store_does_not_create_an_empty_session() {
        let temp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(temp.path().to_path_buf()).unwrap();
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn branches_exports_and_imports_preserve_history() {
        let temp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(temp.path().to_path_buf()).unwrap();
        let original = store.start(None, "echo/demo").unwrap();
        store
            .append_message(&original, &Message::user("hello"))
            .unwrap();
        let branch = store
            .fork(&original.session_id, None, Some("topic"))
            .unwrap();
        assert_eq!(
            branch.parent_id.as_deref(),
            Some(original.session_id.as_str())
        );
        assert_eq!(store.load(&branch.session_id).unwrap().messages.len(), 1);
        let exported = store.export_jsonl(&original.session_id).unwrap();
        let imported = store
            .import_jsonl(&Uuid::new_v4().to_string(), &exported)
            .unwrap();
        assert_eq!(store.load(&imported.session_id).unwrap().messages.len(), 1);
        assert!(store
            .export_html(&original.session_id)
            .unwrap()
            .contains("hello"));
        store.rename(&original.session_id, "named").unwrap();
        assert_eq!(
            store.load(&original.session_id).unwrap().name.as_deref(),
            Some("named")
        );
    }

    #[test]
    fn compaction_records_restore_summary_and_retained_messages() {
        let temp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(temp.path().to_path_buf()).unwrap();
        let data = store.start(None, "echo/demo").unwrap();
        store.append_message(&data, &Message::user("old")).unwrap();
        store
            .append_compaction(&data, "summary", vec![Message::user("new")])
            .unwrap();
        let loaded = store.load(&data.session_id).unwrap();
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.messages[0].role, "system");
        assert_eq!(loaded.messages[1].content.as_deref(), Some("new"));
    }
}
