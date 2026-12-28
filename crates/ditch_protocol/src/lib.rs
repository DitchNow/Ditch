use chrono::{DateTime, Utc};
use ditch_core::{
    AgentExecutionProfile, AgentId, AgentRun, AppPaths, AttentionKind, CodexLaunchMode,
    PermissionRequest, Project, ProjectGitPolicy, ProjectId, Task,
};
use ditch_ssh::{NewSshHost, ResolvedSshHost, SshHostSummary};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const PROTOCOL_VERSION: u16 = 1;
pub const REMOTE_RUNTIME_PROTOCOL_VERSION: u16 = 4;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub protocol_version: u16,
    pub id: Uuid,
    pub sent_at: DateTime<Utc>,
    pub body: T,
}

impl<T> Envelope<T> {
    pub fn new(body: T) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            id: Uuid::new_v4(),
            sent_at: Utc::now(),
            body,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ClientRequest {
    ToolIntegration(ditch_core::tool_integrations::ToolIntegrationRequest),
    ModelDefaults {
        project_id: Option<ProjectId>,
        update: Option<ditch_core::ModelChoice>,
        #[serde(default)]
        inherit: bool,
    },
    Ollama(ditch_core::ollama::OllamaRequest),
    SkillRequest(ditch_core::SkillRequest),
    TaskRequest(ditch_core::TaskRequest),
    GitHub(ditch_core::github::GitHubRequest),
    Health,
    RuntimeStatus,
    Snapshot,
    Shutdown,
    RemoteRuntimeMaintenance {
        instance_id: Uuid,
        token: Uuid,
        action: String,
    },
    SubscribeEvents {
        since_sequence: u64,
    },
    SubscribeEventsSince {
        epoch: Uuid,
        sequence: u64,
    },
    ReconnectRemoteHost {
        alias: String,
    },
    GetOperationOutcome {
        request_id: Uuid,
    },
    RejoinAgent {
        agent_id: AgentId,
        after_sequence: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pending_turn_ids: Vec<Uuid>,
    },
    SubscribeAttention,
    ListAgentMessages {
        agent_id: AgentId,
        before_sequence: Option<u64>,
        limit: u16,
    },
    ListProjects,
    DiscoverProjects {
        search_root: String,
    },
    StartProjectClone {
        operation_id: Uuid,
        url: String,
        parent: String,
        folder: String,
        name: String,
    },
    ProjectCloneStatus {
        operation_id: Uuid,
    },
    CancelProjectClone {
        operation_id: Uuid,
    },
    RetryProjectCloneRegistration {
        operation_id: Uuid,
    },
    RenameProject {
        project_id: ProjectId,
        name: String,
    },
    CreateProject {
        name: String,
        root: String,
        git_policy: ProjectGitPolicy,
    },
    DiscoverSshHosts,
    ResolveSshHost {
        alias: String,
    },
    PreviewSshHost {
        host: NewSshHost,
    },
    AddSshHost {
        host: NewSshHost,
    },
    CheckRemoteSetup {
        alias: String,
        #[serde(default)]
        password: Option<String>,
        #[serde(default)]
        remember_password: bool,
        #[serde(default)]
        trust_unknown_host: bool,
    },
    InstallRemoteRuntime {
        alias: String,
    },
    RemoteRuntimeUpdateStatus { alias: String },
    InstallRemoteCodex {
        alias: String,
    },
    InstallRemoteGit {
        alias: String,
    },
    OpenRemoteCodexSandboxSetup {
        alias: String,
        columns: u16,
        rows: u16,
    },
    OpenRemoteCodexAuthentication {
        alias: String,
        columns: u16,
        rows: u16,
    },
    /// Internal remote-daemon command. It can only launch the fixed Codex
    /// login flow and is not a generic PTY/shell launcher.
    OpenCodexAuthentication {
        columns: u16,
        rows: u16,
    },
    /// Internal remote-daemon command. It can only launch the fixed Codex
    /// Linux sandbox prerequisite installer.
    OpenCodexSandboxSetup {
        columns: u16,
        rows: u16,
    },
    WriteSetupTerminal {
        terminal_id: Uuid,
        data: Vec<u8>,
    },
    ResizeSetupTerminal {
        terminal_id: Uuid,
        columns: u16,
        rows: u16,
    },
    TakeSetupTerminalOutput {
        terminal_id: Uuid,
    },
    CloseSetupTerminal {
        terminal_id: Uuid,
    },
    ListRemoteDirectory {
        alias: String,
        absolute_path: String,
    },
    /// Bootstrap-only typed query handled by a remote daemon. This is not a
    /// generic shell or file mutation API.
    ListFilesystemDirectory {
        absolute_path: String,
    },
    CreateRemoteProject {
        ssh_host_alias: String,
        name: String,
        remote_root: String,
        git_policy: ProjectGitPolicy,
    },
    CheckRemoteProject {
        project_id: ProjectId,
    },
    DeleteProject {
        project_id: ProjectId,
    },
    StartCodexSession {
        #[serde(default)]
        project_id: Option<ProjectId>,
        project_name: String,
        project_root: String,
        prompt: String,
        mode: CodexLaunchMode,
        #[serde(default)]
        execution_profile: AgentExecutionProfile,
        #[serde(default)]
        turn_options: ditch_core::tool_integrations::TurnOptions,
    },
    ResumeCodexSession {
        #[serde(default)]
        project_id: Option<ProjectId>,
        project_name: String,
        project_root: String,
        thread_id: String,
        prompt: String,
        #[serde(default)]
        execution_profile: AgentExecutionProfile,
        #[serde(default)]
        turn_options: ditch_core::tool_integrations::TurnOptions,
    },
    /// Internal SSH-daemon command. Desktop clients use `StartCodexSession`;
    /// the local runtime translates remote projects to this App Server-only
    /// launch so local Codex sessions keep their existing execution path.
    StartRemoteCodexAppServerSession {
        project_id: ProjectId,
        project_name: String,
        project_root: String,
        prompt: String,
        #[serde(default)]
        execution_profile: AgentExecutionProfile,
    },
    /// Internal SSH-daemon counterpart to `ResumeCodexSession`.
    ResumeRemoteCodexAppServerSession {
        project_id: ProjectId,
        project_name: String,
        project_root: String,
        thread_id: String,
        prompt: String,
        #[serde(default)]
        execution_profile: AgentExecutionProfile,
    },
    /// Internal SSH-daemon follow-up for an App Server-backed remote agent.
    PromptRemoteCodexAppServerAgent {
        agent_id: AgentId,
        prompt: String,
        #[serde(default)]
        execution_profile: AgentExecutionProfile,
    },
    StartCodex {
        project_id: ProjectId,
        prompt: String,
        mode: CodexLaunchMode,
    },
    PromptAgent {
        agent_id: AgentId,
        prompt: String,
        #[serde(default)]
        execution_profile: AgentExecutionProfile,
        #[serde(default)]
        turn_options: ditch_core::tool_integrations::TurnOptions,
    },
    ListAgentModels {
        provider: ditch_core::AgentProvider,
        #[serde(default)]
        project_id: Option<ProjectId>,
    },
    DiscoverCodexInstallations,
    CheckCodexReadiness,
    UpdateSelectedCodex,
    SelectCodexBinary {
        path: String,
    },
    OpenProjectTerminal {
        project_id: ProjectId,
        columns: u16,
        rows: u16,
    },
    GetProjectTerminalStatus { project_id: ProjectId },
    ResumeProjectTerminalInput { terminal_id: Uuid },
    WriteProjectTerminal {
        terminal_id: Uuid,
        data: Vec<u8>,
        #[serde(default)]
        expires_at_ms: Option<i64>,
    },
    ResizeProjectTerminal {
        terminal_id: Uuid,
        columns: u16,
        rows: u16,
    },
    CloseProjectTerminal {
        terminal_id: Uuid,
    },
    ListProjectDirectory {
        project_id: ProjectId,
        relative_path: String,
    },
    ReadProjectContext {
        project_id: ProjectId,
        relative_path: String,
        max_bytes: u32,
    },
    ReadProjectFile {
        project_id: ProjectId,
        relative_path: String,
    },
    WriteProjectFile {
        project_id: ProjectId,
        relative_path: String,
        expected_revision: Option<String>,
        content: String,
    },
    StopAgent {
        agent_id: AgentId,
    },
    ForceKillAgent {
        agent_id: AgentId,
    },
    DeleteAgent {
        agent_id: AgentId,
    },
    RenameAgent {
        agent_id: AgentId,
        title: Option<String>,
    },
    DismissAttention {
        attention_id: Uuid,
    },
    MarkAttentionRead {
        attention_ids: Vec<Uuid>,
    },
    MarkAllAttentionRead,
    HostIdentityStatus,
    CommercialOffers,
    CreateCommercialCheckout {
        offer_id: String,
    },
    CommercialEntitlement,
    ActivateCommercialDevice,
    RedeemCommercialLicense {
        license_key: String,
        #[serde(default)]
        operation_id: Option<Uuid>,
        #[serde(default)]
        expected_authority_generation: Option<u64>,
        #[serde(default)]
        enable_disabled: bool,
    },
    CommercialBillingManagement,
    CheckCommercialRelease,
    CheckCommunityRelease,
    CurrentCommercialRelease,
    CurrentCommunityRelease,
    GetPermissionRequest {
        request_id: Uuid,
    },
    AnswerAgentQuestions {
        request_id: Uuid,
        answers: std::collections::BTreeMap<String, Vec<String>>,
    },
    ApprovePermission {
        request_id: Uuid,
    },
    ApprovePermissionForSession {
        request_id: Uuid,
    },
    DenyPermission {
        request_id: Uuid,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ServerResponse {
    ToolIntegration(ditch_core::tool_integrations::ToolIntegrationResponse),
    Ollama(ditch_core::ollama::OllamaResponse),
    PermissionDetails(ditch_core::PermissionRequest),
    SkillResponse(ditch_core::SkillResponse),
    TaskResponse(ditch_core::TaskResponse),
    GitHub(serde_json::Value),
    Health(HealthResponse),
    RuntimeStatus(RuntimeStatus),
    Snapshot(Snapshot),
    Projects(Vec<Project>),
    SshHosts(Vec<SshHostSummary>),
    ResolvedSshHost(ResolvedSshHost),
    SshConfigPreview(String),
    RemoteSetup(RemoteSetupStatus),
    RemoteDirectory(RemoteDirectory),
    ModelDefaults(ditch_core::ModelDefaults),
    AgentModels(Vec<AgentModel>),
    CodexInstallations(Vec<CodexInstallation>),
    CodexReadiness(CodexReadiness),
    ProjectTerminal(ProjectTerminal),
    ProjectTerminalStatus {
        terminal: Option<ProjectTerminal>,
        input_suspended: bool,
        output_available: bool,
    },
    SetupTerminal(SetupTerminal),
    SetupTerminalOutput(SetupTerminalOutput),
    ProjectDirectory(ProjectDirectory),
    ProjectFile(ProjectFile),
    ProjectFileSaved(ProjectFileSaved),
    ProjectCreated(Project),
    ProjectRenamed(Project),
    ProjectClone(CloneOperationStatus),
    AgentStarted(AgentRun),
    AgentMessages(AgentMessagePage),
    OperationOutcome {
        request_id: Uuid,
        state: String,
        response: Option<serde_json::Value>,
    },
    AgentRejoined {
        epoch: Uuid,
        agent: AgentRun,
        messages: Vec<SequencedAgentMessage>,
        next_sequence: u64,
        has_more: bool,
        permissions: Vec<PermissionRequest>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        turn_timings: Vec<ditch_core::AgentTurnTiming>,
    },
    HostIdentity(HostIdentityStatus),
    CommercialOffers(ditch_upgrade::CommercialOfferCatalog),
    CommercialCheckout(ditch_upgrade::CheckoutSession),
    CommercialEntitlement(ditch_upgrade::EntitlementSummary),
    CommercialBillingManagement(ditch_upgrade::BillingManagementSession),
    CommercialRelease(ditch_upgrade::SignedCommercialRelease),
    Accepted,
    Error(ProtocolError),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CodexInstallation {
    pub path: String,
    pub version: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CodexReadiness {
    pub path: Option<String>,
    pub version: Option<String>,
    pub compatible: bool,
    pub authenticated: bool,
    pub update_supported: bool,
    pub doctor_supported: bool,
    pub issues: Vec<String>,
    pub diagnostics: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentModel {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub default_reasoning_effort: Option<String>,
    #[serde(default)]
    pub supported_reasoning_efforts: Vec<String>,
    /// The maximum prompt context accepted by this model, when the provider
    /// publishes it.  It is deliberately optional: model discovery is the
    /// authority and Ditch must not invent a limit when it has none.
    #[serde(default)]
    pub context_window_tokens: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProjectTerminal {
    pub id: Uuid,
    pub project_id: ProjectId,
    pub shell: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetupTerminal {
    pub id: Uuid,
    pub purpose: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetupTerminalOutput {
    pub terminal_id: Uuid,
    pub data: Vec<u8>,
    pub exited: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ProjectFileKind {
    Directory,
    File,
    Symlink,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProjectFileEntry {
    pub name: String,
    pub relative_path: String,
    pub kind: ProjectFileKind,
    pub size: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProjectDirectory {
    pub project_id: ProjectId,
    pub relative_path: String,
    pub entries: Vec<ProjectFileEntry>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProjectFile {
    pub project_id: ProjectId,
    pub relative_path: String,
    pub content: String,
    pub revision: String,
    pub size: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProjectFileSaved {
    pub project_id: ProjectId,
    pub relative_path: String,
    pub revision: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub version: String,
    pub app_paths: AppPaths,
    pub codex_binary: Option<String>,
    pub claude_binary: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteCheckState {
    Checking,
    Ready,
    Missing,
    AuthenticationRequired,
    InstallAvailable,
    ManualActionRequired,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoteSetupCheck {
    pub key: String,
    pub label: String,
    pub state: RemoteCheckState,
    pub detail: String,
    #[serde(default)]
    pub technical_detail: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoteRuntimeHandshake {
    pub client_version: String,
    pub server_version: Option<String>,
    pub protocol_version: u16,
    pub build_identifier: Option<String>,
    pub daemon_epoch: Option<Uuid>,
    pub os: Option<String>,
    pub architecture: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoteSetupStatus {
    pub ssh_host_alias: String,
    pub remote_machine_id: Option<Uuid>,
    pub ready: bool,
    pub connection_state: String,
    pub home_directory: Option<String>,
    pub checks: Vec<RemoteSetupCheck>,
    pub handshake: RemoteRuntimeHandshake,
    #[serde(default)]
    pub host_key_fingerprint: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoteDirectoryEntry {
    pub name: String,
    pub absolute_path: String,
    pub is_directory: bool,
    pub is_symlink: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoteDirectory {
    pub ssh_host_alias: String,
    pub absolute_path: String,
    pub parent_path: Option<String>,
    pub entries: Vec<RemoteDirectoryEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub event_epoch: Uuid,
    #[serde(default)]
    pub event_sequence: u64,
    #[serde(default)]
    pub remote_hosts: Vec<RemoteHostPresence>,
    pub projects: Vec<Project>,
    #[serde(default)]
    pub releases: Vec<ditch_core::ProjectRelease>,
    pub tasks: Vec<Task>,
    pub agents: Vec<AgentRun>,
    pub attention: Vec<RuntimeAttention>,
    pub messages: Vec<AgentChatMessage>,
    #[serde(default)]
    pub permissions: Vec<PermissionRequest>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuntimeStatus {
    pub identity: String,
    #[serde(default)]
    pub edition: String,
    #[serde(default)]
    pub deployment_environment: String,
    #[serde(default)]
    pub build_identifier: String,
    #[serde(default)]
    pub build_number: String,
    #[serde(default)]
    pub release_sequence: u64,
    #[serde(default)]
    pub community_revision: Option<String>,
    pub pid: u32,
    pub socket_path: String,
    pub active_session_count: usize,
    #[serde(default)]
    pub attention_count: usize,
    #[serde(default)]
    pub unread_attention_count: usize,
    #[serde(default)]
    pub instance_id: Uuid,
    #[serde(default)]
    pub codex_home: Option<String>,
    #[serde(default)]
    pub codex_binary: Option<String>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub build_version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub protocol_version: u16,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub architecture: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum AgentChatRole {
    User,
    Assistant,
    System,
    Tool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentChatMessage {
    pub agent_id: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<Uuid>,
    pub role: AgentChatRole,
    pub text: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SequencedAgentMessage {
    pub sequence: u64,
    pub message: AgentChatMessage,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentMessagePage {
    pub agent_id: AgentId,
    pub messages: Vec<SequencedAgentMessage>,
    pub next_before_sequence: Option<u64>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_timings: Vec<ditch_core::AgentTurnTiming>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuntimeAttention {
    pub id: Uuid,
    pub kind: AttentionKind,
    pub agent_id: Option<AgentId>,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    pub title: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub read_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ServerEvent {
    /// Sent only on the explicit ToolIntegration Subscribe stream.
    ToolIntegration(ditch_core::tool_integrations::ToolIntegrationEvent),
    Heartbeat,
    PermissionResolved {
        request_id: Uuid,
    },
    AgentStreamingText {
        agent_id: AgentId,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created_at: Option<DateTime<Utc>>,
    },
    SkillsChanged {
        project_id: Option<ProjectId>,
    },
    SnapshotReplaced(Snapshot),
    AttentionSnapshotReplaced(Vec<RuntimeAttention>),
    RuntimeStatusChanged(RuntimeStatus),
    RemoteHostStatusChanged(RemoteHostPresence),
    RemoteRuntimeRestarted { alias: String },
    ProjectChanged(Project),
    ProjectDeleted {
        project_id: ProjectId,
    },
    ReleaseCreated(ditch_core::ProjectRelease),
    TaskChanged(Task),
    BoardExecutionChanged(ditch_core::BoardExecutionState),
    TaskDeleted {
        task_id: ditch_core::TaskId,
        project_id: ProjectId,
    },
    AgentChanged(AgentRun),
    AgentDeleted {
        agent_id: AgentId,
    },
    AgentMessageAppended(AgentChatMessage),
    AttentionRaised(RuntimeAttention),
    AttentionDismissed {
        attention_id: Uuid,
    },
    AttentionRead {
        attention_ids: Vec<Uuid>,
    },
    PermissionRequested(PermissionRequest),
    Bell {
        agent_id: Option<AgentId>,
        reason: String,
    },
    ScrollbackAppended {
        agent_id: AgentId,
        bytes: usize,
    },
    ProjectTerminalOutput {
        terminal_id: Uuid,
        /// Raw PTY bytes. JSON serializes this as an array, preserving ANSI
        /// control sequences and avoiding lossy text conversion in the daemon.
        data: Vec<u8>,
    },
    ProjectTerminalOutputGap { terminal_id: Uuid },
    ProjectTerminalFailed { terminal_id: Uuid },
    ProjectTerminalExited {
        terminal_id: Uuid,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoteHostPresence {
    pub ssh_host_alias: String,
    pub state: String,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProtocolError {
    pub code: String,
    pub message: String,
}

/// Community-safe stable identity for a local or SSH runtime. It carries no
/// device enrollment or transport data.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostIdentityStatus {
    pub installation_id: Uuid,
    pub signing_public_key: String,
    pub key_version: u16,
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMERCIAL_OFFER_FIXTURE: &str =
        include_str!("../../../docs/contracts/commercial-offers-v1.json");

    #[test]
    fn commercial_offer_catalog_round_trips_through_local_ipc_canonically() {
        let catalog = serde_json::from_str(COMMERCIAL_OFFER_FIXTURE).unwrap();
        let response = ServerResponse::CommercialOffers(catalog);
        let encoded = serde_json::to_value(response).unwrap();
        let catalog = &encoded["CommercialOffers"];

        assert_eq!(catalog["protocol_version"], 1);
        assert_eq!(catalog["refreshed_at"], "2026-08-30T08:00:00Z");
        assert_eq!(catalog["offers"][0]["base_amount_minor"], "1500");
        assert_eq!(catalog["offers"][0]["minor_unit_exponent"], 2);
        assert_eq!(
            catalog["offers"][1]["introductory_price"]["amount_minor"],
            "750"
        );
        assert!(
            catalog["offers"][0]["entitlement"]["ssh_hosts_unlimited"]
                .as_bool()
                .unwrap()
        );

        let text = serde_json::to_string(&encoded).unwrap();
        for obsolete in [
            "normal_unit_amount",
            "introductory_unit_amount",
            "macs_per_unit",
            "ssh_remote_nodes",
        ] {
            assert!(!text.contains(obsolete));
        }
    }
}

/// Percentages describe only `progress_label`, never the entire operation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CloneOperationStatus {
    pub operation_id: Uuid,
    pub destination: String,
    pub phase: ClonePhase,
    pub percentage: Option<u8>,
    pub progress_label: Option<String>,
    pub error: Option<String>,
    pub project: Option<Project>,
    pub checkout_ready: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClonePhase {
    Validating,
    Cloning,
    Checkout,
    Configuring,
    Completed,
    Failed,
    Cancelled,
}

#[cfg(test)]
mod clone_protocol_tests {
    use super::*;
    #[test]
    fn clone_requests_and_status_round_trip() {
        let id = Uuid::new_v4();
        for request in [
            ClientRequest::StartProjectClone {
                operation_id: id,
                url: "git@github.com:owner/repo.git".into(),
                parent: "/projects".into(),
                folder: "repo".into(),
                name: "Repo".into(),
            },
            ClientRequest::ProjectCloneStatus { operation_id: id },
            ClientRequest::CancelProjectClone { operation_id: id },
            ClientRequest::RetryProjectCloneRegistration { operation_id: id },
        ] {
            let envelope = Envelope::new(request);
            let json = serde_json::to_string(&envelope).unwrap();
            assert_eq!(
                serde_json::from_str::<Envelope<ClientRequest>>(&json).unwrap(),
                envelope
            );
        }
        let project = Project::new("Repo", "/projects/repo");
        let status = ServerResponse::ProjectClone(CloneOperationStatus {
            operation_id: id,
            destination: "/projects/repo".into(),
            phase: ClonePhase::Completed,
            percentage: None,
            progress_label: None,
            error: None,
            project: Some(project),
            checkout_ready: true,
        });
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(
            serde_json::from_str::<ServerResponse>(&json).unwrap(),
            status
        );
    }
}

#[cfg(test)]
mod project_rename_protocol_tests {
    use super::*;

    #[test]
    fn project_rename_request_and_response_round_trip() {
        let project = Project::new("Renamed", "/projects/app");
        let request = ClientRequest::RenameProject {
            project_id: project.id,
            name: project.name.clone(),
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json["RenameProject"]["project_id"],
            project.id.0.to_string()
        );
        assert_eq!(
            serde_json::from_value::<ClientRequest>(json).unwrap(),
            request
        );
        let response = ServerResponse::ProjectRenamed(project);
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["ProjectRenamed"]["name"], "Renamed");
        assert_eq!(
            serde_json::from_value::<ServerResponse>(json).unwrap(),
            response
        );
    }
}

#[cfg(test)]
mod release_protocol_tests {
    use super::*;
    #[test]
    fn old_snapshot_defaults_releases_and_release_events_round_trip() {
        let snapshot: Snapshot = serde_json::from_value(serde_json::json!({
            "projects": [], "tasks": [], "agents": [], "attention": [], "messages": []
        }))
        .unwrap();
        assert!(snapshot.releases.is_empty());
        let release =
            ditch_core::ProjectRelease::new(ditch_core::ProjectId::new(), "Preview").unwrap();
        let event = ServerEvent::ReleaseCreated(release);
        assert_eq!(
            serde_json::from_slice::<ServerEvent>(&serde_json::to_vec(&event).unwrap()).unwrap(),
            event
        );
    }
}

#[cfg(test)]
mod visualizer_protocol_tests {
    use super::*;
    #[test]
    fn visualizer_is_optional_per_turn_metadata() {
        let old = serde_json::json!({"PromptAgent":{
            "agent_id":Uuid::new_v4(),"prompt":"test"
        }});
        let request: ClientRequest = serde_json::from_value(old.clone()).unwrap();
        let ClientRequest::PromptAgent { turn_options, .. } = request else { panic!() };
        assert!(!turn_options.computer_use_visualizer);
        let mut enabled = old;
        enabled["PromptAgent"]["turn_options"] = serde_json::json!({"computer_use_visualizer":true});
        let request: ClientRequest = serde_json::from_value(enabled).unwrap();
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["PromptAgent"]["turn_options"]["computer_use_visualizer"], true);
        assert!(value["PromptAgent"]["execution_profile"].get("computer_use_visualizer").is_none());
    }
}
