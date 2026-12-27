use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error("workspace path does not exist: {0}")]
    NotFound(PathBuf),
    #[error("workspace path is not a directory: {0}")]
    NotDirectory(PathBuf),
    #[error("use either a positional path or --dir, not both")]
    ConflictingPaths,
}

pub fn canonicalize_directory(path: &Path) -> Result<PathBuf, WorkspaceError> {
    if !path.exists() {
        return Err(WorkspaceError::NotFound(path.to_path_buf()));
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| WorkspaceError::NotFound(path.to_path_buf()))?;
    if !canonical.is_dir() {
        return Err(WorkspaceError::NotDirectory(canonical));
    }
    Ok(canonical)
}

pub fn resolve_workspace(
    positional: Option<&str>,
    directory: Option<&Path>,
) -> Result<Option<PathBuf>, WorkspaceError> {
    let positional_path = positional.map(Path::new);
    if positional_path.is_some() && directory.is_some() {
        return Err(WorkspaceError::ConflictingPaths);
    }
    let selected = positional_path
        .map(Path::to_path_buf)
        .or_else(|| directory.map(Path::to_path_buf));
    let Some(path) = selected else {
        return Ok(None);
    };
    canonicalize_directory(&path).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_path_means_general_chat() {
        assert_eq!(resolve_workspace(None, None).unwrap(), None);
    }

    #[test]
    fn paths_are_canonicalized() {
        let temp = tempfile::tempdir().unwrap();
        let resolved = resolve_workspace(Some(temp.path().to_str().unwrap()), None)
            .unwrap()
            .unwrap();
        assert_eq!(resolved, temp.path().canonicalize().unwrap());
    }

    #[test]
    fn reserved_desktop_name_can_be_a_project_path() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("desktop");
        std::fs::create_dir(&path).unwrap();
        let resolved = resolve_workspace(Some(path.to_str().unwrap()), None)
            .unwrap()
            .unwrap();
        assert_eq!(resolved, path.canonicalize().unwrap());
    }

    #[test]
    fn conflicting_path_options_are_rejected() {
        assert!(resolve_workspace(Some("."), Some(Path::new("."))).is_err());
    }
}
