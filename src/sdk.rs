use crate::config::Config;
use crate::runtime::{AgentRuntime, AlwaysPermission, ChannelPermissionDriver, RuntimeError};
use crate::session::SessionStore;
use crate::types::{Attachment, Event, PermissionResponse};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::Mutex;

/// A small stable API for embedders. The session owns one shared runtime and
/// one event stream; permissions, tools, persistence, and compaction are not
/// reimplemented by the SDK wrapper.
pub struct AgentSession {
    runtime: Arc<AgentRuntime>,
    driver: ChannelPermissionDriver,
    permission_tx: UnboundedSender<PermissionResponse>,
    events: Mutex<UnboundedReceiver<Event>>,
}

impl AgentSession {
    pub fn start(
        config: Config,
        workspace: Option<PathBuf>,
        store: SessionStore,
    ) -> Result<Self, RuntimeError> {
        let (events, receiver) = tokio::sync::mpsc::unbounded_channel();
        let (driver, permission_tx) = ChannelPermissionDriver::new();
        let runtime = AgentRuntime::start(config, workspace, store, events)?;
        Ok(Self {
            runtime: Arc::new(runtime),
            driver,
            permission_tx,
            events: Mutex::new(receiver),
        })
    }

    pub fn resume(
        config: Config,
        workspace: Option<PathBuf>,
        store: SessionStore,
        session_id: &str,
    ) -> Result<Self, RuntimeError> {
        let (events, receiver) = tokio::sync::mpsc::unbounded_channel();
        let (driver, permission_tx) = ChannelPermissionDriver::new();
        let runtime = AgentRuntime::resume(config, workspace, store, session_id, events)?;
        Ok(Self {
            runtime: Arc::new(runtime),
            driver,
            permission_tx,
            events: Mutex::new(receiver),
        })
    }

    pub fn session_id(&self) -> &str {
        self.runtime.session_id()
    }

    /// Send with interactive permission handling. Run this future concurrently
    /// with `next_event` and call `respond` when a permission request arrives.
    pub async fn send(&self, prompt: &str, attachments: Vec<Attachment>) {
        self.runtime
            .run_with_attachments(prompt, attachments, &self.driver)
            .await;
    }

    /// Convenience for non-interactive SDK clients that explicitly approve all
    /// permission requests. Deny rules and workspace confinement still apply.
    pub async fn send_auto(&self, prompt: &str, attachments: Vec<Attachment>) {
        self.runtime
            .run_with_attachments(prompt, attachments, &AlwaysPermission)
            .await;
    }

    pub async fn next_event(&self) -> Option<Event> {
        self.events.lock().await.recv().await
    }

    pub fn respond(&self, response: PermissionResponse) {
        let _ = self.permission_tx.send(response);
    }

    pub fn cancel(&self) {
        self.runtime.cancel();
    }

    pub async fn compact(&self) -> Result<String, String> {
        self.runtime.compact().await
    }

    pub fn background(&self) -> &crate::background::BackgroundSupervisor {
        self.runtime.background()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[tokio::test]
    async fn sdk_session_uses_the_shared_runtime() {
        let temp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(temp.path().join("sessions")).unwrap();
        let session = AgentSession::start(Config::default(), None, store).unwrap();
        session.send_auto("hello", Vec::new()).await;
        let mut finished = false;
        while let Some(event) = session.next_event().await {
            if matches!(event, Event::TurnFinished { .. }) {
                finished = true;
                break;
            }
        }
        assert!(finished);
        assert!(!session.session_id().is_empty());
    }
}
