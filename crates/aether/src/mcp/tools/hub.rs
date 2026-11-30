use aether_store::NodeStore;
use rmcp::{
    handler::server::{tool::RequestState, wrapper::Parameters},
    model::{CallToolResponse, CallToolResult, ErrorData, RequestMetaObject},
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::hub_client::valid_full_name;

use super::super::output::{
    AccessRequestOutput, InviteMutationOutput, InvitesListOutput,
};
use super::super::support::{tool_error, tool_success, tool_success_value};
use super::super::{McpServer, find_error, within_find_wait};

fn invite_status_string(status: crate::hub_client::Status) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AccessRequestArguments {
    /// The full name of a listed service agent, such as law#0042, from
    /// aether.agents.find.
    pub agent: String,
    /// The days of access to ask for: 1 to 30; 7 when it is missing.
    pub days: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InviteNameArguments {
    pub to: String,
    pub days: u64,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InviteIdArguments {
    pub id: String,
    #[serde(default)]
    pub dry_run: bool,
}

#[tool_router(router = hub_tool_router, vis = "pub(crate)")]
impl McpServer {
    #[tool(
        name = "aether.invites.list",
        title = "List hub invites",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::InvitesListOutput>(),
        annotations(
            title = "List hub invites",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true,
        ),
        description = "List this node's open hub invites by ID, sender, recipient and status. Use an ID to accept or remove an invite."
    )]
    async fn invites_list(&self) -> CallToolResult {
        let hub = match self.hub() {
            Ok(hub) => hub,
            Err(error) => return tool_error(error),
        };
        match hub.invites(None, std::time::Duration::ZERO).await {
            Ok(list) => tool_success_value(&InvitesListOutput {
                invites: list
                    .invites
                    .iter()
                    .map(|invite| {
                        json!({
                            "id": invite.id,
                            "from": invite.from,
                            "to": invite.to,
                            "role": invite.role,
                            "days": invite.days,
                            "status": invite.status,
                        })
                    })
                    .collect(),
            }),
            Err(error) => tool_error(error.to_string()),
        }
    }

    #[tool(
        name = "aether.invites.offer",
        title = "Offer hub invite",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::InviteMutationOutput>(),
        annotations(
            title = "Offer hub invite",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true,
        ),
        description = "Offer this node's agent to a person by full Aether name, such as bob#0042, for 1, 7 or 30 days. The person accepts on their node."
    )]
    async fn invites_offer(
        &self,
        Parameters(arguments): Parameters<InviteNameArguments>,
    ) -> CallToolResult {
        let to = arguments.to.trim();
        if !valid_full_name(to)
            || !crate::hub_client::protocol::OFFER_DAYS.contains(&arguments.days)
        {
            return tool_error(
                "use a full Aether name with its number, such as bob#0042, and 1, 7 or 30 days",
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
        match crate::hub_membership::offer(&hub, data_dir, to, arguments.days).await {
            Ok(invite) => tool_success_value(&InviteMutationOutput {
                id: invite.id,
                status: invite_status_string(invite.status),
            }),
            Err(error) => tool_error(error),
        }
    }

    #[tool(
        name = "aether.invites.accept",
        title = "Accept hub invite",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::InviteMutationOutput>(),
        annotations(
            title = "Accept hub invite",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true,
        ),
        description = "Accept one hub invite by ID. This node's worker will then import the access code."
    )]
    async fn invites_accept(
        &self,
        Parameters(arguments): Parameters<InviteIdArguments>,
    ) -> CallToolResult {
        let hub = match self.hub() {
            Ok(hub) => hub,
            Err(error) => return tool_error(error),
        };
        if arguments.id.is_empty() {
            return tool_error("give an invite ID");
        }
        if arguments.dry_run {
            return tool_success("validated");
        }
        let data_dir = self.data_dir.as_path();
        match crate::hub_membership::accept(&hub, data_dir, &arguments.id).await {
            Ok(invite) => tool_success_value(&InviteMutationOutput {
                id: invite.id,
                status: invite_status_string(invite.status),
            }),
            Err(error) => tool_error(error.to_string()),
        }
    }

    #[tool(
        name = "aether.invites.remove",
        title = "Remove hub invite",
        annotations(
            title = "Remove hub invite",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = true,
        ),
        description = "Decline or cancel one hub invite by ID."
    )]
    async fn invites_remove(
        &self,
        Parameters(arguments): Parameters<InviteIdArguments>,
    ) -> CallToolResult {
        let hub = match self.hub() {
            Ok(hub) => hub,
            Err(error) => return tool_error(error),
        };
        if arguments.id.is_empty() {
            return tool_error("give an invite ID");
        }
        if arguments.dry_run {
            return tool_success("validated");
        }
        match hub.remove(&arguments.id).await {
            Ok(()) => tool_success("removed"),
            Err(error) => tool_error(error.to_string()),
        }
    }
    #[tool(
        name = "aether.access.request",
        title = "Request service access",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::mcp::output::AccessRequestOutput>(),
        annotations(
            title = "Request service access",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true,
        ),
        description = "Prepare a request for access to a listed service agent from aether.agents.find. It sends nothing until the owner confirms it on the Aether page on this computer. Clients that support MCP URL elicitation get a link to that page. It returns a request ID and status needs_confirmation until the request is sent, then requested. After the agent owner approves on the hub, aether.agents.find shows access ready."
    )]
    async fn access_request(
        &self,
        Parameters(arguments): Parameters<AccessRequestArguments>,
        request_state: RequestState,
        meta: RequestMetaObject,
    ) -> Result<CallToolResponse, ErrorData> {
        use super::super::elicitation::{
            caller_page_url, digest_of, err_response, ok_response, opened_retry_state,
            seal_state, url_elicitation, url_mode,
        };

        const KIND: &str = "access_request";
        const TOOL: &str = "aether.access.request";

        let data_dir = self.data_dir.as_path();
        let agent = arguments.agent.trim();
        if !crate::hub_client::valid_full_name(agent) {
            return err_response(
                "aether.access.request agent must be a full name such as law#0042",
            );
        }
        let days = arguments.days.unwrap_or(7);
        if !(crate::hub_client::protocol::ACCESS_DAYS_MIN
            ..=crate::hub_client::protocol::ACCESS_DAYS_MAX)
            .contains(&days)
        {
            return err_response("aether.access.request days must be from 1 to 30");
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
            let now = aether_core::time::unix_timestamp(std::time::SystemTime::now())
                .unwrap_or(0);
            let store = NodeStore::in_dir(data_dir).map_err(|_| {
                ErrorData::internal_error("the requests are unavailable", None)
            })?;
            if let Ok(Some(draft)) = store.access_request_draft(&opened.item_id) {
                if draft.target_name != agent || u64::from(draft.days) != days {
                    return err_response("requestState does not match this tool call");
                }
                if draft.expires_at <= now {
                    let store = NodeStore::in_dir(data_dir).map_err(|_| {
                        ErrorData::internal_error("the requests are unavailable", None)
                    })?;
                    let _ = store.remove_access_request_draft(&opened.item_id);
                    return ok_response(tool_success_value(&AccessRequestOutput {
                        request_id: opened.item_id,
                        agent: agent.to_owned(),
                        status: "expired".to_owned(),
                        message: "This request draft expired on the Aether page."
                            .to_owned(),
                    }));
                }
                return ok_response(tool_success_value(&AccessRequestOutput {
                    request_id: draft.id,
                    agent: draft.target_name,
                    status: "needs_confirmation".to_owned(),
                    message: "Ask the user to open the Aether page on this computer and confirm the request.".to_owned(),
                }));
            }
            if store.access_requested(agent, now).is_ok_and(|requested| requested) {
                return ok_response(tool_success_value(&AccessRequestOutput {
                    request_id: opened.item_id,
                    agent: agent.to_owned(),
                    status: "requested".to_owned(),
                    message: "The request was sent to the agent owner. Aether.agents.find shows when access is ready.".to_owned(),
                }));
            }
            return ok_response(tool_success_value(&AccessRequestOutput {
                request_id: opened.item_id,
                agent: agent.to_owned(),
                status: "cancelled".to_owned(),
                message: "The request draft was removed on the Aether page.".to_owned(),
            }));
        }
        let hub = match self.caller_hub() {
            Ok(Some(hub)) => hub,
            Ok(None) => {
                return err_response("no hub is set, so there are no access requests");
            }
            Err(error) => return err_response(error),
        };
        let row = match within_find_wait(hub.agent(agent)).await {
            Ok(row) => row,
            Err(crate::hub_client::HubError::NotFound) => {
                return err_response("no listed service agent has this name");
            }
            Err(error) => return err_response(find_error(error)),
        };
        let draft = match crate::access_requests::draft(data_dir, agent, &row, days) {
            Ok(draft) => draft,
            Err(error) => return err_response(error.to_string()),
        };
        let pending = tool_success_value(&AccessRequestOutput {
            request_id: draft.id.clone(),
            agent: draft.target_name.clone(),
            status: "needs_confirmation".to_owned(),
            message: "Ask the user to open the Aether page on this computer and confirm the request.".to_owned(),
        });
        if url_mode(&meta)
            && let (Some(url), Ok(sealed)) = (
                caller_page_url(data_dir),
                seal_state(data_dir, TOOL, &digest, KIND, &draft.id, digest.clone()),
            )
        {
            return Ok(url_elicitation(
                "Confirm this access request on the Aether page.",
                url,
                sealed,
            ));
        }
        ok_response(pending)
    }
}

