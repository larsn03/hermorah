use crate::attachments;
use crate::config::{Config, UiTheme};
use crate::management;
use crate::markdown::{parse as parse_markdown, MarkdownLine, MarkdownLineKind, MarkdownStyle};
use crate::presentation::{Transcript, TranscriptEntry};
use crate::runtime::{AgentRuntime, ChannelPermissionDriver};
use crate::session::{SessionStore, SessionSummary};
use crate::types::{Attachment, AttachmentKind, Event, PermissionRequest, PermissionResponse};
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event as InputEvent, KeyCode, KeyEvent,
        KeyEventKind, KeyModifiers, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Paragraph, Wrap},
    Terminal,
};
use std::io::{self, Stdout};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

const LOADING_FRAMES: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
const STATUS_MESSAGE_DURATION: Duration = Duration::from_secs(3);

pub async fn run(
    config: Config,
    workspace: Option<PathBuf>,
    store: SessionStore,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut stdout = io::stdout();
    crossterm::terminal::enable_raw_mode()?;
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;
    let result = event_loop(&mut terminal, config, workspace, store).await;
    crossterm::terminal::disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    )?;
    result
}

struct UiState {
    transcript: Transcript,
    input: String,
    pending: Option<PermissionRequest>,
    picker: Option<Vec<SessionSummary>>,
    picker_index: usize,
    running: bool,
    status: String,
    status_reset_at: Option<Instant>,
    cursor: usize,
    selection_anchor: Option<usize>,
    completion_prefix: Option<String>,
    collapse_all_tools: bool,
    collapse_all_thinking: bool,
    scroll_offset: usize,
    scroll_max: usize,
    scroll_page: usize,
    follow_output: bool,
    spinner_frame: usize,
    attachments: Vec<Attachment>,
    undo: Vec<String>,
    history: Vec<String>,
    history_index: Option<usize>,
    search: Option<String>,
    queued: Vec<(String, Vec<Attachment>)>,
}

impl UiState {
    fn new() -> Self {
        Self {
            transcript: Transcript::new(),
            input: String::new(),
            pending: None,
            picker: None,
            picker_index: 0,
            running: false,
            status: "Ready. Type a message, or /help for commands.".into(),
            status_reset_at: None,
            cursor: 0,
            selection_anchor: None,
            completion_prefix: None,
            collapse_all_tools: false,
            collapse_all_thinking: false,
            scroll_offset: 0,
            scroll_max: 0,
            scroll_page: 1,
            follow_output: true,
            spinner_frame: 0,
            attachments: Vec::new(),
            undo: Vec::new(),
            history: Vec::new(),
            history_index: None,
            search: None,
            queued: Vec::new(),
        }
    }

    fn append(&mut self, text: &str) {
        self.transcript.notice(text);
    }

    fn set_persistent_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
        self.status_reset_at = None;
    }

    fn set_transient_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
        self.status_reset_at = Some(Instant::now() + STATUS_MESSAGE_DURATION);
    }

    fn expire_status(&mut self) -> bool {
        let Some(reset_at) = self.status_reset_at else {
            return false;
        };
        if reset_at > Instant::now() {
            return false;
        }
        self.status = if self.running {
            "Waiting for model".into()
        } else if self.pending.is_some() {
            "Permission required".into()
        } else if self.picker.is_some() {
            "Choose a session: ↑/↓ and Enter; Esc cancels.".into()
        } else {
            "Ready. Type a message, or /help for commands.".into()
        };
        self.status_reset_at = None;
        true
    }

    fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.selection_anchor?.min(self.input.len());
        let cursor = self.cursor.min(self.input.len());
        if anchor == cursor {
            return None;
        }
        Some((anchor.min(cursor), anchor.max(cursor)))
    }

    fn move_cursor(&mut self, cursor: usize, select: bool) {
        if select {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor);
            }
        } else {
            self.selection_anchor = None;
        }
        self.cursor = cursor.min(self.input.len());
        self.completion_prefix = None;
    }

    fn remember(&mut self) {
        self.undo.push(self.input.clone());
        if self.undo.len() > 50 {
            self.undo.remove(0);
        }
    }

    fn restore_undo(&mut self) {
        if let Some(input) = self.undo.pop() {
            self.input = input;
            self.cursor = self.input.len();
            self.selection_anchor = None;
            self.completion_prefix = None;
            self.set_transient_status("Restored composer text.");
        }
    }

    fn history_previous(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let index = self
            .history_index
            .map(|index| index.saturating_sub(1))
            .unwrap_or(self.history.len() - 1);
        self.history_index = Some(index);
        self.input = self.history[index].clone();
        self.cursor = self.input.len();
        self.selection_anchor = None;
        self.completion_prefix = None;
    }

    fn history_next(&mut self) {
        let Some(index) = self.history_index else {
            return;
        };
        if index + 1 >= self.history.len() {
            self.history_index = None;
            self.input.clear();
        } else {
            self.history_index = Some(index + 1);
            self.input = self.history[index + 1].clone();
        }
        self.cursor = self.input.len();
        self.selection_anchor = None;
        self.completion_prefix = None;
    }

    fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection_range() else {
            return false;
        };
        self.remember();
        self.input.replace_range(start..end, "");
        self.cursor = start;
        self.selection_anchor = None;
        self.completion_prefix = None;
        true
    }

    fn replace_selection(&mut self, text: &str) {
        let (start, end) = self.selection_range().unwrap_or((self.cursor, self.cursor));
        self.remember();
        self.input.replace_range(start..end, text);
        self.cursor = start + text.len();
        self.selection_anchor = None;
        self.completion_prefix = None;
    }

    fn delete_last_attachment(&mut self) -> bool {
        let Some(attachment) = self.attachments.pop() else {
            return false;
        };
        self.set_transient_status(format!("Removed attachment {}.", attachment.name));
        true
    }

    fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if let Some(character) = self.input[..self.cursor].chars().next_back() {
            let start = self.cursor - character.len_utf8();
            self.remember();
            self.input.replace_range(start..self.cursor, "");
            self.cursor = start;
            self.selection_anchor = None;
            self.completion_prefix = None;
            return;
        }
        self.delete_last_attachment();
    }

    fn delete(&mut self) {
        if self.delete_selection() {
            return;
        }
        if let Some(character) = self.input[self.cursor..].chars().next() {
            let end = self.cursor + character.len_utf8();
            self.remember();
            self.input.replace_range(self.cursor..end, "");
            self.selection_anchor = None;
            self.completion_prefix = None;
            return;
        }
        if self.cursor == self.input.len() {
            self.delete_last_attachment();
        }
    }

    fn toggle_tool_blocks(&mut self) {
        self.collapse_all_tools = !self.collapse_all_tools;
        self.set_transient_status(if self.collapse_all_tools {
            "Tool calls collapsed, including new calls."
        } else {
            "Tool calls expanded."
        });
    }

    fn toggle_thinking_blocks(&mut self) {
        self.collapse_all_thinking = !self.collapse_all_thinking;
        self.set_transient_status(if self.collapse_all_thinking {
            "Thinking blocks collapsed, including new blocks."
        } else {
            "Thinking blocks expanded."
        });
    }

    fn scroll_up(&mut self, amount: usize) {
        if self.follow_output {
            self.scroll_offset = self.scroll_max;
        }
        self.follow_output = false;
        self.scroll_offset = self.scroll_offset.saturating_sub(amount);
    }

    fn scroll_down(&mut self, amount: usize) {
        if self.follow_output {
            self.scroll_offset = self.scroll_max;
        }
        self.scroll_offset = self
            .scroll_offset
            .saturating_add(amount)
            .min(self.scroll_max);
        self.follow_output = self.scroll_offset == self.scroll_max;
    }

    fn scroll_to_top(&mut self) {
        self.scroll_offset = 0;
        self.follow_output = false;
    }

    fn scroll_to_bottom(&mut self) {
        self.scroll_offset = self.scroll_max;
        self.follow_output = true;
    }
}

