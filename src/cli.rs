use clap::Parser;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(name = "hermorah", version, about = "A local-first AI agent harness")]
pub struct Cli {
    /// Optional project directory. `desktop` and `doctor` are reserved words.
    #[arg(value_name = "PATH")]
    pub path: Option<String>,
    /// Use a specific configuration file instead of ~/.hermorah/config.yaml.
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    /// Override the workspace for this invocation.
    #[arg(long, global = true)]
    pub dir: Option<PathBuf>,
    /// Override the selected model for this invocation.
    #[arg(long, global = true)]
    pub model: Option<String>,
}

impl Cli {
    pub fn kind(&self) -> LaunchKind {
        match self.path.as_deref() {
            Some("desktop") => LaunchKind::Desktop,
            Some("doctor") => LaunchKind::Doctor,
            _ => LaunchKind::Terminal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchKind {
    Terminal,
    Desktop,
    Doctor,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn parses_requested_invocation_forms() {
        let cli = Cli::try_parse_from(["hermorah"]).unwrap();
        assert_eq!(cli.kind(), LaunchKind::Terminal);
        assert_eq!(cli.path, None);

        let cli = Cli::try_parse_from(["hermorah", "."]).unwrap();
        assert_eq!(cli.kind(), LaunchKind::Terminal);
        assert_eq!(cli.path.as_deref(), Some("."));

        let cli = Cli::try_parse_from(["hermorah", "desktop"]).unwrap();
        assert_eq!(cli.kind(), LaunchKind::Desktop);

        let cli = Cli::try_parse_from(["hermorah", "./desktop"]).unwrap();
        assert_eq!(fn_kind(&cli), LaunchKind::Terminal);
        assert_eq!(cli.path.as_deref(), Some("./desktop"));

        let cli = Cli::try_parse_from(["hermorah", "doctor"]).unwrap();
        assert_eq!(cli.kind(), LaunchKind::Doctor);
    }

    fn fn_kind(cli: &Cli) -> LaunchKind {
        cli.kind()
    }
}
