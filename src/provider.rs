use crate::config::{ModelConfig, ProviderConfig, ProviderKind};
use crate::types::{AttachmentKind, Event, Message, ToolCall};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use thiserror::Error;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("provider request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("provider returned {status}: {body}")]
    Status {
        status: reqwest::StatusCode,
        body: String,
    },
    #[error("invalid provider response: {0}")]
    Response(String),
    #[error("missing API key for provider")]
    MissingKey(String),
}

#[derive(Debug, Clone, Default)]
pub struct ProviderOutput {
    pub content: Option<String>,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCall>,
}

#[derive(Clone)]
pub struct ProviderClient {
    client: reqwest::Client,
}

impl Default for ProviderClient {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderClient {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }

    pub async fn chat(
        &self,
        provider: &ProviderConfig,
        model: &ModelConfig,
        messages: &[Message],
        events: &UnboundedSender<Event>,
    ) -> Result<ProviderOutput, ProviderError> {
        self.chat_with_tools(provider, model, messages, &builtin_tool_schemas(), events)
            .await
    }

    pub async fn chat_with_tools(
        &self,
        provider: &ProviderConfig,
        model: &ModelConfig,
        messages: &[Message],
        tools: &[Value],
        events: &UnboundedSender<Event>,
    ) -> Result<ProviderOutput, ProviderError> {
        if provider.kind == ProviderKind::Echo {
            let input = messages
                .iter()
                .rev()
                .filter(|message| message.role == "user")
                .find_map(|message| message.content.clone())
                .unwrap_or_else(|| "(empty message)".into());
            let content = format!("Offline echo: {input}");
            let _ = events.send(Event::MessageDelta {
                text: content.clone(),
            });
            return Ok(ProviderOutput {
                content: Some(content),
                reasoning: None,
                tool_calls: Vec::new(),
            });
        }

        let api_key = provider
            .api_key()
            .ok_or_else(|| ProviderError::MissingKey(provider.credential_env()))?;
        let base = provider.base_url.trim_end_matches('/');
        let endpoint = match provider.kind {
            ProviderKind::OpenAI => format!("{base}/chat/completions"),
            ProviderKind::Anthropic => format!("{base}/messages"),
            ProviderKind::Echo => unreachable!(),
        };
        let body = match provider.kind {
            ProviderKind::OpenAI => openai_request(messages, model, tools),
            ProviderKind::Anthropic => anthropic_request(messages, model, tools),
            ProviderKind::Echo => unreachable!(),
        };
        let mut request = self.client.post(endpoint).json(&body);
        if provider.kind == ProviderKind::OpenAI {
            request = request.bearer_auth(api_key);
        } else {
            request = request
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01");
        }
        let response = request.send().await?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(ProviderError::Status { status, body });
        }
        let is_event_stream = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.contains("text/event-stream"))
            .unwrap_or(false);
        if !is_event_stream {
            let body = response.text().await?;
            return parse_non_streaming(provider.kind, &body, events);
        }
        consume_event_stream(response, provider.kind, events).await
    }
}

