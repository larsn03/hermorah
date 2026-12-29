use crate::config::Config;
use crate::session::SessionStore;
#[cfg(feature = "desktop")]
use std::collections::BTreeMap;
use std::path::PathBuf;

#[cfg(feature = "desktop")]
use crate::attachments;
#[cfg(feature = "desktop")]
use crate::config::UiTheme;
#[cfg(feature = "desktop")]
use crate::markdown::{parse as parse_markdown, MarkdownLineKind, MarkdownStyle};
#[cfg(feature = "desktop")]
use crate::presentation::{Transcript, TranscriptEntry};
#[cfg(feature = "desktop")]
use crate::runtime::{AgentRuntime, ChannelPermissionDriver};
#[cfg(feature = "desktop")]
use crate::session::SessionSummary;
#[cfg(feature = "desktop")]
use crate::types::Attachment;
#[cfg(feature = "desktop")]
use crate::types::{Event, PermissionRequest, PermissionResponse};
#[cfg(feature = "desktop")]
use std::sync::Arc;
#[cfg(feature = "desktop")]
use std::time::{Duration, Instant};
#[cfg(feature = "desktop")]
use tokio::sync::mpsc;

#[cfg(feature = "desktop")]
use gpui::prelude::*;
#[cfg(feature = "desktop")]
use gpui::{
    div, px, rgb, size, App, Bounds, ClickEvent, Context, Corners, Div, FocusHandle, FontStyle,
    FontWeight, HighlightStyle, IntoElement, Render, Rgba, StrikethroughStyle, StyledText, Task,
    UnderlineStyle, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowOptions,
};
#[cfg(feature = "desktop")]
use gpui_platform::application;

#[cfg(feature = "desktop")]
const STATUS_MESSAGE_DURATION: Duration = Duration::from_secs(3);

#[cfg(not(feature = "desktop"))]
pub async fn run(
    _config: Config,
    _workspace: Option<PathBuf>,
    _store: SessionStore,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("Hermorah desktop requires the `desktop` Cargo feature.");
    println!("Build with the default desktop feature: cargo run -- desktop");
    Ok(())
}

#[cfg(feature = "desktop")]
pub async fn run(
    config: Config,
    workspace: Option<PathBuf>,
    store: SessionStore,
) -> Result<(), Box<dyn std::error::Error>> {
    let (events_tx, events_rx) = mpsc::unbounded_channel::<Event>();
    let preferred_workspace = workspace.clone().or_else(|| {
        store
            .list()
            .ok()
            .and_then(|sessions| sessions.into_iter().find_map(|session| session.workspace))
    });
    let runtime = Arc::new(AgentRuntime::start(
        config.clone(),
        preferred_workspace.clone(),
        store.clone(),
        events_tx.clone(),
    )?);
    let (driver, permission_responses) = ChannelPermissionDriver::new();
    let driver = Arc::new(driver);

    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1200.0), px(800.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Transparent,
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("Hermorah");
                window.set_client_corner_radii(Corners::all(px(16.0)));
                let view = cx.new(|cx| {
                    DesktopView::new(
                        cx,
                        config.clone(),
                        preferred_workspace.clone(),
                        store.clone(),
                        runtime.clone(),
                        driver.clone(),
                        permission_responses.clone(),
                        events_tx.clone(),
                        events_rx,
                    )
                });
                let focus = view.read(cx).focus_handle.clone();
                window.focus(&focus, cx);
                view
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
    Ok(())
}

#[cfg(feature = "desktop")]
#[derive(Clone, Copy)]
struct DesktopPalette {
    canvas: Rgba,
    sidebar: Rgba,
    surface_alt: Rgba,
    border: Rgba,
    text: Rgba,
    muted: Rgba,
    accent: Rgba,
    heading: Rgba,
    accent_text: Rgba,
    user: Rgba,
    danger: Rgba,
    warning: Rgba,
    success: Rgba,
    icon_mint: Rgba,
    icon_gold: Rgba,
}

#[cfg(feature = "desktop")]
fn desktop_palette(theme: UiTheme) -> DesktopPalette {
    match theme {
        UiTheme::Dark => DesktopPalette {
            canvas: rgb(0x191919),
            sidebar: rgb(0x1f1f1f),
            surface_alt: rgb(0x2a2a2a),
            border: rgb(0x3f3f3f),
            text: rgb(0xf5f5f5),
            muted: rgb(0xa3a3a3),
            accent: rgb(0xc084fc),
            heading: rgb(0xa855f7),
            accent_text: rgb(0x2e1065),
            user: rgb(0xa78bfa),
            danger: rgb(0xf87171),
            warning: rgb(0xfbbf24),
            success: rgb(0x34d399),
            icon_mint: rgb(0x8df5e6),
            icon_gold: rgb(0xd8d6a8),
        },
        UiTheme::Light => DesktopPalette {
            canvas: rgb(0xfafafa),
            sidebar: rgb(0xf0f0f0),
            surface_alt: rgb(0xf0f0f0),
            border: rgb(0xd4d4d4),
            text: rgb(0x262626),
            muted: rgb(0x737373),
            accent: rgb(0x7e22ce),
            heading: rgb(0x6b21a8),
            accent_text: rgb(0xffffff),
            user: rgb(0x7c3aed),
            danger: rgb(0xb91c1c),
            warning: rgb(0xb45309),
            success: rgb(0x15803d),
            icon_mint: rgb(0x0f766e),
            icon_gold: rgb(0x854d0e),
        },
    }
}

