use crate::types::{Message, PermissionRequest, ToolCall, ToolResult};

/// A frontend-independent representation of the visible conversation. Keeping
/// events structured lets the terminal and desktop render the same information
/// with different visual treatments.
#[derive(Debug, Clone, PartialEq)]
pub enum TranscriptEntry {
    User {
        text: String,
    },
    Assistant {
        text: String,
    },
    Thinking {
        id: u64,
        text: String,
    },
    Tool {
        id: String,
        name: String,
        arguments: String,
        result: Option<ToolResult>,
    },
    Permission {
        request: PermissionRequest,
    },
    Notice {
        text: String,
    },
    Error {
        text: String,
    },
}

#[derive(Debug, Default)]
pub struct Transcript {
    entries: Vec<TranscriptEntry>,
    assistant_open: bool,
    next_thinking_id: u64,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> &[TranscriptEntry] {
        &self.entries
    }

    /// Return readable transcript entries containing a case-insensitive query.
    /// Both frontends can use this without duplicating transcript traversal.
    pub fn search(&self, query: &str) -> Vec<String> {
        let query = query.to_lowercase();
        self.entries
            .iter()
            .filter_map(|entry| {
                let text = match entry {
                    TranscriptEntry::User { text }
                    | TranscriptEntry::Assistant { text }
                    | TranscriptEntry::Thinking { text, .. }
                    | TranscriptEntry::Notice { text }
                    | TranscriptEntry::Error { text } => text.clone(),
                    TranscriptEntry::Tool {
                        name,
                        arguments,
                        result,
                        ..
                    } => format!(
                        "{} {} {}",
                        name,
                        arguments,
                        result
                            .as_ref()
                            .map(|result| result.content.as_str())
                            .unwrap_or_default()
                    ),
                    TranscriptEntry::Permission { request } => request.call.name.clone(),
                };
                text.to_lowercase().contains(&query).then_some(text)
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Rebuild a complete visible transcript from messages saved in a session.
    /// Saved messages are already complete values, so unlike streaming deltas
    /// they are restored directly without coalescing or size-based trimming.
    pub fn from_messages(messages: &[Message]) -> Self {
        let mut transcript = Self::new();
        for message in messages {
            match message.role.as_str() {
                "user" => {
                    transcript.close_assistant();
                    if let Some(text) = message.content.as_deref().filter(|text| !text.is_empty()) {
                        transcript.entries.push(TranscriptEntry::User {
                            text: text.to_string(),
                        });
                    }
                    for attachment in &message.attachments {
                        transcript.entries.push(TranscriptEntry::Notice {
                            text: format!(
                                "Attached: {} ({})",
                                attachment.name, attachment.media_type
                            ),
                        });
                    }
                }
                "assistant" => {
                    transcript.close_assistant();
                    if let Some(reasoning) =
                        message.reasoning.as_deref().filter(|text| !text.is_empty())
                    {
                        let id = transcript.next_thinking_id;
                        transcript.next_thinking_id += 1;
                        transcript.entries.push(TranscriptEntry::Thinking {
                            id,
                            text: reasoning.to_string(),
                        });
                    }
                    if let Some(text) = message.content.as_deref().filter(|text| !text.is_empty()) {
                        transcript.entries.push(TranscriptEntry::Assistant {
                            text: text.to_string(),
                        });
                        transcript.assistant_open = true;
                    }
                    for call in &message.tool_calls {
                        transcript.close_assistant();
                        transcript.entries.push(TranscriptEntry::Tool {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            arguments: call.arguments.to_string(),
                            result: None,
                        });
                    }
                }
                "tool" => {
                    transcript.close_assistant();
                    let call_id = message.tool_call_id.clone().unwrap_or_default();
                    let name = message.name.clone().unwrap_or_else(|| "tool".into());
                    let result = message.tool_result.clone().unwrap_or_else(|| ToolResult {
                        // Legacy sessions did not persist success/diff. A tool
                        // message still contains the output, so show it with a
                        // conservative fallback rather than dropping the call.
                        call_id: call_id.clone(),
                        name: name.clone(),
                        success: true,
                        content: message.content.clone().unwrap_or_default(),
                        diff: None,
                    });
                    let existing = transcript.entries.iter().rposition(|entry| {
                        matches!(
                            entry,
                            TranscriptEntry::Tool { id, .. } if id == &call_id
                        )
                    });
                    if let Some(index) = existing {
                        if let TranscriptEntry::Tool { result: saved, .. } =
                            &mut transcript.entries[index]
                        {
                            *saved = Some(result);
                        }
                    } else {
                        transcript.entries.push(TranscriptEntry::Tool {
                            id: call_id,
                            name,
                            arguments: String::from("{}"),
                            result: Some(result),
                        });
                    }
                }
                _ => {}
            }
        }
        transcript.finish();
        transcript
    }

    pub fn user(&mut self, text: impl Into<String>) {
        self.close_assistant();
        self.entries
            .push(TranscriptEntry::User { text: text.into() });
    }

    pub fn notice(&mut self, text: impl Into<String>) {
        self.close_assistant();
        self.entries
            .push(TranscriptEntry::Notice { text: text.into() });
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.close_assistant();
        self.entries
            .push(TranscriptEntry::Error { text: text.into() });
    }

    pub fn assistant_delta(&mut self, text: &str) {
        if !self.assistant_open {
            self.entries.push(TranscriptEntry::Assistant {
                text: String::new(),
            });
            self.assistant_open = true;
        }
        if let Some(TranscriptEntry::Assistant { text: current }) = self.entries.last_mut() {
            current.push_str(text);
        }
    }

    pub fn thinking_delta(&mut self, text: &str) {
        self.close_assistant();
        if let Some(TranscriptEntry::Thinking { text: current, .. }) = self.entries.last_mut() {
            current.push_str(text);
        } else {
            let id = self.next_thinking_id;
            self.next_thinking_id += 1;
            self.entries.push(TranscriptEntry::Thinking {
                id,
                text: text.into(),
            });
        }
    }

    pub fn tool_started(&mut self, call: &ToolCall) {
        self.close_assistant();
        self.entries.push(TranscriptEntry::Tool {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.to_string(),
            result: None,
        });
    }

    pub fn tool_finished(&mut self, result: &ToolResult) {
        self.close_assistant();
        let existing = self.entries.iter().rposition(|entry| {
            matches!(
                entry,
                TranscriptEntry::Tool { id, .. } if id == &result.call_id
            )
        });
        if let Some(index) = existing {
            if let TranscriptEntry::Tool { result: saved, .. } = &mut self.entries[index] {
                *saved = Some(result.clone());
            }
        } else {
            self.entries.push(TranscriptEntry::Tool {
                id: result.call_id.clone(),
                name: result.name.clone(),
                arguments: String::from("{}"),
                result: Some(result.clone()),
            });
        }
    }

    pub fn permission(&mut self, request: PermissionRequest) {
        self.close_assistant();
        self.entries.push(TranscriptEntry::Permission { request });
    }

    pub fn finish(&mut self) {
        self.close_assistant();
    }

    fn close_assistant(&mut self) {
        self.assistant_open = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn assistant_deltas_and_tool_results_are_structured() {
        let mut transcript = Transcript::new();
        transcript.user("hello");
        transcript.assistant_delta("working");
        transcript.assistant_delta(" now");
        let call = ToolCall::new("call-1", "read", json!({"path": "note.txt"}));
        transcript.tool_started(&call);
        transcript.tool_finished(&ToolResult::new(&call, true, "contents"));
        assert_eq!(transcript.entries().len(), 3);
        assert!(
            matches!(&transcript.entries()[1], TranscriptEntry::Assistant { text } if text == "working now")
        );
        assert!(
            matches!(&transcript.entries()[2], TranscriptEntry::Tool { result: Some(result), .. } if result.success)
        );
    }

    #[test]
    fn thinking_deltas_coalesce_into_one_block() {
        let mut transcript = Transcript::new();
        transcript.thinking_delta("first");
        transcript.thinking_delta(" second");
        assert_eq!(transcript.entries().len(), 1);
        assert!(matches!(
            &transcript.entries()[0],
            TranscriptEntry::Thinking { text, .. } if text == "first second"
        ));
    }

    #[test]
    fn a_new_assistant_message_starts_after_a_tool() {
        let mut transcript = Transcript::new();
        transcript.assistant_delta("before");
        transcript.tool_started(&ToolCall::new("call-1", "read", json!({})));
        transcript.assistant_delta("after");
        assert!(matches!(
            &transcript.entries()[1],
            TranscriptEntry::Tool { .. }
        ));
        assert!(
            matches!(&transcript.entries()[2], TranscriptEntry::Assistant { text } if text == "after")
        );
    }

    #[test]
    fn saved_messages_restore_the_whole_chat() {
        let call = ToolCall::new("call-1", "read", json!({"path": "note.txt"}));
        let long_text = "x".repeat(70_000);
        let mut assistant = Message::assistant(Some(long_text.clone()), vec![call.clone()]);
        assistant.reasoning = Some("saved reasoning".into());
        let result = ToolResult {
            call_id: call.id.clone(),
            name: call.name.clone(),
            success: false,
            content: "saved failure".into(),
            diff: Some("saved diff".into()),
        };
        let messages = vec![
            Message::user("first question"),
            assistant,
            Message::tool(&call, &result),
        ];
        let transcript = Transcript::from_messages(&messages);
        assert_eq!(transcript.entries().len(), 4);
        assert!(matches!(
            &transcript.entries()[0],
            TranscriptEntry::User { text } if text == "first question"
        ));
        assert!(matches!(
            &transcript.entries()[1],
            TranscriptEntry::Thinking { text, .. } if text == "saved reasoning"
        ));
        assert!(matches!(
            &transcript.entries()[2],
            TranscriptEntry::Assistant { text } if text == &long_text
        ));
        assert!(matches!(
            &transcript.entries()[3],
            TranscriptEntry::Tool { result: Some(result), .. }
                if !result.success && result.diff.as_deref() == Some("saved diff")
        ));
    }
}
