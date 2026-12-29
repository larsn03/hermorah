use clap::Parser;
use hermorah::attachments;
use hermorah::cli::{Cli, LaunchKind};
use hermorah::config::{Config, PermissionMode};
use hermorah::invocation::{self, InvocationOptions, OutputFormat};
use hermorah::management;
use hermorah::runtime::{
    AgentRuntime, AlwaysPermission, ChannelPermissionDriver, NonInteractive, PermissionDriver,
    RuntimeError,
};
use hermorah::session::SessionStore;
use hermorah::workspace::{self, Workspace};
use hermorah::{desktop, diagnostics, state, tui};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("hermorah: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let paths = state::ensure_state_dir()?;
    let kind = cli.kind();
    let requested_workspace = if matches!(
        kind,
        LaunchKind::Terminal | LaunchKind::Headless | LaunchKind::Rpc
    ) {
        workspace::resolve_workspace(cli.path.as_deref(), cli.dir.as_deref())?
    } else {
        workspace::resolve_workspace(None, cli.dir.as_deref())?
    };
    let store = SessionStore::new(paths.sessions)?;
    let workspace = if kind == LaunchKind::Desktop && requested_workspace.is_none() {
        store
            .list()
            .ok()
            .and_then(|sessions| sessions.into_iter().find_map(|session| session.workspace))
            .or(requested_workspace)
    } else {
        requested_workspace
    };
    let mut config = Config::load(cli.config.as_deref(), workspace.as_deref())?;
    if let Some(model) = cli.model.clone() {
        config.model = model;
    }
    if let Some(mode) = &cli.permission {
        config.permissions.mode = parse_permission_mode(mode)?;
    }
    config.validate()?;

    match kind {
        LaunchKind::Doctor => {
            println!(
                "Hermorah configuration loaded from {}",
                paths.root.display()
            );
            println!("Selected model: {}", config.model);
            println!("Available models: {}", config.available_models().join(", "));
            println!("Search endpoint: {}", config.search.base_url);
            println!("Default permission: {:?}", config.permissions.default);
            let report = diagnostics::run(&config).await;
            print!("{}", report.render());
            if report.has_failures() {
                std::process::exit(1);
            }
        }
        LaunchKind::Desktop => {
            desktop::run(config, workspace, store).await?;
        }
        LaunchKind::Terminal => {
            tui::run(config, workspace, store).await?;
        }
        LaunchKind::Sessions
        | LaunchKind::Packages
        | LaunchKind::Providers
        | LaunchKind::Auth
        | LaunchKind::Mcp
        | LaunchKind::Worktree => {
            let command = match kind {
                LaunchKind::Sessions => "sessions",
                LaunchKind::Packages => "packages",
                LaunchKind::Providers => "providers",
                LaunchKind::Auth => "auth",
                LaunchKind::Mcp => "mcp",
                LaunchKind::Worktree => "worktree",
                _ => unreachable!(),
            };
            let output = management::run(
                command,
                &cli.args,
                &mut config,
                &store,
                workspace.as_deref(),
            )
            .await?;
            if !output.is_empty() {
                println!("{output}");
            }
        }
        LaunchKind::Headless | LaunchKind::Rpc => {
            let invocation_workspace = invocation_workspace(&cli, workspace)?;
            let (events, event_receiver) = tokio::sync::mpsc::unbounded_channel();
            let mut runtime = make_runtime(
                config,
                invocation_workspace.clone(),
                store,
                cli.session.as_deref(),
                events,
            )?;
            let allowed_tools = if cli.allow_tool.is_empty() {
                None
            } else {
                Some(cli.allow_tool.iter().cloned().collect())
            };
            let excluded_tools = cli.exclude_tool.iter().cloned().collect();
            let permission_mode = cli
                .permission
                .as_deref()
                .map(parse_permission_mode)
                .transpose()?;
            runtime.set_invocation_options(InvocationOptions {
                model: cli.model.clone(),
                allowed_tools,
                excluded_tools,
                permission_mode,
                max_turns: cli.max_turns,
                output_char_limit: cli.output_char_limit,
                system_prompt: cli.system_prompt.clone(),
            });
            let runtime = Arc::new(runtime);
            if kind == LaunchKind::Headless {
                let prompt = cli.print.clone().unwrap_or_default();
                let mut attachments = Vec::new();
                for path in &cli.attach {
                    attachments.push(attachments::load(
                        path,
                        invocation_workspace.primary.as_deref(),
                    )?);
                }
                let format = OutputFormat::from_str(cli.output.as_deref().unwrap_or("text"))
                    .map_err(|error| {
                        std::io::Error::new(std::io::ErrorKind::InvalidInput, error)
                    })?;
                let always = AlwaysPermission;
                let non_interactive = NonInteractive;
                let driver: &dyn PermissionDriver =
                    if cli.yes { &always } else { &non_interactive };
                let result =
                    invocation::run_headless(runtime, &prompt, attachments, driver, event_receiver)
                        .await;
                for event in &result.events {
                    if let hermorah::types::Event::Error { message } = event {
                        eprintln!("hermorah: {message}");
                    }
                }
                let rendered = invocation::render_headless(&result, format);
                if !rendered.is_empty() {
                    println!("{rendered}");
                }
                if result.failed {
                    std::process::exit(1);
                }
            } else {
                let (driver, responses) = ChannelPermissionDriver::new();
                invocation::run_rpc(
                    runtime,
                    Arc::new(driver),
                    responses,
                    event_receiver,
                    cli.yes,
                )
                .await?;
            }
        }
    }
    Ok(())
}

fn invocation_workspace(
    cli: &Cli,
    primary: Option<PathBuf>,
) -> Result<Workspace, Box<dyn std::error::Error>> {
    let mut additional = Vec::new();
    for path in &cli.add_dir {
        additional.push(workspace::canonicalize_directory(path)?);
    }
    Ok(Workspace::new(primary, additional)?)
}

fn make_runtime(
    config: Config,
    workspace: Workspace,
    store: SessionStore,
    session_id: Option<&str>,
    events: tokio::sync::mpsc::UnboundedSender<hermorah::types::Event>,
) -> Result<AgentRuntime, RuntimeError> {
    if let Some(session_id) = session_id {
        AgentRuntime::resume(config, workspace.primary.clone(), store, session_id, events)
    } else {
        AgentRuntime::with_workspace(config, workspace, store, events)
    }
}

fn parse_permission_mode(value: &str) -> Result<PermissionMode, Box<dyn std::error::Error>> {
    match value.to_ascii_lowercase().as_str() {
        "manual" => Ok(PermissionMode::Manual),
        "accept_edits" | "accept-edits" => Ok(PermissionMode::AcceptEdits),
        "plan" => Ok(PermissionMode::Plan),
        "auto" => Ok(PermissionMode::Auto),
        "dont_ask" | "dont-ask" => Ok(PermissionMode::DontAsk),
        "bypass" => Ok(PermissionMode::Bypass),
        other => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("unknown permission mode {other}"),
        )
        .into()),
    }
}