fn handle_scroll_key(key: KeyEvent, state: &mut UiState) -> bool {
    if !key.modifiers.is_empty() {
        return false;
    }
    match key.code {
        KeyCode::Up => state.scroll_up(1),
        KeyCode::Down => state.scroll_down(1),
        KeyCode::PageUp => state.scroll_up(state.scroll_page),
        KeyCode::PageDown => state.scroll_down(state.scroll_page),
        _ => return false,
    }
    true
}

const COMMAND_COMPLETIONS: &[&str] = &[
    "/help",
    "/new",
    "/resume",
    "/workspace",
    "/add-dir",
    "/permissions",
    "/permission",
    "/model",
    "/compact",
    "/task",
    "/tasks",
    "/attach",
    "/stop",
    "/tree",
    "/fork",
    "/clone",
    "/name",
    "/export",
    "/import",
    "/delete",
    "/worktree",
    "/checkpoints",
    "/restore",
    "/checkpoint-cleanup",
    "/reload",
    "/edit",
    "/hotkeys",
    "/doctor",
    "/skills",
    "/mcp",
    "/quit",
];

fn configured_action(key: KeyEvent, config: &Config) -> Option<&'static str> {
    let name = key_name(key)?;
    const ACTIONS: &[&str] = &[
        "quit",
        "paste",
        "undo",
        "history_previous",
        "history_next",
        "search",
        "editor",
        "toggle_tools",
        "toggle_thinking",
    ];
    ACTIONS.iter().copied().find(|action| {
        config
            .ui
            .keybindings
            .get(*action)
            .is_some_and(|binding| binding == &name)
    })
}

fn key_name(key: KeyEvent) -> Option<String> {
    let mut parts = Vec::new();
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        parts.push("ctrl");
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        parts.push("alt");
    }
    if key.modifiers.contains(KeyModifiers::SHIFT) {
        parts.push("shift");
    }
    let key = match key.code {
        KeyCode::Char(character) => character.to_string(),
        KeyCode::Enter => "enter".into(),
        KeyCode::Esc => "escape".into(),
        KeyCode::Backspace => "backspace".into(),
        KeyCode::Delete => "delete".into(),
        KeyCode::Left => "left".into(),
        KeyCode::Right => "right".into(),
        KeyCode::Up => "up".into(),
        KeyCode::Down => "down".into(),
        KeyCode::Home => "home".into(),
        KeyCode::End => "end".into(),
        KeyCode::PageUp => "pageup".into(),
        KeyCode::PageDown => "pagedown".into(),
        KeyCode::F(number) => format!("f{number}"),
        _ => return None,
    };
    parts.push(&key);
    Some(parts.join("-"))
}

fn paste_clipboard(state: &mut UiState, workspace: &Option<PathBuf>) {
    match attachments::load_clipboard(workspace.as_deref()) {
        Ok(attachment) => {
            state.set_transient_status(format!(
                "Attached {}; paste again for another.",
                attachment.name
            ));
            state.attachments.push(attachment);
        }
        Err(error) => state.set_transient_status(format!("Attachment error: {error}")),
    }
}

