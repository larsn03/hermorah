use crate::config::Config;
use crate::runtime::{AgentRuntime, ChannelPermissionDriver};
use crate::session::{SessionStore, SessionSummary};
use crate::types::{Event, PermissionRequest, PermissionResponse};
use crossterm::{
    event::{self, Event as InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Style},
    widgets::{Block, Borders, Paragraph, Wrap},
    Terminal,
};
use std::io::{self, Stdout};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

pub async fn run(
    config: Config,
    workspace: Option<PathBuf>,
    store: SessionStore,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut stdout = io::stdout();
    crossterm::terminal::enable_raw_mode()?;
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let result = event_loop(&mut terminal, config, workspace, store).await;
    crossterm::terminal::disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    result
}

struct UiState {
    transcript: String,
    input: String,
    pending: Option<PermissionRequest>,
    picker: Option<Vec<SessionSummary>>,
    picker_index: usize,
    running: bool,
    status: String,
    cursor: usize,
    completion_prefix: Option<String>,
    assistant_active: bool,
}

impl UiState {
    fn new() -> Self {
        Self {
            transcript: String::new(),
            input: String::new(),
            pending: None,
            picker: None,
            picker_index: 0,
            running: false,
            status: "Ready. Type a message, or /help for commands.".into(),
            cursor: 0,
            completion_prefix: None,
            assistant_active: false,
        }
    }

    fn append(&mut self, text: &str) {
        self.assistant_active = false;
        self.transcript.push_str(text);
        self.trim_transcript();
    }

    fn append_delta(&mut self, text: &str) {
        if !self.assistant_active {
            self.transcript.push_str("\nAssistant: ");
            self.assistant_active = true;
        }
        self.transcript.push_str(text);
        self.trim_transcript();
    }

    fn trim_transcript(&mut self) {
        let count = self.transcript.chars().count();
        if count > 60_000 {
            self.transcript = self.transcript.chars().skip(count - 40_000).collect();
        }
    }
}

const COMMAND_COMPLETIONS: &[&str] = &[
    "/help",
    "/new",
    "/resume",
    "/workspace",
    "/permissions",
    "/model",
    "/compact",
    "/doctor",
    "/quit",
];

fn previous_word_boundary(input: &str, cursor: usize) -> usize {
    let mut cursor = cursor.min(input.len());
    while cursor > 0 {
        let character = input[..cursor].chars().next_back().unwrap();
        if !character.is_whitespace() {
            break;
        }
        cursor -= character.len_utf8();
    }
    while cursor > 0 {
        let character = input[..cursor].chars().next_back().unwrap();
        if character.is_whitespace() {
            break;
        }
        cursor -= character.len_utf8();
    }
    cursor
}

fn next_word_boundary(input: &str, cursor: usize) -> usize {
    let mut cursor = cursor.min(input.len());
    while cursor < input.len() {
        let character = input[cursor..].chars().next().unwrap();
        if character.is_whitespace() {
            break;
        }
        cursor += character.len_utf8();
    }
    while cursor < input.len() {
        let character = input[cursor..].chars().next().unwrap();
        if !character.is_whitespace() {
            break;
        }
        cursor += character.len_utf8();
    }
    cursor
}

fn completion_candidates(input: &str, config: &Config) -> Vec<String> {
    if !input.starts_with('/') {
        return Vec::new();
    }
    if let Some((command, argument)) = input.split_once(' ') {
        if command != "/model" {
            return Vec::new();
        }
        let argument = argument.trim_start();
        return config
            .available_models()
            .into_iter()
            .filter(|model| model.starts_with(argument))
            .map(|model| format!("/model {model}"))
            .collect();
    }
    COMMAND_COMPLETIONS
        .iter()
        .filter(|command| command.starts_with(input))
        .map(|command| (*command).to_string())
        .collect()
}

