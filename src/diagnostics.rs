use crate::config::Config;
use crate::provider::ProviderClient;
use crate::tools::execute_tool;
use crate::types::{Message, ToolCall};
use serde_json::json;

#[derive(Debug, Clone)]
pub struct DiagnosticCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub struct DiagnosticReport {
    pub checks: Vec<DiagnosticCheck>,
}

impl DiagnosticReport {
    pub fn has_failures(&self) -> bool {
        self.checks.iter().any(|check| !check.ok)
    }

    pub fn render(&self) -> String {
        let mut output = String::from("Hermorah diagnostics\n");
        for check in &self.checks {
            output.push_str(&format!(
                "{} {} — {}\n",
                if check.ok { "OK" } else { "FAIL" },
                check.name,
                check.detail
            ));
        }
        output
    }
}

/// Check the selected provider and the configured SearXNG endpoint without
/// changing the active session. A failed check is reported, not hidden.
pub async fn run(config: &Config) -> DiagnosticReport {
    let mut report = DiagnosticReport::default();

    let provider_check = match config.provider_for_model(&config.model) {
        Ok((provider, model)) => {
            let events = tokio::sync::mpsc::unbounded_channel();
            let messages = vec![
                Message::system("You are Hermorah's diagnostics provider."),
                Message::user("Reply with a short diagnostic response."),
            ];
            match ProviderClient::new()
                .chat(provider, model, &messages, &events.0)
                .await
            {
                Ok(_) => DiagnosticCheck {
                    name: "provider".into(),
                    ok: true,
                    detail: format!("{} is reachable", config.model),
                },
                Err(error) => DiagnosticCheck {
                    name: "provider".into(),
                    ok: false,
                    detail: error.to_string(),
                },
            }
        }
        Err(error) => DiagnosticCheck {
            name: "provider".into(),
            ok: false,
            detail: error.to_string(),
        },
    };
    report.checks.push(provider_check);

    let call = ToolCall::new(
        "doctor",
        "web_search",
        json!({"query": "Hermorah diagnostics"}),
    );
    let search_check = match execute_tool(&call, None, config).await {
        Ok(result) if result.success => DiagnosticCheck {
            name: "SearXNG".into(),
            ok: true,
            detail: format!("{} endpoint returned JSON", config.search.base_url),
        },
        Ok(result) => DiagnosticCheck {
            name: "SearXNG".into(),
            ok: false,
            detail: result.content,
        },
        Err(error) => DiagnosticCheck {
            name: "SearXNG".into(),
            ok: false,
            detail: error.to_string(),
        },
    };
    report.checks.push(search_check);
    report
}
