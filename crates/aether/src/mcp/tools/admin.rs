use aether_store::NodeStore;
use rmcp::{
    handler::server::{tool::RequestState, wrapper::Parameters},
    model::{CallToolResponse, CallToolResult, ErrorData, RequestMetaObject},
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::access_groups::{self, Action};
use crate::admin::ChangeRequest;
use crate::admin_socket::{Request, Response};
use crate::hub_client::{AgentKind, valid_name_part};

use super::super::McpServer;
use super::super::output::{
    AccessListOutput, AuditListOutput, CodeCreateOutput, CodeImportOutput,
    GroupsListOutput, NameGetOutput, NameSetOutput, PolicySnapshot, PolicyUpdateOutput,
    SettingStatusOutput, SettingsGetOutput,
};
use super::super::support::{
    AuditField, audit_item, no_node, refused, tool_error, tool_success,
    tool_success_value,
};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuditArguments {
    pub cursor: Option<usize>,
    pub limit: Option<usize>,
    pub fields: Vec<AuditField>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeArguments {
    pub change: ChangeRequest,
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupArguments {
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupMemberArguments {
    pub group: String,
    pub agent: String,
    pub endpoint_id: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyUpdateArguments {
    /// Existing absolute folder for new empty task folders.
    pub workspace: Option<String>,
    pub max_context_tokens: Option<u32>,
    pub max_seconds: Option<u64>,
    pub queue_global: Option<usize>,
    pub queue_per_peer: Option<usize>,
    /// How many tasks the node runs at once, from 1 to 32.
    pub running_tasks: Option<usize>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UrlSettingArguments {
    /// An HTTP(S) URL, or "off" to turn this connection off.
    pub url: String,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NameArguments {
    pub handle: String,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeInviteArguments {
    pub friend_name: String,
    pub endpoint_id: String,
    pub days: u64,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeImportArguments {
    pub code: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeArguments {
    pub grant_id: String,
    #[serde(default)]
    pub dry_run: bool,
}

#[tool_router(router = admin_tool_router, vis = "pub(crate)")]
impl McpServer {
    #[tool(
        name = "aether.settings.get",
        title = "Get node settings",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::SettingsGetOutput>(),
        annotations(
            title = "Get node settings",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        ),
        description = "Read the node's saved task policy, relay and hub settings. Task policy changes need a node restart."
    )]
    async fn settings_get(&self) -> CallToolResult {
        let data_dir = self.data_dir.as_path();
        let policy = match crate::policy::policy_settings(data_dir) {
            Ok(policy) => policy.map(|settings| PolicySnapshot {
                workspace: settings.workspace,
                max_context_tokens: settings.max_context_tokens,
                max_seconds: settings.max_seconds,
                queue_global: settings.queue.global,
                queue_per_peer: settings.queue.per_peer,
                running_tasks: settings.queue.running,
            }),
            Err(_) => return tool_error("the node policy is unavailable"),
        };
        let Ok(relay_url) =
            crate::settings::setting::<crate::transport::relay::Relay>(data_dir)
        else {
            return tool_error("the node relay setting is unavailable");
        };
        let Ok(hub_url) = self.node_hub().resolve_url() else {
            return tool_error("the node hub setting is unavailable");
        };
        tool_success_value(&SettingsGetOutput {
            policy,
            relay_url,
            hub_url,
            policy_changes_need_restart: true,
        })
    }

    #[tool(
        name = "aether.settings.update_policy",
        title = "Update task policy",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::PolicyUpdateOutput>(),
        annotations(
            title = "Update task policy",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false,
        ),
        description = "Validate or save task policy limits and the task folder root. Omitted fields keep their values. A new task folder root or a higher limit waits for the owner's confirmation on the Advanced page. MCP clients with URL elicitation receive that page link. Saved changes take effect after a node restart."
    )]
    async fn settings_update_policy(
        &self,
        Parameters(arguments): Parameters<PolicyUpdateArguments>,
        request_state: RequestState,
        meta: RequestMetaObject,
    ) -> Result<CallToolResponse, ErrorData> {
        use super::super::elicitation::{
            advanced_pending_url, digest_of, err_response, ok_response,
            opened_retry_state, seal_state, url_elicitation, url_mode,
        };

        const KIND: &str = "policy_update";
        const TOOL: &str = "aether.settings.update_policy";
        const POLICY_ID: &str = "policy";

        let data_dir = self.data_dir.as_path();
        if arguments.workspace.is_none()
            && arguments.max_context_tokens.is_none()
            && arguments.max_seconds.is_none()
            && arguments.queue_global.is_none()
            && arguments.queue_per_peer.is_none()
            && arguments.running_tasks.is_none()
        {
            return err_response("give at least one policy field");
        }
        match crate::policy::policy_settings(data_dir) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return err_response("start the node once to create its policy");
            }
            Err(_) => return err_response("the node policy is unavailable"),
        }
        let digest = digest_of(&arguments)?;
        let RequestState(retry_state) = request_state;
        if let Some(state) = retry_state
            && let Some(opened) = opened_retry_state(
                data_dir,
                TOOL,
                &digest,
                RequestState(Some(state)),
                KIND,
            )?
        {
            let store = NodeStore::in_dir(data_dir).map_err(|_| {
                ErrorData::internal_error("the node policy is unavailable", None)
            })?;
            if opened.item_id != POLICY_ID {
                return err_response("requestState does not match this tool call");
            }
            let active = store.pending_changes().is_ok_and(|changes| {
                changes.iter().any(|change| change.id == POLICY_ID)
            });
            if store.pending_change_ignoring_expiry(POLICY_ID).is_ok() {
                if active {
                    return ok_response(tool_success_value(&PolicyUpdateOutput {
                        status: "pending".to_owned(),
                        restart_required: false,
                        next: Some(
                            "The owner confirms this change on the Advanced page."
                                .to_owned(),
                        ),
                    }));
                }
                return ok_response(tool_success_value(&PolicyUpdateOutput {
                    status: "expired".to_owned(),
                    restart_required: false,
                    next: Some(
                        "The pending policy change expired on the Advanced page."
                            .to_owned(),
                    ),
                }));
            }
            if policy_matches_arguments(data_dir, &arguments) {
                return ok_response(tool_success_value(&PolicyUpdateOutput {
                    status: "saved".to_owned(),
                    restart_required: true,
                    next: None,
                }));
            }
            return ok_response(tool_success_value(&PolicyUpdateOutput {
                status: "cancelled".to_owned(),
                restart_required: false,
                next: Some(
                    "The pending policy change was removed on the Advanced page."
                        .to_owned(),
                ),
            }));
        }
        let response = self.ask(&Request::UpdatePolicy {
            workspace: arguments.workspace.clone(),
            max_context_tokens: arguments.max_context_tokens,
            max_seconds: arguments.max_seconds,
            queue_global: arguments.queue_global,
            queue_per_peer: arguments.queue_per_peer,
            running_tasks: arguments.running_tasks,
            dry_run: arguments.dry_run,
        });
        match response {
            Ok(Response::Validated) => {
                ok_response(tool_success_value(&PolicyUpdateOutput {
                    status: "validated".to_owned(),
                    restart_required: false,
                    next: None,
                }))
            }
            Ok(Response::Applied) => {
                ok_response(tool_success_value(&PolicyUpdateOutput {
                    status: "saved".to_owned(),
                    restart_required: true,
                    next: None,
                }))
            }
            Ok(Response::Pending) => {
                let pending = tool_success_value(&PolicyUpdateOutput {
                    status: "pending".to_owned(),
                    restart_required: false,
                    next: Some(
                        "The owner confirms this change on the Advanced page."
                            .to_owned(),
                    ),
                });
                if url_mode(&meta)
                    && !arguments.dry_run
                    && let (Some(url), Ok(sealed)) = (
                        advanced_pending_url(data_dir),
                        seal_state(
                            data_dir,
                            TOOL,
                            &digest,
                            KIND,
                            POLICY_ID,
                            digest.clone(),
                        ),
                    )
                {
                    return Ok(url_elicitation(
                        "Confirm this policy change on the Advanced page.",
                        url,
                        sealed,
                    ));
                }
                ok_response(pending)
            }
            Ok(Response::Error { code }) => {
                ok_response(refused("the policy change", &code))
            }
            _ => err_response("administration service is unavailable"),
        }
    }

    #[tool(
        name = "aether.settings.set_relay",
        title = "Set relay URL",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::SettingStatusOutput>(),
        annotations(
            title = "Set relay URL",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true,
        ),
        description = "Set the node's relay URL. Use 'off' for local access only. A running node switches relay now; otherwise the saved choice applies on its next start."
    )]
    async fn settings_set_relay(
        &self,
        Parameters(arguments): Parameters<UrlSettingArguments>,
    ) -> CallToolResult {
        let data_dir = self.data_dir.as_path();
        let url = arguments.url.trim();
        let relay = if url.is_empty() || url == crate::transport::relay::RELAY_OFF {
            None
        } else {
            Some(url)
        };
        if relay.is_some_and(|url| !crate::transport::relay::valid_relay_url(url)) {
            return tool_error("use a relay URL that starts with https://, or 'off'");
        }
        if arguments.dry_run {
            return tool_success_value(&SettingStatusOutput {
                status: "validated".to_owned(),
                restart_required: None,
            });
        }
        match self.ask(&Request::SetRelay { url: relay.map(str::to_owned) }) {
            Ok(Response::Applied) => tool_success_value(&SettingStatusOutput {
                status: "applied".to_owned(),
                restart_required: Some(false),
            }),
            Ok(Response::Error { code }) => refused("the relay", &code),
            // No node runs: it uses the saved choice on its next start.
            Err(error) if no_node(&error) => {
                match NodeStore::in_dir(data_dir).and_then(|mut store| {
                    store.save_relay(
                        relay.unwrap_or(crate::transport::relay::RELAY_OFF),
                        aether_store::AuditActor::Mcp,
                    )
                }) {
                    Ok(()) => tool_success_value(&SettingStatusOutput {
                        status: "saved".to_owned(),
                        restart_required: Some(true),
                    }),
                    Err(_) => tool_error("the relay setting could not be saved"),
                }
            }
            _ => tool_error("the running node is unavailable"),
        }
    }

    #[tool(
        name = "aether.name.get",
        title = "Get hub name",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::NameGetOutput>(),
        annotations(
            title = "Get hub name",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true,
        ),
        description = "Read this node's name on the Aether hub."
    )]
    async fn name_get(&self) -> CallToolResult {
        let hub = match self.hub() {
            Ok(hub) => hub,
            Err(error) => return tool_error(error),
        };
        match hub.account().await {
            Ok(account) => tool_success_value(&NameGetOutput {
                name: account.map(|account| account.handle),
            }),
            Err(error) => tool_error(error.to_string()),
        }
    }

    #[tool(
        name = "aether.name.set",
        title = "Set hub name",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::NameSetOutput>(),
        annotations(
            title = "Set hub name",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true,
        ),
        description = "Claim or change this node's name on the Aether hub. The hub adds a number, as in ana#0042. A first claim keeps the agent type of this node, else makes a personal agent: claim a service agent on the Aether page."
    )]
    async fn name_set(
        &self,
        Parameters(arguments): Parameters<NameArguments>,
    ) -> CallToolResult {
        let handle = arguments.handle.trim();
        if !valid_name_part(handle) {
            return tool_error(
                "use 1 to 32 lowercase letters, digits, dots, dashes or underscores",
            );
        }
        let hub = match self.hub() {
            Ok(hub) => hub,
            Err(error) => return tool_error(error),
        };
        let data_dir = self.data_dir.as_path();
        if arguments.dry_run {
            return tool_success("validated");
        }
        // The hub sets the type once: only the first claim names it.
        let kind = match hub.account().await {
            Ok(None) => Some(
                crate::hub_client::settings::agent_kind(data_dir)
                    .unwrap_or(AgentKind::Personal),
            ),
            Ok(Some(_)) => None,
            Err(error) => return tool_error(error.to_string()),
        };
        match hub.claim(handle, kind).await {
            Ok(account) => {
                crate::hub_membership::keep_hub_name(data_dir, &account.handle);
                let _ = crate::hub_client::settings::store_agent_kind(
                    data_dir,
                    account.kind,
                );
                tool_success_value(&NameSetOutput { name: account.handle })
            }
            Err(error) => tool_error(error.to_string()),
        }
    }

    #[tool(
        name = "aether.invites.code_create",
        title = "Create connect code",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::CodeCreateOutput>(),
        annotations(
            title = "Create connect code",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false,
        ),
        description = "Grant a person direct access and return a one-time connect code for their endpoint. The running node applies the grant at once."
    )]
    async fn invites_code_create(
        &self,
        Parameters(arguments): Parameters<CodeInviteArguments>,
    ) -> CallToolResult {
        if !crate::direct::valid_name(&arguments.friend_name)
            || arguments
                .endpoint_id
                .split_whitespace()
                .collect::<String>()
                .parse::<iroh::EndpointId>()
                .is_err()
            || !crate::direct::valid_direct_invite_days(arguments.days)
        {
            return tool_error(
                "use a valid friend name, endpoint ID and 1, 7 or 30 days",
            );
        }
        if arguments.dry_run {
            return tool_success("validated");
        }
        match self.ask(&Request::CreateInvite {
            friend_name: arguments.friend_name,
            endpoint_id: arguments.endpoint_id.split_whitespace().collect(),
            days: arguments.days,
        }) {
            Ok(Response::Invitation { line }) => {
                tool_success_value(&CodeCreateOutput { code: line })
            }
            Ok(Response::Error { code }) => refused("the invite", &code),
            _ => tool_error("the running node is unavailable"),
        }
    }

    #[tool(
        name = "aether.invites.code_import",
        title = "Import connect code",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::CodeImportOutput>(),
        annotations(
            title = "Import connect code",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false,
        ),
        description = "Import a connect code that another person gave this computer. It becomes an agent you can send tasks to."
    )]
    async fn invites_code_import(
        &self,
        Parameters(arguments): Parameters<CodeImportArguments>,
    ) -> CallToolResult {
        let data_dir = self.data_dir.as_path();
        let bundle = match crate::direct::InvitationBundle::decode(&arguments.code) {
            Ok(bundle) => bundle,
            Err(error) => return tool_error(error.to_string()),
        };
        match crate::direct::import_bundle(data_dir, &bundle) {
            Ok(invitation) => {
                tool_success_value(&CodeImportOutput { agent: invitation.agent_id })
            }
            Err(error) => tool_error(error.to_string()),
        }
    }

    #[tool(
        name = "aether.access.list",
        title = "List direct access",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::AccessListOutput>(),
        annotations(
            title = "List direct access",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        ),
        description = "List direct access and PACT delegations for this running node and their grant IDs."
    )]
    async fn access_list(&self) -> CallToolResult {
        match self.ask(&Request::OwnerGrants) {
            Ok(Response::DirectGrants { grants }) => {
                tool_success_value(&AccessListOutput { grants })
            }
            _ => tool_error("the running node is unavailable"),
        }
    }

    #[tool(
        name = "aether.access.revoke",
        title = "Revoke direct access",
        annotations(
            title = "Revoke direct access",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false,
        ),
        description = "Revoke direct access or a PACT delegation by grant ID. The running node stops accepting new tasks from that grant at once."
    )]
    async fn access_revoke(
        &self,
        Parameters(arguments): Parameters<RevokeArguments>,
    ) -> CallToolResult {
        if arguments.grant_id.is_empty() {
            return tool_error("give a grant ID from aether.access.list");
        }
        if arguments.dry_run {
            return tool_success("validated");
        }
        match self.ask(&Request::RevokeGrant { id: arguments.grant_id }) {
            Ok(Response::Applied) => tool_success("revoked"),
            Ok(Response::Error { code }) => refused("the revocation", &code),
            _ => tool_error("the running node is unavailable"),
        }
    }
    #[tool(
        name = "aether.groups.list",
        title = "List access groups",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::GroupsListOutput>(),
        annotations(
            title = "List access groups",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        ),
        description = "List incoming access groups and their members."
    )]
    async fn groups_list(&self) -> CallToolResult {
        let data_dir = self.data_dir.as_path();
        match access_groups::list(data_dir) {
            Ok(groups) => tool_success_value(&GroupsListOutput {
                groups: groups
                    .iter()
                    .map(|group| {
                        json!({
                            "name": group.name,
                            "members": group
                                .members
                                .iter()
                                .map(|member| {
                                    json!({
                                        "agent": member.agent_id,
                                        "endpointId": member.endpoint_id,
                                    })
                                })
                                .collect::<Vec<_>>(),
                        })
                    })
                    .collect(),
            }),
            Err(error) => tool_error(error),
        }
    }

    #[tool(
        name = "aether.groups.create",
        title = "Create access group",
        annotations(
            title = "Create access group",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false,
        ),
        description = "Create a named incoming access group."
    )]
    async fn groups_create(
        &self,
        Parameters(arguments): Parameters<GroupArguments>,
    ) -> CallToolResult {
        self.group_change(Action::Create, &arguments.name, None, None)
    }

    #[tool(
        name = "aether.groups.add",
        title = "Add group member",
        annotations(
            title = "Add group member",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        ),
        description = "Add a person with active direct access to an incoming access group."
    )]
    async fn groups_add(
        &self,
        Parameters(arguments): Parameters<GroupMemberArguments>,
    ) -> CallToolResult {
        self.group_change(
            Action::Add,
            &arguments.group,
            Some(&arguments.agent),
            arguments.endpoint_id.as_deref(),
        )
    }

    #[tool(
        name = "aether.groups.remove",
        title = "Remove group member",
        annotations(
            title = "Remove group member",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false,
        ),
        description = "Remove a person from an incoming access group."
    )]
    async fn groups_remove(
        &self,
        Parameters(arguments): Parameters<GroupMemberArguments>,
    ) -> CallToolResult {
        self.group_change(
            Action::Remove,
            &arguments.group,
            Some(&arguments.agent),
            arguments.endpoint_id.as_deref(),
        )
    }

    #[tool(
        name = "aether.groups.delete",
        title = "Delete access group",
        annotations(
            title = "Delete access group",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false,
        ),
        description = "Delete an incoming access group and its memberships."
    )]
    async fn groups_delete(
        &self,
        Parameters(arguments): Parameters<GroupArguments>,
    ) -> CallToolResult {
        self.group_change(Action::Delete, &arguments.name, None, None)
    }
    #[tool(
        name = "aether.audit.list",
        title = "List audit log",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::AuditListOutput>(),
        annotations(
            title = "List audit log",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        ),
        description = "List redacted administration audit results."
    )]
    async fn audit_list(
        &self,
        Parameters(arguments): Parameters<AuditArguments>,
    ) -> CallToolResult {
        let cursor = arguments.cursor.unwrap_or(0);
        let limit = arguments.limit.unwrap_or(50);
        if !(1..=50).contains(&limit) {
            return tool_error("aether.audit.list limit must be from 1 to 50");
        }
        if arguments.fields.is_empty() || arguments.fields.len() > 3 {
            return tool_error("aether.audit.list requires one to three fields");
        }
        if arguments.fields.iter().enumerate().any(|(index, field)| {
            arguments.fields.iter().take(index).any(|seen| seen == field)
        }) {
            return tool_error("aether.audit.list fields must be unique");
        }
        let entries = match self.audit_entries(cursor, limit.saturating_add(1)) {
            Ok(entries) => entries,
            Err(message) => return tool_error(message),
        };
        let has_more = entries.len() > limit;
        let items = entries
            .into_iter()
            .take(limit)
            .map(|entry| audit_item(&arguments.fields, &entry))
            .collect::<Vec<_>>();
        let next_cursor = has_more.then_some(cursor.saturating_add(items.len()));
        tool_success_value(&AuditListOutput { items, next_cursor })
    }

    #[tool(
        name = "aether.change",
        title = "Apply administration change",
        annotations(
            title = "Apply administration change",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false,
        ),
        description = "Validate or apply one typed administration change. A high-risk change waits for the owner's confirmation on the Advanced page. MCP clients with URL elicitation receive that page link."
    )]
    async fn change(
        &self,
        Parameters(arguments): Parameters<ChangeArguments>,
        request_state: RequestState,
        meta: RequestMetaObject,
    ) -> Result<CallToolResponse, ErrorData> {
        use super::super::elicitation::{
            advanced_pending_url, digest_of, err_response, ok_response,
            opened_retry_state, seal_state, url_elicitation, url_mode,
        };

        const KIND: &str = "admin_change";
        const TOOL: &str = "aether.change";

        let data_dir = self.data_dir.as_path();
        let digest = digest_of(&arguments)?;
        let change_id = arguments.change.id().to_owned();
        let RequestState(retry_state) = request_state;
        if let Some(state) = retry_state
            && let Some(opened) = opened_retry_state(
                data_dir,
                TOOL,
                &digest,
                RequestState(Some(state)),
                KIND,
            )?
        {
            if opened.item_id != change_id {
                return err_response("requestState does not match this tool call");
            }
            let store = NodeStore::in_dir(data_dir).map_err(|_| {
                ErrorData::internal_error("administration service is unavailable", None)
            })?;
            let active = store.pending_changes().is_ok_and(|changes| {
                changes.iter().any(|change| change.id == change_id)
            });
            if store.pending_change_ignoring_expiry(&change_id).is_ok() {
                if active {
                    return ok_response(tool_success("pending local confirmation"));
                }
                return ok_response(tool_error(
                    "the pending change expired on the Advanced page",
                ));
            }
            if change_confirmed(data_dir, &arguments.change) {
                return ok_response(tool_success("applied"));
            }
            return ok_response(tool_error(
                "the pending change was removed on the Advanced page",
            ));
        }
        match self.change_request(arguments.change, arguments.dry_run) {
            Ok("validated") => ok_response(tool_success("validated")),
            Ok("applied") => ok_response(tool_success("applied")),
            Ok("pending local confirmation") => {
                if url_mode(&meta)
                    && !arguments.dry_run
                    && let (Some(url), Ok(sealed)) = (
                        advanced_pending_url(data_dir),
                        seal_state(
                            data_dir,
                            TOOL,
                            &digest,
                            KIND,
                            &change_id,
                            digest.clone(),
                        ),
                    )
                {
                    return Ok(url_elicitation(
                        "Confirm this administration change on the Advanced page.",
                        url,
                        sealed,
                    ));
                }
                ok_response(tool_success("pending local confirmation"))
            }
            Ok(message) => ok_response(tool_success(message)),
            Err(message) => err_response(message),
        }
    }
    #[tool(
        name = "aether.settings.set_hub",
        title = "Set name hub URL",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::SettingStatusOutput>(),
        annotations(
            title = "Set name hub URL",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true,
        ),
        description = "Request a name hub URL change. Use 'off' to turn name invites off. The owner must confirm the change on the Advanced page."
    )]
    async fn settings_set_hub(
        &self,
        Parameters(arguments): Parameters<UrlSettingArguments>,
    ) -> CallToolResult {
        if crate::admin::normalized_hub(&arguments.url).is_err() {
            return tool_error("use an HTTPS hub URL, or 'off'");
        }
        let status = if arguments.dry_run {
            "validated"
        } else {
            match self.ask(&Request::SetHub { url: arguments.url }) {
                Ok(Response::Applied) => "saved",
                Ok(Response::Pending) => "pending local confirmation",
                Ok(Response::Error { code }) => {
                    return refused("the hub setting", &code);
                }
                _ => return tool_error("the running node is unavailable"),
            }
        };
        tool_success_value(&SettingStatusOutput {
            status: status.to_owned(),
            restart_required: Some(false),
        })
    }
}