fn apply_completion(state: &mut UiState, config: &Config, forward: bool) {
    let prefix = state
        .completion_prefix
        .clone()
        .unwrap_or_else(|| state.input.clone());
    let candidates = completion_candidates(&prefix, config);
    if candidates.is_empty() {
        state.status = "No command or model completions for this input.".into();
        return;
    }
    let current = candidates
        .iter()
        .position(|candidate| candidate == &state.input);
    let index = match current {
        Some(index) if forward => (index + 1) % candidates.len(),
        Some(index) => (index + candidates.len() - 1) % candidates.len(),
        None if forward => 0,
        None => candidates.len() - 1,
    };
    state.input = candidates[index].clone();
    state.cursor = state.input.len();
    state.completion_prefix = Some(prefix);
    state.status = format!("Completion: {}", state.input);
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    mut config: Config,
    mut workspace: Option<PathBuf>,
    store: SessionStore,
) -> Result<(), Box<dyn std::error::Error>> {
    let (events_tx, mut events_rx) = mpsc::unbounded_channel::<Event>();
    let mut runtime = Arc::new(AgentRuntime::start(
        config.clone(),
        workspace.clone(),
        store.clone(),
        events_tx.clone(),
    )?);
    let (driver, permission_responses) = ChannelPermissionDriver::new();
    let driver = Arc::new(driver);
    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<InputEvent>();
    std::thread::spawn(move || {
        while let Ok(input) = event::read() {
            if input_tx.send(input).is_err() {
                break;
            }
        }
    });
    let mut state = UiState::new();
    state.append("✦ hermorah — local-first AI agent\n");
    state.append(&format!("Model: {}\n", config.model));
    if let Some(workspace) = &workspace {
        state.append(&format!("Workspace: {}\n", workspace.display()));
    } else {
        state.append("General chat: use /workspace PATH to enable project tools.\n");
    }
    state.append("\n");
    draw(terminal, &state, &config, runtime.workspace())?;

    loop {
        tokio::select! {
            input = input_rx.recv() => {
                let Some(input) = input else { break; };
                if let InputEvent::Key(key) = input {
                    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                        continue;
                    }
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        break;
                    }
                    if let Some(request) = state.pending.take() {
                        let response = match key.code {
                            KeyCode::Char('1') | KeyCode::Enter => PermissionResponse::Once,
                            KeyCode::Char('2') => PermissionResponse::Always,
                            KeyCode::Char('3') | KeyCode::Esc => PermissionResponse::Deny,
                            _ => {
                                state.pending = Some(request);
                                draw(terminal, &state, &config, runtime.workspace())?;
                                continue;
                            }
                        };
                        let _ = permission_responses.send(response);
                        state.status = "Permission decision sent.".into();
                        draw(terminal, &state, &config, runtime.workspace())?;
                        continue;
                    }
                    if state.picker.is_some() {
                        handle_picker_key(
                            key,
                            &mut state,
                            &mut runtime,
                            &mut config,
                            &mut workspace,
                            &store,
                            events_tx.clone(),
                        )?;
                        draw(terminal, &state, &config, runtime.workspace())?;
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL) {
                        match key.code {
                            KeyCode::Left => {
                                state.cursor = previous_word_boundary(&state.input, state.cursor);
                            }
                            KeyCode::Right => {
                                state.cursor = next_word_boundary(&state.input, state.cursor);
                            }
                            KeyCode::Char('a') => state.cursor = 0,
                            KeyCode::Char('e') => state.cursor = state.input.len(),
                            KeyCode::Char('w') => {
                                let start = previous_word_boundary(&state.input, state.cursor);
                                state.input.replace_range(start..state.cursor, "");
                                state.cursor = start;
                                state.completion_prefix = None;
                            }
                            KeyCode::Char('u') => {
                                state.input.replace_range(..state.cursor, "");
                                state.cursor = 0;
                                state.completion_prefix = None;
                            }
                            KeyCode::Char('k') => {
                                state.input.replace_range(state.cursor.., "");
                                state.completion_prefix = None;
                            }
                            _ => {}
                        }
                        draw(terminal, &state, &config, runtime.workspace())?;
                        continue;
                    }
                    match key.code {
                        KeyCode::Esc => {
                            if state.running {
                                runtime.cancel();
                                state.status = "Interrupt requested; waiting for the current turn to stop.".into();
                            }
                        }
                        KeyCode::Enter => {
                            if state.input.trim().is_empty() {
                                continue;
                            }
                            let input = state.input.clone();
                            state.input.clear();
                            state.cursor = 0;
                            state.completion_prefix = None;
                            if input.starts_with('/') {
                                if input == "/quit" {
                                    break;
                                }
                                handle_command(
                                    &input,
                                    &mut state,
                                    &mut runtime,
                                    &mut config,
                                    &mut workspace,
                                    &store,
                                    events_tx.clone(),
                                ).await?;
                            } else {
                                state.append(&format!("You: {input}\n"));
                                state.running = true;
                                state.status = "Agent turn running… Esc interrupts.".into();
                                let task_runtime = runtime.clone();
                                let task_driver = driver.clone();
                                tokio::spawn(async move {
                                    task_runtime.run(&input, task_driver.as_ref()).await;
                                });
                            }
                        }
                        KeyCode::Left => {
                            if let Some(character) = state.input[..state.cursor].chars().next_back() {
                                state.cursor -= character.len_utf8();
                            }
                        }
                        KeyCode::Right => {
                            if let Some(character) = state.input[state.cursor..].chars().next() {
                                state.cursor += character.len_utf8();
                            }
                        }
                        KeyCode::Home => state.cursor = 0,
                        KeyCode::End => state.cursor = state.input.len(),
                        KeyCode::Backspace => {
                            if let Some(character) = state.input[..state.cursor].chars().next_back() {
                                let start = state.cursor - character.len_utf8();
                                state.input.replace_range(start..state.cursor, "");
                                state.cursor = start;
                                state.completion_prefix = None;
                            }
                        }
                        KeyCode::Delete => {
                            if let Some(character) = state.input[state.cursor..].chars().next() {
                                let end = state.cursor + character.len_utf8();
                                state.input.replace_range(state.cursor..end, "");
                                state.completion_prefix = None;
                            }
                        }
                        KeyCode::Tab => apply_completion(&mut state, &config, true),
                        KeyCode::BackTab => apply_completion(&mut state, &config, false),
                        KeyCode::Char(character) => {
                            state.input.insert(state.cursor, character);
                            state.cursor += character.len_utf8();
                            state.completion_prefix = None;
                        }
                        _ => {}
                    }
                }
                draw(terminal, &state, &config, runtime.workspace())?;
            }
            event = events_rx.recv() => {
                let Some(event) = event else { break; };
                handle_event(event, &mut state);
                draw(terminal, &state, &config, runtime.workspace())?;
            }
        }
    }
    Ok(())
}

