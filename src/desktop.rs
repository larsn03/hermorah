use crate::config::Config;
use crate::session::SessionStore;
use std::path::PathBuf;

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
    div, px, rgb, size, App, Bounds, ClickEvent, Context, FocusHandle, IntoElement, Render, Task,
    Window, WindowBounds, WindowOptions,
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
        let bounds = Bounds::centered(None, size(px(1100.0), px(760.0)), cx);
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
struct DesktopView {
    config: Config,
    workspace: Option<PathBuf>,
    store: SessionStore,
    runtime: Arc<AgentRuntime>,
    driver: Arc<ChannelPermissionDriver>,
    permission_responses: mpsc::UnboundedSender<PermissionResponse>,
    events_tx: mpsc::UnboundedSender<Event>,
    sessions: Vec<SessionSummary>,
    transcript: String,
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
        Self {
            config,
            workspace,
            store,
            runtime,
            driver,
            permission_responses,
            events_tx,
            sessions,
            transcript: String::from("✦ hermorah — desktop\n\n"),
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
            Event::MessageDelta { text } => self.transcript.push_str(&text),
            Event::ToolStarted { call } => {
                self.transcript
                    .push_str(&format!("\n[tool] {} {}\n", call.name, call.arguments));
            }
            Event::ToolFinished { result } => {
                self.transcript.push_str(&format!(
                    "\n[tool result: {}] {}\n",
                    if result.success {
                        "ok"
                    } else {
                        "blocked/error"
                    },
                    result.content
                ));
            }
            Event::PermissionRequested { request } => {
                self.pending = Some(request.clone());
                self.status = "Permission required".into();
                self.transcript.push_str(&format!(
                    "\nPermission requested: {} ({})\n",
                    request.call.name, request.reason
                ));
            }
            Event::PermissionChanged { rule } => {
                self.transcript
                    .push_str(&format!("Permission rule added: {rule}\n"));
            }
            Event::TurnFinished { cancelled } => {
                self.running = false;
                self.status = if cancelled { "Interrupted" } else { "Ready" }.into();
                self.sessions = self.store.list().unwrap_or_default();
            }
            Event::Error { message } => {
                self.running = false;
                self.transcript.push_str(&format!("Error: {message}\n"));
                self.status = "Error".into();
            }
            Event::Info { message } => self.transcript.push_str(&message),
        }
        if self.transcript.chars().count() > 60_000 {
            let count = self.transcript.chars().count();
            self.transcript = self.transcript.chars().skip(count - 40_000).collect();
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
        self.transcript.push_str(&format!("You: {input}\n"));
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
                self.runtime = Arc::new(runtime);
                self.transcript = String::from("✦ hermorah — new chat\n\n");
                self.status = "New chat ready".into();
            }
            Err(error) => self.transcript.push_str(&format!("Error: {error}\n")),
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
                        self.runtime = Arc::new(runtime);
                        self.transcript = format!("✦ hermorah — workspace {}\n\n", path.display());
                        self.status = "Workspace selected".into();
                    }
                    Err(error) => self.transcript.push_str(&format!("Error: {error}\n")),
                }
            }
            Err(error) => self
                .transcript
                .push_str(&format!("Workspace error: {error}\n")),
        }
        cx.notify();
    }

    fn approve(&mut self, response: PermissionResponse, cx: &mut Context<Self>) {
        if self.pending.take().is_some() {
            let _ = self.permission_responses.send(response);
            self.status = format!("Permission decision: {response:?}");
            self.transcript
                .push_str(&format!("Permission: {response:?}\n"));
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
                self.transcript = format!("Resumed session {}.\n\n", session.session_id);
                self.status = "Session resumed".into();
            }
            Err(error) => self.transcript.push_str(&format!("Error: {error}\n")),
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
        let mut sidebar = div()
            .w(px(250.0))
            .h_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(0x17202a))
            .text_color(rgb(0xe6edf3))
            .child(div().text_xl().child("✦ hermorah"))
            .child(
                div()
                    .id("new-chat")
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0x2d3748))
                    .cursor_pointer()
                    .child("New chat")
                    .on_click(cx.listener(Self::new_chat)),
            )
            .child(div().text_sm().child("Recent sessions"));
        for (index, session) in self.sessions.iter().enumerate() {
            sidebar = sidebar.child(
                div()
                    .id(("session", index))
                    .p_2()
                    .cursor_pointer()
                    .child(format!(
                        "{}  {}",
                        session.session_id.get(..8).unwrap_or(&session.session_id),
                        session.created_at
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| this.resume_index(index, cx))),
            );
        }
        sidebar
    }
}

#[cfg(feature = "desktop")]
impl Render for DesktopView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace_label = self
            .workspace
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "general chat".into());
        let composer = if self.picking_workspace {
            format!("Workspace path: {}", self.workspace_input)
        } else if self.pending.is_some() {
            "Permission: choose once, always, or deny".into()
        } else {
            format!("> {}", self.input)
        };
        let permission = if self.pending.is_some() {
            div()
                .flex()
                .flex_row()
                .gap_2()
                .p_2()
                .child(button("Once", cx.listener(Self::once)))
                .child(button("Always", cx.listener(Self::always)))
                .child(button("Deny", cx.listener(Self::deny)))
                .into_any()
        } else {
            div().into_any()
        };
        div()
            .size_full()
            .flex()
            .flex_row()
            .bg(rgb(0x0d1117))
            .text_color(rgb(0xe6edf3))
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
                            .child(format!("{}  |  {}", self.config.model, workspace_label))
                            .child(
                                div()
                                    .id("choose-workspace")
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
                            .p_2()
                            .bg(rgb(0x161b22))
                            .child(if self.transcript.is_empty() {
                                "Start a conversation.".into()
                            } else {
                                self.transcript.clone()
                            }),
                    )
                    .child(permission)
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
                                    .bg(rgb(0x21262d))
                                    .child(composer),
                            )
                            .child(button(
                                if self.picking_workspace {
                                    "Open workspace"
                                } else {
                                    "Send"
                                },
                                cx.listener(Self::send),
                            )),
                    )
                    .child(div().text_sm().child(self.status.clone())),
            )
    }
}

#[cfg(feature = "desktop")]
fn button(
    label: &str,
    listener: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(label.to_string())
        .p_2()
        .rounded_md()
        .bg(rgb(0x2d3748))
        .cursor_pointer()
        .child(label.to_string())
        .on_click(listener)
}
