use crate::config::Config;
use crate::session::SessionStore;
use std::path::PathBuf;

#[cfg(feature = "desktop")]
use crate::config::UiTheme;
#[cfg(feature = "desktop")]
use crate::presentation::{Transcript, TranscriptEntry};
#[cfg(feature = "desktop")]
use crate::runtime::{AgentRuntime, ChannelPermissionDriver};
#[cfg(feature = "desktop")]
use crate::session::SessionSummary;
#[cfg(feature = "desktop")]
use crate::types::{Event, PermissionRequest, PermissionResponse};
#[cfg(feature = "desktop")]
use std::sync::Arc;
#[cfg(feature = "desktop")]
use tokio::sync::mpsc;

#[cfg(feature = "desktop")]
use gpui::prelude::*;
#[cfg(feature = "desktop")]
use gpui::{
    div, px, rgb, size, App, Bounds, ClickEvent, Context, FocusHandle, FontWeight, IntoElement,
    Render, Rgba, Task, Window, WindowBounds, WindowOptions,
};
#[cfg(feature = "desktop")]
use gpui_platform::application;

#[cfg(not(feature = "desktop"))]
pub async fn run(
    _config: Config,
    _workspace: Option<PathBuf>,
    _store: SessionStore,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("Hermorah desktop requires the `desktop` Cargo feature.");
    println!("Build with: cargo run --features desktop -- desktop");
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
                ..Default::default()
            },
            move |window, cx| {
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
    surface: Rgba,
    surface_alt: Rgba,
    border: Rgba,
    text: Rgba,
    muted: Rgba,
    accent: Rgba,
    accent_text: Rgba,
    user: Rgba,
    danger: Rgba,
    warning: Rgba,
    success: Rgba,
}