fn handle_event(event: Event, state: &mut UiState) {
    match event {
        Event::MessageDelta { text } => state.append_delta(&text),
        Event::ToolStarted { call } => {
            state.append(&format!("\n[tool] {} {}\n", call.name, call.arguments));
        }
        Event::ToolFinished { result } => {
            state.append(&format!(
                "[tool result: {}] {}\n",
                if result.success {
                    "ok"
                } else {
                    "blocked/error"
                },
                result.content
            ));
            if let Some(diff) = result.diff {
                state.append(&format!("{diff}\n"));
            }
        }
        Event::PermissionRequested { request } => {
            state.pending = Some(request.clone());
            state.status = format!(
                "Permission: {} — [1] once  [2] always  [3] deny",
                request.call.name
            );
            state.append(&format!(
                "\nPermission requested: {} ({})\n",
                request.call.name, request.reason
            ));
        }
        Event::PermissionChanged { rule } => {
            state.append(&format!("Permission rule added: {rule}\n"));
        }
        Event::TurnFinished { cancelled } => {
            state.running = false;
            state.status = if cancelled {
                "Turn interrupted."
            } else {
                "Turn finished."
            }
            .into();
            state.append("\n");
        }
        Event::Error { message } => {
            state.append(&format!("Error: {message}\n"));
            state.status = "Error; ready for another message.".into();
        }
        Event::Info { message } => state.append(&format!("{message}\n")),
    }
}