#[cfg(feature = "desktop")]
struct DesktopView {
    config: Config,
    workspace: Option<PathBuf>,
    store: SessionStore,
    runtime: Arc<AgentRuntime>,
    driver: Arc<ChannelPermissionDriver>,
    permission_responses: mpsc::UnboundedSender<PermissionResponse>,
    events_tx: mpsc::UnboundedSender<Event>,
    sessions: Vec<SessionSummary>,
    transcript: Transcript,
    collapse_all_tools: bool,
    collapse_all_thinking: bool,
    active_session: String,
    input: String,
    attachments: Vec<Attachment>,
    undo: Vec<String>,
    history: Vec<String>,
    history_index: Option<usize>,
    search: Option<String>,
    queued: Vec<(String, Vec<Attachment>)>,
    workspace_input: String,
    picking_workspace: bool,
    pending: Option<PermissionRequest>,
    running: bool,
    status: String,
    status_reset_at: Option<Instant>,
    focus_handle: FocusHandle,
    _events_task: Task<()>,
    _status_task: Task<()>,
}

#[cfg(feature = "desktop")]
impl DesktopView {
    #[allow(clippy::too_many_arguments)]
    fn new(
        cx: &mut Context<Self>,
        config: Config,
        workspace: Option<PathBuf>,
        store: SessionStore,
        runtime: Arc<AgentRuntime>,
        driver: Arc<ChannelPermissionDriver>,
        permission_responses: mpsc::UnboundedSender<PermissionResponse>,
        events_tx: mpsc::UnboundedSender<Event>,
        mut events_rx: mpsc::UnboundedReceiver<Event>,
    ) -> Self {
        let events_task = cx.spawn(async move |this, cx| {
            while let Some(event) = events_rx.recv().await {
                let updated = this.update(cx, |this, cx| {
                    this.handle_event(event, cx);
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        let status_task = cx.spawn(async move |this, cx| {
            let mut interval = tokio::time::interval(Duration::from_millis(250));
            loop {
                interval.tick().await;
                let updated = this.update(cx, |this, cx| {
                    if this.expire_status() {
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        let sessions = store.list().unwrap_or_default();
        let active_session = runtime.session_id().to_string();
        Self {
            config,
            workspace,
            store,
            runtime,
            driver,
            permission_responses,
            events_tx,
            sessions,
            transcript: Transcript::new(),
            collapse_all_tools: false,
            collapse_all_thinking: false,
            active_session,
            input: String::new(),
            attachments: Vec::new(),
            undo: Vec::new(),
            history: Vec::new(),
            history_index: None,
            search: None,
            queued: Vec::new(),
            workspace_input: String::new(),
            picking_workspace: false,
            pending: None,
            running: false,
            status: "Ready".into(),
            status_reset_at: None,
            focus_handle: cx.focus_handle(),
            _events_task: events_task,
            _status_task: status_task,
        }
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
        } else if self.picking_workspace {
            "Choose a workspace".into()
        } else {
            "Ready".into()
        };
        self.status_reset_at = None;
        true
    }

    fn handle_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::MessageDelta { text } => self.transcript.assistant_delta(&text),
            Event::ThinkingDelta { text } => self.transcript.thinking_delta(&text),
            Event::ToolStarted { call } => self.transcript.tool_started(&call),
            Event::ToolFinished { result } => self.transcript.tool_finished(&result),
            Event::PermissionRequested { request } => {
                self.pending = Some(request.clone());
                self.set_persistent_status("Permission required");
                self.transcript.permission(request);
            }
            Event::PermissionChanged { rule } => {
                self.transcript
                    .notice(format!("Permission rule added: {rule}"));
            }
            Event::BackgroundStarted { task_id, command } => {
                self.transcript
                    .notice(format!("Started background task {task_id}: {command}\n"));
            }
            Event::BackgroundOutput { task_id, text } => {
                self.transcript.notice(format!("[{task_id}] {text}\n"));
            }
            Event::BackgroundFinished {
                task_id,
                success,
                exit_code,
            } => {
                self.transcript.notice(format!(
                    "Background task {task_id} finished (success={success}, exit={}).\n",
                    exit_code
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "unknown".into())
                ));
            }
            Event::TurnFinished { cancelled } => {
                self.running = false;
                self.set_transient_status(if cancelled { "Interrupted" } else { "Ready" });
                self.transcript.finish();
                self.sessions = self.store.list().unwrap_or_default();
                if let Some((input, attachments)) = self.queued.pop() {
                    self.start_prompt(cx, input, attachments);
                }
            }
            Event::Error { message } => {
                self.running = false;
                self.transcript.error(message);
                self.set_transient_status("Error");
            }
            Event::Info { message } => self.transcript.notice(message),
        }
    }

    fn toggle_tool_blocks(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.collapse_all_tools = !self.collapse_all_tools;
        self.set_transient_status(if self.collapse_all_tools {
            "Tool calls collapsed, including new calls."
        } else {
            "Tool calls expanded."
        });
        cx.notify();
    }

    fn toggle_thinking_blocks(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.collapse_all_thinking = !self.collapse_all_thinking;
        self.set_transient_status(if self.collapse_all_thinking {
            "Thinking blocks collapsed, including new blocks."
        } else {
            "Thinking blocks expanded."
        });
        cx.notify();
    }

    fn send(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.picking_workspace {
            self.choose_workspace(cx);
        } else {
            self.submit(cx);
        }
    }

    fn remember_input(&mut self) {
        self.undo.push(self.input.clone());
        if self.undo.len() > 50 {
            self.undo.remove(0);
        }
    }

    fn restore_undo(&mut self, cx: &mut Context<Self>) {
        if let Some(input) = self.undo.pop() {
            self.input = input;
            self.set_transient_status("Restored composer text.");
            cx.notify();
        }
    }

    fn history_previous(&mut self, cx: &mut Context<Self>) {
        if self.history.is_empty() {
            return;
        }
        let index = self
            .history_index
            .map(|index| index.saturating_sub(1))
            .unwrap_or(self.history.len() - 1);
        self.history_index = Some(index);
        self.input = self.history[index].clone();
        cx.notify();
    }

    fn history_next(&mut self, cx: &mut Context<Self>) {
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
        cx.notify();
    }

    fn start_prompt(
        &mut self,
        cx: &mut Context<Self>,
        input: String,
        attachments: Vec<Attachment>,
    ) {
        self.transcript.user(input.clone());
        for attachment in &attachments {
            self.transcript.notice(format!(
                "Attached: {} ({})",
                attachment.name, attachment.media_type
            ));
        }
        self.running = true;
        self.set_persistent_status("Waiting for model");
        let runtime = self.runtime.clone();
        let driver = self.driver.clone();
        tokio::spawn(async move {
            runtime
                .run_with_attachments(&input, attachments, driver.as_ref())
                .await;
        });
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.pending.is_some() || (self.input.trim().is_empty() && self.attachments.is_empty()) {
            return;
        }
        let input = self.input.clone();
        self.history.push(input.clone());
        if self.history.len() > 100 {
            self.history.remove(0);
        }
        self.history_index = None;
        self.input.clear();
        let attachments = std::mem::take(&mut self.attachments);
        if input.starts_with('/') && attachments.is_empty() {
            if input == "/quit" {
                cx.quit();
                return;
            }
            if input == "/worktree" || input.starts_with("/worktree ") {
                self.run_worktree(cx, input);
                return;
            }
        }
        if self.running {
            self.queued.push((input, attachments));
            self.transcript
                .notice("Queued message; it will start after the current turn.");
            self.set_transient_status("Message queued.");
        } else {
            self.start_prompt(cx, input, attachments);
        }
        cx.notify();
    }

    fn run_worktree(&mut self, cx: &mut Context<Self>, input: String) {
        let mut config = self.config.clone();
        let store = self.store.clone();
        let workspace = self.workspace.clone();
        let events_tx = self.events_tx.clone();
        cx.spawn(async move |this, cx| {
            let argument = input.trim().strip_prefix("/worktree").unwrap_or_default();
            let mut parts = argument.split_whitespace();
            let action = parts.next().unwrap_or_default().to_string();
            let path = parts.next().map(str::to_string);
            let branch = parts.next().map(str::to_string);
            let valid = !action.is_empty() && (action != "add" || path.is_some());
            let result = if valid {
                let mut args = vec![action.clone()];
                if let Some(path) = &path {
                    args.push(path.clone());
                }
                if let Some(branch) = &branch {
                    args.push(branch.clone());
                }
                crate::management::run("worktree", &args, &mut config, &store, workspace.as_deref())
                    .await
                    .map_err(|error| error.to_string())
            } else {
                Ok("Usage: /worktree list|add PATH [BRANCH]|remove PATH".into())
            };
            let added = valid && action == "add" && result.is_ok();
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(output) => this.transcript.notice(output),
                    Err(error) => this.transcript.error(format!("Worktree error: {error}")),
                }
                if added {
                    if let Some(path) = path {
                        let resolved = crate::workspace::resolve_worktree_path(
                            this.workspace.as_deref(),
                            &path,
                        )
                        .and_then(|path| {
                            crate::workspace::canonicalize_directory(&path)
                                .map_err(|error| std::io::Error::other(error.to_string()))
                        });
                        match resolved {
                            Ok(path) => {
                                if this.running {
                                    this.runtime.cancel();
                                }
                                match AgentRuntime::start(
                                    config.clone(),
                                    Some(path.clone()),
                                    store.clone(),
                                    events_tx.clone(),
                                ) {
                                    Ok(runtime) => {
                                        this.workspace = Some(path);
                                        this.active_session = runtime.session_id().to_string();
                                        this.runtime = Arc::new(runtime);
                                        this.transcript = Transcript::new();
                                        this.running = false;
                                        this.queued.clear();
                                        this.attachments.clear();
                                        this.search = None;
                                        this.pending = None;
                                        this.picking_workspace = false;
                                        this.workspace_input.clear();
                                        this.collapse_all_tools = false;
                                        this.collapse_all_thinking = false;
                                        this.sessions = store.list().unwrap_or_default();
                                        this.set_transient_status("Worktree selected");
                                    }
                                    Err(error) => {
                                        this.transcript.error(format!("Runtime error: {error}"));
                                    }
                                }
                            }
                            Err(error) => {
                                this.transcript.error(format!("Worktree error: {error}"));
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn new_chat(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            self.runtime.cancel();
        }
        match AgentRuntime::start(
            self.config.clone(),
            self.workspace.clone(),
            self.store.clone(),
            self.events_tx.clone(),
        ) {
            Ok(runtime) => {
                self.active_session = runtime.session_id().to_string();
                self.runtime = Arc::new(runtime);
                self.transcript = Transcript::new();
                self.running = false;
                self.queued.clear();
                self.attachments.clear();
                self.search = None;
                self.pending = None;
                self.collapse_all_tools = false;
                self.collapse_all_thinking = false;
                self.set_transient_status("New chat ready");
            }
            Err(error) => self.transcript.error(format!("Error: {error}")),
        }
        cx.notify();
    }

    fn choose_workspace(&mut self, cx: &mut Context<Self>) {
        let path = self.workspace_input.trim();
        if path.is_empty() {
            return;
        }
        match crate::workspace::canonicalize_directory(std::path::Path::new(path)) {
            Ok(path) => {
                let new_workspace = Some(path.clone());
                self.picking_workspace = false;
                self.workspace_input.clear();
                if self.running {
                    self.runtime.cancel();
                }
                match AgentRuntime::start(
                    self.config.clone(),
                    new_workspace.clone(),
                    self.store.clone(),
                    self.events_tx.clone(),
                ) {
                    Ok(runtime) => {
                        self.workspace = new_workspace;
                        self.active_session = runtime.session_id().to_string();
                        self.runtime = Arc::new(runtime);
                        self.transcript = Transcript::new();
                        self.running = false;
                        self.queued.clear();
                        self.attachments.clear();
                        self.search = None;
                        self.pending = None;
                        self.collapse_all_tools = false;
                        self.collapse_all_thinking = false;
                        self.set_transient_status("Workspace selected");
                    }
                    Err(error) => self.transcript.error(format!("Error: {error}")),
                }
            }
            Err(error) => self.transcript.error(format!("Workspace error: {error}")),
        }
        cx.notify();
    }

    fn approve(&mut self, response: PermissionResponse, cx: &mut Context<Self>) {
        if self.pending.take().is_some() {
            let _ = self.permission_responses.send(response);
            self.set_transient_status(format!("Permission decision: {response:?}"));
            self.transcript.notice(format!("Permission: {response:?}"));
        }
        cx.notify();
    }

    fn once(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.approve(PermissionResponse::Once, cx);
    }

    fn always(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.approve(PermissionResponse::Always, cx);
    }

    fn deny(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.approve(PermissionResponse::Deny, cx);
    }

    fn resume_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(index).cloned() else {
            return;
        };
        if self.running {
            self.runtime.cancel();
        }
        let restored = self
            .store
            .load(&session.session_id)
            .map(|saved| Transcript::from_messages(&saved.messages))
            .unwrap_or_default();
        match AgentRuntime::resume(
            self.config.clone(),
            session.workspace.clone(),
            self.store.clone(),
            &session.session_id,
            self.events_tx.clone(),
        ) {
            Ok(runtime) => {
                self.config.model = session.model.clone();
                self.runtime = Arc::new(runtime);
                self.workspace = self.runtime.workspace().cloned();
                self.active_session = session.session_id.clone();
                self.transcript = restored;
                self.running = false;
                self.queued.clear();
                self.attachments.clear();
                self.search = None;
                self.pending = None;
                self.collapse_all_tools = false;
                self.collapse_all_thinking = false;
                self.transcript
                    .notice(format!("Resumed session {}.", session.session_id));
                self.set_transient_status("Session resumed");
            }
            Err(error) => self.transcript.error(format!("Error: {error}")),
        }
        cx.notify();
    }

    fn open_editor(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let mut temporary = tempfile::NamedTempFile::new()?;
            use std::io::Write;
            temporary.write_all(self.input.as_bytes())?;
            let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
            let status = std::process::Command::new(editor)
                .arg(temporary.path())
                .status()?;
            if !status.success() {
                return Err(format!("Editor exited with {status}").into());
            }
            self.input = std::fs::read_to_string(temporary.path())?;
            Ok(())
        })();
        match result {
            Ok(()) => self.set_transient_status("Composer text loaded from editor."),
            Err(error) => self.transcript.error(format!("Editor error: {error}")),
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &gpui::KeyDownEvent, cx: &mut Context<Self>) {
        if let Some(action) = configured_desktop_action(event, &self.config) {
            match action {
                "quit" => cx.quit(),
                "paste" => match attachments::load_clipboard(self.workspace.as_deref()) {
                    Ok(attachment) => {
                        self.attachments.push(attachment);
                        self.set_transient_status("Clipboard attachment added.");
                    }
                    Err(error) => self.set_transient_status(format!("Attachment error: {error}")),
                },
                "undo" => self.restore_undo(cx),
                "history_previous" => self.history_previous(cx),
                "history_next" => self.history_next(cx),
                "search" => {
                    self.search = Some(String::new());
                    self.set_persistent_status(
                        "Transcript search: type a query, Enter to search, Esc to cancel.",
                    );
                }
                "editor" => self.open_editor(cx),
                "toggle_tools" => {
                    self.collapse_all_tools = !self.collapse_all_tools;
                    self.set_transient_status("Tool call collapse state changed.");
                }
                "toggle_thinking" => {
                    self.collapse_all_thinking = !self.collapse_all_thinking;
                    self.set_transient_status("Thinking block collapse state changed.");
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        if self.pending.is_some() {
            match event.keystroke.key.as_str() {
                "1" | "enter" => self.approve(PermissionResponse::Once, cx),
                "2" => self.approve(PermissionResponse::Always, cx),
                "3" | "escape" => self.approve(PermissionResponse::Deny, cx),
                _ => {}
            }
            return;
        }
        if self.search.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.search = None;
                    self.set_persistent_status("Search cancelled.");
                }
                "enter" => {
                    let query = self.search.take().unwrap_or_default();
                    if query.trim().is_empty() {
                        self.set_transient_status("Search cancelled.");
                    } else {
                        let matches = self.transcript.search(&query);
                        if matches.is_empty() {
                            self.transcript
                                .notice(format!("No transcript matches for {query:?}."));
                        } else {
                            self.transcript.notice(format!(
                                "Transcript matches for {query:?}:\n{}",
                                matches.join("\n---\n")
                            ));
                        }
                        self.set_transient_status(format!(
                            "Found {} transcript match(es).",
                            matches.len()
                        ));
                    }
                }
                "backspace" => {
                    if let Some(query) = &mut self.search {
                        query.pop();
                    }
                }
                _ => {
                    if !event.keystroke.modifiers.modified() {
                        if let Some(text) = &event.keystroke.key_char {
                            if let Some(query) = &mut self.search {
                                query.push_str(text);
                            }
                        }
                    }
                }
            }
            cx.notify();
            return;
        }
        if event.keystroke.modifiers.control {
            match event.keystroke.key.as_str() {
                "q" => cx.quit(),
                "o" => {
                    self.collapse_all_tools = !self.collapse_all_tools;
                    self.set_transient_status(if self.collapse_all_tools {
                        "Tool calls collapsed, including new calls."
                    } else {
                        "Tool calls expanded."
                    });
                }
                "t" => {
                    self.collapse_all_thinking = !self.collapse_all_thinking;
                    self.set_transient_status(if self.collapse_all_thinking {
                        "Thinking blocks collapsed, including new blocks."
                    } else {
                        "Thinking blocks expanded."
                    });
                }
                "z" => self.restore_undo(cx),
                "p" => self.history_previous(cx),
                "n" => self.history_next(cx),
                "r" => {
                    self.search = Some(String::new());
                    self.set_persistent_status(
                        "Transcript search: type a query, Enter to search, Esc to cancel.",
                    );
                }
                "e" => self.open_editor(cx),
                "v" => match attachments::load_clipboard(self.workspace.as_deref()) {
                    Ok(attachment) => {
                        self.attachments.push(attachment);
                        self.set_transient_status("Clipboard attachment added.");
                    }
                    Err(error) => self.set_transient_status(format!("Attachment error: {error}")),
                },
                _ => {}
            }
            cx.notify();
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                if self.picking_workspace {
                    self.choose_workspace(cx);
                } else {
                    self.submit(cx);
                }
            }
            "backspace" => {
                if self.picking_workspace {
                    self.workspace_input.pop();
                } else if !self.input.is_empty() {
                    self.remember_input();
                    self.input.pop();
                } else if self.attachments.pop().is_some() {
                    self.set_transient_status("Removed the most recent attachment.");
                }
                cx.notify();
            }
            "escape" => {
                if self.running {
                    self.runtime.cancel();
                    self.set_persistent_status("Interrupt requested");
                }
                cx.notify();
            }
            _ => {
                if let Some(text) = &event.keystroke.key_char {
                    if self.picking_workspace {
                        self.workspace_input.push_str(text);
                    } else {
                        self.remember_input();
                        self.input.push_str(text);
                    }
                    cx.notify();
                }
            }
        }
    }

    fn render_titlebar(&self, palette: DesktopPalette) -> impl IntoElement {
        div()
            .id("window-titlebar")
            .w_full()
            .h(px(36.0))
            .rounded(px(16.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px_3()
            .bg(palette.sidebar)
            .on_mouse_down(gpui::MouseButton::Left, |event, window, _| {
                if event.click_count > 1 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            })
            .on_click(|event, window, _| {
                if event.is_right_click() {
                    window.show_window_menu(event.position());
                }
            })
            .child(
                gpui::canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                    |_, hitbox, window, _| {
                        window.insert_window_control_hitbox(gpui::WindowControlArea::Drag, hitbox);
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(palette.accent)
                    .child("hermorah"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .child(window_control(
                        "titlebar-minimize",
                        "−",
                        gpui::WindowControlArea::Min,
                        palette,
                        |window| window.minimize_window(),
                    ))
                    .child(window_control(
                        "titlebar-maximize",
                        "□",
                        gpui::WindowControlArea::Max,
                        palette,
                        |window| window.zoom_window(),
                    ))
                    .child(window_control(
                        "titlebar-close",
                        "×",
                        gpui::WindowControlArea::Close,
                        palette,
                        |window| window.remove_window(),
                    )),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = desktop_palette(self.config.ui.theme);
        let mut sidebar = div()
            .w(px(260.0))
            .h_full()
            .rounded(px(12.0))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(palette.sidebar)
            .text_color(palette.text)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(palette.accent)
                            .child("hermorah"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.muted)
                            .child("Local agent"),
                    ),
            )
            .child(
                div()
                    .id("new-chat")
                    .p_2()
                    .rounded_md()
                    .bg(palette.accent)
                    .text_color(palette.accent_text)
                    .font_weight(FontWeight::BOLD)
                    .cursor_pointer()
                    .child("+  New session")
                    .on_click(cx.listener(Self::new_chat)),
            )
            .child(div().text_xs().text_color(palette.muted).child("SESSIONS"));
        if self.sessions.is_empty() {
            sidebar = sidebar.child(
                div()
                    .text_sm()
                    .text_color(palette.muted)
                    .child("No saved sessions"),
            );
        } else {
            let mut groups: BTreeMap<String, Vec<(usize, &SessionSummary)>> = BTreeMap::new();
            for (index, session) in self.sessions.iter().enumerate() {
                let workspace = session
                    .workspace
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "general chat".into());
                groups.entry(workspace).or_default().push((index, session));
            }
            for (workspace, sessions) in groups {
                sidebar = sidebar.child(div().text_xs().text_color(palette.muted).child(workspace));
                for (index, session) in sessions {
                    let selected = session.session_id == self.active_session;
                    let short_id = session.session_id.get(..8).unwrap_or(&session.session_id);
                    sidebar = sidebar.child(
                        div()
                            .id(("session", index))
                            .p_2()
                            .rounded_md()
                            .bg(if selected {
                                palette.surface_alt
                            } else {
                                palette.sidebar
                            })
                            .flex()
                            .flex_col()
                            .gap_1()
                            .cursor_pointer()
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .child(div().text_sm().child(short_id.to_string()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(palette.muted)
                                            .child(format_session_date(&session.created_at)),
                                    ),
                            )
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.resume_index(index, cx)),
                            ),
                    );
                }
            }
        }
        sidebar
    }

    fn render_transcript(&self, palette: DesktopPalette) -> impl IntoElement {
        let mut conversation = div().flex().flex_col().gap_3();
        if self.transcript.is_empty() {
            conversation =
                conversation.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_6()
                        .child(
                            div()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::BOLD)
                                .child("Start a conversation"),
                        )
                        .child(div().text_sm().text_color(palette.muted).child(
                            "Ask a question, or choose a workspace to enable project tools.",
                        )),
                );
        } else {
            for entry in self.transcript.entries() {
                conversation = conversation.child(render_transcript_entry(
                    entry,
                    palette,
                    self.collapse_all_tools,
                    self.collapse_all_thinking,
                    self.config.ui.plain_text,
                ));
            }
        }
        conversation
    }
}

#[cfg(feature = "desktop")]
impl Render for DesktopView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = desktop_palette(self.config.ui.theme);
        let workspace_label = self
            .workspace
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "general chat".into());
        let (composer_label, composer_value, send_label) = if self.picking_workspace {
            (
                "WORKSPACE PATH",
                if self.workspace_input.is_empty() {
                    "Choose a folder path".into()
                } else {
                    self.workspace_input.clone()
                },
                "Open workspace",
            )
        } else if self.pending.is_some() {
            (
                "PERMISSION",
                "Permission: choose once, always, or deny".into(),
                "Send",
            )
        } else {
            let markers = self
                .attachments
                .iter()
                .map(|attachment| format!("[{:?}: {}]", attachment.kind, attachment.name))
                .collect::<Vec<_>>()
                .join(" ");
            (
                "MESSAGE",
                if self.input.is_empty() && markers.is_empty() {
                    "> Ask Hermorah…".into()
                } else if markers.is_empty() {
                    format!("> {}", self.input)
                } else {
                    format!("> {} {}", self.input, markers)
                },
                "Send",
            )
        };
        let permission = if let Some(request) = &self.pending {
            div()
                .rounded_md()
                .p_2()
                .border_1()
                .border_color(palette.warning)
                .bg(palette.surface_alt)
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette.warning)
                        .child("Permission required"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child(format!("{} · {}", request.call.name, request.reason)),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(button("Once", cx.listener(Self::once), palette))
                        .child(button("Always", cx.listener(Self::always), palette))
                        .child(button("Deny", cx.listener(Self::deny), palette)),
                )
                .into_any()
        } else {
            div().into_any()
        };
        let status_color = if self.pending.is_some() {
            palette.warning
        } else if self.status == "Error" {
            palette.danger
        } else if self.running {
            palette.accent
        } else {
            palette.success
        };
        let status_text = if self.running {
            format!("⠋ {}", self.status)
        } else {
            self.status.clone()
        };
        div()
            .size_full()
            .p(px(8.0))
            .child(
                div()
                    .size_full()
                    .rounded(px(16.0))
                    .overflow_hidden()
            .flex()
            .flex_col()
            .bg(palette.canvas)
            .text_color(palette.text)
            .child(self.render_titlebar(palette))
            .child(div().w_full().h(px(1.0)).bg(palette.accent))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar(cx))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                    .gap_2()
                    .p_3()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .child(workspace_label.clone()),
                                    )
                                    .child(
                                        div().text_xs().text_color(palette.muted).child(format!(
                                            "{} · Local session",
                                            self.config.model
                                        )),
                                    ),
                            )
                            .child(
                                div()
                                    .id("choose-workspace")
                                    .text_sm()
                                    .text_color(palette.accent)
                                    .cursor_pointer()
                                    .child("Change folder")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.workspace_input = this
                                            .workspace
                                            .as_ref()
                                            .map(|path| path.display().to_string())
                                            .unwrap_or_default();
                                        this.picking_workspace = true;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                div()
                                    .id("toggle-tools")
                                    .text_xs()
                                    .text_color(palette.accent)
                                    .cursor_pointer()
                                    .child("Toggle tool calls")
                                    .on_click(cx.listener(Self::toggle_tool_blocks)),
                            )
                            .child(
                                div()
                                    .id("toggle-thinking")
                                    .text_xs()
                                    .text_color(palette.accent)
                                    .cursor_pointer()
                                    .child("Toggle thinking blocks")
                                    .on_click(cx.listener(Self::toggle_thinking_blocks)),
                            ),
                    )
                    .child(
                        div()
                            .id("conversation-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .p_2()
                            .child(self.render_transcript(palette)),
                    )
                    .child(permission)
                    .child(
                        div()
                            .rounded_lg()
                            .border_1()
                            .border_color(palette.border)
                            .bg(palette.surface_alt)
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.muted)
                                    .child(composer_label),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("composer")
                                            .flex_1()
                                            .track_focus(&self.focus_handle)
                                            .on_key_down(cx.listener(
                                                |this, event: &gpui::KeyDownEvent, _, cx| {
                                                    this.on_key(event, cx);
                                                },
                                            ))
                                            .p_2()
                                            .text_color(palette.text)
                                            .child(composer_value),
                                    )
                                    .child(button(send_label, cx.listener(Self::send), palette)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .child(div().text_xs().text_color(palette.muted).child(
                                        format!("{} · {}", self.config.model, workspace_label),
                                    ))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(palette.muted)
                                            .child("Enter send · Ctrl+E editor · Ctrl+R search · Ctrl+Z undo · Esc interrupt"),
                                    ),
                            ),
                    )
                    .child(div().w_full().h(px(1.0)).bg(palette.accent))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(status_color)
                                    .child(status_text),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.muted)
                                    .child("Shared runtime · local sessions"),
                            ),
                    ),
                )
            )
            )
    }
}

