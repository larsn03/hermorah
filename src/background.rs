use crate::types::Event;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum BackgroundError {
    #[error("background task I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("background task not found: {0}")]
    NotFound(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundStatus {
    Running,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone)]
pub struct BackgroundTaskInfo {
    pub id: String,
    pub command: String,
    pub status: BackgroundStatus,
    pub output: String,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone)]
struct BackgroundTask {
    info: BackgroundTaskInfo,
    stop: UnboundedSender<()>,
}

#[derive(Debug, Clone)]
pub struct BackgroundSupervisor {
    tasks: Arc<Mutex<BTreeMap<String, BackgroundTask>>>,
    events: UnboundedSender<Event>,
}

impl BackgroundSupervisor {
    pub fn new(events: UnboundedSender<Event>) -> Self {
        Self {
            tasks: Arc::new(Mutex::new(BTreeMap::new())),
            events,
        }
    }

    pub async fn spawn(
        &self,
        command_text: &str,
        workspace: &Path,
    ) -> Result<String, BackgroundError> {
        if command_text.trim().is_empty() {
            return Err(BackgroundError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "background command cannot be empty",
            )));
        }
        let mut command = shell_command(command_text);
        command.current_dir(workspace).kill_on_drop(true);
        command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let child = Arc::new(Mutex::new(command.spawn()?));
        let (stop_tx, mut stop_rx) = tokio::sync::mpsc::unbounded_channel();
        let id = Uuid::new_v4().to_string();
        let task = BackgroundTask {
            info: BackgroundTaskInfo {
                id: id.clone(),
                command: command_text.into(),
                status: BackgroundStatus::Running,
                output: String::new(),
                exit_code: None,
            },
            stop: stop_tx,
        };
        self.tasks.lock().await.insert(id.clone(), task);
        let _ = self.events.send(Event::BackgroundStarted {
            task_id: id.clone(),
            command: command_text.into(),
        });
        let tasks = self.tasks.clone();
        let events = self.events.clone();
        let id_for_task = id.clone();
        tokio::spawn(async move {
            let id = id_for_task;
            let (stdout, stderr) = {
                let mut child = child.lock().await;
                (child.stdout.take(), child.stderr.take())
            };
            let read_stdout = async {
                if let Some(stdout) = stdout {
                    let mut lines = BufReader::new(stdout).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        append_output(&tasks, &id, &format!("{line}\n")).await;
                        let _ = events.send(Event::BackgroundOutput {
                            task_id: id.clone(),
                            text: line,
                        });
                    }
                }
            };
            let read_stderr = async {
                if let Some(stderr) = stderr {
                    let mut lines = BufReader::new(stderr).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        append_output(&tasks, &id, &format!("[stderr] {line}\n")).await;
                        let _ = events.send(Event::BackgroundOutput {
                            task_id: id.clone(),
                            text: format!("[stderr] {line}"),
                        });
                    }
                }
            };
            // Stop must also interrupt the output-reading phase. Otherwise a
            // child with open stdout/stderr pipes can remain alive until it
            // exits naturally, even when its cancellation channel was signaled.
            let stopped = tokio::select! {
                _ = async { tokio::join!(read_stdout, read_stderr); } => false,
                _ = stop_rx.recv() => {
                    let mut child = child.lock().await;
                    let _ = child.start_kill();
                    true
                }
            };
            let status = {
                let mut child = child.lock().await;
                child.wait().await
            };
            let (exit_code, succeeded) = match status {
                Ok(status) => (status.code(), status.success()),
                Err(_) => (None, false),
            };
            if let Some(task) = tasks.lock().await.get_mut(&id) {
                task.info.status = if stopped {
                    BackgroundStatus::Stopped
                } else if succeeded {
                    BackgroundStatus::Completed
                } else {
                    BackgroundStatus::Failed
                };
                task.info.exit_code = exit_code;
            }
            let _ = events.send(Event::BackgroundFinished {
                task_id: id,
                success: succeeded,
                exit_code,
            });
        });
        Ok(id)
    }

    pub async fn stop(&self, id: &str) -> Result<(), BackgroundError> {
        let task = self
            .tasks
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| BackgroundError::NotFound(id.into()))?;
        if task.info.status == BackgroundStatus::Running {
            let _ = task.stop.send(());
            let _ = self.events.send(Event::Info {
                message: format!("Stopping background task {id}."),
            });
        }
        Ok(())
    }

    pub async fn list(&self) -> Vec<BackgroundTaskInfo> {
        self.tasks
            .lock()
            .await
            .values()
            .map(|task| task.info.clone())
            .collect()
    }

    pub async fn get(&self, id: &str) -> Result<BackgroundTaskInfo, BackgroundError> {
        self.tasks
            .lock()
            .await
            .get(id)
            .map(|task| task.info.clone())
            .ok_or_else(|| BackgroundError::NotFound(id.into()))
    }
}

async fn append_output(tasks: &Arc<Mutex<BTreeMap<String, BackgroundTask>>>, id: &str, text: &str) {
    if let Some(task) = tasks.lock().await.get_mut(id) {
        task.info.output.push_str(text);
    }
}

fn shell_command(command_text: &str) -> Command {
    #[cfg(windows)]
    {
        let mut command = Command::new("cmd");
        command.arg("/C").arg(command_text);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = Command::new("sh");
        command.arg("-c").arg(command_text);
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn background_tasks_have_stable_ids_and_output() {
        let (events, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let supervisor = BackgroundSupervisor::new(events);
        let temp = tempfile::tempdir().unwrap();
        let id = supervisor.spawn("printf hello", temp.path()).await.unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if let Ok(event) = receiver.try_recv() {
                if matches!(event, Event::BackgroundFinished { .. }) {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "background task did not finish"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let task = supervisor.get(&id).await.unwrap();
        assert_eq!(task.status, BackgroundStatus::Completed);
        assert!(task.output.contains("hello"));
    }

    #[tokio::test]
    async fn stopped_tasks_have_a_distinct_status() {
        let (events, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let supervisor = BackgroundSupervisor::new(events);
        let temp = tempfile::tempdir().unwrap();
        let id = supervisor.spawn("sleep 10", temp.path()).await.unwrap();
        supervisor.stop(&id).await.unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if let Ok(event) = receiver.try_recv() {
                if matches!(event, Event::BackgroundFinished { .. }) {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "stopped background task did not finish"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            supervisor.get(&id).await.unwrap().status,
            BackgroundStatus::Stopped
        );
    }
}
