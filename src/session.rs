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
    },
    Message {
        message: Message,
    },
    Permission {
        request_id: u64,
        rule: String,
        response: String,
    },
}

#[derive(Debug, Clone)]
pub struct SessionData {
    pub session_id: String,
    pub workspace: Option<PathBuf>,
    pub model: String,
    pub created_at: String,
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub session_id: String,
    pub workspace: Option<PathBuf>,
    pub model: String,
    pub created_at: String,
    pub updated_at: String,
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
        let session_id = Uuid::new_v4().to_string();
        let created_at = Utc::now().to_rfc3339();
        Ok(SessionData {
            session_id,
            workspace: workspace.map(Path::to_path_buf),
            model: model.into(),
            created_at,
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

    pub fn load(&self, session_id: &str) -> Result<SessionData, SessionError> {
        self.validate_id(session_id)?;
        let text = std::fs::read_to_string(self.path(session_id))?;
        let mut workspace = None;
        let mut model = None;
        let mut created_at = None;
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
                } => {
                    workspace = saved_workspace;
                    model = Some(saved_model);
                    created_at = Some(saved_created_at);
                }
                SessionKind::Message { message } => messages.push(message),
                SessionKind::Permission { .. } => {}
            }
        }
        Ok(SessionData {
            session_id: session_id.into(),
            workspace,
            model: model.ok_or(SessionError::MissingMetadata)?,
            created_at: created_at.ok_or(SessionError::MissingMetadata)?,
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
            });
        }
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(sessions)
    }

    pub fn path(&self, session_id: &str) -> PathBuf {
        self.root.join(format!("{session_id}.jsonl"))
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
}