#[cfg(feature = "desktop")]
fn desktop_markdown_highlight(
    kind: MarkdownLineKind,
    markdown: MarkdownStyle,
    palette: DesktopPalette,
    base_color: Rgba,
) -> HighlightStyle {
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
    let mut highlight = HighlightStyle::from(color);
    if matches!(
        kind,
        MarkdownLineKind::Heading(_) | MarkdownLineKind::TableHead
    ) || markdown.bold
    {
        highlight.font_weight = Some(FontWeight::BOLD);
    }
    if markdown.italic || kind == MarkdownLineKind::Quote {
        highlight.font_style = Some(FontStyle::Italic);
    }
    if markdown.link {
        highlight.underline = Some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(palette.accent.into()),
            wavy: false,
        });
    }
    if markdown.strike {
        highlight.strikethrough = Some(StrikethroughStyle {
            thickness: px(1.0),
            color: Some(color.into()),
        });
    }
    highlight
}

#[cfg(feature = "desktop")]
fn render_desktop_markdown(text: &str, palette: DesktopPalette) -> Div {
    let mut content = div().flex().flex_col().gap_1();
    let lines = parse_markdown(text);
    if lines.is_empty() {
        return content.child(div().child(text.to_string()));
    }
    for line in lines {
        let kind = line.kind;
        if kind == MarkdownLineKind::Blank {
            content = content.child(div().h(px(6.0)));
            continue;
        }
        let mut value = line.prefix.clone();
        let mut highlights = Vec::new();
        if !line.prefix.is_empty() {
            let prefix_color = match kind {
                MarkdownLineKind::Heading(_) => palette.heading,
                MarkdownLineKind::ListItem
                | MarkdownLineKind::TableHead
                | MarkdownLineKind::Rule => palette.accent,
                MarkdownLineKind::CodeBlock => palette.icon_mint,
                MarkdownLineKind::Quote => palette.icon_gold,
                _ => palette.muted,
            };
            highlights.push((
                0..value.len(),
                desktop_markdown_highlight(kind, MarkdownStyle::default(), palette, prefix_color),
            ));
        }
        for span in line.spans {
            let start = value.len();
            value.push_str(&span.text);
            highlights.push((
                start..value.len(),
                desktop_markdown_highlight(kind, span.style, palette, palette.text),
            ));
        }
        let mut rendered = div()
            .flex()
            .flex_col()
            .text_size(px(match kind {
                MarkdownLineKind::Heading(1) => 20.0,
                MarkdownLineKind::Heading(2) => 17.0,
                MarkdownLineKind::Heading(_) => 15.0,
                _ => 14.0,
            }))
            .text_color(palette.text);
        if kind == MarkdownLineKind::CodeBlock {
            rendered = rendered.bg(palette.surface_alt).rounded_md().p_2();
        }
        if value.is_empty() {
            value.push(' ');
        }
        rendered = rendered.child(StyledText::new(value).with_highlights(highlights));
        content = content.child(rendered);
    }
    content
}