fn parse_non_streaming(
    kind: ProviderKind,
    body: &str,
    events: &UnboundedSender<Event>,
) -> Result<ProviderOutput, ProviderError> {
    let value: Value =
        serde_json::from_str(body).map_err(|error| ProviderError::Response(error.to_string()))?;
    let mut output = ProviderOutput::default();
    match kind {
        ProviderKind::OpenAI => {
            let message = value
                .pointer("/choices/0/message")
                .ok_or_else(|| ProviderError::Response("missing choices[0].message".into()))?;
            if let Some(content) = message.get("content").and_then(Value::as_str) {
                output.content = Some(content.into());
                let _ = events.send(Event::MessageDelta {
                    text: content.into(),
                });
            }
            if let Some(reasoning) = message
                .get("reasoning_content")
                .and_then(Value::as_str)
                .or_else(|| message.get("reasoning").and_then(Value::as_str))
            {
                output.reasoning = Some(reasoning.into());
                let _ = events.send(Event::ThinkingDelta {
                    text: reasoning.into(),
                });
            }
            if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                    let id = if id.is_empty() {
                        Uuid::new_v4().to_string()
                    } else {
                        id.into()
                    };
                    let function = call.get("function").cloned().unwrap_or_default();
                    let name = function
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let arguments = function
                        .get("arguments")
                        .and_then(Value::as_str)
                        .map(|arguments| {
                            serde_json::from_str(arguments)
                                .unwrap_or_else(|_| Value::String(arguments.into()))
                        })
                        .unwrap_or_else(|| json!({}));
                    output.tool_calls.push(ToolCall::new(id, name, arguments));
                }
            }
        }
        ProviderKind::Anthropic => {
            let blocks = value
                .get("content")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ProviderError::Response("missing Anthropic content blocks".into())
                })?;
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            output
                                .content
                                .get_or_insert_with(String::new)
                                .push_str(text);
                            let _ = events.send(Event::MessageDelta { text: text.into() });
                        }
                    }
                    Some("thinking") => {
                        if let Some(thinking) = block.get("thinking").and_then(Value::as_str) {
                            output
                                .reasoning
                                .get_or_insert_with(String::new)
                                .push_str(thinking);
                            let _ = events.send(Event::ThinkingDelta {
                                text: thinking.into(),
                            });
                        }
                    }
                    Some("tool_use") => {
                        let id = block.get("id").and_then(Value::as_str).unwrap_or_default();
                        let id = if id.is_empty() {
                            Uuid::new_v4().to_string()
                        } else {
                            id.into()
                        };
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let arguments = block.get("input").cloned().unwrap_or_else(|| json!({}));
                        output.tool_calls.push(ToolCall::new(id, name, arguments));
                    }
                    _ => {}
                }
            }
        }
        ProviderKind::Echo => unreachable!(),
    }
    Ok(output)
}

async fn consume_event_stream(
    response: reqwest::Response,
    kind: ProviderKind,
    events: &UnboundedSender<Event>,
) -> Result<ProviderOutput, ProviderError> {
    let mut buffer = Vec::<u8>::new();
    let mut openai = OpenAiStream::default();
    let mut anthropic = AnthropicStream::default();
    let mut done = false;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        buffer.extend_from_slice(&chunk);
        while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=position).collect();
            let line = String::from_utf8_lossy(&line);
            let finished = match kind {
                ProviderKind::OpenAI => handle_openai_line(&line, &mut openai, events)?,
                ProviderKind::Anthropic => handle_anthropic_line(&line, &mut anthropic, events)?,
                ProviderKind::Echo => unreachable!(),
            };
            if finished {
                done = true;
            }
        }
        if done {
            break;
        }
    }
    if !done && !buffer.is_empty() {
        let line = String::from_utf8_lossy(&buffer);
        match kind {
            ProviderKind::OpenAI => {
                handle_openai_line(&line, &mut openai, events)?;
            }
            ProviderKind::Anthropic => {
                handle_anthropic_line(&line, &mut anthropic, events)?;
            }
            ProviderKind::Echo => unreachable!(),
        }
    }
    let content = match kind {
        ProviderKind::OpenAI => {
            if openai.content.is_empty() {
                None
            } else {
                Some(openai.content)
            }
        }
        ProviderKind::Anthropic => {
            if anthropic.content.is_empty() {
                None
            } else {
                Some(anthropic.content)
            }
        }
        ProviderKind::Echo => None,
    };
    let reasoning = match kind {
        ProviderKind::OpenAI => {
            if openai.reasoning.is_empty() {
                None
            } else {
                Some(openai.reasoning)
            }
        }
        ProviderKind::Anthropic => {
            if anthropic.reasoning.is_empty() {
                None
            } else {
                Some(anthropic.reasoning)
            }
        }
        ProviderKind::Echo => None,
    };
    let tools = match kind {
        ProviderKind::OpenAI => finish_tool_fragments(openai.tools)?,
        ProviderKind::Anthropic => finish_tool_fragments(anthropic.tools)?,
        ProviderKind::Echo => Vec::new(),
    };
    Ok(ProviderOutput {
        content,
        reasoning,
        tool_calls: tools,
    })
}