fn change_confirmed(data_dir: &std::path::Path, change: &ChangeRequest) -> bool {
    let Ok(store) = NodeStore::in_dir(data_dir) else {
        return false;
    };
    match change {
        ChangeRequest::Workspace { path, .. } => store
            .current_workspace()
            .ok()
            .flatten()
            .is_some_and(|workspace| workspace == *path),
        ChangeRequest::Grant { id, grant } => {
            let encoded = crate::identity::encode_grant(grant).unwrap_or_default();
            store
                .applied_change(aether_store::ChangeKind::Grant, id)
                .ok()
                .flatten()
                .is_some_and(|value| value == encoded)
        }
        ChangeRequest::Directory { id, url } => store
            .applied_change(aether_store::ChangeKind::Directory, id)
            .ok()
            .flatten()
            .is_some_and(|value| value == *url),
        ChangeRequest::Capability { id, capability } => store
            .applied_change(aether_store::ChangeKind::Capability, id)
            .ok()
            .flatten()
            .is_some_and(|value| value == *capability),
        ChangeRequest::Limit { id, limit } => store
            .applied_change(aether_store::ChangeKind::Limit, id.as_str())
            .ok()
            .flatten()
            .is_some_and(|value| value == limit.to_string()),
        ChangeRequest::Policy { .. } | ChangeRequest::Hub { .. } => false,
    }
}