#[cfg(test)]
mod tests {

    use aether_store::NodeStore;
    use rmcp::handler::server::wrapper::Parameters;

    use super::{AccessRequestArguments, InviteIdArguments, InviteNameArguments};

    use crate::admin::test_support::shared_in;

    use rmcp::{handler::server::tool::RequestState, model::RequestMetaObject};

    use crate::mcp::McpServer;

    use super::super::test_support::*;

    async fn call_access(
        server: &McpServer,
        arguments: Parameters<AccessRequestArguments>,
    ) -> rmcp::model::CallToolResult {
        complete_tool_result(
            server
                .access_request(
                    arguments,
                    RequestState(None),
                    RequestMetaObject::default(),
                )
                .await,
        )
    }

    #[tokio::test]
    async fn access_request_creates_a_pending_item_and_sends_nothing_to_the_hub() {
        let hub = crate::hub_client::test_hub::TestHub::start().await;
        let caller = hub_caller(&hub);
        let lawyer = tempfile::tempdir().expect("directory must create");
        list_on_hub(&hub, lawyer.path(), "lawyer#0042", "Reviews contracts");
        let server = served(caller.path(), shared_in(caller.path()));

        let result = call_access(&server, access_arguments("lawyer#0042")).await;
        assert_eq!(result.is_error, Some(false), "{}", decode_text(&result));
        let answer = decode(&result);
        assert_eq!(answer["agent"], "lawyer#0042");
        assert_eq!(answer["status"], "needs_confirmation");
        assert!(
            answer["message"].as_str().is_some_and(|text| text.contains("confirm"))
        );
        let drafts = NodeStore::in_dir(caller.path())
            .expect("store")
            .access_request_drafts(0)
            .expect("drafts");
        assert_eq!(drafts.len(), 1);
        assert_eq!(answer["requestId"], drafts[0].id);
        assert_eq!(drafts[0].days, 7);
        assert!(!hub.requests().iter().any(|request| request.target == "/v1/requests"));
        assert!(hub.state().invites.is_empty());
    }

