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

/// Resolve a path passed to Git's `worktree add` command. Git interprets a
/// relative path from the repository directory, not from the caller's cwd.
pub fn resolve_worktree_path(workspace: Option<&Path>, path: &str) -> std::io::Result<PathBuf> {
    let path = Path::new(path);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let directory = match workspace {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir()?,
    };
    Ok(directory.join(path))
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

#[derive(Debug, Clone, Default)]
pub struct Workspace {
    pub primary: Option<PathBuf>,
    pub additional: Vec<PathBuf>,
}

impl Workspace {
    pub fn new(
        primary: Option<PathBuf>,
        additional_paths: Vec<PathBuf>,
    ) -> Result<Self, WorkspaceError> {
        let primary = primary
            .map(|path| canonicalize_directory(&path))
            .transpose()?;
        let mut additional = Vec::new();
        for path in additional_paths {
            let canonical = canonicalize_directory(&path)?;
            if primary.as_ref() != Some(&canonical) && !additional.contains(&canonical) {
                additional.push(canonical);
            }
        }
        Ok(Self {
            primary,
            additional,
        })
    }

    pub fn roots(&self) -> Vec<&Path> {
        self.primary
            .iter()
            .map(PathBuf::as_path)
            .chain(self.additional.iter().map(PathBuf::as_path))
            .collect()
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.roots().iter().any(|root| path.starts_with(root))
    }
}

pub fn resolve_workspace_with_additional(
    positional: Option<&str>,
    directory: Option<&Path>,
    additional: Vec<PathBuf>,
) -> Result<Workspace, WorkspaceError> {
    let primary = resolve_workspace(positional, directory)?;
    Workspace::new(primary, additional)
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
    fn worktree_paths_are_relative_to_the_repository() {
        let temp = tempfile::tempdir().unwrap();
        let resolved = resolve_worktree_path(Some(temp.path()), "feature").unwrap();
        assert_eq!(resolved, temp.path().join("feature"));
        let absolute = temp.path().join("absolute");
        assert_eq!(
            resolve_worktree_path(Some(temp.path()), absolute.to_str().unwrap()).unwrap(),
            absolute
        );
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

    #[test]
    fn additional_directories_are_canonicalized_and_deduplicated() {
        let temp = tempfile::tempdir().unwrap();
        let other = temp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let workspace = Workspace::new(
            Some(temp.path().to_path_buf()),
            vec![other.clone(), other.clone()],
        )
        .unwrap();
        assert_eq!(workspace.additional.len(), 1);
        assert_eq!(workspace.roots().len(), 2);
        assert!(workspace.contains(&other.canonicalize().unwrap()));
    }
}
