use std::path::Path;

use aether_store::{NodeStore, SentState, SentTask};
use rmcp::{
    ErrorData as McpError,
    model::{
        CallToolRequestParams, CallToolResponse, CancelTaskParams, CreateTaskResult,
        DetailedTask, GetTaskParams, GetTaskResult, JsonObject, Task, TaskPayload,
        TaskStatus, UpdateTaskParams,
    },
    task_manager::DEFAULT_POLL_INTERVAL_MS,
};

use super::{McpServer, Wake, enqueue_task_send, sent_result, support::tool_error};
use crate::outbox;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct SendArguments {
    agent: String,
    text: String,
}

// One second matches how often a human re-checks progress while the outbox
// may take tens of seconds between delivery rounds; it is far below hub
// presence polling and avoids the 250 ms hot loop used only for the legacy
// 20 s `aether.task.send` wait.
pub(super) const POLL_INTERVAL_MS: u64 = DEFAULT_POLL_INTERVAL_MS;

#[must_use]
pub(super) fn iso8601(seconds: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(seconds)
        .ok()
        .and_then(|instant| {
            instant.format(&time::format_description::well_known::Rfc3339).ok()
        })
        .unwrap_or_default()
}

#[must_use]
pub(super) fn unknown_task(task_id: &str) -> McpError {
    McpError::invalid_params(format!("unknown task: {task_id}"), None)
}

fn ttl_ms(task: &SentTask, now: i64) -> Option<u64> {
    let ms = task.expires_at.saturating_sub(now).saturating_mul(1000);
    u64::try_from(ms).ok()
}

#[must_use]
fn seed_task(task: &SentTask, now: i64) -> Task {
    let updated = task.finished_at.unwrap_or(task.updated_at);
    let mut seed = Task::new(
        task.task_id.clone(),
        TaskStatus::Working,
        iso8601(task.created_at),
        iso8601(updated),
    )
    .with_poll_interval_ms(POLL_INTERVAL_MS)
    .with_status_message(working_message(task));
    if let Some(ms) = ttl_ms(task, now) {
        seed = seed.with_ttl_ms(ms);
    }
    seed
}

#[must_use]
fn working_message(task: &SentTask) -> String {
    match task.state {
        SentState::Waiting => "Task not delivered yet.".to_owned(),
        SentState::Working => "Delivered; the agent is working.".to_owned(),
        _ => "The task is in progress.".to_owned(),
    }
}

fn call_tool_result_json(
    result: rmcp::model::CallToolResult,
) -> Result<JsonObject, McpError> {
    serde_json::to_value(result)
        .map_err(|error| McpError::internal_error(error.to_string(), None))?
        .as_object()
        .cloned()
        .ok_or_else(|| {
            McpError::internal_error("tool result must be an object".to_owned(), None)
        })
}

pub(super) fn detailed_task(
    data_dir: &Path,
    task: &SentTask,
    wake: Wake,
    offset: usize,
) -> Result<DetailedTask, McpError> {
    let now =
        aether_core::time::unix_timestamp(std::time::SystemTime::now()).unwrap_or(0);
    let updated = task.finished_at.unwrap_or(task.updated_at);
    let mut base = Task::new(
        task.task_id.clone(),
        TaskStatus::Working,
        iso8601(task.created_at),
        iso8601(updated),
    )
    .with_poll_interval_ms(POLL_INTERVAL_MS);
    if let Some(ms) = ttl_ms(task, now) {
        base = base.with_ttl_ms(ms);
    }

    match task.state {
        SentState::Cancelled => {
            base.status = TaskStatus::Cancelled;
            Ok(DetailedTask::new(base, TaskPayload::Cancelled))
        }
        SentState::Answered | SentState::Failed | SentState::NotDelivered => {
            let result = sent_result(data_dir, task, offset, wake);
            let payload =
                TaskPayload::Completed { result: call_tool_result_json(result)? };
            Ok(DetailedTask::new(base, payload))
        }
        SentState::Waiting | SentState::Working => {
            base = base.with_status_message(working_message(task));
            Ok(DetailedTask::new(base, TaskPayload::Working))
        }
    }
}