fn policy_matches_arguments(
    data_dir: &std::path::Path,
    arguments: &PolicyUpdateArguments,
) -> bool {
    let Ok(Some(saved)) = crate::policy::policy_settings(data_dir) else {
        return false;
    };
    let mut expected = saved.clone();
    if let Some(workspace) = &arguments.workspace {
        expected.workspace = workspace.clone().into();
    }
    if let Some(value) = arguments.max_context_tokens {
        expected.max_context_tokens = value;
    }
    if let Some(value) = arguments.max_seconds {
        expected.max_seconds = value;
    }
    if let Some(value) = arguments.queue_global {
        expected.queue.set(aether_core::limits::QueueLimitId::Global, value);
    }
    if let Some(value) = arguments.queue_per_peer {
        expected.queue.set(aether_core::limits::QueueLimitId::PerPeer, value);
    }
    if let Some(value) = arguments.running_tasks {
        expected.queue.set(aether_core::limits::QueueLimitId::Running, value);
    }
    saved == expected
}

#[cfg(test)]
mod tests {

    use std::sync::Arc;

    use aether_store::NodeStore;
    use rmcp::{
        handler::server::{tool::RequestState, wrapper::Parameters},
        model::{CallToolResponse, RequestMetaObject},
    };

    use crate::mcp::McpServer;
    use crate::mcp::support::AuditField;

