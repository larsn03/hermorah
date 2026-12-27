use std::path::PathBuf;

/// The user state directory. `HERMORAH_HOME` is useful for tests and portable
/// installations; otherwise Hermorah uses `~/.hermorah`.
pub fn state_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("HERMORAH_HOME") {
        return PathBuf::from(path);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".hermorah")
}

#[derive(Debug, Clone)]
pub struct StatePaths {
    pub root: PathBuf,
    pub sessions: PathBuf,
    pub logs: PathBuf,
}

impl StatePaths {
    pub fn config_path(&self) -> PathBuf {
        self.root.join("config.yaml")
    }
}

pub fn ensure_state_dir() -> std::io::Result<StatePaths> {
    let root = state_dir();
    let paths = StatePaths {
        sessions: root.join("sessions"),
        logs: root.join("logs"),
        root: root.clone(),
    };
    std::fs::create_dir_all(&paths.sessions)?;
    std::fs::create_dir_all(&paths.logs)?;
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_directory_is_created() {
        let temp = tempfile::tempdir().unwrap();
        std::env::set_var("HERMORAH_HOME", temp.path());
        let paths = ensure_state_dir().unwrap();
        assert!(paths.sessions.is_dir());
        assert!(paths.logs.is_dir());
        std::env::remove_var("HERMORAH_HOME");
    }
}
