use crate::attachments;
use crate::config::PermissionMode;
use crate::runtime::{AgentRuntime, ChannelPermissionDriver, PermissionDriver};
use crate::types::{Attachment, Event, PermissionResponse};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::Write;
use std::str::FromStr;
use std::sync::Arc;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

#[derive(Debug, Clone, Default)]
pub struct InvocationOptions {
    pub model: Option<String>,
    pub allowed_tools: Option<BTreeSet<String>>,
    pub excluded_tools: BTreeSet<String>,
    pub permission_mode: Option<PermissionMode>,
    pub max_turns: Option<usize>,
    pub output_char_limit: Option<usize>,
    pub system_prompt: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Text,
    Json,
    StreamJson,
}

impl FromStr for OutputFormat {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "stream-json" | "stream_json" => Ok(Self::StreamJson),
            other => Err(format!("unsupported output format {other}")),
        }
    }
}

#[derive(Debug)]
pub struct HeadlessResult {
    pub text: String,
    pub events: Vec<Event>,
    pub failed: bool,
}

pub async fn run_headless(
    runtime: Arc<AgentRuntime>,
    prompt: &str,
    attachments: Vec<Attachment>,
    driver: &dyn PermissionDriver,
    mut events: UnboundedReceiver<Event>,
) -> HeadlessResult {
    runtime
        .run_with_attachments(prompt, attachments, driver)
        .await;
    let mut collected = Vec::new();
    while let Ok(event) = events.try_recv() {
        collected.push(event);
    }
    let mut text = String::new();
    let mut failed = false;
    let mut cancelled = false;
    for event in &collected {
        match event {
            Event::MessageDelta { text: delta } => text.push_str(delta),
            Event::Error { .. } => failed = true,
            Event::TurnFinished { cancelled: value } => cancelled |= *value,
            _ => {}
        }
    }
    HeadlessResult {
        text,
        events: collected,
        failed: failed || cancelled,
    }
}

pub fn render_headless(result: &HeadlessResult, format: OutputFormat) -> String {
    match format {
        OutputFormat::Text => result.text.clone(),
        OutputFormat::Json => serde_json::json!({
            "text": result.text,
            "failed": result.failed,
            "events": result.events,
        })
        .to_string(),
        OutputFormat::StreamJson => result
            .events
            .iter()
            .map(|event| {
                serde_json::to_string(event).unwrap_or_else(|_| "{\"type\":\"error\"}".into())
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

#[derive(Debug, Error)]
pub enum RpcError {
    #[error("RPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid RPC command: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Deserialize)]
struct RpcCommand {
    #[serde(default)]
    id: Option<String>,
    #[serde(default = "default_command", rename = "type")]
    kind: String,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    attachments: Vec<String>,
    #[serde(default)]
    request_id: Option<u64>,
    #[serde(default)]
    response: Option<String>,
}

fn default_command() -> String {
    "prompt".into()
}

#[derive(Serialize)]
struct RpcOutput<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    event: &'a Event,
}

/// Serve newline-delimited JSON commands on stdin and events on stdout.
/// Permission responses are separate commands, so a host can approve a tool
/// without terminating or replacing the agent process.
pub async fn run_rpc(
    runtime: Arc<AgentRuntime>,
    driver: Arc<ChannelPermissionDriver>,
    responses: UnboundedSender<PermissionResponse>,
    mut events: UnboundedReceiver<Event>,
    auto_approve: bool,
) -> Result<(), RpcError> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut current_id: Option<String> = None;
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Some(line) = line? else { break; };
                if line.trim().is_empty() { continue; }
                let command: RpcCommand = serde_json::from_str(&line)?;
                match command.kind.as_str() {
                    "prompt" => {
                        current_id = command.id.clone();
                        let mut attachments = Vec::new();
                        for path in &command.attachments {
                            match attachments::load(path, runtime.workspace().map(|path| path.as_path())) {
                                Ok(attachment) => attachments.push(attachment),
                                Err(error) => send_event(current_id.as_deref(), &Event::Error { message: error.to_string() })?,
                            }
                        }
                        let runtime = runtime.clone();
                        let driver = driver.clone();
                        let prompt = command.prompt.unwrap_or_default();
                        tokio::spawn(async move {
                            runtime.run_with_attachments(&prompt, attachments, &*driver).await;
                        });
                    }
                    "cancel" => {
                        runtime.cancel();
                        send_event(command.id.as_deref(), &Event::Info { message: "cancellation requested".into() })?;
                    }
                    "permission" => {
                        let response = match command.response.as_deref().unwrap_or("deny") {
                            "once" => PermissionResponse::Once,
                            "always" => PermissionResponse::Always,
                            "deny" => PermissionResponse::Deny,
                            other => {
                                let request = command
                                    .request_id
                                    .map(|id| format!(" for request {id}"))
                                    .unwrap_or_default();
                                send_event(
                                    command.id.as_deref(),
                                    &Event::Error {
                                        message: format!("unknown permission response {other}{request}"),
                                    },
                                )?;
                                continue;
                            }
                        };
                        let _ = responses.send(response);
                    }
                    "quit" => break,
                    "ping" => send_event(command.id.as_deref(), &Event::Info { message: "pong".into() })?,
                    other => send_event(command.id.as_deref(), &Event::Error { message: format!("unknown RPC command {other}") })?,
                }
            }
            event = events.recv() => {
                let Some(event) = event else { break; };
                let finished = matches!(event, Event::TurnFinished { .. });
                if auto_approve && matches!(&event, Event::PermissionRequested { .. }) {
                    let _ = responses.send(PermissionResponse::Always);
                }
                send_event(current_id.as_deref(), &event)?;
                if finished { current_id = None; }
            }
        }
    }
    Ok(())
}

fn send_event(id: Option<&str>, event: &Event) -> Result<(), RpcError> {
    let output = RpcOutput { id, event };
    let json = serde_json::to_string(&output)?;
    println!("{json}");
    std::io::stdout().flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_output_formats() {
        assert_eq!(OutputFormat::from_str("json").unwrap(), OutputFormat::Json);
        assert_eq!(
            OutputFormat::from_str("stream-json").unwrap(),
            OutputFormat::StreamJson
        );
        assert!(OutputFormat::from_str("yaml").is_err());
    }

    #[test]
    fn rpc_commands_have_ids_and_permission_responses() {
        let command: RpcCommand = serde_json::from_str(
            "{\"id\":\"c1\",\"type\":\"permission\",\"request_id\":4,\"response\":\"always\"}",
        )
        .unwrap();
        assert_eq!(command.id.as_deref(), Some("c1"));
        assert_eq!(command.request_id, Some(4));
        assert_eq!(command.response.as_deref(), Some("always"));
    }
}
