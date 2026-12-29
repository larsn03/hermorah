use clap::Parser;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(name = "hermorah", version, about = "A local-first AI agent harness")]
pub struct Cli {
    /// Optional project directory. `desktop` and `doctor` are reserved words.
    #[arg(value_name = "PATH")]
    pub path: Option<String>,
    /// Arguments for reserved management commands.
    #[arg(value_name = "ARGS")]
    pub args: Vec<String>,
    /// Use a specific configuration file instead of ~/.hermorah/config.yaml.
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    /// Override the workspace for this invocation.
    #[arg(long, global = true)]
    pub dir: Option<PathBuf>,
    /// Override the selected model for this invocation.
    #[arg(long, global = true)]
    pub model: Option<String>,
    /// Run one non-interactive turn and print its result.
    #[arg(short = 'p', long = "print", value_name = "PROMPT")]
    pub print: Option<String>,
    /// Serve newline-delimited JSON commands on stdin.
    #[arg(long)]
    pub rpc: bool,
    /// Headless output: text, json, or stream-json.
    #[arg(long, value_name = "FORMAT")]
    pub output: Option<String>,
    /// Resume a saved session for headless or RPC invocation.
    #[arg(long, value_name = "SESSION_ID")]
    pub session: Option<String>,
    /// Add another canonical workspace root for this invocation.
    #[arg(long = "add-dir", value_name = "PATH")]
    pub add_dir: Vec<PathBuf>,
    /// Attach a file to a headless or RPC prompt.
    #[arg(long = "attach", value_name = "PATH")]
    pub attach: Vec<String>,
    /// Select a permission mode for this invocation.
    #[arg(long, value_name = "MODE")]
    pub permission: Option<String>,
    /// Allow a tool for this invocation.
    #[arg(long = "allow-tool", value_name = "TOOL")]
    pub allow_tool: Vec<String>,
    /// Exclude a tool for this invocation.
    #[arg(long = "exclude-tool", value_name = "TOOL")]
    pub exclude_tool: Vec<String>,
    /// Approve permission requests automatically in headless/RPC mode.
    #[arg(long)]
    pub yes: bool,
    /// Override the agent turn limit for this invocation.
    #[arg(long, value_name = "COUNT")]
    pub max_turns: Option<usize>,
    /// Override the tool output character limit for this invocation.
    #[arg(long, value_name = "CHARACTERS")]
    pub output_char_limit: Option<usize>,
    /// Replace the base system prompt for this invocation.
    #[arg(long, value_name = "TEXT")]
    pub system_prompt: Option<String>,
}

impl Cli {
    pub fn kind(&self) -> LaunchKind {
        match self.path.as_deref() {
            Some("doctor") => LaunchKind::Doctor,
            Some("desktop") if !self.rpc && self.print.is_none() => LaunchKind::Desktop,
            Some("sessions") => LaunchKind::Sessions,
            Some("packages") | Some("package") => LaunchKind::Packages,
            Some("providers") | Some("provider") => LaunchKind::Providers,
            Some("auth") => LaunchKind::Auth,
            Some("mcp") => LaunchKind::Mcp,
            Some("worktree") | Some("worktrees") => LaunchKind::Worktree,
            _ if self.rpc => LaunchKind::Rpc,
            _ if self.print.is_some() => LaunchKind::Headless,
            _ => LaunchKind::Terminal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchKind {
    Terminal,
    Desktop,
    Doctor,
    Headless,
    Rpc,
    Sessions,
    Packages,
    Providers,
    Auth,
    Mcp,
    Worktree,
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

        let cli = Cli::try_parse_from(["hermorah", "-p", "hello"]).unwrap();
        assert_eq!(cli.kind(), LaunchKind::Headless);
        assert_eq!(cli.print.as_deref(), Some("hello"));

        let cli = Cli::try_parse_from(["hermorah", "--rpc"]).unwrap();
        assert_eq!(cli.kind(), LaunchKind::Rpc);
    }

    fn fn_kind(cli: &Cli) -> LaunchKind {
        cli.kind()
    }
}