    use super::{
        AuditArguments, ChangeArguments, CodeImportArguments, CodeInviteArguments,
        GroupArguments, NameArguments, PolicyUpdateArguments, RevokeArguments,
        UrlSettingArguments,
    };
    use crate::{
        admin::{
            ChangeRequest, shared_with_store,
            test_support::{FakeNode, shared_in},
        },
        admin_socket::start,
    };

    use super::super::test_support::*;

    async fn call_policy(
        server: &McpServer,
        arguments: Parameters<PolicyUpdateArguments>,
    ) -> rmcp::model::CallToolResult {
        complete_tool_result(
            server
                .settings_update_policy(
                    arguments,
                    RequestState(None),
                    RequestMetaObject::default(),
                )
                .await,
        )
    }

    async fn call_change(
        server: &McpServer,
        arguments: Parameters<ChangeArguments>,
    ) -> rmcp::model::CallToolResult {
        complete_tool_result(
            server
                .change(arguments, RequestState(None), RequestMetaObject::default())
                .await,
        )
    }

    #[tokio::test]
    async fn group_tools_use_the_nodes_data_directory() {
        let directory = tempfile::tempdir().expect("directory must create");
        let store =
            aether_store::NodeStore::in_dir(directory.path()).expect("store must open");
        drop(store);
        let server = served(directory.path(), shared_in(directory.path()));
        let created = server
            .groups_create(Parameters(GroupArguments { name: "work".to_owned() }))
            .await;
        assert_eq!(created.is_error, Some(false));
        let groups = decode(&server.groups_list().await);
        assert!(
            groups["groups"]
                .as_array()
                .expect("groups must list")
                .iter()
                .any(|group| group["name"] == "work")
        );
        let deleted = server
            .groups_delete(Parameters(GroupArguments { name: "work".to_owned() }))
            .await;
        assert_eq!(deleted.is_error, Some(false));
    }

