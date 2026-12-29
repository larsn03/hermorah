use crate::background::BackgroundSupervisor;
use crate::checkpoints::CheckpointStore;
use crate::config::PermissionMode;
use crate::config::{Config, ConfigError};
use crate::hooks::HookRegistry;
use crate::invocation::InvocationOptions;
use crate::mcp::McpRegistry;
use crate::permissions::{evaluate_with_mode, resolve_path_any, rule_for_call, GateDecision};
use crate::provider::{builtin_tool_schemas, ProviderClient};
use crate::session::{SessionData, SessionError, SessionStore};
use crate::skills::SkillRegistry;
use crate::tools::{execute_tool, preview_call};
use crate::types::{
    Attachment, Event, Message, PermissionRequest, PermissionResponse, ToolCall, ToolResult,
};
use crate::workspace::Workspace;
use async_trait::async_trait;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use thiserror::Error;
use tokio::sync::{mpsc::UnboundedSender, Mutex, RwLock};

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("session error: {0}")]
    Session(#[from] SessionError),
}

/// A frontend supplies the interactive part of the permission gate. The agent
/// core remains responsible for policy, persistence, and tool execution.
#[async_trait]
pub trait PermissionDriver: Send + Sync {
    async fn request(&self, request: PermissionRequest) -> PermissionResponse;