async fn handle_command(
    input: &str,
    state: &mut UiState,
    runtime: &mut Arc<AgentRuntime>,
    config: &mut Config,
    workspace: &mut Option<PathBuf>,
    store: &SessionStore,
    events_tx: mpsc::UnboundedSender<Event>,
) -> Result<(), Box<dyn std::error::Error>> {
    let (command, argument) = input
        .split_once(' ')
        .map(|(command, argument)| (command, argument.trim()))
        .unwrap_or((input, ""));
    match command {
        "/help" => {
            state.append(
                "Commands: /new /resume /workspace /permissions /model /compact /help /doctor /quit\n\
/workspace PATH selects a project workspace; /workspace general returns to general chat.\n\
Editing: arrows, Home/End, Backspace/Delete, Ctrl+←/→ words, Ctrl+A/E line, Ctrl+W/U/K delete.\n\
Completion: Tab or Shift+Tab completes commands and /model values.\n\
Permission prompt: 1 once, 2 always, 3 deny. Esc interrupts a running turn. Ctrl+C quits.\n",
            );
        }
        "/new" => {
            if state.running {
                runtime.cancel();
            }
            *runtime = Arc::new(AgentRuntime::start(
                config.clone(),
                workspace.clone(),
                store.clone(),
                events_tx,
            )?);
            state.append("Started a new session.\n");
        }
        "/workspace" => {
            if argument.is_empty() {
                state.append("Usage: /workspace PATH, or /workspace general.\n");
            } else if argument == "general" {
                if state.running {
                    runtime.cancel();
                }
                *workspace = None;
                *runtime = Arc::new(AgentRuntime::start(
                    config.clone(),
                    None,
                    store.clone(),
                    events_tx,
                )?);
                state.append("Started general chat; project tools are unavailable.\n");
            } else {
                match crate::workspace::canonicalize_directory(std::path::Path::new(argument)) {
                    Ok(path) => {
                        if state.running {
                            runtime.cancel();
                        }
                        *workspace = Some(path.clone());
                        *runtime = Arc::new(AgentRuntime::start(
                            config.clone(),
                            workspace.clone(),
                            store.clone(),
                            events_tx,
                        )?);
                        state.append(&format!("Selected workspace: {}\n", path.display()));
                    }
                    Err(error) => state.append(&format!("Workspace error: {error}\n")),
                }
            }
        }
        "/resume" => {
            let sessions = store.list()?;
            if sessions.is_empty() {
                state.append("No saved sessions.\n");
            } else {
                state.picker = Some(sessions);
                state.picker_index = 0;
                state.status = "Choose a session: ↑/↓ and Enter; Esc cancels.".into();
            }
        }
        "/permissions" => {
            let config = runtime.config().await;
            state.append(&format!(
                "Default permission: {:?}\nAllow: {}\nAsk: {}\nDeny: {}\n",
                config.permissions.default,
                config.permissions.allow.join(", "),
                config.permissions.ask.join(", "),
                config.permissions.deny.join(", ")
            ));
        }
        "/model" => {
            if argument.is_empty() {
                state.append(&format!(
                    "Available models: {}\n",
                    config.available_models().join(", ")
                ));
            } else {
                config.model = argument.into();
                config.validate()?;
                *runtime = Arc::new(AgentRuntime::start(
                    config.clone(),
                    workspace.clone(),
                    store.clone(),
                    events_tx,
                )?);
                state.append(&format!(
                    "Selected model: {argument}; started a new session.\n"
                ));
            }
        }
        "/compact" => {
            state.append("Compact keeps the current append-only session; provider context is bounded by the selected model.\n");
        }
        "/doctor" => {
            state.append(&format!(
                "Configuration: {}\nSelected model: {}\n",
                crate::state::state_dir().display(),
                config.model
            ));
        }
        _ => state.append(&format!("Unknown command: {input}. Try /help.\n")),
    }
    Ok(())
}