fn handle_openai_line(
    line: &str,
    state: &mut OpenAiStream,
    events: &UnboundedSender<Event>,
) -> Result<bool, ProviderError> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(false);
    }
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(false);
    };
    let data = data.trim();
    if data == "[DONE]" {
        return Ok(true);
    }
    let value: Value =
        serde_json::from_str(data).map_err(|error| ProviderError::Response(error.to_string()))?;
    let Some(delta) = value.pointer("/choices/0/delta") else {
        return Ok(false);
    };
    if let Some(content) = delta.get("content").and_then(Value::as_str) {
        state.content.push_str(content);
        let _ = events.send(Event::MessageDelta {
            text: content.into(),
        });
    }
    if let Some(reasoning) = delta
        .get("reasoning_content")
        .and_then(Value::as_str)
        .or_else(|| delta.get("reasoning").and_then(Value::as_str))
    {
        state.reasoning.push_str(reasoning);
        let _ = events.send(Event::ThinkingDelta {
            text: reasoning.into(),
        });
    }
    if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let fragment = state.tools.entry(index).or_default();
            if let Some(id) = call.get("id").and_then(Value::as_str) {
                fragment.id = id.into();
            }
            if let Some(function) = call.get("function") {
                if let Some(name) = function.get("name").and_then(Value::as_str) {
                    fragment.name = name.into();
                }
                if let Some(arguments) = function.get("arguments") {
                    if let Some(arguments) = arguments.as_str() {
                        fragment.arguments.push_str(arguments);
                    } else {
                        fragment.arguments.push_str(&arguments.to_string());
                    }
                }
            }
        }
    }
    Ok(false)
}

fn handle_anthropic_line(
    line: &str,
    state: &mut AnthropicStream,
    events: &UnboundedSender<Event>,
) -> Result<bool, ProviderError> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(false);
    }
    if let Some(event) = line.strip_prefix("event:") {
        state.event = event.trim().into();
        return Ok(false);
    }
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(false);
    };
    let data = data.trim();
    if data == "[DONE]" {
        return Ok(true);
    }
    let value: Value =
        serde_json::from_str(data).map_err(|error| ProviderError::Response(error.to_string()))?;
    match state.event.as_str() {
        "content_block_start" => {
            let block = value.get("content_block").cloned().unwrap_or_default();
            let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let block_type = block.get("type").and_then(Value::as_str);
            state.current_thinking = block_type == Some("thinking");
            if block_type == Some("tool_use") {
                let fragment = state.tools.entry(index).or_default();
                if let Some(id) = block.get("id").and_then(Value::as_str) {
                    fragment.id = id.into();
                }
                if let Some(name) = block.get("name").and_then(Value::as_str) {
                    fragment.name = name.into();
                }
                state.current_tool = Some(index);
            } else {
                state.current_tool = None;
            }
            if state.current_thinking {
                if let Some(thinking) = block.get("thinking").and_then(Value::as_str) {
                    state.reasoning.push_str(thinking);
                    let _ = events.send(Event::ThinkingDelta {
                        text: thinking.into(),
                    });
                }
            }
        }
        "content_block_delta" => {
            if let Some(delta) = value.get("delta") {
                if state.current_thinking {
                    if let Some(thinking) = delta.get("thinking").and_then(Value::as_str) {
                        state.reasoning.push_str(thinking);
                        let _ = events.send(Event::ThinkingDelta {
                            text: thinking.into(),
                        });
                    }
                } else if let Some(text) = delta.get("text").and_then(Value::as_str) {
                    state.content.push_str(text);
                    let _ = events.send(Event::MessageDelta { text: text.into() });
                }
                let arguments = delta.get("input_json").and_then(Value::as_str).or_else(|| {
                    if delta.get("type").and_then(Value::as_str) == Some("input_json_delta") {
                        delta.get("partial_json").and_then(Value::as_str)
                    } else {
                        None
                    }
                });
                if let Some(arguments) = arguments {
                    if let Some(index) = state.current_tool {
                        state
                            .tools
                            .entry(index)
                            .or_default()
                            .arguments
                            .push_str(arguments);
                    }
                }
            }
        }
        "content_block_stop" => {
            state.current_tool = None;
            state.current_thinking = false;
        }
        _ => {}
    }
    Ok(false)
}

#[derive(Default)]
struct OpenAiStream {
    content: String,
    reasoning: String,
    tools: BTreeMap<usize, ToolFragment>,
}

#[derive(Default)]
struct AnthropicStream {
    content: String,
    reasoning: String,
    tools: BTreeMap<usize, ToolFragment>,
    current_tool: Option<usize>,
    current_thinking: bool,
    event: String,
}