    #[tokio::test]
    async fn access_request_refuses_an_agent_that_is_not_a_listed_service_agent() {
        let hub = crate::hub_client::test_hub::TestHub::start().await;
        let caller = hub_caller(&hub);
        {
            let mut state = hub.state();
            state.add_account(&"a".repeat(64), "ana#0042");
            state.add_account(&"b".repeat(64), "quiet#0001");
            state.kinds.insert("b".repeat(64), crate::hub_client::AgentKind::Service);
        }
        let server = served(caller.path(), shared_in(caller.path()));
        for (agent, message) in [
            ("ana#0042", "no listed service agent has this name"),
            ("quiet#0001", "no listed service agent has this name"),
            ("nobody#0001", "no listed service agent has this name"),
            (
                "lawyer",
                "aether.access.request agent must be a full name such as law#0042",
            ),
        ] {
            let result = call_access(&server, access_arguments(agent)).await;
            assert_eq!(result.is_error, Some(true), "{agent}");
            assert_eq!(decode_text(&result), message, "{agent}");
        }
        let days = call_access(
            &server,
            Parameters(AccessRequestArguments {
                agent: "ana#0042".to_owned(),
                days: Some(31),
            }),
        )
        .await;
        assert_eq!(
            decode_text(&days),
            "aether.access.request days must be from 1 to 30"
        );
        assert!(
            NodeStore::in_dir(caller.path())
                .expect("store")
                .access_request_drafts(0)
                .expect("drafts")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn access_request_refuses_a_contact_a_second_request_and_more_than_five() {
        let hub = crate::hub_client::test_hub::TestHub::start().await;
        let caller = hub_caller(&hub);
        let lawyer = tempfile::tempdir().expect("directory must create");
        list_on_hub(&hub, lawyer.path(), "lawyer#0042", "Reviews contracts");
        import_named(caller.path(), lawyer.path(), "lawyer#0042");
        let server = served(caller.path(), shared_in(caller.path()));
        let contact = call_access(&server, access_arguments("lawyer#0042")).await;
        assert_eq!(decode_text(&contact), "this agent is a contact already");

        let hosts: Vec<tempfile::TempDir> = (0..6)
            .map(|_| tempfile::tempdir().expect("directory must create"))
            .collect();
        for (index, host) in hosts.iter().enumerate() {
            list_on_hub(
                &hub,
                host.path(),
                &format!("service{index}#0001"),
                "Reviews tax",
            );
        }
        let first = call_access(&server, access_arguments("service0#0001")).await;
        assert_eq!(first.is_error, Some(false), "{}", decode_text(&first));
        let second = call_access(&server, access_arguments("service0#0001")).await;
        assert_eq!(
            decode_text(&second),
            crate::access_requests::DraftError::Duplicate.to_string()
        );
        for index in 1..5 {
            let result =
                call_access(&server, access_arguments(&format!("service{index}#0001")))
                    .await;
            assert_eq!(result.is_error, Some(false), "{}", decode_text(&result));
        }
        let sixth = call_access(&server, access_arguments("service5#0001")).await;
        assert_eq!(
            decode_text(&sixth),
            crate::access_requests::DraftError::Limit(
                crate::hub_client::protocol::MAX_OPEN_REQUESTS,
            )
            .to_string()
        );
    }

    #[tokio::test]
    async fn hub_invite_tools_keep_the_local_approvals_that_the_worker_needs() {
        let hub = crate::hub_client::test_hub::TestHub::start().await;
        let host = hub_caller(&hub);
        let friend = tempfile::tempdir().expect("directory must create");
        crate::settings::store_setting::<crate::hub_client::settings::Hub>(
            friend.path(),
            &Some(hub.url.clone()),
        )
        .expect("the hub must store");
        let friend_endpoint =
            crate::direct::endpoint_id(friend.path()).expect("endpoint");
        hub.state().add_account(&friend_endpoint, "bob#0042");
        let host_server = served(host.path(), shared_in(host.path()));
        let offer = |to: &str| InviteNameArguments {
            to: to.to_owned(),
            days: 7,
            dry_run: false,
        };
        let bare = host_server.invites_offer(Parameters(offer("bob"))).await;
        assert_eq!(bare.is_error, Some(true));
        let offered = host_server.invites_offer(Parameters(offer("bob#0042"))).await;
        assert_eq!(offered.is_error, Some(false), "{}", decode_text(&offered));
        let id =
            decode(&offered)["id"].as_str().expect("invite must have an id").to_owned();
        let approval = |data_dir: &std::path::Path| {
            NodeStore::in_dir(data_dir)
                .expect("store must open")
                .hub_approval(&id)
                .expect("approval must read")
                .expect("approval must exist")
        };
        let sent = approval(host.path());
        assert_eq!(sent.side, aether_store::ApprovalSide::Sender);
        assert_eq!((sent.peer_name.as_str(), sent.days), ("bob#0042", 7));

        let friend_server = served(friend.path(), shared_in(friend.path()));
        let accepted = friend_server
            .invites_accept(Parameters(InviteIdArguments {
                id: id.clone(),
                dry_run: false,
            }))
            .await;
        assert_eq!(accepted.is_error, Some(false), "{}", decode_text(&accepted));
        assert_eq!(decode(&accepted)["status"], "accepted");
        let kept = approval(friend.path());
        assert_eq!(kept.side, aether_store::ApprovalSide::Receiver);
        assert_eq!(kept.peer_name, "me#0001");
    }

    #[tokio::test]
    async fn access_request_url_elicitation_opens_the_caller_page() {
        use rmcp::model::CallToolResponse;

        use crate::mcp::elicitation::url_client_capabilities;

        let hub = crate::hub_client::test_hub::TestHub::start().await;
        let caller = hub_caller(&hub);
        let lawyer = tempfile::tempdir().expect("directory must create");
        list_on_hub(&hub, lawyer.path(), "lawyer#0042", "Reviews contracts");
        let server = served(caller.path(), shared_in(caller.path()));
        let arguments = access_arguments("lawyer#0042");
        let response = server
            .access_request(arguments, RequestState(None), url_client_capabilities())
            .await
            .expect("tool must run");
        let CallToolResponse::InputRequired(required) = response else {
            panic!("url client must get input required");
        };
        let url = required
            .input_requests
            .as_ref()
            .and_then(|requests| requests.get("aether_confirm"))
            .and_then(|request| serde_json::to_value(request).ok())
            .and_then(|value| value["params"]["url"].as_str().map(str::to_owned))
            .expect("elicitation must carry a url");
        assert_eq!(url, "https://127.0.0.1:3000/");
        assert!(required.request_state.is_some());
    }

    #[tokio::test]
    async fn access_request_without_url_elicitation_keeps_the_text_result() {
        let hub = crate::hub_client::test_hub::TestHub::start().await;
        let caller = hub_caller(&hub);
        let lawyer = tempfile::tempdir().expect("directory must create");
        list_on_hub(&hub, lawyer.path(), "lawyer#0042", "Reviews contracts");
        let server = served(caller.path(), shared_in(caller.path()));
        let result = call_access(&server, access_arguments("lawyer#0042")).await;
        assert_eq!(decode(&result)["status"], "needs_confirmation");
    }

    #[tokio::test]
    async fn access_request_retry_keeps_one_draft_and_can_finish_after_confirmation() {
        use aether_store::{ApprovalKind, ApprovalSide};
        use rmcp::model::CallToolResponse;

        use crate::mcp::elicitation::url_client_capabilities;

        let hub = crate::hub_client::test_hub::TestHub::start().await;
        let caller = hub_caller(&hub);
        let lawyer = tempfile::tempdir().expect("directory must create");
        list_on_hub(&hub, lawyer.path(), "lawyer#0042", "Reviews contracts");
        let server = served(caller.path(), shared_in(caller.path()));
        let meta = url_client_capabilities();
        let CallToolResponse::InputRequired(required) = server
            .access_request(
                access_arguments("lawyer#0042"),
                RequestState(None),
                meta.clone(),
            )
            .await
            .expect("first call must run")
        else {
            panic!("first call must elicit");
        };
        let request_state =
            required.request_state.clone().expect("request state must be sealed");
        let store = NodeStore::in_dir(caller.path()).expect("store");
        let draft_id = store
            .access_request_drafts(0)
            .expect("drafts")
            .pop()
            .expect("one draft")
            .id;
        let before = store.access_request_drafts(0).expect("drafts").len();
        let still_pending = complete_tool_result(
            server
                .access_request(
                    access_arguments("lawyer#0042"),
                    RequestState(Some(request_state.clone())),
                    meta.clone(),
                )
                .await,
        );
        assert_eq!(before, store.access_request_drafts(0).expect("drafts").len());
        assert_eq!(decode(&still_pending)["status"], "needs_confirmation");
        let hub_client =
            crate::hub_client::NodeHub::new(caller.path().to_path_buf(), None)
                .client()
                .expect("hub client must open")
                .expect("hub must be set");
        let invite =
            hub_client.request_access("lawyer#0042", 7).await.expect("hub must accept");
        let now = aether_core::time::unix_timestamp(std::time::SystemTime::now())
            .unwrap_or(0);
        let store = NodeStore::in_dir(caller.path()).expect("store");
        let draft = store
            .access_request_draft(&draft_id)
            .expect("draft must read")
            .expect("draft must exist");
        let approval = aether_store::HubApproval {
            listing: Some(draft.listing),
            ..crate::hub_membership::new_approval(
                &invite.id,
                ApprovalSide::Receiver,
                ApprovalKind::Request,
                "lawyer#0042",
                7,
                crate::access_groups::REQUESTS_GROUP,
                now,
            )
        };
        store.put_hub_approval(&approval).expect("approval must store");
        store.remove_access_request_draft(&draft_id).expect("draft must go");
        let done = complete_tool_result(
            server
                .access_request(
                    access_arguments("lawyer#0042"),
                    RequestState(Some(request_state)),
                    meta,
                )
                .await,
        );
        assert_eq!(decode(&done)["status"], "requested");
    }

    #[tokio::test]
    async fn access_request_retry_rejects_a_mismatched_request_state() {
        use rmcp::model::CallToolResponse;

        use crate::mcp::elicitation::url_client_capabilities;

        let hub = crate::hub_client::test_hub::TestHub::start().await;
        let caller = hub_caller(&hub);
        let lawyer = tempfile::tempdir().expect("directory must create");
        list_on_hub(&hub, lawyer.path(), "lawyer#0042", "Reviews contracts");
        let server = served(caller.path(), shared_in(caller.path()));
        let CallToolResponse::InputRequired(required) = server
            .access_request(
                access_arguments("lawyer#0042"),
                RequestState(None),
                url_client_capabilities(),
            )
            .await
            .expect("first call must run")
        else {
            panic!("first call must elicit");
        };
        let mismatch = server
            .access_request(
                Parameters(AccessRequestArguments {
                    agent: "lawyer#0042".to_owned(),
                    days: Some(14),
                }),
                RequestState(required.request_state),
                url_client_capabilities(),
            )
            .await
            .expect_err("mismatched arguments must fail");
        assert_eq!(mismatch.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    }
}