    #[tokio::test]
    async fn settings_tools_save_the_policy_used_by_the_owner_page() {
        let directory = tempfile::tempdir().expect("directory must create");
        let data_dir = directory.path().join("node");
        crate::node_builder::load_or_create_service(
            &directory.path().join("missing-policy.json"),
            &data_dir,
            "codex".into(),
            None,
        )
        .expect("first policy must create");
        let administration = shared_in(&data_dir);
        let server = served(&data_dir, administration.clone());
        let request = PolicyUpdateArguments {
            workspace: None,
            max_context_tokens: None,
            max_seconds: Some(75),
            queue_global: Some(2),
            queue_per_peer: None,
            running_tasks: None,
            dry_run: true,
        };
        let validated = call_policy(&server, Parameters(request)).await;
        assert_eq!(validated.is_error, Some(false), "{}", decode_text(&validated));
        assert_eq!(
            crate::policy::policy_settings(&data_dir)
                .expect("policy must read")
                .expect("policy must exist")
                .max_seconds,
            120
        );
        let saved = call_policy(
            &server,
            Parameters(PolicyUpdateArguments {
                workspace: None,
                max_context_tokens: None,
                max_seconds: Some(75),
                queue_global: None,
                queue_per_peer: None,
                running_tasks: None,
                dry_run: false,
            }),
        )
        .await;
        assert_eq!(saved.is_error, Some(false));
        assert_eq!(decode(&saved)["restartRequired"], true);
        let settings = crate::policy::policy_settings(&data_dir)
            .expect("policy must read")
            .expect("policy must exist");
        assert_eq!(settings.max_seconds, 75);

        // A higher limit or another task folder root waits for the owner.
        let other = directory.path().join("other");
        std::fs::create_dir(&other).expect("folder must create");
        let raised = call_policy(
            &server,
            Parameters(PolicyUpdateArguments {
                workspace: Some(other.display().to_string()),
                max_context_tokens: None,
                max_seconds: Some(76),
                queue_global: Some(2),
                queue_per_peer: None,
                running_tasks: None,
                dry_run: false,
            }),
        )
        .await;
        assert_eq!(raised.is_error, Some(false), "{}", decode_text(&raised));
        assert_eq!(decode(&raised)["status"], "pending");
        let saved = || {
            crate::policy::policy_settings(&data_dir)
                .expect("policy must read")
                .expect("policy must exist")
        };
        assert_eq!(saved().max_seconds, 75);
        assert_ne!(saved().workspace, other);
        administration
            .lock()
            .expect("administration must lock")
            .confirm_ui("policy")
            .expect("the owner must confirm the policy");
        assert_eq!(saved().max_seconds, 76);
        assert_eq!(saved().queue.global, 2);
        assert_eq!(saved().workspace, other);
    }