#[cfg(feature = "desktop")]
fn render_transcript_entry(
    entry: &TranscriptEntry,
    palette: DesktopPalette,
    collapsed_tools: bool,
    collapsed_thinking: bool,
    plain: bool,
) -> impl IntoElement {
    let mut card = div().flex().flex_col().gap_1().p_2();
    match entry {
        TranscriptEntry::User { text } => {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(palette.user).child("YOU"))
                    .child(if plain {
                        div().text_sm().child(text.clone()).into_any()
                    } else {
                        render_desktop_markdown(text, palette).into_any()
                    }),
            );
        }
        TranscriptEntry::Assistant { text } => {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(palette.accent).child("HERMORAH"))
                    .child(if plain {
                        div().text_sm().child(text.clone()).into_any()
                    } else {
                        render_desktop_markdown(text, palette).into_any()
                    }),
            );
        }
        TranscriptEntry::Thinking { text, .. } => {
            let collapsed = collapsed_thinking;
            let mut thinking = div().flex().flex_col().gap_1().child(
                div()
                    .text_xs()
                    .text_color(palette.muted)
                    .child(if collapsed {
                        "THINKING · COLLAPSED"
                    } else {
                        "THINKING"
                    }),
            );
            if !collapsed {
                thinking = thinking.child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child(text.clone()),
                );
            }
            card = card.child(thinking);
        }
        TranscriptEntry::Tool {
            name,
            arguments,
            result,
            ..
        } => {
            let collapsed = collapsed_tools;
            let status = match result {
                Some(result) if result.success => "OK",
                Some(_) => "ERROR",
                None => "RUNNING",
            };
            let mut tool = div().flex().flex_col().gap_1().child(
                div()
                    .text_xs()
                    .text_color(palette.muted)
                    .child(if collapsed {
                        format!("TOOL · {name} · {status} · COLLAPSED")
                    } else {
                        format!("TOOL · {name}")
                    }),
            );
            if !collapsed {
                tool = tool.child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child(arguments.clone()),
                );
            }
            card = card.rounded_md().bg(palette.surface_alt).child(tool);
            if !collapsed {
                if let Some(result) = result {
                    card = card.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if result.success {
                                        palette.success
                                    } else {
                                        palette.danger
                                    })
                                    .child(if result.success {
                                        "RESULT · OK"
                                    } else {
                                        "RESULT · ERROR"
                                    }),
                            )
                            .child(div().text_sm().child(result.content.clone())),
                    );
                    if let Some(diff) = &result.diff {
                        card = card.child(
                            div()
                                .text_sm()
                                .text_color(palette.muted)
                                .child(diff.clone()),
                        );
                    }
                }
            }
        }
        TranscriptEntry::Permission { request } => {
            card = card
                .rounded_md()
                .border_1()
                .border_color(palette.warning)
                .bg(palette.surface_alt)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.warning)
                                .child("PERMISSION REQUIRED"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .child(format!("{} · {}", request.call.name, request.reason)),
                        ),
                );
            if let Some(preview) = &request.preview {
                card = card.child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child(preview.clone()),
                );
            }
        }
        TranscriptEntry::Notice { text } => {
            card = card.child(
                div()
                    .text_sm()
                    .text_color(palette.muted)
                    .child(text.clone()),
            );
        }
        TranscriptEntry::Error { text } => {
            card = card
                .rounded_md()
                .border_1()
                .border_color(palette.danger)
                .bg(palette.surface_alt)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_xs().text_color(palette.danger).child("ERROR"))
                        .child(div().text_sm().child(text.clone())),
                );
        }
    }
    card
}