#[derive(Default)]
struct ToolFragment {
    id: String,
    name: String,
    arguments: String,
}

fn finish_tool_fragments(
    fragments: BTreeMap<usize, ToolFragment>,
) -> Result<Vec<ToolCall>, ProviderError> {
    let mut calls = Vec::new();
    for (_, fragment) in fragments {
        if fragment.name.is_empty() {
            continue;
        }
        let arguments = if fragment.arguments.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&fragment.arguments).map_err(|error| {
                ProviderError::Response(format!("invalid tool arguments: {error}"))
            })?
        };
        let id = if fragment.id.is_empty() {
            Uuid::new_v4().to_string()
        } else {
            fragment.id
        };
        calls.push(ToolCall::new(id, fragment.name, arguments));
    }
    Ok(calls)
}

fn openai_request(messages: &[Message], model: &ModelConfig, tools: &[Value]) -> Value {
    json!({
        "model": model.id,
        "max_tokens": model.max_output,
        "stream": true,
        "messages": openai_messages(messages),
        "tools": openai_tools(tools),
    })
}

fn openai_messages(messages: &[Message]) -> Vec<Value> {
    messages
        .iter()
        .map(|message| {
            let content = message.content.clone().unwrap_or_default();
            let mut payload = match message.role.as_str() {
                "assistant" if !message.tool_calls.is_empty() => {
                    let calls = message.tool_calls.iter().map(|call| {
                        json!({
                            "id": call.id,
                            "type": "function",
                            "function": {
                                "name": call.name,
                                "arguments": serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".into()),
                            }
                        })
                    }).collect::<Vec<_>>();
                    json!({
                        "role": "assistant",
                        "content": if content.is_empty() { Value::Null } else { Value::String(content) },
                        "tool_calls": calls,
                    })
                }
                "tool" => json!({
                    "role": "tool",
                    "tool_call_id": message.tool_call_id,
                    "content": message.content,
                }),
                _ if !message.attachments.is_empty() => json!({
                    "role": message.role,
                    "content": openai_content_parts(message),
                }),
                _ => json!({"role": message.role, "content": content}),
            };
            if message.role == "assistant" {
                if let Some(reasoning) = message
                    .reasoning
                    .as_deref()
                    .filter(|text| !text.is_empty())
                {
                    payload["reasoning_content"] = Value::String(reasoning.to_string());
                }
            }
            payload
        })
        .collect()
}

fn anthropic_assistant_blocks(message: &Message, content: &str) -> Vec<Value> {
    let mut blocks = Vec::new();
    if let Some(reasoning) = message.reasoning.as_deref().filter(|text| !text.is_empty()) {
        blocks.push(json!({"type": "thinking", "thinking": reasoning}));
    }
    if !content.is_empty() {
        blocks.push(json!({"type": "text", "text": content}));
    }
    blocks
}

fn openai_content_parts(message: &Message) -> Vec<Value> {
    let mut parts = Vec::new();
    let content = message.content.clone().unwrap_or_default();
    if !content.is_empty() {
        parts.push(json!({"type": "text", "text": content}));
    }
    for attachment in &message.attachments {
        match attachment.kind {
            AttachmentKind::Image => {
                if let Some(data) = &attachment.data {
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{};base64,{}", attachment.media_type, data),
                            "detail": "auto"
                        }
                    }));
                }
            }
            AttachmentKind::Document => {
                if let Some(text) = &attachment.text {
                    parts.push(json!({
                        "type": "text",
                        "text": format!("[Attached document: {}]\n{}", attachment.name, text),
                    }));
                } else if let Some(data) = &attachment.data {
                    parts.push(json!({
                        "type": "file",
                        "file": {
                            "filename": attachment.name,
                            "file_data": format!("data:{};base64,{}", attachment.media_type, data)
                        }
                    }));
                }
            }
        }
    }
    parts
}

