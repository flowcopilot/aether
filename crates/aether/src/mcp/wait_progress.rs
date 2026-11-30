use aether_store::{SentState, SentTask};
use rmcp::{
    Peer, RoleServer,
    model::{ProgressNotificationParam, ProgressToken, RequestMetaObject},
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskProgressKey {
    state: SentState,
    host_state: Option<String>,
}

impl TaskProgressKey {
    fn from_task(task: &SentTask) -> Self {
        Self { state: task.state, host_state: task.host_state.clone() }
    }

    fn delivered(&self) -> bool {
        self.state == SentState::Working || self.host_state.is_some()
    }
}

fn progress_message(
    previous: Option<&TaskProgressKey>,
    current: &TaskProgressKey,
) -> Option<&'static str> {
    if current.state.is_active() {
        let now_delivered = current.delivered();
        let was_delivered = previous.is_some_and(TaskProgressKey::delivered);
        if !was_delivered && now_delivered {
            return Some("Task sent to the agent.");
        }
        if let Some(prev) = previous
            && was_delivered
            && now_delivered
            && prev.host_state != current.host_state
        {
            return Some("The agent is working.");
        }
        None
    } else if previous.is_some_and(|prev| prev.state.is_active()) {
        Some("The task finished.")
    } else {
        None
    }
}

pub struct WaitProgressSink<'a> {
    peer: &'a Peer<RoleServer>,
    token: ProgressToken,
    progress: f64,
    last: Option<TaskProgressKey>,
}

impl<'a> WaitProgressSink<'a> {
    #[must_use]
    pub fn from_meta(
        peer: &'a Peer<RoleServer>,
        meta: &RequestMetaObject,
    ) -> Option<Self> {
        meta.get_progress_token().map(|token| Self {
            peer,
            token,
            progress: 0.0,
            last: None,
        })
    }

    pub(crate) async fn observe_task(&mut self, task: &SentTask) {
        let key = TaskProgressKey::from_task(task);
        if self.last.as_ref() == Some(&key) {
            return;
        }
        let message = progress_message(self.last.as_ref(), &key);
        self.last = Some(key);
        let Some(message) = message else {
            return;
        };
        self.progress += 1.0;
        let _ = self
            .peer
            .notify_progress(
                ProgressNotificationParam::new(self.token.clone(), self.progress)
                    .with_message(message),
            )
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(state: SentState, host_state: Option<&str>) -> TaskProgressKey {
        TaskProgressKey { state, host_state: host_state.map(str::to_owned) }
    }

    #[test]
    fn progress_message_covers_delivery_working_and_end() {
        let waiting = key(SentState::Waiting, None);
        assert_eq!(
            progress_message(None, &waiting),
            None,
            "the first snapshot is not a change"
        );
        let working = key(SentState::Working, None);
        assert_eq!(
            progress_message(Some(&waiting), &working),
            Some("Task sent to the agent.")
        );
        let working_progress = key(SentState::Working, Some("running"));
        assert_eq!(
            progress_message(Some(&working), &working_progress),
            Some("The agent is working.")
        );
        let answered = key(SentState::Answered, Some("running"));
        assert_eq!(
            progress_message(Some(&working_progress), &answered),
            Some("The task finished.")
        );
    }

    #[test]
    fn progress_message_ignores_unchanged_snapshots_before_observe() {
        let waiting = key(SentState::Waiting, None);
        assert_eq!(progress_message(Some(&waiting), &waiting), None);
    }

    #[test]
    fn delivery_can_start_from_host_state() {
        let waiting = key(SentState::Waiting, None);
        let host_state = key(SentState::Waiting, Some("queued"));
        assert_eq!(
            progress_message(Some(&waiting), &host_state),
            Some("Task sent to the agent.")
        );
    }
}
