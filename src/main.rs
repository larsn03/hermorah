use clap::Parser;
use hermorah::cli::{Cli, LaunchKind};
use hermorah::config::Config;
use hermorah::session::SessionStore;
use hermorah::{desktop, diagnostics, state, tui, workspace};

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
    let requested_workspace = if kind == LaunchKind::Terminal {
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
    }
    Ok(())
}