fn anthropic_user_blocks(message: &Message) -> Vec<Value> {
    let mut blocks = Vec::new();
    let content = message.content.clone().unwrap_or_default();
    if !content.is_empty() {
        blocks.push(json!({"type": "text", "text": content}));
    }
    for attachment in &message.attachments {
        match attachment.kind {
            AttachmentKind::Image => {
                if let Some(data) = &attachment.data {
                    blocks.push(json!({
                        "type": "image",
                        "source": {"type": "base64", "media_type": attachment.media_type, "data": data}
                    }));
                }
            }
            AttachmentKind::Document => {
                if let Some(text) = &attachment.text {
                    blocks.push(json!({
                        "type": "document",
                        "source": {"type": "text", "media_type": attachment.media_type, "data": text}
                    }));
                } else if let Some(data) = &attachment.data {
                    blocks.push(json!({
                        "type": "document",
                        "source": {"type": "base64", "media_type": attachment.media_type, "data": data}
                    }));
                }
            }
        }
    }
    blocks
}

fn anthropic_request(messages: &[Message], model: &ModelConfig, tools: &[Value]) -> Value {
    let api_messages = messages
        .iter()
        .filter(|message| message.role != "system")
        .map(|message| {
            let content = message.content.clone().unwrap_or_default();
            match message.role.as_str() {
                "assistant" if !message.tool_calls.is_empty() => {
                    let mut blocks = anthropic_assistant_blocks(message, &content);
                    for call in &message.tool_calls {
                        blocks.push(json!({"type": "tool_use", "id": call.id, "name": call.name, "input": call.arguments}));
                    }
                    json!({"role": "assistant", "content": blocks})
                }
                "tool" => json!({
                    "role": "user",
                    "content": [{"type": "tool_result", "tool_use_id": message.tool_call_id, "content": message.content}],
                }),
                "user" => json!({"role": "user", "content": anthropic_user_blocks(message)}),
                _ => json!({"role": "assistant", "content": anthropic_assistant_blocks(message, &content)}),
            }
        })
        .collect::<Vec<_>>();
    let mut body = json!({
        "model": model.id,
        "max_tokens": model.max_output,
        "stream": true,
        "messages": api_messages,
        "tools": tools,
    });
    if let Some(system) = messages.iter().find(|message| message.role == "system") {
        body["system"] = Value::String(system.content.clone().unwrap_or_default());
    }
    body
}

fn openai_tools(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .map(|schema| {
            json!({
                "type": "function",
                "function": {
                    "name": schema["name"],
                    "description": schema["description"],
                    "parameters": schema["input_schema"],
                }
            })
        })
        .collect()
}