    #[tokio::test]
    async fn connect_code_tools_grant_import_and_revoke_live_access() {
        let host = tempfile::tempdir().expect("host must create");
        let caller = tempfile::tempdir().expect("caller must create");
        let data_dir = host.path().join("node");
        let service = Arc::new(
            crate::node_builder::load_or_create_service(
                &host.path().join("missing-policy.json"),
                &data_dir,
                "codex".into(),
                None,
            )
            .expect("node must create"),
        );
        crate::settings::store_setting::<crate::direct::HostName>(
            &data_dir,
            &"bob".to_owned(),
        )
        .expect("host name must save");
        crate::settings::store_setting::<crate::transport::relay::ActiveRelay>(
            &data_dir,
            &Some("https://relay.example.com".to_owned()),
        )
        .expect("active relay must save");
        let store = NodeStore::in_dir(&data_dir).expect("store must open");
        let administration = shared_with_store(store);
        administration.lock().expect("administration must lock").set_live(Arc::new(
            crate::node_service::RunningNode::new(
                Arc::clone(&service),
                data_dir.clone(),
            ),
        ));
        let socket = crate::data_dir::DataDir::new(&data_dir).admin_socket();
        start(&socket, administration.clone()).expect("socket must start");
        let server = McpServer::new(socket, data_dir.clone(), None, false);
        let endpoint = crate::direct::endpoint_id(caller.path())
            .expect("caller endpoint must create");
        let result = server
            .invites_code_create(Parameters(CodeInviteArguments {
                friend_name: "alice".to_owned(),
                endpoint_id: endpoint.clone(),
                days: 7,
                dry_run: false,
            }))
            .await;
        assert_eq!(result.is_error, Some(false), "{}", decode_text(&result));
        // As with an invite from the page, the new person joins friends: the
        // node admits a direct task only from a member of a group.
        assert!(
            NodeStore::in_dir(&data_dir)
                .expect("store must open")
                .access_group_allows("alice", &endpoint)
                .expect("groups must read"),
            "the invited person must join a group"
        );
        let code =
            decode(&result)["code"].as_str().expect("code must be returned").to_owned();
        // The code holds the card, and the grant is for the general skill.
        let bundle =
            crate::direct::InvitationBundle::decode(&code).expect("code must decode");
        assert_eq!(bundle.format, crate::direct::BUNDLE_FORMAT_V2);
        let grants = administration
            .lock()
            .expect("administration must lock")
            .grants()
            .expect("grants must load");
        assert_eq!(grants.len(), 1);
        assert!(grants.iter().all(|grant| {
            grant
                .capabilities
                .iter()
                .map(aether_core::CapabilityId::as_str)
                .eq([crate::execution::GENERAL_SKILL])
        }));
        let access = decode(&server.access_list().await);
        let grant_id = access["grants"][0]["id"]
            .as_str()
            .expect("grant ID must be listed")
            .to_owned();
        assert_eq!(access["grants"][0]["agent"], "alice");
        let caller_server = served(caller.path(), shared_in(caller.path()));
        let imported = caller_server
            .invites_code_import(Parameters(CodeImportArguments { code }))
            .await;
        assert_eq!(decode(&imported)["agent"], "bob");
        let revoked = server
            .access_revoke(Parameters(RevokeArguments { grant_id, dry_run: false }))
            .await;
        assert_eq!(revoked.is_error, Some(false));
        assert!(
            decode(&server.access_list().await)["grants"]
                .as_array()
                .expect("grants must list")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn name_tools_keep_the_hub_name_that_invites_carry() {
        let hub = crate::hub_client::test_hub::TestHub::start().await;
        let directory = tempfile::tempdir().expect("directory must create");
        crate::settings::store_setting::<crate::hub_client::settings::Hub>(
            directory.path(),
            &Some(hub.url.clone()),
        )
        .expect("the hub must store");
        let administration = shared_in(directory.path());
        let server = served(directory.path(), administration.clone());
        let claimed = server
            .name_set(Parameters(NameArguments {
                handle: "ana".to_owned(),
                dry_run: false,
            }))
            .await;
        assert_eq!(claimed.is_error, Some(false), "{}", decode_text(&claimed));
        let name =
            decode(&claimed)["name"].as_str().expect("name must return").to_owned();
        assert!(name.starts_with("ana#"));
        assert_eq!(crate::hub_client::settings::hub_name(directory.path()), Some(name));
        assert_eq!(
            crate::hub_client::settings::agent_kind(directory.path()),
            Some(crate::hub_client::AgentKind::Personal)
        );
        let changed = server
            .settings_set_hub(Parameters(UrlSettingArguments {
                url: "off".to_owned(),
                dry_run: false,
            }))
            .await;
        assert_eq!(changed.is_error, Some(false));
        assert_eq!(decode(&changed)["status"], "pending local confirmation");
        assert!(crate::hub_client::settings::hub_name(directory.path()).is_some());
        administration.lock().unwrap().confirm_ui("hub").unwrap();
        assert_eq!(crate::hub_client::settings::hub_name(directory.path()), None);
    }

    #[tokio::test]
    async fn relay_setting_reaches_the_running_node() {
        let directory = tempfile::tempdir().expect("directory must create");
        let data_dir = directory.path().to_path_buf();
        let administration =
            shared_with_store(NodeStore::in_dir(&data_dir).expect("store must open"));
        let node = Arc::new(FakeNode::default());
        administration.lock().expect("administration must lock").set_live(node.clone());
        let socket = crate::data_dir::DataDir::new(&data_dir).admin_socket();
        start(&socket, administration).expect("socket must start");
        let server = McpServer::new(socket, data_dir.clone(), None, false);
        let result = server
            .settings_set_relay(Parameters(UrlSettingArguments {
                url: "off".to_owned(),
                dry_run: false,
            }))
            .await;
        assert_eq!(result.is_error, Some(false), "{}", decode_text(&result));
        assert_eq!(decode(&result)["restartRequired"], false);
        assert_eq!(node.calls(), ["relay off"]);
    }

    #[tokio::test]
    async fn socket_change_uses_the_ui_administration_state() {
        let directory = tempfile::tempdir().expect("directory must create");
        let socket = crate::data_dir::DataDir::new(directory.path()).admin_socket();
        let administration = shared_in(directory.path());
        start(&socket, administration.clone()).expect("socket must start");
        let server =
            McpServer::new(socket.clone(), directory.path().to_path_buf(), None, false);
        let response = call_change(
            &server,
            Parameters(ChangeArguments {
                change: ChangeRequest::Workspace {
                    id: "workspace".to_owned(),
                    path: "project".to_owned(),
                },
                dry_run: false,
            }),
        )
        .await;
        assert_eq!(response.is_error, Some(false));
        administration
            .lock()
            .expect("administration must unlock")
            .confirm_ui("workspace")
            .expect("ui must confirm");
    }

    #[tokio::test]
    async fn a_signed_grant_and_workspace_change_apply_live_through_mcp_and_the_socket()
    {
        let directory = tempfile::tempdir().expect("directory must create");
        let database = directory.path().join(aether_store::NODE_DATABASE);
        let socket = crate::data_dir::DataDir::new(directory.path()).admin_socket();
        let store = NodeStore::open(&database).expect("store must open");
        let administration = shared_with_store(store);
        let node = Arc::new(FakeNode::default());
        administration
            .lock()
            .expect("administration must unlock")
            .set_live(node.clone());
        start(&socket, administration.clone()).expect("socket must start");

        // MCP submits the workspace change through the live administration
        // socket, exactly as a caller connecting over MCP would. It is
        // high-risk, so it lands pending, not applied — an MCP caller
        // cannot lower a change's risk class by confirming its own request.
        let server =
            McpServer::new(socket.clone(), directory.path().to_path_buf(), None, false);
        let workspace_response = call_change(
            &server,
            Parameters(ChangeArguments {
                change: ChangeRequest::Workspace {
                    id: "workspace".to_owned(),
                    path: "project".to_owned(),
                },
                dry_run: false,
            }),
        )
        .await;
        assert_eq!(workspace_response.is_error, Some(false));
        assert!(node.calls().is_empty());

        // Confirmation is a local-UI action, not an MCP one — simulate it
        // the same way `admin_ui.rs`'s confirmed form does, directly on the
        // shared administration state the socket also serves.
        administration
            .lock()
            .expect("administration must unlock")
            .confirm_ui("workspace")
            .expect("workspace must confirm");
        assert_eq!(node.calls(), ["workspace workspace project"]);

        // Queuing and confirming the grant change only after the workspace
        // change fully applied (rather than queuing both up front) matters:
        let grant_response = call_change(
            &server,
            Parameters(ChangeArguments {
                change: {
                    let grant = crate::admin::peer_grant();
                    ChangeRequest::Grant { id: grant.id.as_str().to_owned(), grant }
                },
                dry_run: false,
            }),
        )
        .await;
        assert_eq!(grant_response.is_error, Some(false));
        assert_eq!(node.calls(), ["workspace workspace project"]);
        administration
            .lock()
            .expect("administration must unlock")
            .confirm_ui("peer")
            .expect("grant must confirm");
        assert_eq!(node.calls(), ["workspace workspace project", "grant peer"]);
        let grant_text = node.granted().into_iter().next().expect("grant must apply");
        crate::identity::decode_grant(&grant_text).expect("grant must decode");

        // Both changes must have left durable state behind, readable through
        // an independent connection to the same database — the same
        // guarantee an actual restart depends on, without needing to stop the
        // socket's own background listener thread to prove it.
        let restarted = NodeStore::open(&database).expect("store must reopen");
        assert_eq!(restarted.current_workspace(), Ok(Some("project".to_owned())));
        assert_eq!(
            restarted.applied_change(aether_store::ChangeKind::Grant, "peer"),
            Ok(Some(grant_text))
        );
    }

    #[tokio::test]
    async fn policy_update_url_elicitation_points_at_advanced_pending() {
        use rmcp::model::CallToolResponse;

        use crate::mcp::elicitation::url_client_capabilities;

        let directory = tempfile::tempdir().expect("directory must create");
        let data_dir = directory.path().join("node");
        crate::node_builder::load_or_create_service(
            &directory.path().join("missing-policy.json"),
            &data_dir,
            "codex".into(),
            None,
        )
        .expect("first policy must create");
        let server = served(&data_dir, shared_in(&data_dir));
        let other = directory.path().join("other");
        std::fs::create_dir(&other).expect("folder must create");
        let response = server
            .settings_update_policy(
                Parameters(PolicyUpdateArguments {
                    workspace: Some(other.display().to_string()),
                    max_context_tokens: None,
                    max_seconds: None,
                    queue_global: None,
                    queue_per_peer: None,
                    running_tasks: None,
                    dry_run: false,
                }),
                RequestState(None),
                url_client_capabilities(),
            )
            .await
            .expect("call must run");
        let CallToolResponse::InputRequired(required) = response else {
            panic!("url client must get input required");
        };
        let url = required
            .input_requests
            .as_ref()
            .and_then(|requests| requests.get("aether_confirm"))
            .and_then(|request| serde_json::to_value(request).ok())
            .and_then(|value| value["params"]["url"].as_str().map(str::to_owned))
            .expect("url elicitation must carry a url");
        assert_eq!(url, "https://127.0.0.1:3000/advanced#pending");
    }

    #[tokio::test]
    async fn policy_update_retry_after_ui_confirmation_returns_saved() {
        use crate::mcp::elicitation::url_client_capabilities;

        let directory = tempfile::tempdir().expect("directory must create");
        let data_dir = directory.path().join("node");
        crate::node_builder::load_or_create_service(
            &directory.path().join("missing-policy.json"),
            &data_dir,
            "codex".into(),
            None,
        )
        .expect("first policy must create");
        let administration = shared_in(&data_dir);
        let server = served(&data_dir, administration.clone());
        let other = directory.path().join("other");
        std::fs::create_dir(&other).expect("folder must create");
        let meta = url_client_capabilities();
        let CallToolResponse::InputRequired(required) = server
            .settings_update_policy(
                Parameters(PolicyUpdateArguments {
                    workspace: Some(other.display().to_string()),
                    max_context_tokens: None,
                    max_seconds: Some(76),
                    queue_global: Some(2),
                    queue_per_peer: None,
                    running_tasks: None,
                    dry_run: false,
                }),
                RequestState(None),
                meta.clone(),
            )
            .await
            .expect("first call must run")
        else {
            panic!("first call must elicit");
        };
        let request_state =
            required.request_state.clone().expect("state must be sealed");
        administration
            .lock()
            .expect("administration must lock")
            .confirm_ui("policy")
            .expect("owner must confirm");
        let saved = complete_tool_result(
            server
                .settings_update_policy(
                    Parameters(PolicyUpdateArguments {
                        workspace: Some(other.display().to_string()),
                        max_context_tokens: None,
                        max_seconds: Some(76),
                        queue_global: Some(2),
                        queue_per_peer: None,
                        running_tasks: None,
                        dry_run: false,
                    }),
                    RequestState(Some(request_state)),
                    meta,
                )
                .await,
        );
        assert_eq!(decode(&saved)["status"], "saved");
    }

    #[tokio::test]
    async fn high_risk_change_needs_ui_confirmation() {
        let directory = tempfile::tempdir().expect("directory must create");
        let server = served(directory.path(), shared_in(directory.path()));
        let response = call_change(
            &server,
            Parameters(ChangeArguments {
                change: ChangeRequest::Workspace {
                    id: "workspace".to_owned(),
                    path: "project".to_owned(),
                },
                dry_run: false,
            }),
        )
        .await;
        assert_eq!(response.is_error, Some(false));
        assert_eq!(
            response.content[0].as_text().map(|text| &text.text),
            Some(&"pending local confirmation".to_owned())
        );
    }

    #[tokio::test]
    async fn audit_requires_selected_unique_fields() {
        let directory = tempfile::tempdir().expect("directory must create");
        let response = served(directory.path(), shared_in(directory.path()))
            .audit_list(Parameters(AuditArguments {
                cursor: None,
                limit: None,
                fields: vec![AuditField::Result, AuditField::Result],
            }))
            .await;
        assert_eq!(response.is_error, Some(true));
    }

    #[test]
    fn generated_change_schema_is_strict_and_typed() {
        let tool = McpServer::change_tool_attr();
        assert_eq!(tool.name, "aether.change");
        assert_eq!(tool.input_schema.get("additionalProperties"), Some(&false.into()));
        assert!(tool.input_schema.get("properties").is_some());
        let variants = tool.input_schema["$defs"]["ChangeRequest"]["oneOf"]
            .as_array()
            .expect("each change type must be in the schema");
        let types: Vec<&str> = variants
            .iter()
            .map(|variant| {
                assert_eq!(variant["additionalProperties"], false);
                variant["properties"]["type"]["const"].as_str().expect("type tag")
            })
            .collect();
        assert_eq!(types, ["workspace", "grant", "directory", "capability", "limit"]);
        let tool = McpServer::cancel_tool_attr();
        assert_eq!(tool.name, "aether.task.cancel");
        assert_eq!(tool.input_schema.get("additionalProperties"), Some(&false.into()));
    }

    #[tokio::test]
    async fn audit_pages_and_redacts_its_results() {
        let directory = tempfile::tempdir().expect("directory must create");
        let administration = shared_in(directory.path());
        {
            // One queued and confirmed change writes three audit records:
            // pending, confirmed and applied.
            let mut locked = administration.lock().expect("administration must lock");
            let grant = crate::admin::peer_grant();
            let id = grant.id.as_str().to_owned();
            locked
                .submit(
                    &ChangeRequest::Grant { id: id.clone(), grant }
                        .into_change()
                        .expect("change must parse"),
                    aether_store::AuditActor::Mcp,
                    false,
                )
                .expect("change must queue");
            locked.confirm_ui(&id).expect("change must confirm");
        }
        let server = served(directory.path(), administration);
        let first = server
            .audit_list(Parameters(AuditArguments {
                cursor: None,
                limit: Some(2),
                fields: vec![AuditField::Actor, AuditField::Result],
            }))
            .await;
        assert_eq!(first.is_error, Some(false));
        let first = decode(&first);
        assert_eq!(first["items"].as_array().map(Vec::len), Some(2));
        assert_eq!(first["next_cursor"], serde_json::json!(2));
        assert_eq!(first["items"][0]["actor"], "mcp");
        assert!(first["items"][0].get("action").is_none());
        let second = server
            .audit_list(Parameters(AuditArguments {
                cursor: first["next_cursor"]
                    .as_u64()
                    .map(|cursor| usize::try_from(cursor).expect("a cursor must fit")),
                limit: Some(2),
                fields: vec![AuditField::Result],
            }))
            .await;
        let second = decode(&second);
        assert_eq!(second["items"].as_array().map(Vec::len), Some(1));
        assert_eq!(second["next_cursor"], serde_json::Value::Null);
        assert!(!first.to_string().contains("private-grant-token"));
        assert!(!second.to_string().contains("private-grant-token"));
    }

    #[tokio::test]
    async fn audit_rejects_an_out_of_range_limit() {
        let directory = tempfile::tempdir().expect("directory must create");
        let response = served(directory.path(), shared_in(directory.path()))
            .audit_list(Parameters(AuditArguments {
                cursor: None,
                limit: Some(51),
                fields: vec![AuditField::Result],
            }))
            .await;
        assert_eq!(response.is_error, Some(true));
    }
}
