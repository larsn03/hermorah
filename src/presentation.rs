use crate::types::{PermissionRequest, ToolCall, ToolResult};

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

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn user(&mut self, text: impl Into<String>) {
        self.close_assistant();
        self.entries
            .push(TranscriptEntry::User { text: text.into() });
        self.trim();
    }

    pub fn notice(&mut self, text: impl Into<String>) {
        self.close_assistant();
        self.entries
            .push(TranscriptEntry::Notice { text: text.into() });
        self.trim();
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.close_assistant();
        self.entries
            .push(TranscriptEntry::Error { text: text.into() });
        self.trim();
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
        self.trim();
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
        self.trim();
    }

    pub fn tool_started(&mut self, call: &ToolCall) {
        self.close_assistant();
        self.entries.push(TranscriptEntry::Tool {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.to_string(),
            result: None,
        });
        self.trim();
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
        self.trim();
    }

    pub fn permission(&mut self, request: PermissionRequest) {
        self.close_assistant();
        self.entries.push(TranscriptEntry::Permission { request });
        self.trim();
    }

    pub fn finish(&mut self) {
        self.close_assistant();
    }

    fn close_assistant(&mut self) {
        self.assistant_open = false;
    }

    fn trim(&mut self) {
        let total = self.entries.iter().map(entry_len).sum::<usize>();
        if total <= 60_000 {
            return;
        }
        let target = 40_000;
        let mut removed = 0;
        while removed < total.saturating_sub(target) && self.entries.len() > 1 {
            removed += entry_len(&self.entries[0]);
            self.entries.remove(0);
        }
        self.assistant_open =
            matches!(self.entries.last(), Some(TranscriptEntry::Assistant { .. }));
    }
}

fn entry_len(entry: &TranscriptEntry) -> usize {
    match entry {
        TranscriptEntry::User { text }
        | TranscriptEntry::Assistant { text }
        | TranscriptEntry::Thinking { text, .. }
        | TranscriptEntry::Notice { text }
        | TranscriptEntry::Error { text } => text.len(),
        TranscriptEntry::Tool {
            name,
            arguments,
            result,
            ..
        } => {
            name.len()
                + arguments.len()
                + result
                    .as_ref()
                    .map(|result| {
                        result.content.len() + result.diff.as_ref().map_or(0, String::len)
                    })
                    .unwrap_or(0)
        }
        TranscriptEntry::Permission { request } => {
            request.call.name.len()
                + request.reason.len()
                + request.preview.as_ref().map_or(0, String::len)
        }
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
}