fn handle_picker_key(
    key: KeyEvent,
    state: &mut UiState,
    runtime: &mut Arc<AgentRuntime>,
    config: &mut Config,
    workspace: &mut Option<PathBuf>,
    store: &SessionStore,
    events_tx: mpsc::UnboundedSender<Event>,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(sessions) = state.picker.as_ref() else {
        return Ok(());
    };
    match key.code {
        KeyCode::Up => {
            state.picker_index = state.picker_index.saturating_sub(1);
        }
        KeyCode::Down => {
            state.picker_index = (state.picker_index + 1).min(sessions.len().saturating_sub(1));
        }
        KeyCode::Esc => {
            state.picker = None;
            state.status = "Session picker cancelled.".into();
        }
        KeyCode::Enter => {
            if let Some(selected) = sessions.get(state.picker_index).cloned() {
                if state.running {
                    runtime.cancel();
                }
                match AgentRuntime::resume(
                    config.clone(),
                    selected.workspace.clone(),
                    store.clone(),
                    &selected.session_id,
                    events_tx,
                ) {
                    Ok(new_runtime) => {
                        config.model = selected.model.clone();
                        *workspace = new_runtime.workspace().cloned();
                        *runtime = Arc::new(new_runtime);
                        state.picker = None;
                        state.append(&format!("Resumed session {}.\n", selected.session_id));
                    }
                    Err(error) => {
                        state.picker = None;
                        state.append(&format!("Could not resume session: {error}\n"));
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn draw(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &UiState,
    config: &Config,
    workspace: Option<&PathBuf>,
) -> io::Result<()> {
    terminal.draw(|frame| {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(3),
                Constraint::Length(4),
                Constraint::Length(2),
                Constraint::Length(2),
            ])
            .split(frame.area());
        let workspace_text = workspace
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "general chat".into());
        let header = format!("✦ hermorah  |  {}  |  {}", config.model, workspace_text);
        frame.render_widget(
            Paragraph::new(header)
                .style(Style::default().fg(Color::Cyan))
                .block(Block::default().borders(Borders::ALL).title("Hermorah")),
            chunks[0],
        );
        let body = if let Some(sessions) = &state.picker {
            let mut lines = String::from("Resume a session:\n\n");
            for (index, session) in sessions.iter().enumerate() {
                let marker = if index == state.picker_index {
                    ">"
                } else {
                    " "
                };
                lines.push_str(&format!(
                    "{marker} {}  {}  {}\n",
                    session.session_id,
                    session.created_at,
                    session
                        .workspace
                        .as_ref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "general chat".into())
                ));
            }
            lines
        } else if state.transcript.is_empty() {
            "Start a conversation. Project tools become available after selecting a workspace."
                .into()
        } else {
            state.transcript.clone()
        };
        let visible_lines = chunks[1].height.saturating_sub(2) as usize;
        let scroll = body
            .lines()
            .count()
            .saturating_sub(visible_lines)
            .min(u16::MAX as usize) as u16;
        frame.render_widget(
            Paragraph::new(body)
                .block(Block::default().borders(Borders::ALL).title("Conversation"))
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0)),
            chunks[1],
        );
        let (composer, composer_color) = if state.pending.is_some() {
            (
                "Permission: [1] once  [2] always  [3] deny".into(),
                Color::Yellow,
            )
        } else if state.picker.is_some() {
            (
                "Session picker: ↑/↓ select, Enter resume, Esc cancel".into(),
                Color::Magenta,
            )
        } else {
            (format!("> {}", state.input), Color::Green)
        };
        frame.render_widget(
            Paragraph::new(composer)
                .style(Style::default().fg(composer_color))
                .block(Block::default().borders(Borders::ALL).title("Composer")),
            chunks[2],
        );
        if state.pending.is_none() && state.picker.is_none() {
            let text_width = chunks[2].width.saturating_sub(4).max(1) as usize;
            let cursor_width = UnicodeWidthStr::width(&state.input[..state.cursor]);
            let row = cursor_width / text_width;
            let column = 2 + cursor_width % text_width;
            if row < chunks[2].height.saturating_sub(2) as usize {
                frame.set_cursor_position((
                    chunks[2].x + 1 + column as u16,
                    chunks[2].y + 1 + row as u16,
                ));
            }
        }
        let completion = if state.pending.is_some() || state.picker.is_some() {
            String::new()
        } else {
            let prefix = state.completion_prefix.as_deref().unwrap_or(&state.input);
            let candidates = completion_candidates(prefix, config);
            if candidates.is_empty() {
                "Tab completes commands · Ctrl+←/→ moves by word".into()
            } else {
                format!("Tab / Shift+Tab: {}", candidates.join("  "))
            }
        };
        frame.render_widget(
            Paragraph::new(completion).style(Style::default().fg(Color::DarkGray)),
            chunks[3],
        );
        let footer = format!(
            "{}\nEnter send · Tab complete · Ctrl+←/→ word · Ctrl+C quit",
            state.status
        );
        frame.render_widget(
            Paragraph::new(footer).style(Style::default().fg(Color::DarkGray)),
            chunks[4],
        );
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_boundaries_handle_spaces_and_unicode() {
        assert_eq!(next_word_boundary("one two three", 0), 4);
        assert_eq!(next_word_boundary("one two three", 3), 4);
        assert_eq!(next_word_boundary("one two three", 4), 8);
        assert_eq!(previous_word_boundary("one two three", 13), 8);
        assert_eq!(next_word_boundary("α β", 0), 3);
        assert_eq!(next_word_boundary("α β", 2), 3);
        assert_eq!(previous_word_boundary("α β", 5), 3);
    }

    #[test]
    fn tab_cycles_command_completions() {
        let config = Config::default();
        let mut state = UiState::new();
        state.input = "/".into();
        apply_completion(&mut state, &config, true);
        assert_eq!(state.input, "/help");
        apply_completion(&mut state, &config, true);
        assert_eq!(state.input, "/new");
        apply_completion(&mut state, &config, false);
        assert_eq!(state.input, "/help");
    }

    #[test]
    fn tab_completes_model_names() {
        let config = Config::default();
        let mut state = UiState::new();
        state.input = "/model ".into();
        apply_completion(&mut state, &config, true);
        assert_eq!(state.input, "/model echo/demo");
    }
}