#[cfg(feature = "desktop")]
fn configured_desktop_action(event: &gpui::KeyDownEvent, config: &Config) -> Option<&'static str> {
    let mut parts = Vec::new();
    if event.keystroke.modifiers.control {
        parts.push("ctrl");
    }
    if event.keystroke.modifiers.alt {
        parts.push("alt");
    }
    if event.keystroke.modifiers.shift {
        parts.push("shift");
    }
    parts.push(event.keystroke.key.as_str());
    let name = parts.join("-");
    desktop_action_for_name(&name, config)
}

#[cfg(feature = "desktop")]
fn desktop_action_for_name(name: &str, config: &Config) -> Option<&'static str> {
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
        let configured = config
            .ui
            .keybindings
            .get(*action)
            .is_some_and(|binding| binding == name);
        configured || default_desktop_binding(action).is_some_and(|binding| binding == name)
    })
}

#[cfg(feature = "desktop")]
fn default_desktop_binding(action: &str) -> Option<&'static str> {
    match action {
        "quit" => Some("ctrl+q"),
        "paste" => Some("ctrl+v"),
        "undo" => Some("ctrl+z"),
        "history_previous" => Some("ctrl+p"),
        "history_next" => Some("ctrl+n"),
        "search" => Some("ctrl+r"),
        "editor" => Some("ctrl+e"),
        "toggle_tools" => Some("ctrl+o"),
        "toggle_thinking" => Some("ctrl+t"),
        _ => None,
    }
}

