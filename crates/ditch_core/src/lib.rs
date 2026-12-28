mod acceptance;
pub use acceptance::*;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

mod skills;
pub use skills::*;
mod tasks;
pub use tasks::*;
mod session_title;
pub use session_title::*;
pub mod github;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct ProjectId(pub Uuid);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct TaskId(pub Uuid);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct AttemptId(pub Uuid);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct AgentId(pub Uuid);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct RuntimePaneId(pub Uuid);

macro_rules! id_newtype {
    ($name:ident) => {
        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }
    };
}

id_newtype!(ProjectId);
id_newtype!(TaskId);
id_newtype!(AttemptId);
id_newtype!(AgentId);
id_newtype!(RuntimePaneId);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum TaskState {
    Draft,
    Backlog,
    Ready,
    Running,
    Blocked,
    InReview,
    Accepted,
    Rejected,
    Cancelled,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum AgentState {
    Starting,
    Working,
    Stopping,
    AwaitingApproval,
    Blocked,
    Idle,
    Completed,
    Failed,
    Stale,
    Interrupted,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum AgentResumeBlockReason {
    NoCodexThread,
    CodexHomeMismatch,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum AttentionKind {
    ApprovalRequired,
    Blocked,
    Completed,
    Failed,
    Stale,
    NoOutput,
    UnknownState,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum PermissionActionKind {
    AnswerQuestion,
    EditFiles,
    RunCommand,
    InstallDependencies,
    ModifyGitState,
    AccessNetwork,
    ManageCodexConfig,
    ManageProjectTools,
    StopProcessGroup,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum AgentProvider {
    Codex,
    Claude,
    Shell,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum CodexLaunchMode {
    InteractiveTui,
    Exec,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
pub enum AgentApprovalPreset {
    Ask,
    #[default]
    ApproveForMe,
    FullAccess,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
pub struct AgentExecutionProfile {
    /// Inference identity; execution still belongs to Codex on the project host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inference_endpoint_id: Option<Uuid>,
    #[serde(default)]
    pub transport: AgentTransport,
    #[serde(default)]
    pub skills: Vec<SkillBinding>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub approval: AgentApprovalPreset,
}

/// A model preference never grants tools, skills or approval permissions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelChoice {
    pub endpoint: Option<Uuid>,
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDefaults {
    pub global: ModelChoice,
    pub project: Option<ModelChoice>,
}
impl ModelDefaults {
    pub fn effective(&self) -> &ModelChoice {
        self.project.as_ref().unwrap_or(&self.global)
    }
}

pub mod ollama;
pub mod tool_integrations;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
pub enum ProjectGitPolicy {
    #[default]
    RequireRepository,
    InitializeRepository,
    AllowOutsideGit,
}

/// Identifies the machine that owns a project's filesystem and runtime.
///
/// `root` on [`Project`] is always interpreted on this target.  Keeping the
/// path on Project preserves the v1 wire/schema shape while preventing a
/// second, unrelated RemoteProject model from forming in higher layers.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectExecutionTarget {
    #[default]
    Local,
    Remote {
        remote_machine_id: Uuid,
        ssh_host_alias: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    pub root: PathBuf,
    pub created_at: DateTime<Utc>,
    pub archived_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub git_policy: ProjectGitPolicy,
    #[serde(default)]
    pub execution_target: ProjectExecutionTarget,
}

impl Project {
    pub fn new(name: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        Self {
            id: ProjectId::new(),
            name: name.into(),
            root: root.into(),
            created_at: Utc::now(),
            archived_at: None,
            git_policy: ProjectGitPolicy::RequireRepository,
            execution_target: ProjectExecutionTarget::Local,
        }
    }

    pub fn new_remote(
        id: ProjectId,
        name: impl Into<String>,
        remote_root: impl Into<PathBuf>,
        remote_machine_id: Uuid,
        ssh_host_alias: impl Into<String>,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            root: remote_root.into(),
            created_at: Utc::now(),
            archived_at: None,
            git_policy: ProjectGitPolicy::RequireRepository,
            execution_target: ProjectExecutionTarget::Remote {
                remote_machine_id,
                ssh_host_alias: ssh_host_alias.into(),
            },
        }
    }

    pub fn is_remote(&self) -> bool {
        matches!(self.execution_target, ProjectExecutionTarget::Remote { .. })
    }

    pub fn ditch_dir(&self) -> PathBuf {
        self.root.join(".ditch")
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Task {
    #[serde(default)]
    pub release_id: Option<Uuid>,
    #[serde(default)]
    pub issue_kind: TaskIssueKind,
    #[serde(default)]
    pub execution_queue: Option<TaskExecutionQueue>,
    #[serde(default)]
    pub planning: TaskPlanning,
    /// Admitted on this Mac, not yet materialized on its SSH execution host.
    #[serde(default)]
    pub remote_pending: bool,
    #[serde(default)]
    pub github_source: Option<github::GitHubTaskSource>,
    /// Runtime-assigned coordinator group. None denotes user-managed work.
    #[serde(default)]
    pub coordinator_group: Option<Uuid>,
    /// Continue this conversation while retaining independent task evidence.
    #[serde(default)]
    pub continue_agent_id: Option<AgentId>,
    #[serde(default)]
    pub acceptance: TaskAcceptance,
    #[serde(default)]
    pub skills: Vec<SkillBinding>,
    pub id: TaskId,
    pub project_id: ProjectId,
    pub title: String,
    pub description: String,
    pub state: TaskState,
    pub acceptance_criteria: Vec<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub condition: TaskCondition,
    #[serde(default)]
    pub order_key: i64,
    #[serde(default)]
    pub priority: TaskPriority,
    #[serde(default)]
    pub creator: TaskActor,
    #[serde(default)]
    pub assigned_agent_id: Option<AgentId>,
    #[serde(default = "initial_task_revision")]
    pub revision: u64,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub submitted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub cancelled_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub last_reason: Option<String>,
    #[serde(default)]
    pub review_summary: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentTurnOutcome {
    Completed,
    Interrupted,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentTurnTiming {
    pub turn_id: Uuid,
    /// The last assistant reply, or the prompt itself if the turn produced no reply.
    pub footer_message_id: Uuid,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub elapsed_ms: u64,
    pub outcome: AgentTurnOutcome,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentRun {
    #[serde(default)]
    pub coordinator_group: Option<Uuid>,
    pub id: AgentId,
    pub provider: AgentProvider,
    pub state: AgentState,
    /// True only while this runtime owns a live Codex child for the agent.
    /// This is deliberately separate from the last semantic turn state: Codex can
    /// emit `turn.completed` shortly before its process and IO readers finish.
    #[serde(default)]
    pub can_stop: bool,
    pub launch_mode: CodexLaunchMode,
    #[serde(default)]
    pub execution_profile: AgentExecutionProfile,
    pub project_id: ProjectId,
    pub task_id: Option<TaskId>,
    pub pane_id: Option<RuntimePaneId>,
    pub native_session_id: Option<String>,
    #[serde(default)]
    pub codex_title: Option<String>,
    /// Local prompt-derived label while automatic naming is pending or unavailable.
    #[serde(default)]
    pub provisional_title: Option<String>,
    #[serde(default)]
    pub naming_failed: bool,
    #[serde(default)]
    pub user_title: Option<String>,
    #[serde(default)]
    pub origin_codex_home: Option<String>,
    pub current_prompt: Option<String>,
    pub last_visible_action: Option<String>,
    pub state_confidence: f32,
    pub state_evidence: String,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
    /// Latest result for live subscribers. The transcript store keeps all results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_timing: Option<AgentTurnTiming>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub resume_block_reason: Option<AgentResumeBlockReason>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PermissionRequest {
    /// A response was sent; await authoritative resolution rather than sending another.
    #[serde(default)]
    pub response_pending: bool,
    #[serde(default)]
    pub questions: Vec<AgentQuestion>,
    pub id: Uuid,
    pub project_id: ProjectId,
    pub agent_id: Option<AgentId>,
    pub action: PermissionActionKind,
    pub summary: String,
    pub target: String,
    pub command: Option<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<AgentQuestionOption>,
    #[serde(default, rename = "isOther")]
    pub is_other: bool,
    #[serde(default, rename = "isSecret")]
    pub is_secret: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentQuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub database_path: PathBuf,
    pub socket_path: PathBuf,
    pub logs_dir: PathBuf,
    pub scrollback_dir: PathBuf,
}

impl AppPaths {
    pub fn for_current_user() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let data_dir = home
            .join("Library")
            .join("Application Support")
            .join(ditch_product::deployment::SUPPORT_DIRECTORY);

        Self {
            database_path: data_dir.join("ditch.sqlite3"),
            socket_path: data_dir.join("ditchd.sock"),
            logs_dir: data_dir.join("logs"),
            scrollback_dir: data_dir.join("scrollback"),
            data_dir,
        }
    }

    /// Per-user paths used by the portable daemon on SSH hosts.
    pub fn for_remote_user() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let data_dir = home.join(ditch_product::deployment::REMOTE_DIRECTORY);
        Self {
            database_path: data_dir.join("state/ditch.sqlite3"),
            socket_path: data_dir.join("run/ditchd.sock"),
            logs_dir: data_dir.join("logs"),
            scrollback_dir: data_dir.join("state/scrollback"),
            data_dir,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProductPolicy {
    pub persist_scrollback: bool,
    pub default_codex_mode: CodexLaunchMode,
    pub allow_project_worktrees: bool,
    pub global_codex_config_requires_explicit_approval: bool,
}

impl Default for ProductPolicy {
    fn default() -> Self {
        Self {
            persist_scrollback: true,
            default_codex_mode: CodexLaunchMode::InteractiveTui,
            allow_project_worktrees: true,
            global_codex_config_requires_explicit_approval: true,
        }
    }
}

#[cfg(test)]
mod deployment_isolation_tests {
    use super::*;
    #[test]
    fn app_state_is_environment_scoped_but_project_metadata_is_shared() {
        let paths = AppPaths::for_current_user();
        let staging = ditch_product::deployment::ENVIRONMENT == "staging";
        assert!(paths.data_dir.ends_with(if staging { "The Ditch Staging" } else { "The Ditch" }));
        assert!(paths.database_path.starts_with(&paths.data_dir));
        assert!(paths.socket_path.starts_with(&paths.data_dir));
        assert!(AppPaths::for_remote_user().data_dir.ends_with(if staging { ".ditch-staging" } else { ".ditch" }));
        assert_eq!(Project::new("Shared", "/project").ditch_dir(), PathBuf::from("/project/.ditch"));
    }
}