fn edit_composer(state: &mut UiState) -> Result<(), Box<dyn std::error::Error>> {
    let mut temporary = tempfile::NamedTempFile::new()?;
    use std::io::Write;
    temporary.write_all(state.input.as_bytes())?;
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
    let status = std::process::Command::new(editor)
        .arg(temporary.path())
        .status()?;
    if !status.success() {
        state.append(&format!("Editor exited with {status}.\n"));
        return Ok(());
    }
    state.input = std::fs::read_to_string(temporary.path())?;
    state.cursor = state.input.len();
    state.selection_anchor = None;
    state.completion_prefix = None;
    state.append("Composer text loaded from the external editor.\n");
    Ok(())
}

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
        state.set_transient_status("No command or model completions for this input.");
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
    state.selection_anchor = None;
    state.completion_prefix = Some(prefix);
    state.set_transient_status(format!("Completion: {}", state.input));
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
    let mut ui_tick = tokio::time::interval(Duration::from_millis(120));
    ui_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    state.append("✦ hermorah — local-first AI agent\n");
    state.append(&format!("Model: {}\n", config.model));
    if let Some(workspace) = &workspace {
        state.append(&format!("Workspace: {}\n", workspace.display()));
    } else {
        state.append("General chat: use /workspace PATH to enable project tools.\n");
    }
    draw(terminal, &mut state, &config, runtime.workspace())?;

    loop {
        tokio::select! {
            input = input_rx.recv() => {
                let Some(input) = input else { break; };
                if let InputEvent::Mouse(mouse) = &input {
                    match mouse.kind {
                        MouseEventKind::ScrollUp => state.scroll_up(3),
                        MouseEventKind::ScrollDown => state.scroll_down(3),
                        _ => {}
                    }
                    draw(terminal, &mut state, &config, runtime.workspace())?;
                    continue;
                }
                if let InputEvent::Key(key) = input {
                    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                        continue;
                    }
                    if let Some(action) = configured_action(key, &config) {
                        match action {
                            "quit" => break,
                            "paste" => paste_clipboard(&mut state, &workspace),
                            "undo" => state.restore_undo(),
                            "history_previous" => state.history_previous(),
                            "history_next" => state.history_next(),
                            "search" => {
                                state.search = Some(String::new());
                                state.set_persistent_status("Transcript search: type a query, Enter to search, Esc to cancel.");
                            }
                            "editor" => {
                                if let Err(error) = edit_composer(&mut state) {
                                    state.append(&format!("Editor error: {error}\n"));
                                }
                            }
                            "toggle_tools" => state.toggle_tool_blocks(),
                            "toggle_thinking" => state.toggle_thinking_blocks(),
                            _ => {}
                        }
                        draw(terminal, &mut state, &config, runtime.workspace())?;
                        continue;
                    }
                    if key.code == KeyCode::Char('q')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        break;
                    }
                    if key.code == KeyCode::Char('v')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                        && state.pending.is_none()
                        && state.picker.is_none()
                    {
                        match attachments::load_clipboard(workspace.as_deref()) {
                            Ok(attachment) => {
                                state.set_transient_status(format!(
                                    "Attached {}; Ctrl+V adds another.",
                                    attachment.name
                                ));
                                state.attachments.push(attachment);
                            }
                            Err(error) => {
                                state.set_transient_status(format!("Attachment error: {error}"))
                            }
                        }
                        draw(terminal, &mut state, &config, runtime.workspace())?;
                        continue;
                    }
                    if state.search.is_some() {
                        handle_search_key(key, &mut state);
                        draw(terminal, &mut state, &config, runtime.workspace())?;
                        continue;
                    }
                    if state.pending.is_some() && handle_scroll_key(key, &mut state) {
                        draw(terminal, &mut state, &config, runtime.workspace())?;
                        continue;
                    }
                    if let Some(request) = state.pending.take() {
                        let response = match key.code {
                            KeyCode::Char('1') | KeyCode::Enter => PermissionResponse::Once,
                            KeyCode::Char('2') => PermissionResponse::Always,
                            KeyCode::Char('3') | KeyCode::Esc => PermissionResponse::Deny,
                            _ => {
                                state.pending = Some(request);
                                draw(terminal, &mut state, &config, runtime.workspace())?;
                                continue;
                            }
                        };
                        let _ = permission_responses.send(response);
                        state.set_transient_status("Permission decision sent.");
                        draw(terminal, &mut state, &config, runtime.workspace())?;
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
                        draw(terminal, &mut state, &config, runtime.workspace())?;
                        continue;
                    }
                    if handle_scroll_key(key, &mut state) {
                        draw(terminal, &mut state, &config, runtime.workspace())?;
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL) {
                        let select = key.modifiers.contains(KeyModifiers::SHIFT);
                        match key.code {
                            KeyCode::Left => {
                                let cursor = previous_word_boundary(&state.input, state.cursor);
                                state.move_cursor(cursor, select);
                            }
                            KeyCode::Right => {
                                let cursor = next_word_boundary(&state.input, state.cursor);
                                state.move_cursor(cursor, select);
                            }
                            KeyCode::Char('a') => state.move_cursor(0, select),
                            KeyCode::Char('e') => {
                                let cursor = state.input.len();
                                state.move_cursor(cursor, select);
                            }
                            KeyCode::Char('r') => {
                                state.search = Some(String::new());
                                state.set_persistent_status("Transcript search: type a query, Enter to search, Esc to cancel.");
                            }
                            KeyCode::Char('p') => state.history_previous(),
                            KeyCode::Char('n') => state.history_next(),
                            KeyCode::Char('z') => state.restore_undo(),
                            KeyCode::Char('w') => {
                                state.remember();
                                let start = previous_word_boundary(&state.input, state.cursor);
                                state.input.replace_range(start..state.cursor, "");
                                state.cursor = start;
                                state.selection_anchor = None;
                                state.completion_prefix = None;
                            }
                            KeyCode::Char('u') => {
                                state.remember();
                                state.input.replace_range(..state.cursor, "");
                                state.cursor = 0;
                                state.selection_anchor = None;
                                state.completion_prefix = None;
                            }
                            KeyCode::Char('k') => {
                                state.remember();
                                state.input.replace_range(state.cursor.., "");
                                state.selection_anchor = None;
                                state.completion_prefix = None;
                            }
                            KeyCode::Char('o') => state.toggle_tool_blocks(),
                            KeyCode::Char('t') => state.toggle_thinking_blocks(),
                            KeyCode::Home => state.scroll_to_top(),
                            KeyCode::End => state.scroll_to_bottom(),
                            _ => {}
                        }
                        draw(terminal, &mut state, &config, runtime.workspace())?;
                        continue;
                    }
                    match key.code {
                        KeyCode::Esc => {
                            if state.running {
                                runtime.cancel();
                                state.set_persistent_status(
                                    "Interrupt requested; waiting for the current turn to stop.",
                                );
                            }
                        }
                        KeyCode::Enter => {
                            if state.input.trim().is_empty() && state.attachments.is_empty() {
                                continue;
                            }
                            let input = state.input.clone();
                            if !input.trim().is_empty() {
                                state.history.push(input.clone());
                                if state.history.len() > 100 {
                                    state.history.remove(0);
                                }
                                state.history_index = None;
                            }
                            let attachments = std::mem::take(&mut state.attachments);
                            state.input.clear();
                            state.cursor = 0;
                            state.selection_anchor = None;
                            state.completion_prefix = None;
                            if input.starts_with('/') && attachments.is_empty() {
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
                            } else if state.running {
                                state.queued.push((input, attachments));
                                state.transcript.notice("Queued message; it will start after the current turn.");
                                state.set_transient_status("Message queued.");
                            } else {
                                start_prompt(&mut state, &runtime, &driver, input, attachments);
                            }
                        }
                        KeyCode::Left => {
                            let cursor = state
                                .input[..state.cursor]
                                .chars()
                                .next_back()
                                .map(|character| state.cursor - character.len_utf8())
                                .unwrap_or(state.cursor);
                            state.move_cursor(cursor, key.modifiers.contains(KeyModifiers::SHIFT));
                        }
                        KeyCode::Right => {
                            let cursor = state.input[state.cursor..]
                                .chars()
                                .next()
                                .map(|character| state.cursor + character.len_utf8())
                                .unwrap_or(state.cursor);
                            state.move_cursor(cursor, key.modifiers.contains(KeyModifiers::SHIFT));
                        }
                        KeyCode::Home => {
                            state.move_cursor(0, key.modifiers.contains(KeyModifiers::SHIFT));
                        }
                        KeyCode::End => {
                            let cursor = state.input.len();
                            state.move_cursor(cursor, key.modifiers.contains(KeyModifiers::SHIFT));
                        }
                        KeyCode::Backspace => state.backspace(),
                        KeyCode::Delete => state.delete(),
                        KeyCode::Tab => apply_completion(&mut state, &config, true),
                        KeyCode::BackTab => apply_completion(&mut state, &config, false),
                        KeyCode::Char(character) => {
                            state.replace_selection(&character.to_string());
                        }
                        _ => {}
                    }
                }
                draw(terminal, &mut state, &config, runtime.workspace())?;
            }
            event = events_rx.recv() => {
                let Some(event) = event else { break; };
                handle_event(event, &mut state);
                if !state.running {
                    if let Some((input, attachments)) = state.queued.pop() {
                        start_prompt(&mut state, &runtime, &driver, input, attachments);
                    }
                }
                draw(terminal, &mut state, &config, runtime.workspace())?;
            }
            _ = ui_tick.tick() => {
                let status_changed = state.expire_status();
                if state.running {
                    state.spinner_frame = (state.spinner_frame + 1) % LOADING_FRAMES.len();
                }
                if state.running || status_changed {
                    draw(terminal, &mut state, &config, runtime.workspace())?;
                }
            }
        }
    }
    Ok(())
}

fn start_prompt(
    state: &mut UiState,
    runtime: &Arc<AgentRuntime>,
    driver: &Arc<ChannelPermissionDriver>,
    input: String,
    attachments: Vec<Attachment>,
) {
    state.transcript.user(input.clone());
    for attachment in &attachments {
        state.transcript.notice(format!(
            "Attached: {} ({})",
            attachment.name, attachment.media_type
        ));
    }
    state.running = true;
    state.spinner_frame = 0;
    state.set_persistent_status("Waiting for model");
    let task_runtime = runtime.clone();
    let task_driver = driver.clone();
    tokio::spawn(async move {
        task_runtime
            .run_with_attachments(&input, attachments, task_driver.as_ref())
            .await;
    });
}

fn handle_search_key(key: KeyEvent, state: &mut UiState) {
    match key.code {
        KeyCode::Esc => {
            state.search = None;
            state.set_persistent_status("Search cancelled.");
        }
        KeyCode::Enter => {
            let query = state.search.take().unwrap_or_default();
            if query.trim().is_empty() {
                state.set_transient_status("Search cancelled.");
                return;
            }
            let matches = state.transcript.search(&query);
            if matches.is_empty() {
                state.append(&format!("No transcript matches for {query:?}.\n"));
            } else {
                state.append(&format!(
                    "Transcript matches for {query:?}:\n{}\n",
                    matches.join("\n---\n")
                ));
            }
            state.set_transient_status(format!("Found {} transcript match(es).", matches.len()));
        }
        KeyCode::Backspace => {
            if let Some(query) = &mut state.search {
                query.pop();
            }
        }
        KeyCode::Char(character) if key.modifiers.is_empty() => {
            if let Some(query) = &mut state.search {
                query.push(character);
            }
        }
        _ => {}
    }
}