pub fn builtin_tool_schemas() -> Vec<Value> {
    vec![
        json!({"name":"read","description":"Read a workspace file.","input_schema":{"type":"object","properties":{"path":{"type":"string"},"offset":{"type":"integer"}},"required":["path"]}}),
        json!({"name":"write","description":"Write a workspace file.","input_schema":{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"]}}),
        json!({"name":"edit","description":"Edit exact text in a workspace file.","input_schema":{"type":"object","properties":{"path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"},"replace_all":{"type":"boolean"}},"required":["path","old_string","new_string"]}}),
        json!({"name":"bash","description":"Run one shell command with a timeout.","input_schema":{"type":"object","properties":{"command":{"type":"string"},"timeout_seconds":{"type":"integer"}},"required":["command"]}}),
        json!({"name":"background","description":"Run a shell command in the background and return its stable task ID.","input_schema":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}}),
        json!({"name":"glob","description":"Find files in the workspace.","input_schema":{"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string"}},"required":["pattern"]}}),
        json!({"name":"grep","description":"Search workspace text.","input_schema":{"type":"object","properties":{"query":{"type":"string"},"path":{"type":"string"}},"required":["query"]}}),
        json!({"name":"web_search","description":"Search with SearXNG.","input_schema":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}),
        json!({"name":"web_fetch","description":"Fetch readable text from a URL.","input_schema":{"type":"object","properties":{"url":{"type":"string"}},"required":["url"]}}),
        json!({"name":"todo","description":"Show a checklist.","input_schema":{"type":"object","properties":{"todos":{"type":"array","items":{"type":"object"}}},"required":["todos"]}}),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_openai_tool_call_fragments() {
        let (events, _) = tokio::sync::mpsc::unbounded_channel();
        let mut state = OpenAiStream::default();
        let line = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"read","arguments":"{\"path\":\"note.txt\"}"}}]}}]}"#;
        handle_openai_line(line, &mut state, &events).unwrap();
        let calls = finish_tool_fragments(state.tools).unwrap();
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].arguments["path"], "note.txt");
    }

    #[test]
    fn parses_llama_server_tool_argument_fragments() {
        let (events, _) = tokio::sync::mpsc::unbounded_channel();
        let mut state = AnthropicStream::default();
        handle_anthropic_line("event: content_block_start", &mut state, &events).unwrap();
        handle_anthropic_line(
            r#"data: {"index":0,"content_block":{"type":"tool_use","id":"call-1","name":"bash"}}"#,
            &mut state,
            &events,
        )
        .unwrap();
        handle_anthropic_line("event: content_block_delta", &mut state, &events).unwrap();
        handle_anthropic_line(
            r#"data: {"index":0,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"date\"}"}}"#,
            &mut state,
            &events,
        )
        .unwrap();
        let calls = finish_tool_fragments(state.tools).unwrap();
        assert_eq!(calls[0].name, "bash");
        assert_eq!(calls[0].arguments["command"], "date");
    }

    #[test]
    fn openai_history_includes_reasoning() {
        let mut message = Message::assistant(Some("answer".into()), Vec::new());
        message.reasoning = Some("reasoning".into());
        let payload = openai_messages(&[message]);
        assert_eq!(payload[0]["reasoning_content"], "reasoning");
    }

    #[test]
    fn anthropic_history_includes_thinking_blocks() {
        let mut message = Message::assistant(Some("answer".into()), Vec::new());
        message.reasoning = Some("reasoning".into());
        let blocks = anthropic_assistant_blocks(&message, "answer");
        assert_eq!(blocks[0]["type"], "thinking");
        assert_eq!(blocks[0]["thinking"], "reasoning");
        assert_eq!(blocks[1]["type"], "text");
    }

    #[test]
    fn attachments_are_serialized_for_both_provider_formats() {
        let mut message = Message::user("Inspect these files");
        message.attachments = vec![
            crate::types::Attachment {
                path: std::path::PathBuf::from("photo.png"),
                name: "photo.png".into(),
                kind: AttachmentKind::Image,
                media_type: "image/png".into(),
                text: None,
                data: Some("aW1hZ2U=".into()),
            },
            crate::types::Attachment {
                path: std::path::PathBuf::from("notes.txt"),
                name: "notes.txt".into(),
                kind: AttachmentKind::Document,
                media_type: "text/plain".into(),
                text: Some("document text".into()),
                data: None,
            },
        ];
        let model = ModelConfig {
            id: "model".into(),
            context: 1_024,
            max_output: 128,
        };
        let openai = openai_request(&[message.clone()], &model, &[]);
        let parts = openai["messages"][0]["content"].as_array().unwrap();
        assert!(parts.iter().any(|part| part["type"] == "image_url"));
        assert!(parts.iter().any(|part| part["text"]
            .as_str()
            .unwrap_or_default()
            .contains("document text")));
        let anthropic = anthropic_request(&[message], &model, &[]);
        let blocks = anthropic["messages"][0]["content"].as_array().unwrap();
        assert!(blocks.iter().any(|block| block["type"] == "image"));
        assert!(blocks
            .iter()
            .any(|block| { block["type"] == "document" && block["source"]["type"] == "text" }));
    }

    #[test]
    fn anthropic_stream_collects_thinking_deltas() {
        let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = AnthropicStream::default();
        handle_anthropic_line("event: content_block_start", &mut state, &events_tx).unwrap();
        handle_anthropic_line(
            r#"data: {"index":0,"content_block":{"type":"thinking","thinking":"first"}}"#,
            &mut state,
            &events_tx,
        )
        .unwrap();
        handle_anthropic_line("event: content_block_delta", &mut state, &events_tx).unwrap();
        handle_anthropic_line(
            r#"data: {"index":0,"delta":{"type":"thinking_delta","thinking":" second"}}"#,
            &mut state,
            &events_tx,
        )
        .unwrap();
        assert_eq!(state.reasoning, "first second");
        let mut events = Vec::new();
        while let Ok(event) = events_rx.try_recv() {
            events.push(event);
        }
        assert_eq!(events.len(), 2);
        assert!(events
            .iter()
            .all(|event| matches!(event, Event::ThinkingDelta { .. })));
    }
}
