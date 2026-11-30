use schemars::JsonSchema;
use serde::Serialize;

#[derive(Serialize, JsonSchema)]
pub struct SettingsGetOutput {
    pub policy: Option<PolicySnapshot>,
    #[serde(rename = "relayUrl")]
    pub relay_url: Option<String>,
    #[serde(rename = "hubUrl")]
    pub hub_url: Option<String>,
    #[serde(rename = "policyChangesNeedRestart")]
    pub policy_changes_need_restart: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct PolicySnapshot {
    pub workspace: std::path::PathBuf,
    #[serde(rename = "maxContextTokens")]
    pub max_context_tokens: u32,
    #[serde(rename = "maxSeconds")]
    pub max_seconds: u64,
    #[serde(rename = "queueGlobal")]
    pub queue_global: usize,
    #[serde(rename = "queuePerPeer")]
    pub queue_per_peer: usize,
    #[serde(rename = "runningTasks")]
    pub running_tasks: usize,
}

#[derive(Serialize, JsonSchema)]
pub struct PolicyUpdateOutput {
    pub status: String,
    #[serde(rename = "restartRequired")]
    pub restart_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct SettingStatusOutput {
    pub status: String,
    #[serde(rename = "restartRequired", skip_serializing_if = "Option::is_none")]
    pub restart_required: Option<bool>,
}

#[derive(Serialize, JsonSchema)]
pub struct NameGetOutput {
    pub name: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct NameSetOutput {
    pub name: String,
}

#[derive(Serialize, JsonSchema)]
pub struct CodeCreateOutput {
    pub code: String,
}

#[derive(Serialize, JsonSchema)]
pub struct CodeImportOutput {
    pub agent: String,
}

#[derive(Serialize, JsonSchema)]
pub struct AccessListOutput {
    pub grants: Vec<crate::admin_socket::DirectGrantInfo>,
}

#[derive(Serialize, JsonSchema)]
pub struct GroupsListOutput {
    pub groups: Vec<serde_json::Value>,
}

#[derive(Serialize, JsonSchema)]
pub struct AuditListOutput {
    pub items: Vec<serde_json::Value>,
    pub next_cursor: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
pub struct AgentsListOutput {
    pub agents: Vec<serde_json::Value>,
}

#[derive(Serialize, JsonSchema)]
pub struct AgentsFindOutput {
    pub agents: Vec<serde_json::Value>,
}

#[derive(Serialize, JsonSchema)]
pub struct PeopleFindOutput {
    pub people: Vec<serde_json::Value>,
    pub note: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct InboxListOutput {
    pub tasks: Vec<serde_json::Value>,
    #[serde(rename = "nextCursor")]
    pub next_cursor: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct InvitesListOutput {
    pub invites: Vec<serde_json::Value>,
}

#[derive(Serialize, JsonSchema)]
pub struct InviteMutationOutput {
    pub id: String,
    pub status: String,
}

#[derive(Serialize, JsonSchema)]
pub struct AccessRequestOutput {
    #[serde(rename = "requestId")]
    pub request_id: String,
    pub agent: String,
    pub status: String,
    pub message: String,
}

#[derive(Serialize, JsonSchema)]
pub struct UntrustedAnswerPart {
    pub note: String,
    pub answer: String,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SentResultOutput {
    pub task_id: String,
    pub agent: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untrusted: Option<UntrustedAnswerPart>,
    #[serde(rename = "nextOffset", skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_running: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}