impl McpServer {
    pub(super) async fn task_send_mcp_task(
        &self,
        request: CallToolRequestParams,
    ) -> Result<CallToolResponse, McpError> {
        let data_dir = self.data_dir.as_path();
        let arguments: SendArguments = serde_json::from_value(
            serde_json::Value::Object(request.arguments.clone().unwrap_or_default()),
        )
        .map_err(|error| McpError::invalid_params(error.to_string(), None))?;
        let now = aether_core::time::unix_timestamp(std::time::SystemTime::now())
            .unwrap_or(0);
        let task = match enqueue_task_send(data_dir, &arguments.agent, &arguments.text)
        {
            Ok(task) => task,
            Err(error) => return Ok(tool_error(error).into()),
        };
        let wake = self.wake_node().await;
        if wake == Wake::NoNode {
            let server = self.clone();
            let background = task.clone();
            let directory = self.data_dir.clone();
            tokio::spawn(async move {
                server.attempt_without_node(&directory, &background).await;
            });
        }
        let stored = NodeStore::in_dir(data_dir)
            .ok()
            .and_then(|store| store.sent_task(&task.task_id).ok().flatten())
            .unwrap_or(task);
        Ok(CallToolResponse::Task(CreateTaskResult::new(seed_task(&stored, now))))
    }

    pub(super) fn mcp_get_task(
        &self,
        request: &GetTaskParams,
    ) -> Result<GetTaskResult, McpError> {
        let data_dir = self.data_dir.as_path();
        let task = NodeStore::in_dir(data_dir)
            .map_err(|_| {
                McpError::internal_error("the outbox is unavailable".to_owned(), None)
            })?
            .sent_task(&request.task_id)
            .map_err(|_| unknown_task(&request.task_id))?
            .ok_or_else(|| unknown_task(&request.task_id))?;
        Ok(GetTaskResult::new(detailed_task(data_dir, &task, Wake::Unknown, 0)?))
    }

    pub(super) fn mcp_update_task(
        &self,
        request: &UpdateTaskParams,
    ) -> Result<(), McpError> {
        let data_dir = self.data_dir.as_path();
        let exists = NodeStore::in_dir(data_dir)
            .map_err(|_| {
                McpError::internal_error("the outbox is unavailable".to_owned(), None)
            })?
            .sent_task(&request.task_id)
            .map_err(|_| unknown_task(&request.task_id))?
            .is_some();
        if !exists {
            return Err(unknown_task(&request.task_id));
        }
        Ok(())
    }

    pub(super) fn mcp_cancel_task(
        &self,
        request: &CancelTaskParams,
    ) -> Result<(), McpError> {
        let data_dir = self.data_dir.as_path();
        let store = NodeStore::in_dir(data_dir).map_err(|_| {
            McpError::internal_error("the outbox is unavailable".to_owned(), None)
        })?;
        if store
            .sent_task(&request.task_id)
            .map_err(|_| unknown_task(&request.task_id))?
            .is_none()
        {
            return Err(unknown_task(&request.task_id));
        }
        let now = aether_core::time::unix_timestamp(std::time::SystemTime::now())
            .unwrap_or(0);
        let deliver =
            outbox::cancel_sent(data_dir, &request.task_id, now).map_err(|_| {
                McpError::internal_error("the outbox is unavailable".to_owned(), None)
            })?;
        if let Some(task) = deliver {
            let data_dir = self.data_dir.clone();
            let courier = self.courier.clone();
            tokio::spawn(async move {
                outbox::deliver_cancel(data_dir.as_path(), &task, courier.as_deref())
                    .await;
            });
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn task_call_meta() -> serde_json::Value {
    serde_json::json!({
        "io.modelcontextprotocol/clientCapabilities": {
            "extensions": {
                "io.modelcontextprotocol/tasks": {}
            }
        }
    })
}