#[cfg(feature = "desktop")]
fn desktop_palette(theme: UiTheme) -> DesktopPalette {
    match theme {
        UiTheme::Dark => DesktopPalette {
            canvas: rgb(0x0f172a),
            sidebar: rgb(0x111827),
            surface: rgb(0x1e293b),
            surface_alt: rgb(0x172033),
            border: rgb(0x334155),
            text: rgb(0xf8fafc),
            muted: rgb(0x94a3b8),
            accent: rgb(0xc084fc),
            accent_text: rgb(0x2e1065),
            user: rgb(0x4c1d95),
            danger: rgb(0xf87171),
            warning: rgb(0xfbbf24),
            success: rgb(0x34d399),
        },
        UiTheme::Light => DesktopPalette {
            canvas: rgb(0xf8fafc),
            sidebar: rgb(0xf1f5f9),
            surface: rgb(0xffffff),
            surface_alt: rgb(0xf8fafc),
            border: rgb(0xcbd5e1),
            text: rgb(0x0f172a),
            muted: rgb(0x64748b),
            accent: rgb(0x7e22ce),
            accent_text: rgb(0xffffff),
            user: rgb(0xf3e8ff),
            danger: rgb(0xb91c1c),
            warning: rgb(0xb45309),
            success: rgb(0x15803d),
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
    active_session: String,
    input: String,
    workspace_input: String,
    picking_workspace: bool,
    pending: Option<PermissionRequest>,
    running: bool,
    status: String,
    focus_handle: FocusHandle,
    _events_task: Task<()>,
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
                    this.handle_event(event);
                    cx.notify();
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
            active_session,
            input: String::new(),
            workspace_input: String::new(),
            picking_workspace: false,
            pending: None,
            running: false,
            status: "Ready".into(),
            focus_handle: cx.focus_handle(),
            _events_task: events_task,
        }
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::MessageDelta { text } => self.transcript.assistant_delta(&text),
            Event::ToolStarted { call } => self.transcript.tool_started(&call),
            Event::ToolFinished { result } => self.transcript.tool_finished(&result),
            Event::PermissionRequested { request } => {
                self.pending = Some(request.clone());
                self.status = "Permission required".into();
                self.transcript.permission(request);
            }
            Event::PermissionChanged { rule } => {
                self.transcript
                    .notice(format!("Permission rule added: {rule}"));
            }
            Event::TurnFinished { cancelled } => {
                self.running = false;
                self.status = if cancelled { "Interrupted" } else { "Ready" }.into();
                self.transcript.finish();
                self.sessions = self.store.list().unwrap_or_default();
            }
            Event::Error { message } => {
                self.running = false;
                self.transcript.error(message);
                self.status = "Error".into();
            }
            Event::Info { message } => self.transcript.notice(message),
        }
    }

    fn send(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.picking_workspace {
            self.choose_workspace(cx);
        } else {
            self.submit(cx);
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.pending.is_some() || self.running || self.input.trim().is_empty() {
            return;
        }
        let input = self.input.clone();
        self.input.clear();
        self.transcript.user(input.clone());
        self.running = true;
        self.status = "Agent turn running…".into();
        let runtime = self.runtime.clone();
        let driver = self.driver.clone();
        tokio::spawn(async move {
            runtime.run(&input, driver.as_ref()).await;
        });
        cx.notify();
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
                self.status = "New chat ready".into();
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
                self.workspace = Some(path.clone());
                self.picking_workspace = false;
                self.workspace_input.clear();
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
                        self.status = "Workspace selected".into();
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
            self.status = format!("Permission decision: {response:?}");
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
                self.transcript = Transcript::new();
                self.transcript
                    .notice(format!("Resumed session {}.", session.session_id));
                self.status = "Session resumed".into();
            }
            Err(error) => self.transcript.error(format!("Error: {error}")),
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &gpui::KeyDownEvent, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            match event.keystroke.key.as_str() {
                "1" | "enter" => self.approve(PermissionResponse::Once, cx),
                "2" => self.approve(PermissionResponse::Always, cx),
                "3" | "escape" => self.approve(PermissionResponse::Deny, cx),
                _ => {}
            }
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
                } else {
                    self.input.pop();
                }
                cx.notify();
            }
            "escape" => {
                if self.running {
                    self.runtime.cancel();
                    self.status = "Interrupt requested".into();
                }
                cx.notify();
            }
            _ => {
                if let Some(text) = &event.keystroke.key_char {
                    if self.picking_workspace {
                        self.workspace_input.push_str(text);
                    } else {
                        self.input.push_str(text);
                    }
                    cx.notify();
                }
            }
        }
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = desktop_palette(self.config.ui.theme);
        let mut sidebar = div()
            .w(px(280.0))
            .h_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(palette.sidebar)
            .text_color(palette.text)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(palette.accent).child("HERMORAH"))
                    .child(div().text_size(px(20.0)).child("Local agent"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.muted)
                            .child("One runtime · two interfaces"),
                    ),
            )
            .child(
                div()
                    .id("new-chat")
                    .p_3()
                    .rounded_md()
                    .bg(palette.accent)
                    .text_color(palette.accent_text)
                    .font_weight(FontWeight::BOLD)
                    .cursor_pointer()
                    .child("New chat")
                    .on_click(cx.listener(Self::new_chat)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(palette.muted)
                    .child("RECENT SESSIONS"),
            );
        for (index, session) in self.sessions.iter().enumerate() {
            let selected = session.session_id == self.active_session;
            let short_id = session.session_id.get(..8).unwrap_or(&session.session_id);
            let workspace = session
                .workspace
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "general chat".into());
            sidebar = sidebar.child(
                div()
                    .id(("session", index))
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(palette.border)
                    .bg(if selected {
                        palette.surface_alt
                    } else {
                        palette.surface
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
                    .child(div().text_xs().text_color(palette.muted).child(workspace))
                    .on_click(cx.listener(move |this, _, _, cx| this.resume_index(index, cx))),
            );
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
                conversation = conversation.child(render_transcript_entry(entry, palette));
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
            (
                "MESSAGE",
                if self.input.is_empty() {
                    "> Ask Hermorah…".into()
                } else {
                    format!("> {}", self.input)
                },
                "Send",
            )
        };
        let permission = if let Some(request) = &self.pending {
            div()
                .rounded_lg()
                .p_3()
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
        div()
            .size_full()
            .flex()
            .flex_row()
            .bg(palette.canvas)
            .text_color(palette.text)
            .child(self.render_sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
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
                                            .text_xs()
                                            .text_color(palette.muted)
                                            .child("CONVERSATION"),
                                    )
                                    .child(div().text_sm().child(format!(
                                        "{} · {}",
                                        self.config.model, workspace_label
                                    ))),
                            )
                            .child(
                                div()
                                    .id("choose-workspace")
                                    .p_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(palette.border)
                                    .cursor_pointer()
                                    .child("Choose workspace")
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
                            .flex_1()
                            .overflow_hidden()
                            .rounded_lg()
                            .border_1()
                            .border_color(palette.border)
                            .bg(palette.surface)
                            .p_4()
                            .child(self.render_transcript(palette)),
                    )
                    .child(permission)
                    .child(
                        div()
                            .rounded_lg()
                            .border_1()
                            .border_color(palette.accent)
                            .bg(palette.surface_alt)
                            .p_3()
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
                                            .p_3()
                                            .rounded_md()
                                            .bg(palette.canvas)
                                            .text_color(palette.text)
                                            .child(composer_value),
                                    )
                                    .child(button(send_label, cx.listener(Self::send), palette)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(status_color)
                                    .child(self.status.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.muted)
                                    .child("Enter to send · Esc to interrupt"),
                            ),
                    ),
            )
    }
}

#[cfg(feature = "desktop")]
fn render_transcript_entry(entry: &TranscriptEntry, palette: DesktopPalette) -> impl IntoElement {
    let mut card = div()
        .rounded_lg()
        .p_3()
        .border_1()
        .border_color(palette.border)
        .bg(palette.surface_alt);
    match entry {
        TranscriptEntry::User { text } => {
            card = card.bg(palette.user).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(palette.accent).child("YOU"))
                    .child(div().child(text.clone())),
            );
        }
        TranscriptEntry::Assistant { text } => {
            card = card.bg(palette.surface).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(palette.accent).child("HERMORAH"))
                    .child(div().child(text.clone())),
            );
        }
        TranscriptEntry::Tool {
            name,
            arguments,
            result,
            ..
        } => {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.muted)
                            .child(format!("TOOL · {name}")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.muted)
                            .child(arguments.clone()),
                    ),
            );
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
        TranscriptEntry::Permission { request } => {
            card = card.border_color(palette.warning).child(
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
            card = card.bg(palette.canvas).border_color(palette.canvas).child(
                div()
                    .text_sm()
                    .text_color(palette.muted)
                    .child(text.clone()),
            );
        }
        TranscriptEntry::Error { text } => {
            card = card.border_color(palette.danger).child(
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
fn format_session_date(value: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|date| date.format("%b %d · %H:%M").to_string())
        .unwrap_or_else(|_| value.to_string())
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