    fn interactive(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AlwaysPermission;

#[async_trait]
impl PermissionDriver for AlwaysPermission {
    async fn request(&self, _request: PermissionRequest) -> PermissionResponse {
        PermissionResponse::Always
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NonInteractive;

#[async_trait]
impl PermissionDriver for NonInteractive {
    async fn request(&self, _request: PermissionRequest) -> PermissionResponse {
        PermissionResponse::Deny
    }

    fn interactive(&self) -> bool {
        false
    }
}

/// A small channel-backed driver used by both graphical frontends. There is at
/// most one outstanding permission request in the serialized agent turn.
pub struct ChannelPermissionDriver {
    responses: Mutex<tokio::sync::mpsc::UnboundedReceiver<PermissionResponse>>,
}

impl ChannelPermissionDriver {
    pub fn new() -> (Self, UnboundedSender<PermissionResponse>) {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        (
            Self {
                responses: Mutex::new(receiver),
            },
            sender,
        )
    }
}

#[async_trait]
impl PermissionDriver for ChannelPermissionDriver {
    async fn request(&self, _request: PermissionRequest) -> PermissionResponse {
        self.responses
            .lock()
            .await
            .recv()
            .await
            .unwrap_or(PermissionResponse::Deny)
    }
}

pub struct AgentRuntime {
    config: RwLock<Config>,
    workspace: Option<PathBuf>,
    additional_workspaces: StdRwLock<Vec<PathBuf>>,
    store: SessionStore,
    session: SessionData,
    provider: ProviderClient,
    events: UnboundedSender<Event>,
    messages: Mutex<Vec<Message>>,
    turn_lock: Mutex<()>,
    cancelled: AtomicBool,
    next_request_id: AtomicU64,
    plan_mode: bool,
    invocation: InvocationOptions,
    skills: SkillRegistry,
    mcp: Mutex<McpRegistry>,
    background: BackgroundSupervisor,
    checkpoints: CheckpointStore,
    hooks: HookRegistry,
}

impl AgentRuntime {
    pub fn start(
        config: Config,
        workspace: Option<PathBuf>,
        store: SessionStore,
        events: UnboundedSender<Event>,
    ) -> Result<Self, RuntimeError> {
        let session = store.start(workspace.as_deref(), &config.model)?;
        Ok(Self::from_session(
            config, workspace, store, session, events, false,
        ))
    }

    pub fn resume(
        mut config: Config,
        workspace: Option<PathBuf>,
        store: SessionStore,
        session_id: &str,
        events: UnboundedSender<Event>,
    ) -> Result<Self, RuntimeError> {
        let session = store.load(session_id)?;
        config.model = session.model.clone();
        let workspace = workspace.or_else(|| session.workspace.clone());
        Ok(Self::from_session(
            config, workspace, store, session, events, false,
        ))
    }

    pub fn planning(
        config: Config,
        workspace: Option<PathBuf>,
        store: SessionStore,
        events: UnboundedSender<Event>,
    ) -> Result<Self, RuntimeError> {
        let session = store.start(workspace.as_deref(), &config.model)?;
        Ok(Self::from_session(
            config, workspace, store, session, events, true,
        ))
    }

    fn from_session(
        config: Config,
        workspace: Option<PathBuf>,
        store: SessionStore,
        session: SessionData,
        events: UnboundedSender<Event>,
        plan_mode: bool,
    ) -> Self {
        let messages = session.messages.clone();
        let skills = SkillRegistry::discover(workspace.as_deref());
        let mcp = McpRegistry::new(config.mcp.clone(), workspace.clone());
        let background = BackgroundSupervisor::new(events.clone());
        let checkpoints = CheckpointStore::new(crate::state::state_dir().join("checkpoints"));
        let hooks = HookRegistry::discover(workspace.as_deref());
        Self {
            config: RwLock::new(config),
            additional_workspaces: StdRwLock::new(session.additional_workspaces.clone()),
            workspace,
            store,
            session,
            provider: ProviderClient::new(),
            events,
            messages: Mutex::new(messages),
            turn_lock: Mutex::new(()),
            cancelled: AtomicBool::new(false),
            next_request_id: AtomicU64::new(1),
            plan_mode,
            invocation: InvocationOptions::default(),
            skills,
            mcp: Mutex::new(mcp),
            background,
            checkpoints,
            hooks,
        }
    }

    pub fn set_invocation_options(&mut self, options: InvocationOptions) {
        self.invocation = options;
    }

    pub fn session_id(&self) -> &str {
        &self.session.session_id
    }

    pub fn background(&self) -> &BackgroundSupervisor {
        &self.background
    }

    pub fn checkpoints(&self) -> &CheckpointStore {
        &self.checkpoints
    }

    pub fn restore_checkpoint(&self, id: &str) -> Result<PathBuf, String> {
        let checkpoint = self
            .checkpoints
            .get(id)
            .map_err(|error| error.to_string())?;
        let roots: Vec<PathBuf> = self
            .workspace
            .iter()
            .cloned()
            .chain(
                self.additional_workspaces
                    .read()
                    .expect("workspace lock")
                    .iter()
                    .cloned(),
            )
            .collect();
        let root_refs: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
        crate::permissions::resolve_path_any(&root_refs, &checkpoint.path.to_string_lossy())
            .map_err(|error| error.to_string())?;
        self.checkpoints
            .restore(id)
            .map_err(|error| error.to_string())
    }

    pub fn workspace(&self) -> Option<&PathBuf> {
        self.workspace.as_ref()
    }

    pub fn additional_workspaces(&self) -> Vec<PathBuf> {
        self.additional_workspaces
            .read()
            .expect("workspace lock")
            .clone()
    }

    pub fn add_workspace(&self, path: &Path) -> Result<(), String> {
        let path =
            crate::workspace::canonicalize_directory(path).map_err(|error| error.to_string())?;
        let mut roots = self
            .additional_workspaces
            .write()
            .map_err(|_| "workspace lock is poisoned".to_string())?;
        if !roots.contains(&path) {
            roots.push(path.clone());
        }
        self.store
            .append_metadata(
                &self.session,
                crate::session::SessionMetadata {
                    additional_workspaces: roots.clone(),
                    ..crate::session::SessionMetadata::default()
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn with_workspace(
        config: Config,
        workspace: Workspace,
        store: SessionStore,
        events: UnboundedSender<Event>,
    ) -> Result<Self, RuntimeError> {
        let session = store.start_with_metadata(
            workspace.primary.as_deref(),
            &config.model,
            crate::session::SessionMetadata {
                additional_workspaces: workspace.additional.clone(),
                ..crate::session::SessionMetadata::default()
            },
        )?;
        Ok(Self::from_session(
            config,
            workspace.primary,
            store,
            session,
            events,
            false,
        ))
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub async fn config(&self) -> Config {
        self.config.read().await.clone()
    }

    pub async fn set_config(&self, config: Config) {
        *self.config.write().await = config;
    }

    pub async fn messages(&self) -> Vec<Message> {
        self.messages.lock().await.clone()
    }

    /// Run one user turn. Provider and tool errors are emitted as events so a
    /// frontend can keep its event loop alive and show the error to the user.
    pub async fn run(&self, input: &str, driver: &dyn PermissionDriver) {
        self.run_with_attachments(input, Vec::new(), driver).await;
    }

    pub async fn run_with_attachments(
        &self,
        input: &str,
        attachments: Vec<Attachment>,
        driver: &dyn PermissionDriver,
    ) {
        let _turn = self.turn_lock.lock().await;
        self.cancelled.store(false, Ordering::SeqCst);
        let session_hook = self
            .hooks
            .run_event(
                "session",
                &serde_json::json!({"session_id": self.session.session_id, "workspace": self.workspace}),
            )
            .await;
        let session_outcome = match session_hook {
            Ok(outcome) => outcome,
            Err(error) => {
                self.emit_error(&format!("Session hook error: {error}"));
                self.finish(false);
                return;
            }
        };
        if let Some(outcome) = session_outcome {
            if outcome.decision == crate::hooks::HookDecision::Deny {
                self.emit_error(&format!(
                    "Session hook denied the turn{}",
                    outcome.message.unwrap_or_default()
                ));
                self.finish(false);
                return;
            }
            if let Some(message) = outcome.message {
                let _ = self.events.send(Event::Info { message });
            }
        }
        let mut user = Message::user(input);
        user.attachments = attachments;
        {
            let mut messages = self.messages.lock().await;
            messages.push(user.clone());
        }
        if let Err(error) = self.store.append_message(&self.session, &user) {
            self.emit_error(&format!("could not save user message: {error}"));
            self.finish(false);
            return;
        }

        let max_turns = {
            let config = self.config.read().await;
            self.invocation.max_turns.unwrap_or(config.agent.max_turns)
        };
        for _ in 0..max_turns {
            if self.cancelled.load(Ordering::SeqCst) {
                self.finish(true);
                return;
            }
            let (provider, model) = {
                let config = self.config.read().await;
                let selected_model = self
                    .invocation
                    .model
                    .clone()
                    .unwrap_or_else(|| config.model.clone());
                match config.provider_for_model(&selected_model) {
                    Ok((provider, model)) => (provider.clone(), model.clone()),
                    Err(error) => {
                        self.emit_error(&error.to_string());
                        self.finish(false);
                        return;
                    }
                }
            };
            let mcp_errors = self.mcp.lock().await.refresh().await;
            for error in mcp_errors {
                self.emit_error(&error);
            }
            let tools = self.available_tools().await;
            let history = self.provider_history().await;
            let output = match self
                .provider
                .chat_with_tools(&provider, &model, &history, &tools, &self.events)
                .await
            {
                Ok(output) => output,
                Err(error) => {
                    self.emit_error(&error.to_string());
                    self.finish(false);
                    return;
                }
            };
            let mut assistant = Message::assistant(output.content, output.tool_calls.clone());
            assistant.reasoning = output.reasoning;
            {
                let mut messages = self.messages.lock().await;
                messages.push(assistant.clone());
            }
            if let Err(error) = self.store.append_message(&self.session, &assistant) {
                self.emit_error(&format!("could not save assistant message: {error}"));
            }
            if output.tool_calls.is_empty() {
                self.finish(false);
                return;
            }
            for call in output.tool_calls {
                if self.cancelled.load(Ordering::SeqCst) {
                    self.finish(true);
                    return;
                }
                let result = self.execute_call(&call, driver).await;
                let tool_message = Message::tool(&call, &result);
                {
                    let mut messages = self.messages.lock().await;
                    messages.push(tool_message.clone());
                }
                if let Err(error) = self.store.append_message(&self.session, &tool_message) {
                    self.emit_error(&format!("could not save tool result: {error}"));
                }
            }
        }
        self.emit_error("agent turn limit reached");
        self.finish(false);
    }

    /// Apply the shared gate and execute one normalized tool call. This is
    /// public so non-interactive callers and tests can use exactly the same
    /// permission path as a full agent turn.
    pub async fn execute_call(&self, call: &ToolCall, driver: &dyn PermissionDriver) -> ToolResult {
        let mut call = call.clone();
        if self.invocation.excluded_tools.contains(&call.name)
            || self
                .invocation
                .allowed_tools
                .as_ref()
                .is_some_and(|allowed| !allowed.contains(&call.name))
        {
            let result =
                ToolResult::error(&call, "Blocked: tool is not enabled for this invocation");
            let _ = self.events.send(Event::ToolFinished {
                result: result.clone(),
            });
            return result;
        }
        let hook = self.hooks.run("tool", &call).await;
        if let Some(outcome) = match hook {
            Ok(outcome) => outcome,
            Err(error) => {
                let result = ToolResult::error(&call, format!("Blocked: hook error: {error}"));
                let _ = self.events.send(Event::ToolFinished {
                    result: result.clone(),
                });
                return result;
            }
        } {
            match outcome.decision {
                crate::hooks::HookDecision::Deny => {
                    let result = ToolResult::error(
                        &call,
                        format!(
                            "Blocked: hook denied call{}",
                            outcome.message.unwrap_or_default()
                        ),
                    );
                    let _ = self.events.send(Event::ToolFinished {
                        result: result.clone(),
                    });
                    return result;
                }
                crate::hooks::HookDecision::Transform => {
                    if let Some(value) = outcome.arguments {
                        let value = value.get("arguments").cloned().unwrap_or(value);
                        if value.is_object() {
                            call.arguments = value;
                        }
                    }
                }
                crate::hooks::HookDecision::Allow => {}
            }
        }
        let _ = self.events.send(Event::ToolStarted { call: call.clone() });
        let decision = {
            let config = self.config.read().await;
            let mode = if self.plan_mode {
                PermissionMode::Plan
            } else {
                self.invocation
                    .permission_mode
                    .unwrap_or(config.permissions.mode)
            };
            evaluate_with_mode(
                &config,
                &call,
                self.workspace.as_deref(),
                &self.additional_workspaces.read().expect("workspace lock"),
                mode,
            )
        };
        let decision = match decision {
            Ok(decision) => decision,
            Err(error) => {
                let result = ToolResult::error(&call, error.to_string());
                let _ = self.events.send(Event::ToolFinished {
                    result: result.clone(),
                });
                return result;
            }
        };
        let mut result = match decision {
            GateDecision::Allow => self.run_tool(&call).await,
            GateDecision::Deny(reason) => ToolResult::error(&call, format!("Blocked: {reason}")),
            GateDecision::Ask(reason) => {
                if !driver.interactive() {
                    ToolResult::error(
                        &call,
                        format!("Blocked: {reason}; non-interactive callers require an explicit allow rule"),
                    )
                } else {
                    let request_id = self.next_request_id.fetch_add(1, Ordering::SeqCst);
                    let request = PermissionRequest {
                        id: request_id,
                        call: call.clone(),
                        reason,
                        preview: preview_call(&call, self.tool_workspace(&call).as_deref()),
                        rule: rule_for_call(&call),
                        non_interactive: false,
                    };
                    let _ = self.events.send(Event::PermissionRequested {
                        request: request.clone(),
                    });
                    let response = driver.request(request.clone()).await;
                    if let Err(error) = self.store.append_permission(
                        &self.session,
                        request_id,
                        &request.rule,
                        response,
                    ) {
                        self.emit_error(&format!("could not save permission decision: {error}"));
                    }
                    match response {
                        PermissionResponse::Once => self.run_tool(&call).await,
                        PermissionResponse::Deny => {
                            ToolResult::error(&call, "Blocked: permission denied by user")
                        }
                        PermissionResponse::Always => {
                            let rule = rule_for_call(&call);
                            let mut config = self.config.write().await;
                            if !config.permissions.allow.contains(&rule) {
                                config.permissions.allow.push(rule.clone());
                            }
                            if let Err(error) = config.save_user() {
                                self.emit_error(&format!(
                                    "could not persist permission rule: {error}"
                                ));
                            }
                            drop(config);
                            let _ = self.events.send(Event::PermissionChanged { rule });
                            self.run_tool(&call).await
                        }
                    }
                }
            }
        };
        if !result.success && result.content.is_empty() {
            result.content = "Tool call was blocked.".into();
        }
        let _ = self.events.send(Event::ToolFinished {
            result: result.clone(),
        });
        result
    }

    fn tool_workspace(&self, call: &ToolCall) -> Option<PathBuf> {
        let roots: Vec<PathBuf> = self
            .workspace
            .iter()
            .cloned()
            .chain(
                self.additional_workspaces
                    .read()
                    .expect("workspace lock")
                    .iter()
                    .cloned(),
            )
            .collect();
        let root_refs: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
        if let Some(raw) = call.arguments.get("path").and_then(Value::as_str) {
            if let Ok(path) = resolve_path_any(&root_refs, raw) {
                if let Some(root) = roots.into_iter().find(|root| path.starts_with(root)) {
                    return Some(root);
                }
            }
        }
        self.workspace.clone().or_else(|| {
            self.additional_workspaces
                .read()
                .expect("workspace lock")
                .first()
                .cloned()
        })
    }

    async fn run_tool(&self, call: &ToolCall) -> ToolResult {
        if matches!(call.name.as_str(), "write" | "edit") {
            if let (Some(workspace), Some(raw)) = (
                self.tool_workspace(call),
                call.arguments.get("path").and_then(Value::as_str),
            ) {
                if let Ok(path) = crate::permissions::resolve_path(&workspace, raw) {
                    let old_bytes = match std::fs::read(&path) {
                        Ok(bytes) => Some(bytes),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                        Err(_) => None,
                    };
                    if let Ok(checkpoint) =
                        self.checkpoints
                            .create(&self.session.session_id, &path, old_bytes)
                    {
                        let _ = self
                            .store
                            .append_checkpoint(&self.session, &checkpoint.id, &path);
                    }
                }
            }
        }
        if call.name == "background" {
            let command = call
                .arguments
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let Some(workspace) = self.tool_workspace(call) else {
                return ToolResult::error(call, "workspace is required for the background tool");
            };
            return match self.background.spawn(command, &workspace).await {
                Ok(task_id) => {
                    ToolResult::new(call, true, format!("Started background task {task_id}"))
                }
                Err(error) => ToolResult::error(call, error.to_string()),
            };
        }
        if matches!(call.name.as_str(), "skill_list" | "skill_read") {
            return self.skills.execute(call);
        }
        if call.name.starts_with("mcp__") {
            return self
                .mcp
                .lock()
                .await
                .call(call)
                .await
                .unwrap_or_else(|| ToolResult::error(call, "MCP tool is not registered"));
        }
        let mut config = self.config.read().await.clone();
        if let Some(limit) = self.invocation.output_char_limit {
            config.agent.output_char_limit = limit;
        }
        match execute_tool(call, self.tool_workspace(call).as_deref(), &config).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(call, error.to_string()),
        }
    }

    async fn available_tools(&self) -> Vec<Value> {
        let mut schemas = builtin_tool_schemas();
        schemas.extend(self.skills.schemas());
        schemas.extend(self.mcp.lock().await.schemas());
        schemas.retain(|schema| {
            let name = schema
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            !self.invocation.excluded_tools.contains(name)
                && self
                    .invocation
                    .allowed_tools
                    .as_ref()
                    .is_none_or(|allowed| allowed.contains(name))
        });
        schemas
    }

    async fn provider_history(&self) -> Vec<Message> {
        let messages = self.messages.lock().await;
        let summaries: Vec<String> = messages
            .iter()
            .filter(|message| message.role == "system")
            .filter_map(|message| message.content.clone())
            .collect();
        let mut initial = Message::system(self.system_prompt().await);
        if !summaries.is_empty() {
            initial.content = Some(format!(
                "{}\n\nCompacted context:\n{}",
                initial.content.unwrap_or_default(),
                summaries.join("\n\n")
            ));
        }
        let mut history = vec![initial];
        history.extend(
            messages
                .iter()
                .filter(|message| message.role != "system")
                .cloned(),
        );
        history
    }

    async fn system_prompt(&self) -> String {
        let mut prompt = self.invocation.system_prompt.clone().unwrap_or_else(|| {
            String::from(
                "You are Hermorah, a practical local AI agent. Use the available tools when they help. \
                 Be concise, explain important actions, and never claim that a tool succeeded without a result.",
            )
        });
        if let Some(workspace) = &self.workspace {
            prompt.push_str(&format!(
                "\n\nWorkspace: {}. Project file and shell tools are confined to this directory.",
                workspace.display()
            ));
        } else {
            prompt.push_str(
                "\n\nGeneral chat has no project workspace. Project file and shell tools are unavailable until a workspace is selected.",
            );
        }
        let additional_workspaces = self
            .additional_workspaces
            .read()
            .expect("workspace lock")
            .clone();
        if !additional_workspaces.is_empty() {
            prompt.push_str("\n\nAdditional workspace directories:");
            for path in &additional_workspaces {
                prompt.push_str(&format!("\n- {}", path.display()));
            }
        }
        if self.plan_mode {
            prompt.push_str("\n\nPlanning mode is read-only. Do not request write tools; MCP tools are disabled in planning mode.");
        }
        let config = self.config.read().await;
        prompt.push_str(&crate::memory::system_prompt(
            self.workspace.as_deref(),
            &config.memory,
        ));
        drop(config);
        prompt.push_str(&self.skills.system_prompt());
        let mcp_summary = self.mcp.lock().await.summary();
        if !mcp_summary.starts_with("No MCP servers") {
            prompt.push_str("\n\nMCP servers:\n");
            prompt.push_str(&mcp_summary);
        }
        prompt
    }

    pub fn skills_summary(&self) -> String {
        self.skills.summary()
    }

    pub async fn mcp_status(&self) -> String {
        let mut mcp = self.mcp.lock().await;
        let errors = mcp.refresh().await;
        let mut status = mcp.summary();
        if !errors.is_empty() {
            status.push_str("\nErrors:\n");
            status.push_str(&errors.join("\n"));
        }
        status
    }

    /// Compact the saved conversation through the configured provider. The
    /// append-only journal keeps the compaction record, while the in-memory
    /// and resumed history contains only the summary and retained messages.
    pub async fn compact(&self) -> Result<String, String> {
        let _turn = self.turn_lock.lock().await;
        let (provider, model) = {
            let config = self.config.read().await;
            let selected = self
                .invocation
                .model
                .clone()
                .unwrap_or_else(|| config.model.clone());
            config
                .provider_for_model(&selected)
                .map(|(provider, model)| (provider.clone(), model.clone()))
                .map_err(|error| error.to_string())?
        };
        let mut history = self.provider_history().await;
        history.push(Message::user(
            "Summarize the conversation so far for continued work. Preserve user requirements, decisions, tool results, and unresolved tasks. Return only the summary.",
        ));
        let (summary_events, _summary_receiver) = tokio::sync::mpsc::unbounded_channel();
        let output = self
            .provider
            .chat_with_tools(&provider, &model, &history, &[], &summary_events)
            .await
            .map_err(|error| error.to_string())?;
        let summary = output
            .content
            .ok_or_else(|| "provider returned an empty compaction summary".to_string())?;
        let messages = self.messages.lock().await;
        let start = messages
            .iter()
            .rposition(|message| message.role == "user")
            .unwrap_or_else(|| messages.len().saturating_sub(4));
        let retained = messages[start..].to_vec();
        drop(messages);
        self.store
            .append_compaction(&self.session, &summary, retained.clone())
            .map_err(|error| error.to_string())?;
        let mut compacted = vec![Message::system(summary.clone())];
        compacted.extend(retained);
        *self.messages.lock().await = compacted;
        let _ = self.events.send(Event::Info {
            message: "Conversation compacted; recent context retained.".into(),
        });
        Ok(summary)
    }

    fn emit_error(&self, message: &str) {
        let _ = self.events.send(Event::Error {
            message: message.into(),
        });
    }

    fn finish(&self, cancelled: bool) {
        let _ = self.events.send(Event::TurnFinished { cancelled });
        let hooks = self.hooks.clone();
        let events = self.events.clone();
        let session_id = self.session.session_id.clone();
        tokio::spawn(async move {
            if let Ok(Some(outcome)) = hooks
                .run_event(
                    "stop",
                    &serde_json::json!({"session_id": session_id, "cancelled": cancelled}),
                )
                .await
            {
                if let Some(message) = outcome.message {
                    let _ = events.send(Event::Info { message });
                }
            }
        });
    }
}

/// Keep the runtime shareable by a frontend task without exposing its locks.
pub type SharedRuntime = Arc<AgentRuntime>;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn runtime(
        config: Config,
        workspace: Option<PathBuf>,
    ) -> (
        AgentRuntime,
        tokio::sync::mpsc::UnboundedReceiver<Event>,
        tempfile::TempDir,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(temp.path().join("sessions")).unwrap();
        let (events, receiver) = tokio::sync::mpsc::unbounded_channel();
        let runtime = AgentRuntime::start(config, workspace, store, events).unwrap();
        (runtime, receiver, temp)
    }

    async fn mock_provider() -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let responses = [
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 177\r\nConnection: close\r\n\r\n{\"choices\":[{\"message\":{\"content\":\"\",\"tool_calls\":[{\"id\":\"call-1\",\"type\":\"function\",\"function\":{\"name\":\"write\",\"arguments\":\"{\\\"path\\\":\\\"note.txt\\\",\\\"content\\\":\\\"hello\\\"}\"}}]}}]}",
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 44\r\nConnection: close\r\n\r\n{\"choices\":[{\"message\":{\"content\":\"done\"}}]}",
            ];
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                loop {
                    let count = socket.read(&mut chunk).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..count]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (format!("http://{address}"), task)
    }

    #[tokio::test]
    async fn full_agent_turn_executes_tools_and_finishes() {
        let (base_url, server) = mock_provider().await;
        let key_env = "HERMORAH_TEST_PROVIDER_KEY";
        std::env::set_var(key_env, "test-key");
        let mut config = Config {
            model: "test/model".into(),
            ..Config::default()
        };
        config.providers.clear();
        config.providers.insert(
            "test".into(),
            crate::config::ProviderConfig {
                kind: crate::config::ProviderKind::OpenAI,
                base_url,
                api_key: String::new(),
                api_key_env: key_env.into(),
                models: vec![crate::config::ModelConfig {
                    id: "model".into(),
                    context: 128_000,
                    max_output: 1_024,
                }],
            },
        );
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _events, _store_temp) = runtime(config, Some(temp.path().to_path_buf()));
        runtime.run("hello", &NonInteractive).await;
        std::env::remove_var(key_env);
        server.await.unwrap();
        assert_eq!(
            std::fs::read_to_string(temp.path().join("note.txt")).unwrap(),
            "hello"
        );
    }

    #[tokio::test]
    async fn allowed_call_executes() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _, _store_temp) = runtime(Config::default(), Some(temp.path().to_path_buf()));
        let call = ToolCall::new("1", "write", json!({"path":"note.txt","content":"hello"}));
        let result = runtime.execute_call(&call, &NonInteractive).await;
        assert!(result.success);
        assert_eq!(
            std::fs::read_to_string(temp.path().join("note.txt")).unwrap(),
            "hello"
        );
    }

    #[tokio::test]
    async fn denied_call_is_blocked() {
        let mut config = Config::default();
        config.permissions.default = crate::config::PermissionDecision::Deny;
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _, _store_temp) = runtime(config, Some(temp.path().to_path_buf()));
        let call = ToolCall::new("1", "write", json!({"path":"note.txt","content":"hello"}));
        let result = runtime.execute_call(&call, &NonInteractive).await;
        assert!(!result.success);
        assert!(result.content.contains("Blocked"));
    }

    #[tokio::test]
    async fn asked_call_waits_for_confirmation() {
        let mut config = Config::default();
        config.permissions.default = crate::config::PermissionDecision::Ask;
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _, _store_temp) = runtime(config, Some(temp.path().to_path_buf()));
        let (driver, responses) = ChannelPermissionDriver::new();
        responses.send(PermissionResponse::Once).unwrap();
        let call = ToolCall::new("1", "write", json!({"path":"note.txt","content":"hello"}));
        let result = runtime.execute_call(&call, &driver).await;
        assert!(result.success);
    }

    #[tokio::test]
    async fn non_interactive_ask_is_blocked() {
        let mut config = Config::default();
        config.permissions.default = crate::config::PermissionDecision::Ask;
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _, _store_temp) = runtime(config, Some(temp.path().to_path_buf()));
        let call = ToolCall::new("1", "write", json!({"path":"note.txt","content":"hello"}));
        let result = runtime.execute_call(&call, &NonInteractive).await;
        assert!(!result.success);
        assert!(result.content.contains("non-interactive"));
    }

    #[tokio::test]
    async fn path_escape_is_blocked_even_with_allow_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let (runtime, _, _store_temp) = runtime(Config::default(), Some(temp.path().to_path_buf()));
        let call = ToolCall::new(
            "1",
            "read",
            json!({"path":outside.path().to_string_lossy()}),
        );
        let result = runtime.execute_call(&call, &NonInteractive).await;
        assert!(!result.success);
        assert!(result.content.contains("escapes the workspace"));
    }
}
