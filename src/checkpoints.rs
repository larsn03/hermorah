use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum CheckpointError {
    #[error("checkpoint I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid checkpoint JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("checkpoint not found: {0}")]
    NotFound(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    pub session_id: String,
    pub path: PathBuf,
    /// None means the file did not exist before the edit. Bytes preserve
    /// binary files as well as UTF-8 text.
    pub old_bytes: Option<Vec<u8>>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct CheckpointStore {
    root: PathBuf,
}

impl CheckpointStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn create(
        &self,
        session_id: &str,
        path: &Path,
        old_bytes: Option<Vec<u8>>,
    ) -> Result<Checkpoint, CheckpointError> {
        std::fs::create_dir_all(&self.root)?;
        let checkpoint = Checkpoint {
            id: Uuid::new_v4().to_string(),
            session_id: session_id.into(),
            path: path.to_path_buf(),
            old_bytes,
            created_at: Utc::now().to_rfc3339(),
        };
        let json = serde_json::to_vec_pretty(&checkpoint)?;
        let mut temporary = tempfile::NamedTempFile::new_in(&self.root)?;
        use std::io::Write;
        temporary.write_all(&json)?;
        temporary
            .persist(self.root.join(format!("{}.json", checkpoint.id)))
            .map_err(std::io::Error::other)?;
        Ok(checkpoint)
    }

    pub fn get(&self, id: &str) -> Result<Checkpoint, CheckpointError> {
        if id.is_empty()
            || !id
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-')
        {
            return Err(CheckpointError::NotFound(id.into()));
        }
        let path = self.root.join(format!("{id}.json"));
        if !path.is_file() {
            return Err(CheckpointError::NotFound(id.into()));
        }
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    pub fn list(&self, session_id: Option<&str>) -> Result<Vec<Checkpoint>, CheckpointError> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut checkpoints = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "json")
            {
                let checkpoint: Checkpoint = serde_json::from_slice(&std::fs::read(entry.path())?)?;
                if session_id.is_none_or(|id| checkpoint.session_id == id) {
                    checkpoints.push(checkpoint);
                }
            }
        }
        checkpoints.sort_by(|left, right| right.created_at.cmp(&left.created_at));
        Ok(checkpoints)
    }

    pub fn restore(&self, id: &str) -> Result<PathBuf, CheckpointError> {
        let checkpoint = self.get(id)?;
        if let Some(bytes) = checkpoint.old_bytes {
            if let Some(parent) = checkpoint.path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&checkpoint.path, bytes)?;
        } else if checkpoint.path.exists() {
            std::fs::remove_file(&checkpoint.path)?;
        }
        Ok(checkpoint.path)
    }

    pub fn delete(&self, id: &str) -> Result<(), CheckpointError> {
        self.get(id)?;
        std::fs::remove_file(self.root.join(format!("{id}.json")))?;
        Ok(())
    }

    /// Remove checkpoints older than `retention_days`, optionally keeping at
    /// most `max_files` newest checkpoints per session.
    pub fn cleanup(&self, retention_days: u64, max_files: usize) -> Result<usize, CheckpointError> {
        let cutoff = Utc::now() - chrono::Duration::days(retention_days as i64);
        let mut removed = 0;
        for checkpoint in self.list(None)? {
            let expired = chrono::DateTime::parse_from_rfc3339(&checkpoint.created_at)
                .map(|created| created < cutoff)
                .unwrap_or(true);
            let same_session = self
                .list(Some(&checkpoint.session_id))?
                .iter()
                .position(|candidate| candidate.id == checkpoint.id)
                .unwrap_or(usize::MAX);
            if expired || same_session >= max_files {
                self.delete(&checkpoint.id)?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoints_restore_text_binary_and_new_files() {
        let temp = tempfile::tempdir().unwrap();
        let store = CheckpointStore::new(temp.path().join("checkpoints"));
        let file = temp.path().join("note.txt");
        std::fs::write(&file, b"before").unwrap();
        let checkpoint = store
            .create("session", &file, Some(b"before".to_vec()))
            .unwrap();
        std::fs::write(&file, b"after").unwrap();
        assert_eq!(store.restore(&checkpoint.id).unwrap(), file);
        assert_eq!(std::fs::read(&file).unwrap(), b"before");
        let new_file = temp.path().join("new.bin");
        let checkpoint = store.create("session", &new_file, None).unwrap();
        std::fs::write(&new_file, [0, 1, 2]).unwrap();
        store.restore(&checkpoint.id).unwrap();
        assert!(!new_file.exists());
        assert_eq!(store.list(Some("session")).unwrap().len(), 2);
    }
}
