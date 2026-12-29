use super::{ClientRequest, DitchStore, RuntimeState, ServerResponse, protocol_error};
use std::io;
use std::sync::{Arc, Mutex};

pub const RUNTIME_EDITION: &str = "community";

/// Zero-sized Community composition. Commercial-only providers cannot be
/// constructed because they are not dependencies of this repository.
pub struct State;

pub(super) fn model_owner(_: &RuntimeState) -> Option<uuid::Uuid> { None }

pub fn context_destination(_: &RuntimeState, _: ditch_core::ProjectId, _: Option<&crate::ollama::ResolvedOllamaProvider>) -> bool { false }

pub fn turn_context(
    _state: &Arc<Mutex<RuntimeState>>,
    _project: ditch_core::ProjectId,
    _root: &std::path::Path,
    _prompt: &str,
) -> Option<String> {
    None
}

pub fn turn_tool(
    _state: &Arc<Mutex<RuntimeState>>,
    _project: ditch_core::ProjectId,
    _root: &std::path::Path,
    _agent: ditch_core::AgentId,
    _run: uuid::Uuid,
) -> Option<super::codex_app_server::TurnTool> {
    None
}

impl State {
    pub fn new() -> Self {
        Self
    }
}

pub fn initialize_store(_store: &mut DitchStore) -> io::Result<()> {
    Ok(())
}

pub fn extend_runtime_capabilities(_state: &State, _capabilities: &mut Vec<String>) {}

pub fn after_broadcast(_state: &mut RuntimeState, _event: &ditch_protocol::ServerEvent) {}

pub fn start(_state: Arc<Mutex<RuntimeState>>) {}

/// Community keeps the provider-neutral upgrade endpoint implemented by the
/// shared runtime. Commercial overrides it so capability gating and the UI
/// consume the same refreshed entitlement snapshot.
pub fn commercial_entitlement(_state: Arc<Mutex<RuntimeState>>) -> Option<ServerResponse> {
    None
}

// The Community runtime has no proprietary capabilities to enable. Its UI
// receives the authoritative activation summary and offers the Commercial app.
pub fn accept_commercial_entitlement(
    _state: Arc<Mutex<RuntimeState>>,
    _summary: ditch_upgrade::EntitlementSummary,
) -> Result<(), String> {
    Ok(())
}

pub fn handle_request(_request: ClientRequest, _state: Arc<Mutex<RuntimeState>>) -> ServerResponse {
    protocol_error(
        "unsupported_request",
        "request is not implemented by the Community runtime",
    )
}

pub fn task_turn_allowed(_state: &RuntimeState, _id: ditch_core::TaskId) -> bool {
    true
}

pub fn restricted_agent(state: &RuntimeState, id: ditch_core::AgentId) -> bool {
    state.agent_coordinator_group(id).is_some()
}

pub fn report_ready(
    _state: &RuntimeState,
    _id: ditch_core::TaskId,
    _summary: Option<&str>,
) -> bool {
    false
}

pub fn shutdown(_state: &mut RuntimeState) {}

pub fn authorize_client(
    _stream: &std::os::unix::net::UnixStream,
    _request: &ClientRequest,
    _state: &Arc<Mutex<RuntimeState>>,
) -> Result<(), String> {
    Ok(())
}

pub fn required_turn(
    _: Arc<Mutex<RuntimeState>>,
    _: Option<ditch_core::ProjectId>,
    _: Option<ditch_core::AgentId>,
    _: String,
    _: ditch_core::AgentExecutionProfile,
    _: ditch_core::tool_integrations::TurnOptions,
) -> ServerResponse {
    protocol_error(
        "context_unavailable",
        "This runtime cannot supply required context.",
    )
}

// Execution directories never change the registered project or Board identity.
pub fn task_workspace(_: &DitchStore, _: ditch_core::TaskId, project: &ditch_core::Project)
    -> Result<ditch_core::Project, String> {
    Ok(project.clone())
}

pub fn resolve_task(state: &RuntimeState, id: ditch_core::TaskId, project: &ditch_core::Project)
    -> Result<ditch_core::Project, String> {
    task_workspace(&state.store, id, project)
}

pub fn validation_copy(project: &ditch_core::Project, _: bool)
    -> Result<(ditch_core::Project, ()), String> {
    Ok((project.clone(), ()))
}

pub fn review_diff(project: &ditch_core::Project, _: bool)
    -> Result<String, String> {
    super::acceptance_evidence::diff(&project.root)
}

pub fn board_admit(_: &mut RuntimeState, _: &ditch_core::Task) -> Result<(), String> {
    Ok(())
}

pub fn board_launch(
    _: &Arc<Mutex<RuntimeState>>,
    _: ditch_core::TaskId,
) -> Result<Option<crate::codex_app_server::BeforeTurn>, String> {
    Ok(None)
}

pub struct BoardReview;
pub fn board_review(
    _: &Arc<Mutex<RuntimeState>>,
    _: &ditch_core::Task,
) -> Result<BoardReview, String> {
    Ok(BoardReview)
}

pub fn board_accept(
    _: &mut RuntimeState,
    _: &ditch_core::Task,
    _: &BoardReview,
) -> Result<(), String> {
    Ok(())
}

// Notification only, after the task and audit were committed together.
pub fn task_committed(
    _: &mut RuntimeState,
    _: &ditch_core::Task,
    _: Option<&ditch_core::Task>,
    _: &ditch_core::TaskAudit,
) {
}

#[cfg(test)]
mod extension_tests {
    use super::*;
    #[test]
    fn default_task_workspace_preserves_registered_checkout() {
        let state = crate::tests::test_runtime();
        let project = ditch_core::Project::new("Example", state.paths.data_dir.clone());
        let execution = task_workspace(&state.store, ditch_core::TaskId::new(), &project).unwrap();
        assert_eq!(execution.id, project.id);
        assert_eq!(execution.root, project.root);
        let (validation, ()) = validation_copy(&execution, false).unwrap();
        assert_eq!(validation.root, project.root);
    }

    #[test]
    fn required_context_without_provider_never_launches() {
        let state = Arc::new(Mutex::new(crate::tests::test_runtime()));
        let request = ClientRequest::StartCodexSession {
            project_id: None,
            project_name: "Unregistered".into(),
            project_root: String::new(),
            prompt: "Keep this draft".into(),
            mode: ditch_core::CodexLaunchMode::Exec,
            execution_profile: Default::default(),
            turn_options: ditch_core::tool_integrations::TurnOptions {
                required_context: Some(uuid::Uuid::new_v4()),
                ..Default::default()
            },
        };
        let response = crate::handle_request(request, state.clone());
        assert!(matches!(response, ServerResponse::Error(e) if e.code=="context_unavailable"));
        assert!(state.lock().unwrap().agents.is_empty());
    }
}
