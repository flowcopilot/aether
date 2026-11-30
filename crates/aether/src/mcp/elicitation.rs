use std::path::Path;

#[cfg(test)]
use rmcp::model::{
    ClientCapabilities, ElicitationCapability, Implementation, UrlElicitationCapability,
};
use rmcp::{
    handler::server::tool::RequestState,
    model::{
        CallToolResponse, CallToolResult, ContentBlock, ElicitRequest,
        ElicitRequestParams, ErrorData, InputRequest, InputRequests,
        InputRequiredResult, ProtocolVersion, RequestMetaObject, RequestStateCodec,
        SealOptions,
    },
};
use serde::{Deserialize, Serialize};

use crate::access_requests::DRAFT_LIFETIME;

const ELICITATION_KEY: &str = "aether_confirm";

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ConfirmationState {
    pub(super) kind: String,
    pub(super) item_id: String,
    pub(super) args_digest: String,
}

#[cfg(test)]
pub(super) fn url_client_capabilities() -> RequestMetaObject {
    RequestMetaObject::with_client_context(
        ProtocolVersion::V_2026_07_28,
        {
            let mut client = Implementation::default();
            client.name = "test".into();
            client.version = "0".into();
            client
        },
        ClientCapabilities::builder()
            .enable_elicitation_with(
                ElicitationCapability::new().with_url(UrlElicitationCapability::new()),
            )
            .build(),
    )
}

fn state_codec(data_dir: &Path) -> Result<RequestStateCodec, ErrorData> {
    let key = crate::data_dir::DataDir::new(data_dir)
        .issuer_key()
        .map_err(|_| ErrorData::internal_error("the node key is unavailable", None))?;
    // A separate key for this purpose: the issuer key itself only signs.
    let derived = blake3::derive_key("aether mcp request-state v1", key.as_bytes());
    RequestStateCodec::try_new(derived).map_err(|_| {
        ErrorData::internal_error("request state could not be sealed", None)
    })
}

pub(super) fn digest_of<T: Serialize>(arguments: &T) -> Result<String, ErrorData> {
    let value = serde_json::to_value(arguments).map_err(|_| {
        ErrorData::internal_error("tool arguments could not encode", None)
    })?;
    Ok(blake3::hash(value.to_string().as_bytes()).to_hex().to_string())
}

fn open_state(
    data_dir: &Path,
    tool: &str,
    arguments: &str,
    request_state: Option<String>,
) -> Result<ConfirmationState, ErrorData> {
    let Some(sealed) = request_state else {
        return Err(ErrorData::invalid_params(
            "requestState is required on retry",
            None,
        ));
    };
    let codec = state_codec(data_dir)?;
    let context = format!("{tool}|{arguments}");
    let bytes = codec.open_with(&sealed, context.as_bytes()).map_err(|_| {
        ErrorData::invalid_params("requestState is invalid or expired", None)
    })?;
    serde_json::from_slice::<ConfirmationState>(&bytes).map_err(|_| {
        ErrorData::invalid_params("requestState does not match this tool call", None)
    })
}

pub(super) fn seal_state(
    data_dir: &Path,
    tool: &str,
    arguments: &str,
    kind: &'static str,
    item_id: impl Into<String>,
    args_digest: String,
) -> Result<String, ErrorData> {
    let payload = ConfirmationState {
        kind: kind.to_owned(),
        item_id: item_id.into(),
        args_digest,
    };
    let body = serde_json::to_vec(&payload).map_err(|_| {
        ErrorData::internal_error("request state could not encode", None)
    })?;
    let codec = state_codec(data_dir)?;
    let context = format!("{tool}|{arguments}");
    Ok(codec.seal_with(
        &body,
        &SealOptions::new().associated_data(context.as_bytes()).ttl(DRAFT_LIFETIME),
    ))
}

pub(super) fn page_base(data_dir: &Path) -> Option<String> {
    crate::data_dir::DataDir::new(data_dir)
        .read_admin_page_url()
        .ok()
        .filter(|url| url.starts_with("https://127.0.0.1:"))
}

pub(super) fn advanced_pending_url(data_dir: &Path) -> Option<String> {
    page_base(data_dir).map(|base| format!("{base}advanced#pending"))
}

pub(super) fn caller_page_url(data_dir: &Path) -> Option<String> {
    page_base(data_dir)
}

pub(super) fn mrtr_capable(meta: &RequestMetaObject) -> bool {
    meta.protocol_version()
        .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
}

pub(super) fn url_mode(meta: &RequestMetaObject) -> bool {
    mrtr_capable(meta)
        && meta.client_capabilities().is_some_and(|caps| {
            caps.elicitation
                .as_ref()
                .is_some_and(|elicitation| elicitation.url.is_some())
        })
}

pub(super) fn url_elicitation(
    message: impl Into<String>,
    url: String,
    request_state: String,
) -> CallToolResponse {
    let mut input_requests = InputRequests::new();
    input_requests.insert(
        ELICITATION_KEY.to_owned(),
        InputRequest::Elicitation(ElicitRequest::new(
            ElicitRequestParams::UrlElicitationParams {
                meta: None,
                message: message.into(),
                url,
                elicitation_id: String::new(),
            },
        )),
    );
    InputRequiredResult::new(Some(input_requests), Some(request_state)).into()
}

pub(super) fn opened_retry_state(
    data_dir: &Path,
    tool: &str,
    digest: &str,
    request_state: RequestState,
    kind: &'static str,
) -> Result<Option<ConfirmationState>, ErrorData> {
    let RequestState(state) = request_state;
    let Some(state) = state else {
        return Ok(None);
    };
    let opened = open_state(data_dir, tool, digest, Some(state))?;
    if opened.args_digest != digest {
        return Err(ErrorData::invalid_params(
            "requestState does not match this tool call",
            None,
        ));
    }
    if opened.kind != kind {
        return Err(ErrorData::invalid_params(
            "requestState does not match this tool call",
            None,
        ));
    }
    Ok(Some(opened))
}

#[expect(clippy::unnecessary_wraps, reason = "tool handlers return Result")]
pub(super) fn ok_response(
    result: CallToolResult,
) -> Result<CallToolResponse, ErrorData> {
    Ok(result.into())
}

#[expect(clippy::unnecessary_wraps, reason = "tool handlers return Result")]
pub(super) fn err_response(
    message: impl Into<String>,
) -> Result<CallToolResponse, ErrorData> {
    Ok(CallToolResult::error(vec![ContentBlock::text(message)]).into())
}