#[cfg(feature = "desktop")]
fn format_session_date(value: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|date| date.format("%b %d · %H:%M").to_string())
        .unwrap_or_else(|_| value.to_string())
}

#[cfg(feature = "desktop")]
fn window_control(
    id: &'static str,
    label: &'static str,
    area: gpui::WindowControlArea,
    palette: DesktopPalette,
    action: impl Fn(&mut Window) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(28.0))
        .w(px(32.0))
        .rounded_md()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(palette.text)
        .child(label)
        .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            action(window);
        })
        .child(
            gpui::canvas(
                |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                move |_, hitbox, window, _| {
                    window.insert_window_control_hitbox(area, hitbox);
                },
            )
            .absolute()
            .size_full(),
        )
}

#[cfg(feature = "desktop")]
fn button(
    label: &str,
    listener: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    palette: DesktopPalette,
) -> impl IntoElement {
    div()
        .id(label.to_string())
        .p_3()
        .rounded_md()
        .bg(palette.accent)
        .text_color(palette.accent_text)
        .font_weight(FontWeight::BOLD)
        .cursor_pointer()
        .child(label.to_string())
        .on_click(listener)
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use super::*;

    #[test]
    fn default_and_custom_desktop_bindings_are_discoverable() {
        let mut config = Config::fresh();
        assert_eq!(desktop_action_for_name("ctrl+q", &config), Some("quit"));
        assert_eq!(
            desktop_action_for_name("ctrl+o", &config),
            Some("toggle_tools")
        );
        assert_eq!(
            desktop_action_for_name("ctrl+t", &config),
            Some("toggle_thinking")
        );

        config.ui.keybindings.insert("quit".into(), "f2".into());
        assert_eq!(desktop_action_for_name("f2", &config), Some("quit"));
        assert_eq!(desktop_action_for_name("ctrl+q", &config), Some("quit"));
        assert_eq!(desktop_action_for_name("ctrl+x", &config), None);
    }
}