fn handle_event(event: Event, state: &mut UiState) {
    match event {
        Event::MessageDelta { text } => state.transcript.assistant_delta(&text),
        Event::ThinkingDelta { text } => state.transcript.thinking_delta(&text),
        Event::ToolStarted { call } => state.transcript.tool_started(&call),
        Event::ToolFinished { result } => state.transcript.tool_finished(&result),
        Event::PermissionRequested { request } => {
            state.pending = Some(request.clone());
            state.set_persistent_status(format!(
                "Permission: {} — [1] once  [2] always  [3] deny",
                request.call.name
            ));
            state.transcript.permission(request);
        }
        Event::PermissionChanged { rule } => {
            state
                .transcript
                .notice(format!("Permission rule added: {rule}"));
        }
        Event::BackgroundStarted { task_id, command } => {
            state
                .transcript
                .notice(format!("Started background task {task_id}: {command}\n"));
        }
        Event::BackgroundOutput { task_id, text } => {
            state.transcript.notice(format!("[{task_id}] {text}\n"));
        }
        Event::BackgroundFinished {
            task_id,
            success,
            exit_code,
        } => {
            state.transcript.notice(format!(
                "Background task {task_id} finished (success={success}, exit={}).\n",
                exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "unknown".into())
            ));
        }
        Event::TurnFinished { cancelled } => {
            state.running = false;
            state.set_transient_status(if cancelled {
                "Turn interrupted."
            } else {
                "Turn finished."
            });
            state.transcript.finish();
        }
        Event::Error { message } => {
            state.transcript.error(message);
            state.set_transient_status("Error; ready for another message.");
        }
        Event::Info { message } => state.transcript.notice(message),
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
                "Commands: /new /resume /workspace /add-dir /permissions /permission /model /compact /task /tasks /attach /stop /tree /fork /clone /name /export /import /delete /worktree /checkpoints /restore /checkpoint-cleanup /help /doctor /quit\n\
/workspace PATH selects a project workspace; /workspace general returns to general chat.\n\
Editing: arrows, Home/End, Backspace/Delete, Ctrl+←/→ words, Ctrl+A/E line, Ctrl+W/U/K delete.\n\
History/undo/search: Ctrl+P/N, Ctrl+Z, Ctrl+R. External editor: /edit. Reload: /reload.\n\
Selection: Shift+←/→ selects characters; Ctrl+Shift+←/→ selects words. Typing replaces a selection.\n\
Scrolling: ↑/↓, PageUp/PageDown, mouse wheel, Ctrl+Home/End. New output follows unless scrolled.\n\
Blocks: Ctrl+O toggles all tool calls; Ctrl+T toggles all thinking blocks, including new blocks.\n\
Completion: Tab or Shift+Tab completes commands and /model values.\n\
Attachments: Ctrl+V pastes clipboard text, images, or file paths; Backspace/Delete removes a marker.\n\
Extensions: /skills lists Agent Skills; /mcp lists MCP servers and tools.\n\
Permission prompt: 1 once, 2 always, 3 deny. Esc interrupts a running turn. Ctrl+Q or /quit exits.\n",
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
                state.set_persistent_status("Choose a session: ↑/↓ and Enter; Esc cancels.");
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
        "/add-dir" => {
            if argument.is_empty() {
                state.append("Usage: /add-dir PATH\n");
            } else {
                match runtime.add_workspace(std::path::Path::new(argument)) {
                    Ok(()) => state.append(&format!("Added workspace: {argument}\n")),
                    Err(error) => state.append(&format!("Workspace error: {error}\n")),
                }
            }
        }
        "/permission" => {
            let mode = match argument {
                "manual" => crate::config::PermissionMode::Manual,
                "accept_edits" | "accept-edits" => crate::config::PermissionMode::AcceptEdits,
                "plan" => crate::config::PermissionMode::Plan,
                "auto" => crate::config::PermissionMode::Auto,
                "dont_ask" | "dont-ask" => crate::config::PermissionMode::DontAsk,
                "bypass" => crate::config::PermissionMode::Bypass,
                _ => {
                    state.append(
                        "Usage: /permission manual|accept_edits|plan|auto|dont_ask|bypass\n",
                    );
                    return Ok(());
                }
            };
            let mut next = runtime.config().await;
            next.permissions.mode = mode;
            next.validate()?;
            next.save_user()?;
            runtime.set_config(next).await;
            state.append(&format!("Permission mode: {argument}\n"));
        }
        "/tree" => {
            let sessions = store.list()?;
            state.append(
                &sessions
                    .iter()
                    .map(|session| {
                        format!(
                            "{} parent={} branch={} status={}\n",
                            session.session_id,
                            session.parent_id.as_deref().unwrap_or("-"),
                            session.branch.as_deref().unwrap_or("-"),
                            session.status.as_deref().unwrap_or("active")
                        )
                    })
                    .collect::<String>(),
            );
        }
        "/fork" => {
            let mut parts = argument.split_whitespace();
            let id = parts.next().ok_or("usage: /fork SESSION_ID [BRANCH]")?;
            let branch = parts.next();
            let data = store.fork(id, None, branch)?;
            *runtime = Arc::new(AgentRuntime::resume(
                config.clone(),
                workspace.clone(),
                store.clone(),
                &data.session_id,
                events_tx.clone(),
            )?);
            state.append(&format!("Forked session {} as {}.\n", id, data.session_id));
        }
        "/clone" => {
            let id = argument;
            if id.is_empty() {
                state.append("Usage: /clone SESSION_ID\n");
            } else {
                let data = store.clone_session(id)?;
                *runtime = Arc::new(AgentRuntime::resume(
                    config.clone(),
                    workspace.clone(),
                    store.clone(),
                    &data.session_id,
                    events_tx.clone(),
                )?);
                state.append(&format!("Cloned session {id} as {}.\n", data.session_id));
            }
        }
        "/name" => {
            if argument.is_empty() {
                state.append("Usage: /name NAME\n");
            } else {
                let id = runtime.session_id().to_string();
                let data = store.rename(&id, argument)?;
                state.append(&format!(
                    "Renamed session {} to {}.\n",
                    data.session_id, argument
                ));
            }
        }
        "/export" => {
            let mut parts = argument.split_whitespace();
            let id = parts
                .next()
                .ok_or("usage: /export SESSION_ID [jsonl|html] [FILE]")?;
            let format = parts.next().unwrap_or("jsonl");
            let path = parts.next();
            let text = match format {
                "jsonl" => store.export_jsonl(id)?,
                "html" => store.export_html(id)?,
                _ => return Err(format!("unknown export format {format}").into()),
            };
            if let Some(path) = path {
                std::fs::write(path, text)?;
                state.append(&format!("Exported session {id} to {path}.\n"));
            } else {
                state.append(&text);
            }
        }
        "/import" => {
            let mut parts = argument.split_whitespace();
            let path = parts.next().ok_or("usage: /import FILE [SESSION_ID]")?;
            let id = parts
                .next()
                .map(str::to_string)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let data = store.import_jsonl(&id, &std::fs::read_to_string(path)?)?;
            *runtime = Arc::new(AgentRuntime::resume(
                config.clone(),
                workspace.clone(),
                store.clone(),
                &data.session_id,
                events_tx.clone(),
            )?);
            state.append(&format!("Imported session {}.\n", data.session_id));
        }
        "/delete" => {
            if argument.is_empty() {
                state.append("Usage: /delete SESSION_ID\n");
            } else {
                store.delete(argument)?;
                state.append(&format!("Deleted session {argument}.\n"));
            }
        }
        "/worktree" => {
            let mut parts = argument.split_whitespace();
            let action = parts.next().unwrap_or_default().to_string();
            let path = parts.next().map(str::to_string);
            let branch = parts.next().map(str::to_string);
            if action.is_empty() || (action == "add" && path.is_none()) {
                state.append("Usage: /worktree list|add PATH [BRANCH]|remove PATH\n");
            } else {
                let mut args = vec![action.clone()];
                if let Some(path) = &path {
                    args.push(path.clone());
                }
                if let Some(branch) = &branch {
                    args.push(branch.clone());
                }
                let mut added = false;
                match management::run("worktree", &args, config, store, workspace.as_deref()).await
                {
                    Ok(output) => {
                        added = action == "add";
                        state.append(&format!("{output}\n"));
                    }
                    Err(error) => state.append(&format!("Worktree error: {error}\n")),
                }
                if added {
                    if let Some(path) = path {
                        let path = match crate::workspace::resolve_worktree_path(
                            workspace.as_deref(),
                            &path,
                        ) {
                            Ok(path) => path,
                            Err(error) => {
                                state.append(&format!("Worktree error: {error}\n"));
                                return Ok(());
                            }
                        };
                        match crate::workspace::canonicalize_directory(&path) {
                            Ok(path) => {
                                let new_workspace = Some(path.clone());
                                match AgentRuntime::start(
                                    config.clone(),
                                    new_workspace.clone(),
                                    store.clone(),
                                    events_tx.clone(),
                                ) {
                                    Ok(new_runtime) => {
                                        *workspace = new_workspace;
                                        *runtime = Arc::new(new_runtime);
                                        state.transcript = Transcript::new();
                                        state.running = false;
                                        state.queued.clear();
                                        state.attachments.clear();
                                        state.collapse_all_tools = false;
                                        state.collapse_all_thinking = false;
                                        state.set_transient_status("Worktree selected");
                                    }
                                    Err(error) => {
                                        state.append(&format!("Runtime error: {error}\n"))
                                    }
                                }
                            }
                            Err(error) => state.append(&format!("Worktree error: {error}\n")),
                        }
                    }
                }
            }
        }
        "/checkpoints" => match runtime.checkpoints().list(Some(runtime.session_id())) {
            Ok(checkpoints) => {
                if checkpoints.is_empty() {
                    state.append("No file-edit checkpoints for this session.\n");
                } else {
                    state.append(
                        &checkpoints
                            .iter()
                            .map(|checkpoint| {
                                format!("{}  {}\n", checkpoint.id, checkpoint.path.display())
                            })
                            .collect::<String>(),
                    );
                }
            }
            Err(error) => state.append(&format!("Checkpoint error: {error}\n")),
        },
        "/restore" => {
            if argument.is_empty() {
                state.append("Usage: /restore CHECKPOINT_ID\n");
            } else {
                match runtime.restore_checkpoint(argument) {
                    Ok(path) => state.append(&format!("Restored file edit: {}\n", path.display())),
                    Err(error) => state.append(&format!("Checkpoint error: {error}\n")),
                }
            }
        }
        "/checkpoint-cleanup" => {
            let mut parts = argument.split_whitespace();
            let days = parts
                .next()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(30);
            let max_files = parts
                .next()
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(100);
            match runtime.checkpoints().cleanup(days, max_files) {
                Ok(removed) => state.append(&format!("Removed {removed} old checkpoints.\n")),
                Err(error) => state.append(&format!("Checkpoint error: {error}\n")),
            }
        }
        "/reload" => {
            let next = Config::load(None, workspace.as_deref())?;
            let session_id = runtime.session_id().to_string();
            *runtime = Arc::new(AgentRuntime::resume(
                next.clone(),
                workspace.clone(),
                store.clone(),
                &session_id,
                events_tx.clone(),
            )?);
            *config = next;
            state.append("Reloaded configuration, skills, hooks, and MCP servers.\n");
        }
        "/edit" => edit_composer(state)?,
        "/hotkeys" => {
            state.append(
                "Keys: Ctrl+Q quit; Ctrl+V paste; Ctrl+Z undo; Ctrl+P/N history;\n\
Ctrl+R transcript search; Ctrl+O tools; Ctrl+T thinking; Ctrl+←/→ words;\n\
Shift+←/→ characters; Ctrl+Shift+←/→ words; Ctrl+A/E line; Ctrl+W/U/K delete;\n\
Ctrl+Home/End, arrows, PageUp/PageDown, and mouse wheel scroll.\n",
            );
        }
        "/compact" => match runtime.compact().await {
            Ok(summary) => state.append(&format!("Compacted conversation.\nSummary: {summary}\n")),
            Err(error) => state.append(&format!("Compaction error: {error}\n")),
        },
        "/task" => {
            if argument.is_empty() {
                state.append("Usage: /task COMMAND\n");
            } else if let Some(workspace) = workspace {
                match runtime.background().spawn(argument, workspace).await {
                    Ok(task_id) => state.append(&format!("Started background task {task_id}.\n")),
                    Err(error) => state.append(&format!("Background error: {error}\n")),
                }
            } else {
                state.append("Select a workspace before starting a background task.\n");
            }
        }
        "/tasks" => {
            let tasks = runtime.background().list().await;
            if tasks.is_empty() {
                state.append("No background tasks.\n");
            } else {
                state.append(
                    &tasks
                        .iter()
                        .map(|task| format!("{}  {:?}  {}\n", task.id, task.status, task.command))
                        .collect::<String>(),
                );
            }
        }
        "/attach" => {
            if argument.is_empty() {
                state.append("Usage: /attach TASK_ID\n");
            } else {
                match runtime.background().get(argument).await {
                    Ok(task) => state.append(&format!(
                        "Task {} {:?}; exit={}; output:\n{}",
                        task.id,
                        task.status,
                        task.exit_code
                            .map(|code| code.to_string())
                            .unwrap_or_else(|| "running".into()),
                        task.output
                    )),
                    Err(error) => state.append(&format!("Background error: {error}\n")),
                }
            }
        }
        "/stop" => {
            if argument.is_empty() {
                state.append("Usage: /stop TASK_ID\n");
            } else {
                match runtime.background().stop(argument).await {
                    Ok(()) => state.append(&format!("Stopping background task {argument}.\n")),
                    Err(error) => state.append(&format!("Background error: {error}\n")),
                }
            }
        }
        "/doctor" => {
            state.append(&format!(
                "Configuration: {}\nSelected model: {}\n",
                crate::state::state_dir().display(),
                config.model
            ));
        }
        "/skills" => {
            state.append(&format!("{}\n", runtime.skills_summary()));
        }
        "/mcp" => {
            let status = runtime.mcp_status().await;
            state.append(&format!("{status}\n"));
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
            state.set_transient_status("Session picker cancelled.");
        }
        KeyCode::Enter => {
            if let Some(selected) = sessions.get(state.picker_index).cloned() {
                if state.running {
                    runtime.cancel();
                }
                let restored = store
                    .load(&selected.session_id)
                    .map(|session| Transcript::from_messages(&session.messages))
                    .unwrap_or_default();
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
                        state.transcript = restored;
                        state.collapse_all_tools = false;
                        state.collapse_all_thinking = false;
                        state.scroll_offset = 0;
                        state.scroll_max = 0;
                        state.follow_output = true;
                        state.running = false;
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

#[derive(Clone, Copy)]
struct TerminalPalette {
    text: Color,
    muted: Color,
    accent: Color,
    heading: Color,
    danger: Color,
    warning: Color,
    success: Color,
    user: Color,
    icon_mint: Color,
    icon_gold: Color,
}

fn terminal_palette(theme: UiTheme) -> TerminalPalette {
    match theme {
        UiTheme::Dark => TerminalPalette {
            text: Color::Rgb(226, 232, 240),
            muted: Color::Rgb(148, 163, 184),
            accent: Color::Rgb(192, 132, 252),
            heading: Color::Rgb(168, 85, 247),
            danger: Color::Rgb(248, 113, 113),
            warning: Color::Rgb(251, 191, 36),
            success: Color::Rgb(52, 211, 153),
            user: Color::Rgb(167, 139, 250),
            icon_mint: Color::Rgb(141, 245, 230),
            icon_gold: Color::Rgb(216, 214, 168),
        },
        UiTheme::Light => TerminalPalette {
            text: Color::Rgb(15, 23, 42),
            muted: Color::Rgb(100, 116, 139),
            accent: Color::Rgb(126, 34, 206),
            heading: Color::Rgb(107, 33, 168),
            danger: Color::Rgb(185, 28, 28),
            warning: Color::Rgb(180, 83, 9),
            success: Color::Rgb(21, 128, 61),
            user: Color::Rgb(124, 58, 237),
            icon_mint: Color::Rgb(15, 118, 110),
            icon_gold: Color::Rgb(133, 77, 14),
        },
    }
}

fn attachment_marker(attachment: &Attachment) -> String {
    let kind = match attachment.kind {
        AttachmentKind::Image => "image",
        AttachmentKind::Document => "document",
    };
    format!("[{kind}: {}]", attachment.name)
}

fn composer_line(state: &UiState, palette: &TerminalPalette) -> Line<'static> {
    let mut spans = vec![Span::raw("> ".to_string())];
    for attachment in &state.attachments {
        spans.push(Span::styled(
            format!("{} ", attachment_marker(attachment)),
            Style::default().fg(palette.accent),
        ));
    }
    if let Some((start, end)) = state.selection_range() {
        spans.push(Span::raw(state.input[..start].to_string()));
        spans.push(Span::styled(
            state.input[start..end].to_string(),
            Style::default().add_modifier(Modifier::REVERSED),
        ));
        spans.push(Span::raw(state.input[end..].to_string()));
    } else {
        spans.push(Span::raw(state.input.clone()));
    }
    Line::from(spans)
}

fn push_entry(
    lines: &mut Vec<Line<'static>>,
    label: &str,
    text: &str,
    label_color: Color,
    text_color: Color,
) {
    let text = text.trim_end_matches('\n');
    if text.is_empty() {
        lines.push(Line::from(vec![Span::styled(
            label.to_string(),
            Style::default().fg(label_color),
        )]));
    } else {
        for (index, part) in text.split('\n').enumerate() {
            let mut spans = Vec::new();
            if index == 0 {
                spans.push(Span::styled(
                    format!("{label}  "),
                    Style::default()
                        .fg(label_color)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                spans.push(Span::styled(
                    "  ".to_string(),
                    Style::default().fg(label_color),
                ));
            }
            spans.push(Span::styled(
                part.to_string(),
                Style::default().fg(text_color),
            ));
            lines.push(Line::from(spans));
        }
    }
    lines.push(Line::default());
}

fn markdown_prefix_style(kind: MarkdownLineKind, palette: &TerminalPalette) -> Style {
    let color = match kind {
        MarkdownLineKind::Heading(_) => palette.heading,
        MarkdownLineKind::ListItem | MarkdownLineKind::TableHead | MarkdownLineKind::Rule => {
            palette.accent
        }
        MarkdownLineKind::CodeBlock => palette.icon_mint,
        MarkdownLineKind::Quote => palette.icon_gold,
        _ => palette.muted,
    };
    let mut style = Style::default().fg(color);
    if matches!(
        kind,
        MarkdownLineKind::Heading(_) | MarkdownLineKind::TableHead
    ) {
        style = style.add_modifier(Modifier::BOLD);
    }
    style
}

fn markdown_span_style(
    kind: MarkdownLineKind,
    markdown: MarkdownStyle,
    palette: &TerminalPalette,
    base_color: Color,
) -> Style {
    let mut color = base_color;
    if markdown.muted {
        color = palette.muted;
    }
    if markdown.italic {
        color = palette.icon_gold;
    }
    if markdown.bold {
        color = palette.icon_mint;
    }
    if markdown.link {
        color = palette.accent;
    }
    if markdown.code {
        color = palette.icon_gold;
    }
    match kind {
        MarkdownLineKind::Heading(_) => color = palette.heading,
        MarkdownLineKind::TableHead | MarkdownLineKind::Rule => color = palette.accent,
        MarkdownLineKind::CodeBlock => color = palette.icon_mint,
        MarkdownLineKind::Quote => color = palette.icon_gold,
        _ => {}
    }
    let mut modifiers = Modifier::empty();
    if matches!(
        kind,
        MarkdownLineKind::Heading(_) | MarkdownLineKind::TableHead
    ) || markdown.bold
    {
        modifiers |= Modifier::BOLD;
    }
    if markdown.italic || kind == MarkdownLineKind::Quote {
        modifiers |= Modifier::ITALIC;
    }
    if markdown.link {
        modifiers |= Modifier::UNDERLINED;
    }
    if markdown.strike {
        modifiers |= Modifier::CROSSED_OUT;
    }
    Style::default().fg(color).add_modifier(modifiers)
}

fn markdown_line_to_ratatui(
    line: MarkdownLine,
    palette: &TerminalPalette,
    base_color: Color,
) -> Line<'static> {
    if line.kind == MarkdownLineKind::Blank {
        return Line::default();
    }
    let mut spans = Vec::new();
    if !line.prefix.is_empty() {
        spans.push(Span::styled(
            line.prefix,
            markdown_prefix_style(line.kind, palette),
        ));
    }
    for span in line.spans {
        spans.push(Span::styled(
            span.text,
            markdown_span_style(line.kind, span.style, palette, base_color),
        ));
    }
    Line::from(spans)
}

fn push_markdown_entry(
    lines: &mut Vec<Line<'static>>,
    label: &str,
    text: &str,
    label_color: Color,
    text_color: Color,
    palette: &TerminalPalette,
) {
    let parsed = parse_markdown(text);
    if parsed.is_empty() {
        push_entry(lines, label, text, label_color, text_color);
        return;
    }
    let mut first = true;
    for line in parsed {
        if line.kind == MarkdownLineKind::Blank {
            lines.push(Line::default());
            continue;
        }
        let mut rendered = markdown_line_to_ratatui(line, palette, text_color);
        let mut spans = Vec::new();
        if first {
            spans.push(Span::styled(
                format!("{label}  "),
                Style::default()
                    .fg(label_color)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(
                "  ".to_string(),
                Style::default().fg(label_color),
            ));
        }
        spans.append(&mut rendered.spans);
        lines.push(Line::from(spans));
        first = false;
    }
    lines.push(Line::default());
}

#[cfg(test)]
fn transcript_text(state: &UiState, palette: TerminalPalette) -> (Text<'static>, usize) {
    transcript_text_mode(state, palette, false)
}

fn transcript_text_mode(
    state: &UiState,
    palette: TerminalPalette,
    plain: bool,
) -> (Text<'static>, usize) {
    let mut lines = Vec::new();
    if state.transcript.is_empty() {
        push_entry(
            &mut lines,
            "welcome",
            "Start a conversation. Project tools become available after selecting a workspace.",
            palette.accent,
            palette.muted,
        );
    } else {
        for entry in state.transcript.entries() {
            match entry {
                TranscriptEntry::User { text } => {
                    if plain {
                        push_entry(&mut lines, "you", text, palette.user, palette.text);
                    } else {
                        push_markdown_entry(
                            &mut lines,
                            "you",
                            text,
                            palette.user,
                            palette.text,
                            &palette,
                        );
                    }
                }
                TranscriptEntry::Assistant { text } => {
                    if plain {
                        push_entry(&mut lines, "hermorah", text, palette.accent, palette.text);
                    } else {
                        push_markdown_entry(
                            &mut lines,
                            "hermorah",
                            text,
                            palette.accent,
                            palette.text,
                            &palette,
                        );
                    }
                }
                TranscriptEntry::Thinking { text, .. } => {
                    let collapsed = state.collapse_all_thinking;
                    let label = if collapsed {
                        "[+] thinking"
                    } else {
                        "[-] thinking"
                    };
                    push_entry(
                        &mut lines,
                        label,
                        if collapsed { "" } else { text },
                        palette.muted,
                        palette.muted,
                    );
                }
                TranscriptEntry::Tool {
                    name,
                    arguments,
                    result,
                    ..
                } => {
                    let collapsed = state.collapse_all_tools;
                    if collapsed {
                        let status = match result {
                            Some(result) if result.success => "ok",
                            Some(_) => "error",
                            None => "running",
                        };
                        push_entry(
                            &mut lines,
                            &format!("[+] tool · {name} · {status}"),
                            "",
                            palette.muted,
                            palette.muted,
                        );
                    } else {
                        push_entry(
                            &mut lines,
                            &format!("[-] tool · {name}"),
                            arguments,
                            palette.muted,
                            palette.muted,
                        );
                        if let Some(result) = result {
                            push_entry(
                                &mut lines,
                                if result.success {
                                    "result · ok"
                                } else {
                                    "result · error"
                                },
                                &result.content,
                                if result.success {
                                    palette.success
                                } else {
                                    palette.danger
                                },
                                palette.text,
                            );
                            if let Some(diff) = &result.diff {
                                push_entry(&mut lines, "diff", diff, palette.muted, palette.muted);
                            }
                        }
                    }
                }
                TranscriptEntry::Permission { request } => {
                    push_entry(
                        &mut lines,
                        "permission required",
                        &format!("{} · {}", request.call.name, request.reason),
                        palette.warning,
                        palette.warning,
                    );
                    if let Some(preview) = &request.preview {
                        push_entry(&mut lines, "preview", preview, palette.muted, palette.muted);
                    }
                }
                TranscriptEntry::Notice { text } => {
                    push_entry(&mut lines, "", text, palette.muted, palette.muted);
                }
                TranscriptEntry::Error { text } => {
                    push_entry(&mut lines, "error", text, palette.danger, palette.danger);
                }
            }
        }
    }
    let line_count = lines.len();
    (Text::from(lines), line_count)
}

fn picker_text(
    sessions: &[SessionSummary],
    selected: usize,
    palette: TerminalPalette,
) -> (Text<'static>, usize) {
    let mut lines = vec![
        Line::from(vec![Span::styled(
            "Resume a session".to_string(),
            Style::default()
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD),
        )]),
        Line::default(),
    ];
    for (index, session) in sessions.iter().enumerate() {
        let selected = index == selected;
        let style = Style::default().fg(if selected {
            palette.accent
        } else {
            palette.text
        });
        let workspace = session
            .workspace
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "general chat".into());
        lines.push(Line::from(vec![
            Span::styled(if selected { "› " } else { "  " }.to_string(), style),
            Span::styled(session.session_id.clone(), style),
            Span::styled(
                format!("  {}", session.created_at),
                Style::default().fg(palette.muted),
            ),
            Span::styled(format!("  {workspace}"), Style::default().fg(palette.muted)),
        ]));
    }
    let line_count = lines.len();
    (Text::from(lines), line_count)
}

fn draw(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut UiState,
    config: &Config,
    workspace: Option<&PathBuf>,
) -> io::Result<()> {
    terminal.draw(|frame| {
        let palette = terminal_palette(config.ui.theme);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(2),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(2),
            ])
            .split(frame.area());
        let workspace_text = workspace
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "general chat".into());
        let header = Text::from(Line::from(vec![
            Span::styled(
                "hermorah".to_string(),
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  /  {}", config.model),
                Style::default().fg(palette.text),
            ),
            Span::styled(
                format!("  ·  {workspace_text}"),
                Style::default().fg(palette.muted),
            ),
        ]));
        frame.render_widget(
            Paragraph::new(header).style(Style::default().fg(palette.text)),
            chunks[0],
        );
        frame.render_widget(
            Paragraph::new("─".repeat(chunks[1].width as usize))
                .style(Style::default().fg(palette.accent)),
            chunks[1],
        );
        let (body, _) = if let Some(sessions) = &state.picker {
            picker_text(sessions, state.picker_index, palette)
        } else {
            transcript_text_mode(state, palette, config.ui.plain_text)
        };
        let body = Paragraph::new(body)
            .style(Style::default().fg(palette.text))
            .wrap(Wrap { trim: false });
        let visible_lines = chunks[2].height as usize;
        let line_count = body.line_count(chunks[2].width);
        let max_scroll = line_count.saturating_sub(visible_lines);
        state.scroll_max = max_scroll;
        state.scroll_page = visible_lines.max(1);
        let scroll = if state.picker.is_some() {
            0
        } else if state.follow_output {
            max_scroll
        } else {
            state.scroll_offset.min(max_scroll)
        };
        if state.picker.is_none() && !state.follow_output {
            state.scroll_offset = scroll;
        }
        frame.render_widget(
            body.scroll((scroll.min(u16::MAX as usize) as u16, 0)),
            chunks[2],
        );
        let (composer, composer_color) = if state.pending.is_some() {
            (
                Text::from("Permission: [1] once  [2] always  [3] deny".to_string()),
                palette.warning,
            )
        } else if state.picker.is_some() {
            (
                Text::from("Session picker: ↑/↓ select, Enter resume, Esc cancel".to_string()),
                palette.accent,
            )
        } else {
            (Text::from(composer_line(state, &palette)), palette.text)
        };
        frame.render_widget(
            Paragraph::new(composer)
                .style(Style::default().fg(composer_color))
                .wrap(Wrap { trim: false }),
            chunks[3],
        );
        if state.pending.is_none() && state.picker.is_none() {
            let text_width = chunks[3].width.saturating_sub(2).max(1) as usize;
            let attachment_width = state
                .attachments
                .iter()
                .map(|attachment| {
                    UnicodeWidthStr::width(attachment_marker(attachment).as_str()) + 1
                })
                .sum::<usize>();
            let cursor_width =
                attachment_width + UnicodeWidthStr::width(&state.input[..state.cursor]);
            let row = cursor_width / text_width;
            let column = cursor_width % text_width;
            if row < chunks[3].height as usize {
                frame.set_cursor_position((
                    chunks[3].x + 2 + column as u16,
                    chunks[3].y + row as u16,
                ));
            }
        }
        let completion = if state.pending.is_some() || state.picker.is_some() {
            String::new()
        } else {
            let prefix = state.completion_prefix.as_deref().unwrap_or(&state.input);
            let candidates = completion_candidates(prefix, config);
            if candidates.is_empty() {
                "Tab completes  ·  ↑/↓ scroll  ·  Ctrl+O tools · Ctrl+T thinking".into()
            } else {
                format!("Tab / Shift+Tab:  {}", candidates.join("  "))
            }
        };
        frame.render_widget(
            Paragraph::new(completion).style(Style::default().fg(palette.muted)),
            chunks[4],
        );
        let status_color = if state.pending.is_some() {
            palette.warning
        } else if state.status.contains("Error") {
            palette.danger
        } else if state.running {
            palette.accent
        } else {
            palette.success
        };
        let status_symbol = if state.running {
            LOADING_FRAMES[state.spinner_frame % LOADING_FRAMES.len()]
        } else {
            "●"
        };
        let footer = Text::from(vec![
            Line::from(vec![Span::styled(
                format!("{status_symbol} {}", state.status),
                Style::default().fg(status_color),
            )]),
            Line::from(vec![Span::styled(
                "Enter send  ·  ↑/↓ scroll  ·  Ctrl+O tools · Ctrl+T thinking  ·  Ctrl+V attach  ·  Ctrl+Q quit"
                    .to_string(),
                Style::default().fg(palette.muted),
            )]),
        ]);
        frame.render_widget(
            Paragraph::new("─".repeat(chunks[5].width as usize))
                .style(Style::default().fg(palette.accent)),
            chunks[5],
        );
        frame.render_widget(Paragraph::new(footer), chunks[6]);
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ToolCall;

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
    fn transient_status_expires_to_ready() {
        let mut state = UiState::new();
        state.set_transient_status("Thinking blocks expanded.");
        state.status_reset_at = Some(Instant::now() - Duration::from_millis(1));
        assert!(state.expire_status());
        assert_eq!(
            state.status,
            "Ready. Type a message, or /help for commands."
        );
        assert_eq!(state.status_reset_at, None);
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

    #[test]
    fn shift_arrows_select_and_replace_text() {
        let mut state = UiState::new();
        state.input = "one two three".into();
        state.cursor = state.input.len();
        let cursor = previous_word_boundary(&state.input, state.cursor);
        state.move_cursor(cursor, true);
        assert_eq!(state.selection_range(), Some((8, 13)));
        let cursor = previous_word_boundary(&state.input, state.cursor);
        state.move_cursor(cursor, true);
        assert_eq!(state.selection_range(), Some((4, 13)));
        state.replace_selection("four");
        assert_eq!(state.input, "one four");
        assert_eq!(state.cursor, 8);
        assert_eq!(state.selection_range(), None);
    }

    #[test]
    fn shift_arrow_selects_unicode_characters() {
        let mut state = UiState::new();
        state.input = "α β".into();
        state.cursor = state.input.len();
        state.move_cursor(3, true);
        assert_eq!(state.selection_range(), Some((3, 5)));
        assert!(state.delete_selection());
        assert_eq!(state.input, "α ");
    }

    #[test]
    fn attachment_markers_are_visible_and_deletable() {
        let mut state = UiState::new();
        let attachment = Attachment {
            path: PathBuf::from("clipboard"),
            name: "clipboard.txt".into(),
            kind: AttachmentKind::Document,
            media_type: "text/plain".into(),
            text: Some("copied text".into()),
            data: None,
        };
        state.attachments.push(attachment.clone());
        let palette = terminal_palette(UiTheme::Dark);
        let rendered = composer_line(&state, &palette)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(rendered.contains("[document: clipboard.txt]"));

        state.backspace();
        assert!(state.attachments.is_empty());
        state.attachments.push(attachment);
        state.delete();
        assert!(state.attachments.is_empty());
    }

    #[test]
    fn thinking_and_tool_blocks_toggle_independently_and_include_new_blocks() {
        let mut state = UiState::new();
        let rendered = |state: &UiState| {
            let (text, _) = transcript_text(state, terminal_palette(UiTheme::Dark));
            text.lines
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        state.toggle_thinking_blocks();
        assert!(state.collapse_all_thinking);
        assert!(!state.collapse_all_tools);

        state.transcript.thinking_delta("reasoning");
        state.transcript.tool_started(&ToolCall::new(
            "call-1",
            "read",
            serde_json::json!({"path": "note.txt"}),
        ));
        assert!(state.collapse_all_thinking);
        assert!(!state.collapse_all_tools);
        let output = rendered(&state);
        assert!(output.contains("[+] thinking"));
        assert!(output.contains("[-] tool"));
        assert!(!output.contains("reasoning"));

        state.toggle_tool_blocks();
        assert!(state.collapse_all_tools);
        assert!(rendered(&state).contains("[+] tool"));
        state.toggle_thinking_blocks();
        assert!(!state.collapse_all_thinking);
        assert!(state.collapse_all_tools);
        assert!(rendered(&state).contains("[-] thinking"));
        state.toggle_tool_blocks();
        assert!(!state.collapse_all_tools);
        assert!(rendered(&state).contains("[-] tool"));
    }

    #[test]
    fn markdown_transcript_uses_archive_palette_and_styles() {
        let mut state = UiState::new();
        state
            .transcript
            .assistant_delta("# Archive\n\nA **bold** `code` [link](https://example.com).");
        for theme in [UiTheme::Dark, UiTheme::Light] {
            let palette = terminal_palette(theme);
            assert_ne!(palette.heading, palette.accent);
            let (text, _) = transcript_text(&state, palette);
            let output = text
                .lines
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(output.contains("Archive"));
            assert!(output.contains("A bold code link (https://example.com)."));
            assert!(!output.contains("**bold**"));
            for (needle, color) in [
                ("Archive", palette.heading),
                ("bold", palette.icon_mint),
                ("code", palette.icon_gold),
                ("link", palette.accent),
            ] {
                let span = text
                    .lines
                    .iter()
                    .flat_map(|line| line.spans.iter())
                    .find(|span| span.content.as_ref() == needle)
                    .expect("Markdown span should be rendered");
                assert_eq!(span.style.fg, Some(color));
            }
            let bold = text
                .lines
                .iter()
                .flat_map(|line| line.spans.iter())
                .find(|span| span.content.as_ref() == "bold")
                .expect("bold span should be rendered");
            assert!(bold.style.add_modifier.contains(Modifier::BOLD));
        }
    }

    #[test]
    fn composer_history_undo_and_transcript_search_work_together() {
        let mut state = UiState::new();
        state.replace_selection("hello");
        state.restore_undo();
        assert!(state.input.is_empty());

        state.history = vec!["first".into(), "second".into()];
        state.history_previous();
        assert_eq!(state.input, "second");
        state.history_previous();
        assert_eq!(state.input, "first");
        state.history_next();
        assert_eq!(state.input, "second");

        state.transcript.user("Alpha project");
        state.transcript.assistant_delta("Beta result");
        assert_eq!(state.transcript.search("alpha"), vec!["Alpha project"]);
        assert_eq!(state.transcript.search("BETA"), vec!["Beta result"]);
        assert!(state.transcript.search("missing").is_empty());
    }

    #[test]
    fn scrolling_leaves_follow_mode_until_bottom_is_reached() {
        let mut state = UiState::new();
        state.scroll_max = 10;
        state.follow_output = true;
        state.scroll_up(2);
        assert_eq!(state.scroll_offset, 8);
        assert!(!state.follow_output);
        state.scroll_down(20);
        assert_eq!(state.scroll_offset, 10);
        assert!(state.follow_output);
        state.scroll_to_top();
        assert_eq!(state.scroll_offset, 0);
        assert!(!state.follow_output);
        state.scroll_to_bottom();
        assert_eq!(state.scroll_offset, 10);
        assert!(state.follow_output);
    }
}
