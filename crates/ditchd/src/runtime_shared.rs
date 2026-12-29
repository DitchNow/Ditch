use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use ditch_core::{
    AgentApprovalPreset, AgentExecutionProfile, AgentId, AgentProvider, AgentResumeBlockReason,
    AgentRun, AgentState, AgentTurnOutcome, AgentTurnTiming, AppPaths, AttentionKind,
    CodexLaunchMode, Project,
    ProjectExecutionTarget, ProjectGitPolicy, ProjectId,
};
#[cfg(target_os = "macos")]
use ditch_identity::MacOsIdentityStore;
use ditch_identity::{FileIdentityStore, IdentityStore, InstallationIdentity};
use ditch_protocol::{
    AgentChatMessage, AgentChatRole, AgentModel, ClientRequest, CodexInstallation, CodexReadiness,
    Envelope, HealthResponse, HostIdentityStatus, ProjectDirectory, ProjectFile, ProjectFileEntry,
    ProjectFileKind, ProjectFileSaved, ProjectTerminal, ProtocolError, RemoteHostPresence,
    RuntimeAttention, RuntimeStatus, ServerEvent, ServerResponse, SetupTerminal,
    SetupTerminalOutput, Snapshot,
};
use ditch_store::{
    DitchStore, discover_legacy_projects, ensure_app_dirs, ensure_project_metadata,
    load_project_config, save_project_config,
};
use ditch_upgrade::{
    HttpUpgradeBackend, LicenseKey, ReleaseVerifier, UpgradeBackend, UpgradeError,
};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;

const RUNTIME_IDENTITY: &str = "The Ditch Runtime";
include!("remote_maintenance.rs");
include!("project_terminal_io.rs");
const RUNTIME_EDITION: &str = edition::RUNTIME_EDITION;
const CODEX_BINARY_SETTING: &str = "codex_binary";
const STOP_INTERRUPT_GRACE: Duration = Duration::from_millis(1500);
const STOP_TERMINATE_GRACE: Duration = Duration::from_millis(500);
const STOP_KILL_GRACE: Duration = Duration::from_millis(1500);
static LOGIN_SHELL_PATH: OnceLock<Option<OsString>> = OnceLock::new();

#[allow(dead_code)]
fn main() {
    let result = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [command] if command == "daemon" => {
            run_runtime_with_paths(AppPaths::for_remote_user(), true)
        }
        [command, flag] if command == "daemon" && flag == "--remote" => {
            run_runtime_with_paths(AppPaths::for_remote_user(), true)
        }
        [command, flag] if command == "bridge" && flag == "--stdio" => {
            bridge_stdio(AppPaths::for_remote_user())
        }
        [command] if command == "version-json" => {
            println!(
                "{}",
                serde_json::json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "deployment_environment": ditch_product::deployment::ENVIRONMENT,
                    "protocol_version": ditch_protocol::PROTOCOL_VERSION,
                    "remote_runtime_protocol_version": ditch_protocol::REMOTE_RUNTIME_PROTOCOL_VERSION,
                    "build_identifier": option_env!("DITCH_BUILD_IDENTIFIER").unwrap_or(env!("CARGO_PKG_VERSION")),
                    "build_number": option_env!("DITCH_BUILD_NUMBER").unwrap_or("0"),
                    "release_sequence": option_env!("DITCH_RELEASE_SEQUENCE").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0),
                    "edition": RUNTIME_EDITION,
                    "os": std::env::consts::OS,
                    "architecture": std::env::consts::ARCH,
                })
            );
            Ok(())
        }
        [command, target, checksum, legacy] if command == "upgrade-remote" => {
            remote_lifecycle::upgrade(target, checksum, legacy == "confirmed")
        }
        [command, pid, identity, owner] if command == "remote-handoff-watchdog" => {
            match (pid.parse(), owner.parse()) {
                (Ok(pid), Ok(owner)) => remote_process::watchdog(pid, identity, owner),
                _ => Err(io::Error::other("Invalid handoff process identity")),
            }
        }
        [] => run_runtime(),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsupported ditchd command",
        )),
    };
    if let Err(error) = result {
        eprintln!("{RUNTIME_IDENTITY} failed: {error}");
        std::process::exit(1);
    }
}

fn run_runtime() -> io::Result<()> {
    let paths = AppPaths::for_current_user();
    run_runtime_with_paths(paths, false)
}

fn run_runtime_with_paths(paths: AppPaths, remote_runtime: bool) -> io::Result<()> {
    validate_codex_home()?;
    ensure_app_dirs(&paths).map_err(io::Error::other)?;
    let _owner = if remote_runtime {
        Some(remote_daemon_lock(&paths)?)
    } else {
        None
    };
    serve(paths, remote_runtime)
}

// The lock is held for the lifetime of a remote daemon, including service starts.
// File descriptors are close-on-exec, so agent children cannot retain ownership.
fn remote_daemon_lock(paths: &AppPaths) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let path = paths.socket_path.with_extension("lock");
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "Remote runtime already starting or running",
        ));
    }
    Ok(file)
}

fn ensure_remote_daemon(paths: &AppPaths) -> io::Result<()> {
    let _upgrade = remote_lifecycle::bootstrap_lock(paths)?;
    // A reachable runtime is never restarted or upgraded by reconnect.
    if UnixStream::connect(&paths.socket_path).is_ok() {
        return Ok(());
    }
    ensure_app_dirs(paths).map_err(io::Error::other)?;
    if remote_lifecycle::start_service_if_configured(paths)? {
        return remote_lifecycle::wait_for_socket(paths);
    }
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.logs_dir.join("runtime.log"))?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["daemon", "--remote"])
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    // All competing starts acquire the same daemon lock before touching sockets.
    // A losing child exits; the winner may be another SSH bridge or user service.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if UnixStream::connect(&paths.socket_path).is_ok() {
            thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        let _ = child.try_wait()?;
        if Instant::now() >= deadline {
            thread::spawn(move || {
                let _ = child.wait();
            });
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Remote runtime did not become ready; inspect ~/.ditch/logs/runtime.log",
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Stdio transport used by OpenSSH. It is intentionally only a byte bridge to
/// the daemon's versioned typed protocol; it does not parse or execute shell
/// commands and exiting it never affects the remote daemon.
fn bridge_stdio(paths: AppPaths) -> io::Result<()> {
    ensure_remote_daemon(&paths)?;
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.len() > 4 * 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bridge request is too large",
            ));
        }
        let mut stream = UnixStream::connect(&paths.socket_path)?;
        stream.write_all(line.as_bytes())?;
        stream.write_all(b"\n")?;
        stream.flush()?;

        let subscription = serde_json::from_str::<Envelope<ClientRequest>>(&line)
            .ok()
            .is_some_and(|envelope| {
                matches!(
                    envelope.body,
                    ClientRequest::SubscribeEvents { .. }
                        | ClientRequest::SubscribeEventsSince { .. }
                        | ClientRequest::SubscribeAttention
                )
            });
        if subscription {
            io::copy(&mut stream, &mut stdout)?;
            stdout.flush()?;
            return Ok(());
        }
        let mut response = String::new();
        BufReader::new(stream).read_line(&mut response)?;
        stdout.write_all(response.as_bytes())?;
        stdout.flush()?;
    }
    Ok(())
}

fn validate_codex_home() -> io::Result<()> {
    let Some(value) = std::env::var_os("CODEX_HOME") else {
        return Ok(());
    };
    let path = PathBuf::from(&value);
    if path.is_absolute() {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "CODEX_HOME must be an absolute path; use $HOME/.codex-name instead of {}",
            path.display()
        ),
    ))
}

struct RuntimeState {
    paths: AppPaths,
    store: DitchStore,
    projects: HashMap<String, Project>,
    project_clones: project_clone::Registry,
    agents: HashMap<AgentId, AgentRecord>,
    releases: HashMap<uuid::Uuid, ditch_core::ProjectRelease>,
    tasks: HashMap<TaskId, Task>,
    app_server_streams: HashMap<AgentId, (String, DateTime<Utc>)>,
    acceptance_controls:HashMap<TaskId,AcceptanceControl>,
    acceptance_waiters:HashMap<AgentId,mpsc::Sender<()>>,
    acceptance_owners:std::collections::HashSet<AgentId>,
    validator_owners:std::collections::HashSet<AgentId>,
    skill_discovery: HashMap<ProjectId, Vec<ditch_core::SkillEntry>>,
    writer_leases: HashMap<AgentId, WorkspaceLease>,
    remote_write_uncertain: HashMap<AgentId,String>,
    orphan_writer_groups: HashMap<AgentId,i32>,
    remote_task_generation: HashMap<String,u64>,
    children: HashMap<AgentId, ActiveAgentChild>,
    remote_launching: HashSet<AgentId>,
    terminals: HashMap<uuid::Uuid, ProjectTerminalRecord>,
    terminal_by_project: HashMap<ditch_core::ProjectId, uuid::Uuid>,
    terminal_opening: HashSet<ProjectId>,
    terminal_closing: HashSet<Uuid>,
    subscribers: Vec<mpsc::SyncSender<String>>,
    event_replay: VecDeque<(u64, String)>,
    event_replay_bytes: usize,
    remote_reconcilers: HashSet<String>,
    remote_event_cursors: HashMap<String, (Uuid, u64)>,
    remote_snapshot_cursors: HashMap<String, (Uuid, u64)>,
    remote_terminal_attachments: HashMap<String, RemoteTerminalAttachment>,
    attention_subscribers: Vec<Sender<String>>,
    next_sequence: u64,
    instance_id: uuid::Uuid,
    attention: Vec<RuntimeAttention>,
    started_at: DateTime<Utc>,
    codex_home: Option<PathBuf>,
    codex_binary: Option<String>,
    installation_identity: Arc<InstallationIdentity>,
    edition: edition::State,
    remote_connections: ssh_remote::RemoteConnectionManager,
    remote_agent_hosts: HashMap<AgentId, String>,
    remote_terminal_hosts: HashMap<uuid::Uuid, String>,
    remote_terminal_by_project: HashMap<ProjectId, Uuid>,
    setup_terminals: HashMap<uuid::Uuid, SetupTerminalRecord>,
    remote_attention_hosts: HashMap<uuid::Uuid, String>,
    remote_event_subscriptions: HashSet<String>,
    remote_epochs: HashMap<String, uuid::Uuid>,
    remote_connection_states: HashMap<String, String>,
    remote_permission_hosts: HashMap<uuid::Uuid, String>,
    pending_permissions: HashMap<uuid::Uuid, ditch_core::PermissionRequest>,
    app_server_turns: HashMap<AgentId, codex_app_server::ActiveTurn>,
    app_server_permission_agents: HashMap<uuid::Uuid, AgentId>,
    remote_runtime: bool,
    remote_maintenance: Option<(Uuid, Instant)>,
    remote_mutations: usize,
    terminal_cleanup_active: bool,
}

#[derive(Default)]
struct RemoteTerminalAttachment {
    pending: usize,
    bytes: usize,
    overflow: bool,
    events: VecDeque<ServerEvent>,
}

impl RuntimeState {
    fn begin_terminal_attachment(&mut self, alias: &str) {
        self.remote_terminal_attachments.entry(alias.to_owned()).or_default().pending += 1;
    }

    fn finish_terminal_attachment(&mut self, alias: &str, terminal: Option<&ProjectTerminal>) {
        if let Some(terminal) = terminal {
            if let Some(previous) = self.remote_terminal_by_project.insert(terminal.project_id, terminal.id) {
                if previous != terminal.id { self.remote_terminal_hosts.remove(&previous); }
            }
            self.remote_terminal_hosts.insert(terminal.id, alias.to_owned());
        }
        let Some(mut pending) = self.remote_terminal_attachments.remove(alias) else { return; };
        pending.pending = pending.pending.saturating_sub(1);
        if let Some(terminal) = terminal {
            if pending.overflow {
                self.broadcast(ServerEvent::ProjectTerminalOutputGap { terminal_id: terminal.id });
            }
            let mut retained = VecDeque::new();
            for event in pending.events.drain(..) {
                let id = match &event {
                    ServerEvent::ProjectTerminalOutput { terminal_id, .. }
                    | ServerEvent::ProjectTerminalExited { terminal_id }
                    | ServerEvent::ProjectTerminalOutputGap { terminal_id }
                    | ServerEvent::ProjectTerminalFailed { terminal_id } => *terminal_id,
                    _ => continue,
                };
                if id == terminal.id { forward_remote_event_locked(self, alias, event); }
                else { retained.push_back(event); }
            }
            pending.events = retained;
        }
        if pending.pending != 0 { self.remote_terminal_attachments.insert(alias.to_owned(), pending); }
    }

    fn buffer_terminal_attachment(&mut self, alias: &str, event: ServerEvent) {
        let Some(pending) = self.remote_terminal_attachments.get_mut(alias) else { return; };
        let size = match &event { ServerEvent::ProjectTerminalOutput { data, .. } => data.len(), _ => 32 };
        if pending.bytes + size > 256 * 1024 || pending.events.len() >= 512 {
            pending.overflow = true;
            if matches!(&event, ServerEvent::ProjectTerminalOutput { .. }) { return; }
            // Lifecycle must survive an early-output flood. Its missing output
            // is represented by the gap event when attachment completes.
            pending.events.retain(|event| !matches!(event, ServerEvent::ProjectTerminalOutput { .. }));
            while pending.events.len() >= 512 { pending.events.pop_front(); }
            pending.bytes = pending.events.len() * 32;
        }
        pending.bytes += size;
        pending.events.push_back(event);
    }
}

struct ProjectTerminalRecord {
    descriptor: ProjectTerminal,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    writer: Arc<project_terminal_io::Writer>,
    output_done: Arc<AtomicBool>,
    child: Box<dyn portable_pty::Child + Send>,
}

struct SetupTerminalRecord {
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Box<dyn portable_pty::Child + Send>,
    output: Arc<Mutex<Vec<u8>>>,
    exited: Arc<AtomicBool>,
}

#[derive(Clone)]
struct AgentRecord {
    run: AgentRun,
    project_root: PathBuf,
    messages: Vec<AgentChatMessage>,
    terminal_failure: Option<String>,
}

/// A child belongs to exactly one prompt run. Its token prevents a late exit
/// watcher from an earlier run from changing the newer run's state.
#[derive(Clone)]
struct ActiveAgentChild {
    run_id: uuid::Uuid,
    process_group_id: i32,
    child: Arc<Mutex<Child>>,
    app_server: bool,
    prompt_started: Option<PromptClock>,
}

#[derive(Clone, Copy)]
struct PromptClock {
    instant: Instant,
    utc: DateTime<Utc>,
}

impl PromptClock {
    fn now() -> Self {
        Self { instant: Instant::now(), utc: Utc::now() }
    }

    fn timing(
        self,
        finished: Self,
        turn_id: Uuid,
        footer_message_id: Uuid,
        outcome: AgentTurnOutcome,
    ) -> AgentTurnTiming {
        AgentTurnTiming {
            turn_id,
            footer_message_id,
            started_at: self.utc,
            finished_at: finished.utc,
            elapsed_ms: u64::try_from(
                finished.instant.saturating_duration_since(self.instant).as_millis(),
            ).unwrap_or(u64::MAX),
            outcome,
        }
    }
}

impl RuntimeState {
    fn new(paths: AppPaths, remote_runtime: bool) -> Result<Self, io::Error> {
        let mut store = DitchStore::open(&paths).map_err(io::Error::other)?;
        edition::initialize_store(&mut store)?;
        store.recover_tool_operations().map_err(io::Error::other)?;
        store.reconcile_active_agents().map_err(io::Error::other)?;
        store.reconcile_tasks().map_err(io::Error::other)?;
        let mut durable = store.load().map_err(io::Error::other)?;
        for task in &mut durable.tasks {
            if durable.projects.iter().any(|p| p.id == task.project_id && !p.is_remote())
                && task.planning.job.as_ref().is_some_and(|j| j.status == "running") {
                let job = task.planning.job.as_mut().unwrap();
                job.status = "interrupted".into();
                job.finished_at = Some(Utc::now());
                job.error = Some("Planning was interrupted by a runtime restart. Try again.".into());
                task.touch();
                let audit = task.audit(TaskActor::Daemon, "plan_interrupted", None, None);
                store.save_task_changes(&[(task.clone(), audit)], None, None).map_err(io::Error::other)?;
            }
        }
        let mut writer_leases=HashMap::new();
        let mut orphan_writer_groups=HashMap::new();
        let mut remote_write_uncertain=HashMap::new();
        for (id,lease,pid) in store.writer_reservations().map_err(io::Error::other)? {
            if lease.target != "local" {
                if let Some(alias)=durable.projects.iter().find_map(|p| match &p.execution_target { ProjectExecutionTarget::Remote {remote_machine_id,ssh_host_alias} if remote_machine_id.to_string()==lease.target => Some(ssh_host_alias.clone()), _=>None }) {
                    remote_write_uncertain.insert(id,alias); writer_leases.insert(id,lease);
                } else { store.release_writer(id).map_err(io::Error::other)?; }
            } else if let Some(pid)=pid.filter(|pid|process_group_exists(*pid)) {
                orphan_writer_groups.insert(id,pid);writer_leases.insert(id,lease);
            } else { store.release_writer(id).map_err(io::Error::other)?; }
        }

        let projects = durable
            .projects
            .into_iter()
            .map(|project| (project.root_key(), project))
            .collect::<HashMap<_, _>>();
        let agents = durable
            .agents
            .into_iter()
            .filter_map(|agent| {
                let project = projects
                    .values()
                    .find(|project| project.id == agent.run.project_id)?;
                let mut run = agent.run;
                // Child processes are not durable. Never expose a persisted
                // stop affordance after a runtime restart.
                run.can_stop = false;
                if matches!(project.execution_target, ProjectExecutionTarget::Local) {
                    // Older builds cached the first prompt as the automatic title.
                    run.codex_title = run.native_session_id.as_deref().and_then(|id| {
                        codex_title_from_state_at(id, run.origin_codex_home.as_deref())
                    });
                }
                // Retain history even if a task workspace is gone. Never resume
                // such a thread against the registered checkout.
                let project_root = match run.task_id {
                    None => project.root.clone(),
                    Some(id) => match edition::task_workspace(&store, id, project) {
                        Ok(p) => p.root,
                        Err(_) => PathBuf::new(),
                    },
                };
                Some((
                    run.id,
                    AgentRecord {
                        run,
                        project_root,
                        messages: agent.messages,
                        terminal_failure: agent.terminal_failure,
                    },
                ))
            })
            .collect();
        let codex_home = std::env::var_os("CODEX_HOME").map(PathBuf::from);
        let selected_codex = store
            .setting(CODEX_BINARY_SETTING)
            .map_err(io::Error::other)?;
        let codex_binary = resolve_codex_binary(selected_codex.as_deref());
        if selected_codex.as_deref() != codex_binary.as_deref()
            && let Some(binary) = codex_binary.as_deref()
        {
            store
                .set_setting(CODEX_BINARY_SETTING, binary)
                .map_err(io::Error::other)?;
        }
        let legacy_identity_path = paths.data_dir.join("identity/installation-v1.json");
        #[cfg(target_os = "macos")]
        let installation_identity = if paths == AppPaths::for_current_user() {
            MacOsIdentityStore::new(&legacy_identity_path).load_or_create()
        } else {
            FileIdentityStore::new(&legacy_identity_path).load_or_create()
        };
        #[cfg(not(target_os = "macos"))]
        let installation_identity = FileIdentityStore::new(&legacy_identity_path).load_or_create();
        let installation_identity = Arc::new(installation_identity.map_err(io::Error::other)?);
        let validator_owners=store.validator_owners().map_err(io::Error::other)?;
        let remote_maintenance = if remote_runtime { remote_lifecycle::initial_maintenance(&paths) } else { None };
        Ok(Self {
            paths,
            store,
            projects,
            project_clones: project_clone::Registry::default(),
            agents,
            app_server_streams: HashMap::new(),
            validator_owners,
            acceptance_controls:HashMap::new(), acceptance_waiters:HashMap::new(), acceptance_owners:std::collections::HashSet::new(),
            skill_discovery: HashMap::new(),
            releases: durable.releases.into_iter().map(|r|(r.id,r)).collect(),
            tasks: durable.tasks.into_iter().map(|t|(t.id,t)).collect(),
            writer_leases,
            remote_write_uncertain,
            orphan_writer_groups,
            remote_task_generation: HashMap::new(),
            children: HashMap::new(),
            remote_launching: HashSet::new(),
            terminals: HashMap::new(),
            terminal_by_project: HashMap::new(),
            terminal_opening: HashSet::new(),
            terminal_closing: HashSet::new(),
            subscribers: Vec::new(),
            event_replay: VecDeque::new(),
            event_replay_bytes: 0,
            remote_reconcilers: HashSet::new(),
            remote_event_cursors: HashMap::new(),
            remote_snapshot_cursors: HashMap::new(),
            remote_terminal_attachments: HashMap::new(),
            attention_subscribers: Vec::new(),
            next_sequence: 1,
            instance_id: uuid::Uuid::new_v4(),
            attention: durable.attention,
            started_at: Utc::now(),
            codex_home,
            codex_binary,
            installation_identity,
            edition: edition::State::new(),
            remote_connections: ssh_remote::RemoteConnectionManager::default(),
            remote_agent_hosts: HashMap::new(),
            remote_terminal_hosts: HashMap::new(),
            remote_terminal_by_project: HashMap::new(),
            setup_terminals: HashMap::new(),
            remote_attention_hosts: HashMap::new(),
            remote_event_subscriptions: HashSet::new(),
            remote_epochs: HashMap::new(),
            remote_connection_states: HashMap::new(),
            remote_permission_hosts: HashMap::new(),
            pending_permissions: HashMap::new(),
            app_server_turns: HashMap::new(),
            app_server_permission_agents: HashMap::new(),
            remote_runtime,
            remote_maintenance,
            remote_mutations: 0,
            terminal_cleanup_active: false,
        })
    }

    fn runtime_status(&self) -> RuntimeStatus {
        let mut capabilities = vec![
            "model_defaults_v1".to_owned(),
            ditch_core::tool_integrations::CAPABILITY.to_owned(),
            ollama::CAPABILITY.to_owned(),
            "ollama_inference_v1".to_owned(),
            format!("edition_{RUNTIME_EDITION}"),
            "project_clone_v1".to_owned(),
            "project_rename_v1".to_owned(),
            "tasks_v1".to_owned(),
            "task_planning_v1".to_owned(),
            "github_task_metadata_v1".to_owned(),
            "board_queue_v1".to_owned(),
            "task_releases_v1".to_owned(),
            "board_agent_resume_v1".to_owned(),
            "board_execution_v1".to_owned(),
            "acceptance_v1".to_owned(),
            "identified_tasks_v1".to_owned(),
            "board_workflow_v1".to_owned(),
            "board_handoff_v2".to_owned(),
            "coordinator_concurrency_v1".to_owned(),
            "bounded_context_v1".to_owned(),
            "persistent_sessions_v1".to_owned(),
            "app_server_sessions_v2".to_owned(),
            "attention_stream_v1".to_owned(),
            "transcript_pagination_v1".to_owned(),
            "project_files_v1".to_owned(),
            "project_terminal_io_v1".to_owned(),
            "persistent_attention_read_v1".to_owned(),
            "always_on_web_access_v1".to_owned(),
            "ssh_remote_runtime_v1".to_owned(),
            "skills_v1".to_owned(),
            "app_server_only_v1".to_owned(),
            "remote_directory_picker_v1".to_owned(),
            format!(
                "remote_runtime_protocol_v{}",
                ditch_protocol::REMOTE_RUNTIME_PROTOCOL_VERSION
            ),
        ];
        if self.remote_runtime {
            capabilities.push("remote_maintenance_v1".to_owned());
            capabilities.push("remote_terminal_maintenance_v1".to_owned());
        }
        edition::extend_runtime_capabilities(&self.edition, &mut capabilities);
        if tool_integrations::native::available() {
            capabilities.push(ditch_core::tool_integrations::DESKTOP_CAPABILITY.to_owned());
            capabilities.push(ditch_core::tool_integrations::VISUALIZER_CAPABILITY.to_owned());
            capabilities.push(ditch_core::tool_integrations::VERIFICATION_CAPABILITY.to_owned());
        }
        RuntimeStatus {
            identity: RUNTIME_IDENTITY.to_owned(),
            edition: RUNTIME_EDITION.to_owned(),
            deployment_environment: option_env!("DITCH_DEPLOYMENT_ENVIRONMENT")
                .unwrap_or("production")
                .to_owned(),
            build_identifier: option_env!("DITCH_BUILD_IDENTIFIER")
                .unwrap_or(env!("CARGO_PKG_VERSION"))
                .to_owned(),
            build_number: option_env!("DITCH_BUILD_NUMBER").unwrap_or("0").to_owned(),
            release_sequence: option_env!("DITCH_RELEASE_SEQUENCE")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
            community_revision: option_env!("DITCH_COMMUNITY_REVISION").map(str::to_owned),
            pid: std::process::id(),
            socket_path: self.paths.socket_path.to_string_lossy().into_owned(),
            active_session_count: self
                .agents
                .values()
                .filter(|record| {
                    matches!(
                        record.run.state,
                        AgentState::Starting
                            | AgentState::Working
                            | AgentState::Stopping
                            | AgentState::AwaitingApproval
                            | AgentState::Blocked
                    )
                })
                .count().max(self.writer_leases.len()),
            attention_count: self.attention.len(),
            unread_attention_count: self
                .attention
                .iter()
                .filter(|attention| attention.read_at.is_none())
                .count(),
            instance_id: self.instance_id,
            codex_home: self
                .codex_home
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            codex_binary: self.codex_binary.clone(),
            started_at: Some(self.started_at),
            build_version: env!("CARGO_PKG_VERSION").to_owned(),
            capabilities,
            protocol_version: ditch_protocol::PROTOCOL_VERSION,
            platform: std::env::consts::OS.to_owned(),
            architecture: std::env::consts::ARCH.to_owned(),
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            event_epoch: self.instance_id,
            event_sequence: self.next_sequence.saturating_sub(1),
            remote_hosts: self
                .remote_connection_states
                .iter()
                .map(|(alias, status)| RemoteHostPresence {
                    ssh_host_alias: alias.clone(),
                    state: status.clone(),
                    updated_at: Utc::now(),
                    detail: None,
                })
                .collect(),
            projects: self.projects.values().cloned().collect(),
            releases: self.releases.values().filter(|r| self.projects.values().any(|p| p.id == r.project_id)).cloned().collect(),
            tasks: self.tasks.values().cloned().collect(),
            agents: self
                .agents
                .values()
                .map(|record| record.run.clone())
                .collect(),
            attention: self.attention.clone(),
            messages: Vec::new(),
            permissions: self.pending_permissions.values().cloned().collect(),
        }
    }

    fn broadcast(&mut self, event: ServerEvent) {
        if let ServerEvent::AgentChanged(run) = &event {
            if !run.can_stop && !self.children.contains_key(&run.id) && !matches!(run.state,AgentState::Starting | AgentState::Working | AgentState::Stopping | AgentState::AwaitingApproval) { self.release_writer(run.id); }
            self.sync_agent_task(run.id);
        }
        let is_attention_event = matches!(
            event,
            ServerEvent::AttentionRaised(_)
                | ServerEvent::AttentionDismissed { .. }
                | ServerEvent::AttentionRead { .. }
        );
        let envelope = Envelope::new(SequencedEvent {
            subscription_reset: false,
            epoch: self.instance_id,
            sequence: self.next_sequence,
            event,
        });
        self.next_sequence += 1;
        let Ok(line) = serde_json::to_string(&envelope) else {
            return;
        };
        self.event_replay_bytes += line.len();
        self.event_replay
            .push_back((self.next_sequence - 1, line.clone()));
        while self.event_replay.len() > 2048 || self.event_replay_bytes > 8 * 1024 * 1024 {
            if let Some((_, old)) = self.event_replay.pop_front() {
                self.event_replay_bytes -= old.len();
            }
        }
        let mut live = Vec::new();
        for tx in self.subscribers.drain(..) {
            match tx.try_send(line.clone()) {
                Ok(()) => live.push(tx),
                Err(mpsc::TrySendError::Full(_)) => eprintln!("runtime_subscriber_disconnected reason=overflow sequence={}", self.next_sequence - 1),
                Err(mpsc::TrySendError::Disconnected(_)) => {},
            }
        }
        self.subscribers = live;

        if is_attention_event {
            let mut live = Vec::new();
            for tx in self.attention_subscribers.drain(..) {
                if tx.send(line.clone()).is_ok() {
                    live.push(tx);
                }
            }
            self.attention_subscribers = live;
        }
        edition::after_broadcast(self, &envelope.body.event);
    }

    fn persist_agent(&mut self, agent_id: AgentId) {
        let Some(record) = self.agents.get(&agent_id) else {
            return;
        };
        let run = record.run.clone();
        let failure = record.terminal_failure.clone();
        let home = self
            .codex_home
            .as_ref()
            .map(|value| value.to_string_lossy().into_owned());
        if let Err(error) = self
            .store
            .upsert_agent(&run, failure.as_deref(), home.as_deref())
        {
            eprintln!("{RUNTIME_IDENTITY} failed to persist agent {agent_id:?}: {error}");
        }
    }

    fn persist_message(&mut self, message: &AgentChatMessage) {
        if let Err(error) = self.store.append_message(message) {
            eprintln!("{RUNTIME_IDENTITY} failed to persist message: {error}");
        }
    }
}

#[derive(serde::Serialize)]
struct SequencedEvent {
    // True only for a subscription baseline when replay could not be used.
    // Broadcast snapshots remain ordinary contiguous events.
    subscription_reset: bool,
    epoch: Uuid,
    sequence: u64,
    event: ServerEvent,
}

fn serve(paths: AppPaths, remote_runtime: bool) -> io::Result<()> {
    remove_stale_socket(&paths.socket_path)?;
    let listener = UnixListener::bind(&paths.socket_path)?;
    fs::set_permissions(&paths.socket_path, fs::Permissions::from_mode(0o600))?;
    let state = Arc::new(Mutex::new(RuntimeState::new(paths, remote_runtime)?));
    write_runtime_metadata(&state)?;
    edition::start(Arc::clone(&state));
    start_remote_reconciler(Arc::clone(&state));
    start_session_name_watcher(&state);
    start_board_queue(&state);

    for stream in listener.incoming() {
        let stream = stream?;
        let state = Arc::clone(&state);
        thread::spawn(move || {
            if let Err(error) = handle_client(stream, state) {
                eprintln!("{RUNTIME_IDENTITY} client error: {error}");
            }
        });
    }

    Ok(())
}

/// Reconciles sanitized projections from remote authorities. A failed poll is
/// deliberately a no-op: losing SSH never changes an agent to stopped and no
/// command is queued for replay. Every successful poll replaces the cache for
/// that host, so remote truth wins after reconnect or a daemon epoch change.
fn start_remote_reconciler(state: Arc<Mutex<RuntimeState>>) {
    thread::spawn(move || {
        loop {
            let hosts = {
                let mut guard = state.lock().unwrap();
                let hosts = guard
                    .projects
                    .values()
                    .filter_map(ssh_remote::remote_alias)
                    .map(str::to_owned)
                    .collect::<HashSet<_>>();
                hosts
                    .into_iter()
                    .filter(|alias| guard.remote_reconcilers.insert(alias.clone()))
                    .collect::<Vec<_>>()
            };
            for alias in hosts {
                let state = state.clone();
                thread::spawn(move || {
                    let mut failures = 0u32;
                    loop {
                        let (projects, connections) = {
                            let guard = state.lock().unwrap();
                            (
                                guard
                                    .projects
                                    .values()
                                    .filter(|project| {
                                        ssh_remote::remote_alias(project) == Some(alias.as_str())
                                    })
                                    .cloned()
                                    .collect::<Vec<_>>(),
                                guard.remote_connections.clone(),
                            )
                        };
                        if projects.is_empty() {
                            state.lock().unwrap().remote_reconcilers.remove(&alias);
                            connections.disconnect(&alias);
                            break;
                        }
                        let task_generation = *state.lock().unwrap().remote_task_generation.get(&alias).unwrap_or(&0);
                        // Recover an explicitly requested update after the Mac
                        // runtime restarts. This never creates a new request.
                        let _ = connections.runtime_update_status(&alias);
                        let result = (|| {
                            let ServerResponse::RuntimeStatus(status) = connections
                                .request(&alias, ClientRequest::RuntimeStatus)
                                .ok()?
                            else {
                                return None;
                            };
                            let ServerResponse::Snapshot(snapshot) =
                                connections.request(&alias, ClientRequest::Snapshot).ok()?
                            else {
                                return None;
                            };
                            if status.instance_id != snapshot.event_epoch {
                                return None;
                            }
                            Some((status, snapshot))
                        })();
                        if let Some((status, snapshot)) = result {
                            failures = 0;
                            let restarted = state
                                .lock()
                                .unwrap()
                                .remote_epochs
                                .get(&alias)
                                .is_some_and(|epoch| *epoch != status.instance_id);
                            if restarted {
                                connections.disconnect(&alias);
                                state.lock().unwrap().remote_event_cursors.remove(&alias);
                                {
                                    let mut locked = state.lock().unwrap();
                                    locked.remote_terminal_hosts.retain(|_, host| host != &alias);
                                    let live = locked.remote_terminal_hosts.keys().copied().collect::<HashSet<_>>();
                                    locked.remote_terminal_by_project.retain(|_, id| live.contains(id));
                                    locked.remote_terminal_attachments.remove(&alias);
                                }
                                state.lock().unwrap().broadcast(ServerEvent::RemoteRuntimeRestarted { alias: alias.clone() });
                            }
                            reconcile_remote_snapshot(
                                &state,
                                &alias,
                                &projects,
                                status.instance_id,
                                snapshot,
                                task_generation,
                            );
                            update_remote_presence(&state, &alias, "online", None);
                            ensure_remote_event_subscription(&state, &alias);
                        } else {
                            failures = failures.saturating_add(1);
                            update_remote_presence(
                                &state,
                                &alias,
                                "offline",
                                Some(
                                    "SSH connection unavailable; remote work may still be running",
                                ),
                            );
                        }
                        let delay = if failures == 0 {
                            3
                        } else {
                            (1u64 << failures.min(5)).min(30)
                        };
                        let jitter = (Uuid::new_v4().as_u128() % 250) as u64;
                        thread::sleep(Duration::from_millis(delay * 1000 + jitter));
                    }
                });
            }
            thread::sleep(Duration::from_secs(3));
        }
    });
}

fn apply_remote_stream_event(
    state: &Arc<Mutex<RuntimeState>>, alias: &str, epoch: Uuid, sequence: u64,
    event: ServerEvent, output_gap: bool,
) {
    let mut guard = state.lock().unwrap();
    // A poll may have installed a newer baseline while this stream was
    // replaying. Never roll its state back or accept an old daemon epoch.
    if guard
        .remote_epochs
        .get(alias)
        .is_some_and(|known| *known != epoch)
    {
        return;
    }
    if !output_gap && guard
        .remote_event_cursors
        .get(alias)
        .is_some_and(|(known, seq)| *known == epoch && *seq >= sequence)
    {
        return;
    }
    let terminal_event = matches!(&event, ServerEvent::ProjectTerminalOutput { .. }
        | ServerEvent::ProjectTerminalExited { .. } | ServerEvent::ProjectTerminalOutputGap { .. }
        | ServerEvent::ProjectTerminalFailed { .. });
    if !terminal_event && !matches!(&event, ServerEvent::SnapshotReplaced(_))
        && guard.remote_snapshot_cursors.get(alias).is_some_and(|(known, seq)| *known == epoch && *seq >= sequence) {
        guard.remote_event_cursors.insert(alias.to_owned(), (epoch, sequence));
        return;
    }
    if let ServerEvent::SnapshotReplaced(snapshot) = event {
        // Only failed replay loses output; ordinary remote snapshots do not.
        let ids = guard.remote_terminal_hosts.iter().filter_map(|(id, host)| (host == alias).then_some(*id)).collect::<Vec<_>>();
        if output_gap {
            for terminal_id in ids { guard.broadcast(ServerEvent::ProjectTerminalOutputGap { terminal_id }); }
        }

        let projects = guard
            .projects
            .values()
            .filter(|project| {
                ssh_remote::remote_alias(project) == Some(alias)
            })
            .cloned()
            .collect::<Vec<_>>();
        let task_generation = *guard.remote_task_generation.get(alias).unwrap_or(&0);
        reconcile_remote_snapshot_locked(
            &mut guard,
            alias,
            &projects,
            epoch,
            snapshot,
            task_generation,
        );
    } else {
        forward_remote_event_locked(&mut guard, alias, event);
    }
    guard
        .remote_event_cursors
        .insert(alias.to_owned(), (epoch, sequence));
}

fn ensure_remote_event_subscription(state: &Arc<Mutex<RuntimeState>>, alias: &str) {
    let connections = {
        let mut state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        if !state.remote_event_subscriptions.insert(alias.to_owned()) {
            return;
        }
        state.remote_connections.clone()
    };
    let state_for_events = Arc::clone(state);
    let alias_for_thread = alias.to_owned();
    thread::spawn(move || {
        let alias_for_event = alias_for_thread.clone();
        let result = connections.stream_events(&alias_for_thread, |epoch, sequence, event, output_gap| {
            apply_remote_stream_event(&state_for_events, &alias_for_event, epoch, sequence, event, output_gap);
        });
        let mut state = state_for_events
            .lock()
            .expect("runtime state lock should not be poisoned");
        state.remote_event_subscriptions.remove(&alias_for_thread);
        if let Err(error) = result {
            ssh_remote::observe(
                "remote_daemon_disconnected",
                &alias_for_thread,
                Some(match error {
                    ditch_ssh::SshError::Timeout => "event_stream_timeout",
                    _ => "event_stream_ended",
                }),
            );
        }
    });
}

#[cfg(test)]
fn forward_remote_event(state: &Arc<Mutex<RuntimeState>>, alias: &str, event: ServerEvent) {
    forward_remote_event_locked(&mut state.lock().unwrap(), alias, event);
}

fn forward_remote_event_locked(state: &mut RuntimeState, alias: &str, event: ServerEvent) {
    match event {
        ServerEvent::ProjectChanged(project) => {
            // Unregistered projects and events for other hosts are ignored.
            if state.projects.values().any(|p| p.id == project.id && ssh_remote::remote_alias(p) == Some(alias)) {
                if let Err(error) = cache_remote_project_name(state, alias, &project) {
                    ssh_remote::observe("remote_project_name_sync_failed", alias, Some(&error.message));
                }
            }
        }
        ServerEvent::BoardExecutionChanged(execution) => {
            if state.projects.values().any(|p| p.id == execution.project_id && ssh_remote::remote_alias(p) == Some(alias)) {
                state.broadcast(ServerEvent::BoardExecutionChanged(execution));
            }
        }
        event @ ServerEvent::AgentStreamingText { agent_id, .. } => {
            if state.remote_agent_hosts.get(&agent_id).is_some_and(|host| host == alias) {
                state.broadcast(event);
            }
        }
        ServerEvent::SkillsChanged {project_id} => {
            if project_id.is_some_and(|id|state.projects.values().any(|p|p.id==id&&ssh_remote::remote_alias(p)==Some(alias))) {state.broadcast(ServerEvent::SkillsChanged{project_id});}
        }
        ServerEvent::ReleaseCreated(release) => {
            *state.remote_task_generation.entry(alias.into()).or_default() += 1;
            if state.projects.values().any(|p| p.id == release.project_id && ssh_remote::remote_alias(p) == Some(alias)) {
                state.releases.insert(release.id, release.clone());
                state.broadcast(ServerEvent::ReleaseCreated(release));
            }
        }
        ServerEvent::TaskChanged(task) => {
            *state.remote_task_generation.entry(alias.into()).or_default() += 1;
            if state.projects.values().any(|p|p.id == task.project_id && ssh_remote::remote_alias(p) == Some(alias))
                && state.tasks.get(&task.id).is_none_or(|old|!old.remote_pending && old.revision <= task.revision) {
                    state.update_remote_task(task.clone()); state.broadcast(ServerEvent::TaskChanged(task));
            }
        }
        ServerEvent::TaskDeleted {task_id,project_id} => {
            *state.remote_task_generation.entry(alias.into()).or_default() += 1;
            if state.projects.values().any(|p|p.id == project_id && ssh_remote::remote_alias(p) == Some(alias))
                && state.tasks.get(&task_id).is_none_or(|task| !task.remote_pending) {
                state.tasks.remove(&task_id); state.broadcast(ServerEvent::TaskDeleted {task_id,project_id});
            }
        }

        ServerEvent::AgentChanged(run) => {
            let project = state.projects.values().find(|project| {
                project.id == run.project_id
                    && ssh_remote::remote_alias(project).is_some_and(|host| host == alias)
            }).cloned();
            let Some(project) = project else { return; };
            if state
                    .agents
                    .get(&run.id)
                    .is_some_and(|existing| existing.run.project_id != run.project_id)
            {
                return;
            }
            state.remote_agent_hosts.insert(run.id, alias.to_owned());
            if let Some(record) = state.agents.get_mut(&run.id) {
                record.run = run.clone();
            } else {
                // Queue-created agents have no local launch response to insert them.
                // Register on the first event so navigation/chat works immediately.
                state.agents.insert(run.id, AgentRecord {
                    run: run.clone(), project_root: project.root,
                    messages: vec![], terminal_failure: None,
                });
            }
            state.broadcast(ServerEvent::AgentChanged(run));
        }
        ServerEvent::AgentMessageAppended(message) => {
            if !state
                .remote_agent_hosts
                .get(&message.agent_id)
                .is_some_and(|host| host == alias)
            {
                return;
            }
            if let Some(record) = state.agents.get_mut(&message.agent_id)
                && !record.messages.iter().any(|existing| existing == &message)
            {
                record.messages.push(message.clone());
            }
            state.broadcast(ServerEvent::AgentMessageAppended(message));
        }
        ServerEvent::PermissionResolved { request_id } => {
            if state
                .remote_permission_hosts
                .get(&request_id)
                .is_some_and(|host| host == alias)
            {
                state.remote_permission_hosts.remove(&request_id);
                state.pending_permissions.remove(&request_id);
                state.broadcast(ServerEvent::PermissionResolved { request_id });
            }
        }
        ServerEvent::PermissionRequested(request) => {
            let owned = state.projects.values().any(|project| {
                project.id == request.project_id
                    && ssh_remote::remote_alias(project).is_some_and(|host| host == alias)
            });
            if !owned {
                return;
            }
            if let Some(agent_id) = request.agent_id {
                state.remote_agent_hosts.insert(agent_id, alias.to_owned());
            }
            state
                .remote_permission_hosts
                .insert(request.id, alias.to_owned());
            state
                .pending_permissions
                .insert(request.id, request.clone());
            state.broadcast(ServerEvent::PermissionRequested(request));
        }
        event @ (ServerEvent::ProjectTerminalOutput { .. }
            | ServerEvent::ProjectTerminalExited { .. }
            | ServerEvent::ProjectTerminalOutputGap { .. } | ServerEvent::ProjectTerminalFailed { .. }) => {
            let id = match &event {
                ServerEvent::ProjectTerminalOutput { terminal_id, .. }
                | ServerEvent::ProjectTerminalExited { terminal_id }
                | ServerEvent::ProjectTerminalOutputGap { terminal_id }
                    | ServerEvent::ProjectTerminalFailed { terminal_id } => *terminal_id,
                _ => unreachable!(),
            };
            if state.remote_terminal_hosts.get(&id).is_some_and(|host| host == alias) {
                if matches!(&event, ServerEvent::ProjectTerminalExited { .. }) {
                    state.remote_terminal_hosts.remove(&id);
                    state.remote_terminal_by_project.retain(|_, terminal| *terminal != id);
                }
                state.broadcast(event);
            } else {
                state.buffer_terminal_attachment(alias, event);
            }
        }
        // Snapshots and attention are reconciled authoritatively by the
        // bounded poller. Agent, permission, and terminal events need low
        // latency and are forwarded directly.
        _ => {}
    }
}

fn update_remote_presence(
    state: &Arc<Mutex<RuntimeState>>,
    alias: &str,
    status: &str,
    detail: Option<&str>,
) {
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    if state
        .remote_connection_states
        .get(alias)
        .is_some_and(|value| value == status)
    {
        return;
    }
    state
        .remote_connection_states
        .insert(alias.to_owned(), status.to_owned());
    state.broadcast(ServerEvent::RemoteHostStatusChanged(RemoteHostPresence {
        ssh_host_alias: alias.to_owned(),
        state: status.to_owned(),
        updated_at: Utc::now(),
        detail: detail.map(str::to_owned),
    }));
}

fn reconcile_remote_snapshot(
    state: &Arc<Mutex<RuntimeState>>,
    alias: &str,
    projects: &[Project],
    epoch: uuid::Uuid,
    snapshot: Snapshot,
    task_generation: u64,
) {
    reconcile_remote_snapshot_locked(&mut state.lock().unwrap(), alias, projects, epoch, snapshot, task_generation);
}

fn reconcile_remote_snapshot_locked(
    state: &mut RuntimeState,
    alias: &str,
    projects: &[Project],
    epoch: Uuid,
    snapshot: Snapshot,
    task_generation: u64,
) {
    let project_ids = projects
        .iter()
        .map(|project| project.id)
        .collect::<HashSet<_>>();
    let projects_by_id = projects
        .iter()
        .map(|project| (project.id, project))
        .collect::<HashMap<_, _>>();
    if state
        .remote_snapshot_cursors
        .get(alias)
        .is_some_and(|(seen_epoch, seq)| *seen_epoch == epoch && *seq > snapshot.event_sequence)
        || state.remote_event_cursors.get(alias)
            .is_some_and(|(seen_epoch, seq)| *seen_epoch == epoch && *seq > snapshot.event_sequence)
    {
        return;
    }
    state
        .remote_snapshot_cursors
        .insert(alias.to_owned(), (epoch, snapshot.event_sequence));
    for project in &snapshot.projects {
        if project_ids.contains(&project.id) {
            if let Err(error) = cache_remote_project_name(state, alias, project) {
                ssh_remote::observe("remote_project_name_sync_failed", alias, Some(&error.message));
            }
        }
    }
    let previous_epoch = state.remote_epochs.insert(alias.to_owned(), epoch);
    if previous_epoch != Some(epoch) {
        ssh_remote::observe(
            "remote_daemon_reconciled",
            alias,
            previous_epoch.map(|_| "daemon_restarted"),
        );
    }

    if *state.remote_task_generation.get(alias).unwrap_or(&0) == task_generation {
        state.releases.retain(|_,r| !project_ids.contains(&r.project_id));
        for release in snapshot.releases.into_iter().filter(|r| project_ids.contains(&r.project_id)) { state.releases.insert(release.id, release); }
        let remote_ids:HashSet<_>=snapshot.tasks.iter().map(|t|t.id).collect();
        state.tasks.retain(|id,t|t.remote_pending || !project_ids.contains(&t.project_id) || remote_ids.contains(id));
        for task in snapshot.tasks.into_iter().filter(|t|project_ids.contains(&t.project_id)) { state.update_remote_task(task); }
    }
    let uncertain:Vec<_>=state.remote_write_uncertain.iter().filter_map(|(id,host)|(host == alias).then_some(*id)).collect();
    for id in uncertain { state.remote_write_uncertain.remove(&id); state.release_writer(id); }
    for run in &snapshot.agents { if !run.can_stop { state.release_writer(run.id); } }
    let authoritative_ids = snapshot
        .agents
        .iter()
        .filter(|run| project_ids.contains(&run.project_id))
        .map(|run| run.id)
        .collect::<HashSet<_>>();
    let stale = state
        .remote_agent_hosts
        .iter()
        .filter(|(_, host)| host.as_str() == alias)
        .filter_map(|(id, _)| (!authoritative_ids.contains(id)).then_some(*id))
        .collect::<Vec<_>>();
    for id in stale {
        state.remote_agent_hosts.remove(&id);
        state.agents.remove(&id);
    }
    for run in snapshot
        .agents
        .into_iter()
        .filter(|run| project_ids.contains(&run.project_id))
    {
        let Some(project) = projects_by_id.get(&run.project_id) else {
            continue;
        };
        if state
            .agents
            .get(&run.id)
            .is_some_and(|existing| existing.run.project_id != run.project_id)
        {
            continue;
        }
        state.remote_agent_hosts.insert(run.id, alias.to_owned());
        let messages = state
            .agents
            .remove(&run.id)
            .map(|record| record.messages)
            .unwrap_or_default();
        state.agents.insert(
            run.id,
            AgentRecord {
                run,
                project_root: project.root.clone(),
                messages,
                terminal_failure: None,
            },
        );
    }

    let authoritative_permission_ids = snapshot
        .permissions
        .iter()
        .filter(|request| project_ids.contains(&request.project_id))
        .map(|request| request.id)
        .collect::<HashSet<_>>();
    let stale_permissions = state
        .remote_permission_hosts
        .iter()
        .filter(|(_, host)| host.as_str() == alias)
        .filter_map(|(id, _)| (!authoritative_permission_ids.contains(id)).then_some(*id))
        .collect::<Vec<_>>();
    for id in stale_permissions {
        state.remote_permission_hosts.remove(&id);
        state.pending_permissions.remove(&id);
    }
    for request in snapshot
        .permissions
        .into_iter()
        .filter(|request| project_ids.contains(&request.project_id))
    {
        if state
            .pending_permissions
            .get(&request.id)
            .is_some_and(|existing| existing.project_id != request.project_id)
        {
            continue;
        }
        state
            .remote_permission_hosts
            .insert(request.id, alias.to_owned());
        state.pending_permissions.insert(request.id, request);
    }

    let replaced_attention_ids = state
        .remote_attention_hosts
        .iter()
        .filter_map(|(id, host)| (host == alias).then_some(*id))
        .collect::<HashSet<_>>();
    state
        .attention
        .retain(|attention| !replaced_attention_ids.contains(&attention.id));
    state.remote_attention_hosts.retain(|_, host| host != alias);
    for attention in snapshot.attention.into_iter().filter(|item| {
        item.project_id.is_some_and(|id| project_ids.contains(&id))
            || item
                .agent_id
                .is_some_and(|id| authoritative_ids.contains(&id))
    }) {
        state
            .remote_attention_hosts
            .insert(attention.id, alias.to_owned());
        state.attention.push(attention);
    }
    let snapshot = state.snapshot();
    state.broadcast(ServerEvent::SnapshotReplaced(snapshot));
    let attention = state.attention.clone();
    state.broadcast(ServerEvent::AttentionSnapshotReplaced(attention));
}

fn write_runtime_metadata(state: &Arc<Mutex<RuntimeState>>) -> io::Result<()> {
    let state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    let run_dir = state
        .paths
        .socket_path
        .parent()
        .unwrap_or(&state.paths.data_dir);
    let path = run_dir.join("daemon.json");
    let temporary = run_dir.join(format!(".daemon-{}.tmp", uuid::Uuid::new_v4()));
    let bytes = serde_json::to_vec(&serde_json::json!({
        "pid": std::process::id(),
        "epoch": state.instance_id,
        "started_at": state.started_at,
        "version": env!("CARGO_PKG_VERSION"),
    }))?;
    fs::write(&temporary, bytes)?;
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
    fs::rename(temporary, path)
}

fn remove_stale_socket(path: &Path) -> io::Result<()> {
    if path.exists() {
        match UnixStream::connect(path) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "Ditch Runtime is already running",
                ));
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                ) =>
            {
                fs::remove_file(path)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn handle_client(mut stream: UnixStream, state: Arc<Mutex<RuntimeState>>) -> io::Result<()> {
    let request = {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        (&mut reader).take(8 * 1024 * 1024 + 1).read_line(&mut line)?;
        if line.len()>8*1024*1024 {return Err(io::Error::new(io::ErrorKind::InvalidData,"Runtime request exceeds 8 MiB"));}
        serde_json::from_str::<Envelope<ClientRequest>>(&line)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
    };

    let request_id = request.id;
    let request = request.body;
    if matches!(request, ClientRequest::GitHub(_)) && !github::native_peer(&stream) {
        let response = Envelope::new(protocol_error("client_not_authorized", "GitHub integration requires the Ditch native client"));
        serde_json::to_writer(&mut stream, &response)?;
        stream.write_all(b"\n")?;
        return Ok(());
    }
    if let Err(message)=edition::authorize_client(&stream,&request,&state) {
        let response=Envelope::new(protocol_error("client_not_authorized",message));
        stream.write_all(serde_json::to_string(&response).map_err(io::Error::other)?.as_bytes())?;
        stream.write_all(b"\n")?;
        return Ok(());
    }
    if let ClientRequest::SubscribeEvents { .. } = request {
        return subscribe(stream, state);
    }
    if let ClientRequest::SubscribeEventsSince { epoch, sequence } = request {
        return subscribe_since(stream, state, Some((epoch, sequence)));
    }
    if let ClientRequest::SubscribeAttention = request {
        return subscribe_attention(stream, state);
    }
    if let ClientRequest::ToolIntegration(operation) = &request {
        use ditch_core::tool_integrations::ToolIntegrationRequest;
        if matches!(operation, ToolIntegrationRequest::Subscribe) {
            stream.set_write_timeout(Some(Duration::from_secs(2)))?;
            let events = tool_integrations::subscribe();
            loop {
                match events.recv_timeout(Duration::from_secs(1)) {
                    Ok(event) => {
                        serde_json::to_writer(&mut stream, &Envelope::new(ServerEvent::ToolIntegration(event)))?;
                        stream.write_all(b"\n")?;
                        stream.flush()?;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        use std::os::fd::AsRawFd;
                        let mut byte = 0u8;
                        let count = unsafe { libc::recv(stream.as_raw_fd(), (&mut byte as *mut u8).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) };
                        if count == 0 { break; }
                    }
                }
            }
            return Ok(());
        }
        if let ToolIntegrationRequest::RequestSystemPermission { permission } = operation {
            let expected = std::env::current_exe().ok().and_then(|p| p.ancestors()
                .filter(|p| p.extension().is_some_and(|e| e == "app")).last().map(Path::to_path_buf));
            let authorized = expected.as_ref().is_some_and(|path| tool_integrations::local_transport::peer_pid(&stream)
                .is_some_and(|pid| tool_integrations::native::verify_peer(pid, 2, path)));
            let body = if authorized {
                use ditch_core::tool_integrations::{SystemPermission,ToolIntegrationResponse};
                tool_integrations::native::request_permission(match permission {
                    SystemPermission::Accessibility => 1, SystemPermission::ScreenRecording => 2, SystemPermission::PostEvent => 3,
                });
                ServerResponse::ToolIntegration(ToolIntegrationResponse::SetupRequested)
            } else { protocol_error("client_not_authorized", "System permission setup requires the signed Ditch UI") };
            let mut response = Envelope::new(body);
            response.id = request_id;
            serde_json::to_writer(&mut stream, &response)?;
            stream.write_all(b"\n")?;
            return Ok(());
        }
    }

    let response = handle_operation(request_id, request, state);
    let mut envelope = Envelope::new(response);
    envelope.id = request_id;
    serde_json::to_writer(&mut stream, &envelope)?;
    stream.write_all(b"\n")?;
    stream.flush()
}

mod model_defaults {
    include!("model_defaults.rs");
}

fn handle_operation(
    request_id: Uuid,
    request: ClientRequest,
    state: Arc<Mutex<RuntimeState>>,
) -> ServerResponse {
    let _admission = match RemoteMutationGuard::acquire(&state, &request) {
        Ok(guard) => guard,
        Err(message) => return protocol_error("remote_maintenance", message),
    };
    // Reserve before dispatch. A crash between launch and completion stays unknown,
    // so reusing an ID never executes a second copy of a possibly accepted command.
    let tracked = matches!(
        request,
        ClientRequest::Ollama(ditch_core::ollama::OllamaRequest {
            operation: ditch_core::ollama::OllamaOperation::Add { .. }
                | ditch_core::ollama::OllamaOperation::Disable { .. }
                | ditch_core::ollama::OllamaOperation::Refresh { .. },
            ..
        }) | ClientRequest::StartRemoteCodexAppServerSession { .. }
            | ClientRequest::ResumeRemoteCodexAppServerSession { .. }
            | ClientRequest::PromptRemoteCodexAppServerAgent { .. }
            | ClientRequest::StartCodexSession { .. }
            | ClientRequest::ResumeCodexSession { .. }
            | ClientRequest::PromptAgent { .. }
            | ClientRequest::ApprovePermission { .. }
            | ClientRequest::ApprovePermissionForSession { .. }
            | ClientRequest::DenyPermission { .. }
            | ClientRequest::AnswerAgentQuestions { .. }
            | ClientRequest::StopAgent { .. }
            | ClientRequest::ForceKillAgent { .. }
    );
    if !tracked {
        return handle_request(request, state);
    }
    use sha2::Digest;
    let hash = format!(
        "{:x}",
        sha2::Sha256::digest(serde_json::to_vec(&request).unwrap())
    );
    {
        let mut guard = state.lock().unwrap();
        match guard.store.operation_outcome(request_id) {
            Ok(Some((previous, response))) => {
                if previous != hash {
                    return protocol_error(
                        "operation_conflict",
                        "Request ID was already used for a different operation",
                    );
                }
                return response.and_then(|json| serde_json::from_str(&json).ok())
                    .unwrap_or_else(|| protocol_error("operation_outcome_unknown", format!("Operation {request_id} may have been accepted; rejoin the agent before sending new work")));
            }
            Err(error) => return protocol_error("operation_store_failed", error.to_string()),
            _ => {}
        }
        if let Err(error) = guard.store.reserve_operation(request_id, &hash) {
            return protocol_error("operation_store_failed", error.to_string());
        }
    }
    let response =
        ssh_remote::with_operation_id(request_id, || handle_request(request, state.clone()));
    if let Err(error) = state
        .lock()
        .unwrap()
        .store
        .finish_operation(request_id, &serde_json::to_string(&response).unwrap())
    {
        return protocol_error(
            "operation_outcome_unknown",
            format!(
                "Operation {request_id} was dispatched but its result could not be saved: {error}"
            ),
        );
    }
    response
}

fn subscribe(stream: UnixStream, state: Arc<Mutex<RuntimeState>>) -> io::Result<()> {
    subscribe_since(stream, state, None)
}

fn subscribe_since(
    mut stream: UnixStream,
    state: Arc<Mutex<RuntimeState>>,
    cursor: Option<(Uuid, u64)>,
) -> io::Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let (tx, rx) = mpsc::sync_channel::<String>(2048);
    let (initial, ready) = {
        let mut guard = state.lock().unwrap();
        let last = guard.next_sequence.saturating_sub(1);
        let can_replay = cursor.is_some_and(|(epoch, sequence)| {
            epoch == guard.instance_id
                && sequence <= last
                && guard
                    .event_replay
                    .front()
                    .map_or(sequence == last, |(first, _)| {
                        sequence.saturating_add(1) >= *first
                    })
        });
        let initial = if can_replay {
            let since = cursor.unwrap().1;
            guard
                .event_replay
                .iter()
                .filter(|(seq, _)| *seq > since)
                .map(|(_, line)| line.clone())
                .collect::<Vec<_>>()
        } else {
            vec![
                serde_json::to_string(&Envelope::new(SequencedEvent {
                    subscription_reset: true,
                    epoch: guard.instance_id,
                    sequence: last,
                    event: ServerEvent::SnapshotReplaced(guard.snapshot()),
                }))
                .map_err(io::Error::other)?,
            ]
        };
        guard.subscribers.push(tx);
        let ready = serde_json::to_string(&Envelope::new(SequencedEvent {
            subscription_reset: false,
            epoch: guard.instance_id, sequence: last, event: ServerEvent::Heartbeat,
        })).map_err(io::Error::other)?;
        (initial, ready)
    };
    for line in initial {
        stream.write_all(line.as_bytes())?;
        stream.write_all(b"\n")?;
    }
    stream.write_all(ready.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    loop {
        let line = match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(line) => line,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let guard = state.lock().unwrap();
                serde_json::to_string(&Envelope::new(SequencedEvent {
                    subscription_reset: false,
                    epoch: guard.instance_id,
                    sequence: guard.next_sequence.saturating_sub(1),
                    event: ServerEvent::Heartbeat,
                }))
                .map_err(io::Error::other)?
            }
        };
        stream.write_all(line.as_bytes())?;
        stream.write_all(b"\n")?;
        stream.flush()?;
    }
}

fn subscribe_attention(mut stream: UnixStream, state: Arc<Mutex<RuntimeState>>) -> io::Result<()> {
    let (tx, rx) = mpsc::channel::<String>();
    let initial = {
        let mut state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        state.attention_subscribers.push(tx);
        let envelope = Envelope::new(SequencedEvent {
            subscription_reset: false,
            epoch: state.instance_id,
            sequence: state.next_sequence.saturating_sub(1),
            event: ServerEvent::AttentionSnapshotReplaced(state.attention.clone()),
        });
        serde_json::to_string(&envelope)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
    };

    stream.write_all(initial.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;

    for line in rx {
        stream.write_all(line.as_bytes())?;
        stream.write_all(b"\n")?;
        stream.flush()?;
    }

    Ok(())
}

#[allow(unreachable_patterns)]
fn handle_request(request: ClientRequest, state: Arc<Mutex<RuntimeState>>) -> ServerResponse {
    match request {
        ClientRequest::ToolIntegration(operation) => {
            use ditch_core::tool_integrations::{ToolIntegrationRequest,ToolIntegrationResponse};
            match operation {
                ToolIntegrationRequest::Status { agent_id } =>
                    ServerResponse::ToolIntegration(ToolIntegrationResponse::Status(tool_integrations::status(agent_id))),
                ToolIntegrationRequest::Revoke { agent_id } => {
                    if tool_integrations::has_lease(agent_id) {
                        let response = stop_agent(state, agent_id);
                        if !matches!(response, ServerResponse::Accepted) { return response; }
                    }
                    ServerResponse::ToolIntegration(ToolIntegrationResponse::Revoked)
                }
                _ => protocol_error("client_not_authorized", "This operation requires a native client connection"),
            }
        }
        ClientRequest::Health => {
            let state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            ServerResponse::Health(HealthResponse {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                app_paths: state.paths.clone(),
                codex_binary: state.codex_binary.clone(),
                claude_binary: find_binary("claude"),
            })
        }
        ClientRequest::RuntimeStatus => {
            let state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            ServerResponse::RuntimeStatus(state.runtime_status())
        }
        ClientRequest::DiscoverCodexInstallations => {
            let mut state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            let installations = discover_codex_installations(state.codex_binary.as_deref());
            let selected_is_available = state.codex_binary.as_deref().is_some_and(|selected| {
                installations
                    .iter()
                    .any(|installation| installation.path == selected)
            });
            if !selected_is_available && let Some(installation) = installations.first() {
                state.codex_binary = Some(installation.path.clone());
                if let Err(error) = state
                    .store
                    .set_setting(CODEX_BINARY_SETTING, &installation.path)
                {
                    return protocol_error("codex_selection_failed", error.to_string());
                }
            }
            ServerResponse::CodexInstallations(
                installations
                    .into_iter()
                    .map(|mut installation| {
                        installation.selected =
                            state.codex_binary.as_deref() == Some(installation.path.as_str());
                        installation
                    })
                    .collect(),
            )
        }
        ClientRequest::CheckCodexReadiness => {
            let binary = active_codex_binary(&state);
            ServerResponse::CodexReadiness(check_codex_readiness(binary.as_deref()))
        }
        ClientRequest::UpdateSelectedCodex => {
            let Some(binary) = active_codex_binary(&state) else {
                return protocol_error(
                    "codex_not_found",
                    "No working Codex CLI installation was found for this user",
                );
            };
            let readiness = check_codex_readiness(Some(&binary));
            if !readiness.update_supported {
                return protocol_error(
                    "codex_update_unsupported",
                    "This Codex installation does not support `codex update`. Ditch will not guess or alter its package manager.",
                );
            }
            let path = effective_path_for_binary(Path::new(&binary));
            let Some(output) = command_output_with_timeout(
                Path::new(&binary),
                &["update"],
                Duration::from_secs(180),
                path,
            ) else {
                return protocol_error(
                    "codex_update_failed",
                    "Codex update did not finish within three minutes",
                );
            };
            if !output.status.success() {
                let detail = command_output_detail(&output);
                return protocol_error("codex_update_failed", detail);
            }
            ServerResponse::CodexReadiness(check_codex_readiness(Some(&binary)))
        }
        ClientRequest::SelectCodexBinary { path } => {
            let installations = discover_codex_installations(Some(&path));
            let Some(selected) = installations
                .iter()
                .find(|installation| installation.path == path)
            else {
                return protocol_error(
                    "invalid_codex_binary",
                    "The selected Codex executable is unavailable or did not report a version",
                );
            };
            let mut state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            if let Err(error) = state
                .store
                .set_setting(CODEX_BINARY_SETTING, &selected.path)
            {
                return protocol_error("codex_selection_failed", error.to_string());
            }
            state.codex_binary = Some(selected.path.clone());
            ServerResponse::Accepted
        }
        ClientRequest::GetOperationOutcome { request_id } => {
            let guard = state.lock().unwrap();
            match guard.store.operation_outcome(request_id) {
                Ok(outcome) => ServerResponse::OperationOutcome {
                    request_id,
                    state: match &outcome {
                        None => "not_found",
                        Some((_, None)) => "unknown",
                        Some((_, Some(_))) => "completed",
                    }
                    .into(),
                    response: outcome
                        .and_then(|(_, json)| json)
                        .and_then(|json| serde_json::from_str(&json).ok()),
                },
                Err(error) => protocol_error("operation_store_failed", error.to_string()),
            }
        }
        ClientRequest::ReconnectRemoteHost { alias } => {
            let connections = state.lock().unwrap().remote_connections.clone();
            connections.disconnect(&alias);
            update_remote_presence(&state, &alias, "reconnecting", None);
            ServerResponse::Accepted
        }
        ClientRequest::RejoinAgent {
            agent_id,
            after_sequence,
            pending_turn_ids,
        } => {
            if let Some((alias, connections)) = remote_agent_connection(&state, agent_id) {
                return connections
                    .request(
                        &alias,
                        ClientRequest::RejoinAgent {
                            agent_id,
                            after_sequence,
                            pending_turn_ids,
                        },
                    )
                    .unwrap_or_else(|error| {
                        protocol_error("remote_unavailable", error.to_string())
                    });
            }
            let guard = state.lock().unwrap();
            let Some(record) = guard.agents.get(&agent_id) else {
                return protocol_error("agent_not_found", "Agent not found");
            };
            let mut messages = match guard.store.agent_messages_after(agent_id, after_sequence) {
                Ok(messages) => messages,
                Err(error) => return protocol_error("agent_store_failed", error.to_string()),
            };
            let has_more = messages.len() > 200;
            messages.truncate(200);
            let turn_timings = match guard.store.agent_turn_timings(
                agent_id,
                pending_turn_ids.into_iter().take(200)
                    .chain(messages.iter().filter_map(|row| row.message.turn_id)),
            ) {
                Ok(timings) => timings,
                Err(error) => return protocol_error("agent_store_failed", error.to_string()),
            };
            ServerResponse::AgentRejoined {
                epoch: guard.instance_id,
                agent: record.run.clone(),
                next_sequence: messages
                    .last()
                    .map_or(after_sequence, |message| message.sequence),
                messages,
                has_more,
                turn_timings,
                permissions: guard
                    .pending_permissions
                    .values()
                    .filter(|request| request.agent_id == Some(agent_id))
                    .cloned()
                    .collect(),
            }
        }
        ClientRequest::Snapshot => {
            let state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            ServerResponse::Snapshot(state.snapshot())
        }
        ClientRequest::ListAgentMessages {
            agent_id,
            before_sequence,
            limit,
        } => {
            let remote = remote_agent_connection(&state, agent_id);
            if let Some((alias, connections)) = remote {
                return match connections.request(
                    &alias,
                    ClientRequest::ListAgentMessages {
                        agent_id,
                        before_sequence,
                        limit,
                    },
                ) {
                    Ok(response) => response,
                    Err(error) => protocol_error("remote_unavailable", error.to_string()),
                };
            }
            let state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            match state
                .store
                .list_agent_messages(agent_id, before_sequence, limit)
            {
                Ok(page) => ServerResponse::AgentMessages(page),
                Err(error) => protocol_error("message_history_failed", error.to_string()),
            }
        }
        ClientRequest::Shutdown => shutdown_runtime(state),
        ClientRequest::RemoteRuntimeMaintenance { instance_id, token, action } => {
            remote_maintenance_request(state, instance_id, token, &action)
        }
        ClientRequest::ListProjects => {
            let state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            ServerResponse::Projects(state.projects.values().cloned().collect())
        }
        ClientRequest::DiscoverProjects { search_root } => {
            match discover_legacy_projects(Path::new(&search_root)) {
                Ok(projects) => ServerResponse::Projects(projects),
                Err(error) => protocol_error("project_discovery_failed", error.to_string()),
            }
        }
        ClientRequest::DiscoverSshHosts => match ssh_remote::ssh_hosts() {
            Ok(hosts) => ServerResponse::SshHosts(hosts),
            Err(error) => protocol_error("ssh_config_failed", error.to_string()),
        },
        ClientRequest::ResolveSshHost { alias } => match ssh_remote::ssh_host(&alias) {
            Ok(host) => ServerResponse::ResolvedSshHost(host),
            Err(error) => protocol_error("ssh_config_failed", error.to_string()),
        },
        ClientRequest::PreviewSshHost { host } => match ssh_remote::preview_host(&host) {
            Ok(preview) => ServerResponse::SshConfigPreview(preview),
            Err(error) => protocol_error("ssh_config_failed", error.to_string()),
        },
        ClientRequest::AddSshHost { host } => match ssh_remote::add_host(&host) {
            Ok(()) => ServerResponse::Accepted,
            Err(error) => protocol_error("ssh_config_failed", error.to_string()),
        },
        ClientRequest::CheckRemoteSetup {
            alias,
            password,
            remember_password,
            trust_unknown_host,
        } => {
            let connections = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .remote_connections
                .clone();
            if let Ok(Some(update)) = connections.runtime_update_status(&alias) {
                if update.connection_state == "updating" { return ServerResponse::RemoteSetup(update); }
            }
            match ssh_remote::check_setup(
                &connections,
                &alias,
                password,
                remember_password,
                trust_unknown_host,
            ) {
                Ok(status) => ServerResponse::RemoteSetup(status),
                Err(error) => protocol_error("remote_setup_failed", error.to_string()),
            }
        }
        ClientRequest::InstallRemoteRuntime { alias, .. } => {
            let connections = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .remote_connections
                .clone();
            match connections.start_runtime_update(&alias) {
                Ok(status) => ServerResponse::RemoteSetup(status),
                Err(error) => protocol_error("remote_runtime_install_failed", error.to_string()),
            }
        }
        ClientRequest::RemoteRuntimeUpdateStatus { alias } => {
            let connections = state.lock().unwrap().remote_connections.clone();
            match connections.runtime_update_status(&alias) {
                Ok(Some(status)) => ServerResponse::RemoteSetup(status),
                Ok(None) => protocol_error("remote_update_not_found", "No runtime update has been requested."),
                Err(error) => protocol_error("remote_update_failed", error.to_string()),
            }
        }
        ClientRequest::InstallRemoteCodex { alias } => {
            let connections = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .remote_connections
                .clone();
            match ssh_remote::install_remote_codex(&connections, &alias) {
                Ok(status) => ServerResponse::RemoteSetup(status),
                Err(error) => protocol_error("remote_codex_install_failed", error.to_string()),
            }
        }
        ClientRequest::InstallRemoteGit { alias } => {
            let connections = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .remote_connections
                .clone();
            match ssh_remote::install_remote_git(&connections, &alias) {
                Ok(status) => ServerResponse::RemoteSetup(status),
                Err(error) => protocol_error("remote_git_install_failed", error.to_string()),
            }
        }
        ClientRequest::OpenRemoteCodexSandboxSetup {
            alias,
            columns,
            rows,
        } => {
            let connections = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .remote_connections
                .clone();
            match connections.request(
                &alias,
                ClientRequest::OpenCodexSandboxSetup { columns, rows },
            ) {
                Ok(ServerResponse::SetupTerminal(terminal)) => {
                    state
                        .lock()
                        .expect("runtime state lock should not be poisoned")
                        .remote_terminal_hosts
                        .insert(terminal.id, alias);
                    ServerResponse::SetupTerminal(terminal)
                }
                Ok(response) => response,
                Err(error) => protocol_error("remote_unavailable", error.to_string()),
            }
        }
        ClientRequest::OpenRemoteCodexAuthentication {
            alias,
            columns,
            rows,
        } => {
            let connections = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .remote_connections
                .clone();
            match connections.request(
                &alias,
                ClientRequest::OpenCodexAuthentication { columns, rows },
            ) {
                Ok(ServerResponse::SetupTerminal(terminal)) => {
                    state
                        .lock()
                        .expect("runtime state lock should not be poisoned")
                        .remote_terminal_hosts
                        .insert(terminal.id, alias);
                    ServerResponse::SetupTerminal(terminal)
                }
                Ok(response) => response,
                Err(error) => protocol_error("remote_unavailable", error.to_string()),
            }
        }
        ClientRequest::OpenCodexAuthentication { columns, rows } => {
            open_codex_authentication(state, columns, rows)
        }
        ClientRequest::OpenCodexSandboxSetup { columns, rows } => {
            open_codex_sandbox_setup(state, columns, rows)
        }
        ClientRequest::WriteSetupTerminal { terminal_id, data } => {
            setup_terminal_request_for_target(
                state,
                terminal_id,
                ClientRequest::WriteSetupTerminal { terminal_id, data },
            )
        }
        ClientRequest::ResizeSetupTerminal {
            terminal_id,
            columns,
            rows,
        } => setup_terminal_request_for_target(
            state,
            terminal_id,
            ClientRequest::ResizeSetupTerminal {
                terminal_id,
                columns,
                rows,
            },
        ),
        ClientRequest::TakeSetupTerminalOutput { terminal_id } => {
            setup_terminal_request_for_target(
                state,
                terminal_id,
                ClientRequest::TakeSetupTerminalOutput { terminal_id },
            )
        }
        ClientRequest::CloseSetupTerminal { terminal_id } => setup_terminal_request_for_target(
            state,
            terminal_id,
            ClientRequest::CloseSetupTerminal { terminal_id },
        ),
        ClientRequest::ListRemoteDirectory {
            alias,
            absolute_path,
        } => {
            let connections = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .remote_connections
                .clone();
            match ssh_remote::list_remote_directory(&connections, &alias, &absolute_path) {
                Ok(directory) => ServerResponse::RemoteDirectory(directory),
                Err(error) => protocol_error("remote_directory_failed", error.to_string()),
            }
        }
        ClientRequest::ListFilesystemDirectory { absolute_path } => {
            list_filesystem_directory(&absolute_path)
        }
        ClientRequest::CreateRemoteProject {
            ssh_host_alias,
            name,
            remote_root,
            git_policy,
        } => create_remote_project(state, ssh_host_alias, name, remote_root, git_policy),
        request @ (ClientRequest::StartProjectClone { .. }
            | ClientRequest::ProjectCloneStatus { .. }
            | ClientRequest::CancelProjectClone { .. }
            | ClientRequest::RetryProjectCloneRegistration { .. }) => {
            project_clone::handle(request, state)
        }
        ClientRequest::CreateProject {
            name,
            root,
            git_policy,
        } => {
            let root = canonical_project_root(Path::new(&root));
            let existing = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .projects
                .get(root.to_string_lossy().as_ref())
                .cloned();
            // The two app environments share project metadata, but not their registries.
            // Preserve an existing project's identity when adding it to the other app.
            let existing = match existing {
                Some(project) => Some(project),
                None if root.join(".ditch/project.json").exists() => match load_project_config(&root) {
                    Ok(project) => Some(project),
                    Err(error) => return protocol_error("project_config_failed", error.to_string()),
                },
                None => None,
            };
            let mut project = existing.unwrap_or_else(|| Project::new(&name, &root));
            project.name = name;
            project.root = root;
            project.git_policy = git_policy;
            if project.git_policy == ProjectGitPolicy::InitializeRepository {
                match Command::new("git")
                    .arg("init")
                    .current_dir(&project.root)
                    .output()
                {
                    Ok(output) if output.status.success() => {
                        project.git_policy = ProjectGitPolicy::RequireRepository;
                    }
                    Ok(output) => {
                        return protocol_error(
                            "git_init_failed",
                            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                        );
                    }
                    Err(error) => return protocol_error("git_init_failed", error.to_string()),
                }
            }
            match register_local_project(&state, project) {
                Ok(project) => ServerResponse::ProjectCreated(project),
                Err(error) => ServerResponse::Error(error),
            }
        }
        ClientRequest::SkillRequest(request) => handle_skill_request(state,request),
        ClientRequest::TaskRequest(request) => handle_task_request(state,request),
        ClientRequest::GitHub(request) => github::handle(state, request),
        ClientRequest::RenameProject { project_id, name } => rename_project_for_target(state, project_id, name),
        ClientRequest::DeleteProject { project_id } => delete_project_for_target(state, project_id),
        ClientRequest::StartCodexSession {
            project_id,
            project_name,
            project_root,
            prompt,
            mode,
            execution_profile,
            turn_options,
        } => {
            if turn_options.required_context.is_some() {
                return edition::required_turn(state, project_id, None, prompt, execution_profile, turn_options);
            }
            if project_id.is_some_and(|id| project_by_id(&state, id).is_none()) {
                return protocol_error(
                    "project_not_found",
                    "Registered project is no longer available",
                );
            }
            if let Some(project) = project_id
                .and_then(|id| project_by_id(&state, id))
                .filter(Project::is_remote)
            {
                forward_remote_start(
                    state,
                    project,
                    project_name,
                    project_root,
                    prompt,
                    mode,
                    execution_profile,
                )
            } else if state.lock().unwrap().remote_runtime {
                let project = project_id.and_then(|id| project_by_id(&state, id));
                let Some(project) = project else {
                    return protocol_error(
                        "project_not_found",
                        "Remote launches require a registered project ID",
                    );
                };
                start_remote_app_server_session(
                    state,
                    project.id,
                    project.name,
                    project.root.to_string_lossy().into_owned(),
                    None,
                    prompt,
                    execution_profile,
                )
            } else {
                let project = project_id
                    .and_then(|id| project_by_id(&state, id))
                    .unwrap_or_else(|| project_for_launch(&state, project_name, project_root));
                start_app_server_session_with_options(
                    state,
                    project.id,
                    project.name,
                    project.root.to_string_lossy().into_owned(),
                    None,
                    prompt,
                    execution_profile,
                    turn_options,
                )
            }
        }
        ClientRequest::ResumeCodexSession {
            project_id,
            project_name,
            project_root,
            thread_id,
            prompt,
            execution_profile,
            turn_options,
        } => {
            if turn_options.required_context.is_some() {
                return protocol_error("context_unavailable", "Preview again in an open local conversation.");
            }
            if let Some(project) = project_id
                .and_then(|id| project_by_id(&state, id))
                .filter(Project::is_remote)
            {
                forward_remote_resume(
                    state,
                    project,
                    project_name,
                    project_root,
                    thread_id,
                    prompt,
                    execution_profile,
                )
            } else if state.lock().unwrap().remote_runtime {
                let Some(project) = project_id.and_then(|id| project_by_id(&state, id)) else {
                    return protocol_error(
                        "project_not_found",
                        "Remote resume requires a registered project ID",
                    );
                };
                start_remote_app_server_session(
                    state,
                    project.id,
                    project.name,
                    project.root.to_string_lossy().into_owned(),
                    Some(thread_id),
                    prompt,
                    execution_profile,
                )
            } else {
                let project = project_id
                    .and_then(|id| project_by_id(&state, id))
                    .unwrap_or_else(|| project_for_launch(&state, project_name, project_root));
                start_app_server_session_with_options(
                    state,
                    project.id,
                    project.name,
                    project.root.to_string_lossy().into_owned(),
                    Some(thread_id),
                    prompt,
                    execution_profile,
                    turn_options,
                )
            }
        }
        ClientRequest::StartRemoteCodexAppServerSession {
            project_id,
            project_name,
            project_root,
            prompt,
            execution_profile,
        } => start_remote_app_server_session(
            state,
            project_id,
            project_name,
            project_root,
            None,
            prompt,
            execution_profile,
        ),
        ClientRequest::ResumeRemoteCodexAppServerSession {
            project_id,
            project_name,
            project_root,
            thread_id,
            prompt,
            execution_profile,
        } => start_remote_app_server_session(
            state,
            project_id,
            project_name,
            project_root,
            Some(thread_id),
            prompt,
            execution_profile,
        ),
        ClientRequest::PromptRemoteCodexAppServerAgent {
            agent_id,
            prompt,
            execution_profile,
        } => prompt_remote_app_server_agent(state, agent_id, prompt, execution_profile),
        ClientRequest::PromptAgent {
            agent_id, prompt, execution_profile, turn_options,
        } => forward_or_prompt_agent_with_options(state, agent_id, prompt, execution_profile, turn_options),
        ClientRequest::ListAgentModels {
            provider,
            project_id,
        } => {
            if let Some(project) = project_id
                .and_then(|id| project_by_id(&state, id))
                .filter(Project::is_remote)
            {
                forward_project_command(
                    &state,
                    &project,
                    ClientRequest::ListAgentModels {
                        provider,
                        project_id: Some(project.id),
                    },
                )
            } else {
                list_agent_models(state, provider, project_id)
            }
        }
        ClientRequest::ModelDefaults { project_id, update, inherit } => {
            match model_defaults::request(&mut state.lock().unwrap(), project_id, update, inherit) {
                Ok(data) => ServerResponse::ModelDefaults(data),
                Err(message) => protocol_error("model_defaults", message),
            }
        }
        ClientRequest::Ollama(request) => ollama_request(state, request),
        ClientRequest::OpenProjectTerminal {
            project_id,
            columns,
            rows,
        } => open_project_terminal_for_target(state, project_id, columns, rows),
        ClientRequest::GetProjectTerminalStatus { project_id } => project_terminal_status_for_target(state, project_id),
        ClientRequest::ResumeProjectTerminalInput { terminal_id } => resume_project_terminal_for_target(state, terminal_id),
        ClientRequest::WriteProjectTerminal { terminal_id, data, expires_at_ms } => {
            write_project_terminal_for_target(state, terminal_id, data, expires_at_ms)
        }
        ClientRequest::ResizeProjectTerminal {
            terminal_id,
            columns,
            rows,
        } => resize_project_terminal_for_target(state, terminal_id, columns, rows),
        ClientRequest::CloseProjectTerminal { terminal_id } => {
            close_project_terminal_for_target(state, terminal_id)
        }
        ClientRequest::ListProjectDirectory {
            project_id,
            relative_path,
        } => project_file_request_for_target(
            state,
            project_id,
            ClientRequest::ListProjectDirectory {
                project_id,
                relative_path,
            },
        ),
        ClientRequest::ReadProjectContext {project_id,relative_path,max_bytes} => project_file_request_for_target(state,project_id,ClientRequest::ReadProjectContext{project_id,relative_path,max_bytes}),
        ClientRequest::ReadProjectFile {
            project_id,
            relative_path,
        } => project_file_request_for_target(
            state,
            project_id,
            ClientRequest::ReadProjectFile {
                project_id,
                relative_path,
            },
        ),
        ClientRequest::WriteProjectFile {
            project_id,
            relative_path,
            expected_revision,
            content,
        } => project_file_request_for_target(
            state,
            project_id,
            ClientRequest::WriteProjectFile {
                project_id,
                relative_path,
                expected_revision,
                content,
            },
        ),
        ClientRequest::StopAgent { agent_id } => forward_or_stop_agent(state, agent_id, false),
        ClientRequest::ForceKillAgent { agent_id } => forward_or_stop_agent(state, agent_id, true),
        ClientRequest::DeleteAgent { agent_id } => {
            forward_or_agent_action(state, agent_id, ClientRequest::DeleteAgent { agent_id })
        }
        ClientRequest::RenameAgent { agent_id, title } => forward_or_agent_action(
            state,
            agent_id,
            ClientRequest::RenameAgent { agent_id, title },
        ),
        ClientRequest::DismissAttention { attention_id } => {
            let remote = {
                let state = state
                    .lock()
                    .expect("runtime state lock should not be poisoned");
                state
                    .remote_attention_hosts
                    .get(&attention_id)
                    .cloned()
                    .map(|alias| (alias, state.remote_connections.clone()))
            };
            if let Some((alias, connections)) = remote {
                return connections
                    .request(&alias, ClientRequest::DismissAttention { attention_id })
                    .unwrap_or_else(|error| {
                        protocol_error("remote_unavailable", error.to_string())
                    });
            }
            let mut state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            if let Err(error) = state.store.dismiss_attention(attention_id) {
                return protocol_error("attention_store_failed", error.to_string());
            }
            state.attention.retain(|item| item.id != attention_id);
            state.broadcast(ServerEvent::AttentionDismissed { attention_id });
            ServerResponse::Accepted
        }
        ClientRequest::MarkAttentionRead { attention_ids } => {
            mark_attention_read_for_targets(state, Some(attention_ids))
        }
        ClientRequest::MarkAllAttentionRead => mark_attention_read_for_targets(state, None),
        ClientRequest::HostIdentityStatus => {
            let state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            let identity = state.installation_identity.summary();
            ServerResponse::HostIdentity(HostIdentityStatus {
                installation_id: identity.installation_id,
                signing_public_key: identity.signing_public_key,
                key_version: identity.key_version,
            })
        }
        ClientRequest::CommercialOffers => {
            let installation = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .installation_identity
                .clone();
            match HttpUpgradeBackend::official()
                .and_then(|backend| backend.commercial_offers(&installation))
            {
                Ok(catalog) => ServerResponse::CommercialOffers(catalog),
                Err(error) => commercial_service_error("commercial_offers_failed", error),
            }
        }
        ClientRequest::CreateCommercialCheckout { offer_id } => {
            let installation = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .installation_identity
                .clone();
            match HttpUpgradeBackend::official()
                .and_then(|backend| backend.create_checkout(&installation, offer_id.trim()))
            {
                Ok(checkout) => ServerResponse::CommercialCheckout(checkout),
                Err(error) => commercial_service_error("commercial_checkout_failed", error),
            }
        }
        ClientRequest::CommercialEntitlement => {
            if let Some(response) = edition::commercial_entitlement(Arc::clone(&state)) {
                return response;
            }
            let installation = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .installation_identity
                .clone();
            match HttpUpgradeBackend::official()
                .and_then(|backend| backend.entitlement(&installation))
            {
                Ok(entitlement) => ServerResponse::CommercialEntitlement(entitlement),
                Err(error) => commercial_service_error("commercial_entitlement_failed", error),
            }
        }
        ClientRequest::ActivateCommercialDevice => {
            let installation = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .installation_identity
                .clone();
            match HttpUpgradeBackend::official()
                .and_then(|backend| backend.reactivate_this_mac(&installation))
            {
                Ok(entitlement) => {
                    apply_commercial_activation(state, entitlement)
                }
                Err(error) => commercial_activation_error(error),
            }
        }
        ClientRequest::RedeemCommercialLicense { mut license_key, operation_id, expected_authority_generation, enable_disabled } => {
            let secret = LicenseKey::new(std::mem::take(&mut license_key));
            activate_commercial_license(state, &secret, operation_id, expected_authority_generation, enable_disabled)
        }
        ClientRequest::CommercialBillingManagement => {
            let installation = state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .installation_identity
                .clone();
            match HttpUpgradeBackend::official()
                .and_then(|backend| backend.billing_management(&installation))
            {
                Ok(session) => ServerResponse::CommercialBillingManagement(session),
                Err(error) => {
                    commercial_service_error("commercial_billing_management_failed", error)
                }
            }
        }
        ClientRequest::CheckCommercialRelease => current_commercial_release(state, false),
        ClientRequest::CheckCommunityRelease => {
            current_official_release(state, false, ditch_product::Edition::Community)
        }
        ClientRequest::CurrentCommercialRelease => current_commercial_release(state, true),
        ClientRequest::CurrentCommunityRelease => {
            current_official_release(state, true, ditch_product::Edition::Community)
        }
        ClientRequest::CheckRemoteProject { project_id } => check_remote_project(state, project_id),
        ClientRequest::GetPermissionRequest { request_id } => {
            let guard = state.lock().unwrap();
            if let Some(alias) = guard.remote_permission_hosts.get(&request_id).cloned() {
                let connections = guard.remote_connections.clone();
                drop(guard);
                return connections
                    .request(&alias, ClientRequest::GetPermissionRequest { request_id })
                    .unwrap_or_else(|e| protocol_error("remote_unavailable", e.to_string()));
            }
            match guard.pending_permissions.get(&request_id) {
                Some(request) => ServerResponse::PermissionDetails(request.clone()),
                None => protocol_error("permission_not_found", "Approval is no longer pending"),
            }
        }
        ClientRequest::AnswerAgentQuestions {
            request_id,
            answers,
        } => answer_agent_questions(state, request_id, answers),
        ClientRequest::ApprovePermission { request_id } => respond_permission_for_target(
            state,
            request_id,
            codex_app_server::PermissionDecision::ApproveOnce,
        ),
        ClientRequest::ApprovePermissionForSession { request_id } => respond_permission_for_target(
            state,
            request_id,
            codex_app_server::PermissionDecision::ApproveForSession,
        ),
        ClientRequest::DenyPermission { request_id, .. } => respond_permission_for_target(
            state,
            request_id,
            codex_app_server::PermissionDecision::Deny,
        ),
        ClientRequest::StartCodex { .. }
        | ClientRequest::SubscribeEvents { .. }
        | ClientRequest::SubscribeAttention => protocol_error(
            "unsupported_request",
            "request is not implemented by this runtime",
        ),
        request => edition::handle_request(request, state),
    }
}

fn current_commercial_release(
    state: Arc<Mutex<RuntimeState>>,
    require_idle_runtime: bool,
) -> ServerResponse {
    current_official_release(
        state,
        require_idle_runtime,
        ditch_product::Edition::Commercial,
    )
}

fn current_official_release(
    state: Arc<Mutex<RuntimeState>>,
    require_idle_runtime: bool,
    edition: ditch_product::Edition,
) -> ServerResponse {
    let installation = {
        let state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        if require_idle_runtime {
            let active_session_count = state.runtime_status().active_session_count;
            if let Some(deferred) = commercial_upgrade_deferred(active_session_count) {
                return deferred;
            }
        }
        state.installation_identity.clone()
    };
    let verified = HttpUpgradeBackend::official()
        .and_then(|backend| backend.current_release_for_edition(&installation, edition))
        .and_then(|release| {
            let configured_key = match edition {
                ditch_product::Edition::Commercial => {
                    option_env!("DITCH_RELEASE_MANIFEST_PUBLIC_KEY_SEC1_B64")
                }
                ditch_product::Edition::Community => {
                    option_env!("DITCH_COMMUNITY_RELEASE_MANIFEST_PUBLIC_KEY_SEC1_B64")
                }
            };
            let public_key = configured_key
                .ok_or_else(|| {
                    ditch_upgrade::UpgradeError::InvalidResponse(
                        "this source build is not configured for official release artifacts"
                            .to_owned(),
                    )
                })
                .and_then(|value| {
                    STANDARD.decode(value).map_err(|_| {
                        ditch_upgrade::UpgradeError::InvalidResponse(
                            "release verification key is invalid".to_owned(),
                        )
                    })
                })?;
            let team_id = option_env!("DITCH_APPLE_TEAM_ID").ok_or_else(|| {
                ditch_upgrade::UpgradeError::InvalidResponse(
                    "official Apple Team ID is not configured".to_owned(),
                )
            })?;
            let community_build = option_env!("DITCH_BUILD_NUMBER")
                .or(option_env!("DITCH_COMMUNITY_BUILD_SEQUENCE"))
                .unwrap_or("0")
                .parse::<u64>()
                .map_err(|_| {
                    ditch_upgrade::UpgradeError::InvalidResponse(
                        "Community build sequence is invalid".to_owned(),
                    )
                })?;
            let installed_release_sequence = option_env!("DITCH_RELEASE_SEQUENCE")
                .unwrap_or("0")
                .parse::<u64>()
                .map_err(|_| {
                    ditch_upgrade::UpgradeError::InvalidResponse(
                        "installed release sequence is invalid".to_owned(),
                    )
                })?;
            ReleaseVerifier::for_edition(&public_key, team_id, edition)?.verify_manifest(
                &release,
                Utc::now(),
                community_build,
                installed_release_sequence,
            )?;
            Ok(release)
        });
    match verified {
        Ok(release) => ServerResponse::CommercialRelease(release),
        Err(error) => commercial_release_error(error),
    }
}

fn commercial_upgrade_deferred(active_session_count: usize) -> Option<ServerResponse> {
    (active_session_count > 0).then(|| {
        protocol_error(
            "commercial_upgrade_deferred",
            format!(
                "Commercial installation is waiting for {active_session_count} active agent{} to finish. Ditch will not interrupt running work.",
                if active_session_count == 1 { "" } else { "s" }
            ),
        )
    })
}

fn mark_attention_read(
    state: Arc<Mutex<RuntimeState>>,
    attention_ids: Option<&[uuid::Uuid]>,
) -> ServerResponse {
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    let now = Utc::now();
    let mut changed = Vec::new();
    for attention in &mut state.attention {
        let selected = attention_ids
            .map(|ids| ids.contains(&attention.id))
            .unwrap_or(true);
        if selected && attention.read_at.is_none() {
            attention.read_at = Some(now);
            changed.push(attention.clone());
        }
    }
    if changed.is_empty() {
        return ServerResponse::Accepted;
    }
    if let Err(error) = state.store.mark_attention_read(&changed) {
        for attention in &mut state.attention {
            if changed.iter().any(|item| item.id == attention.id) {
                attention.read_at = None;
            }
        }
        return protocol_error("attention_read_failed", error.to_string());
    }
    state.broadcast(ServerEvent::AttentionRead {
        attention_ids: changed.iter().map(|attention| attention.id).collect(),
    });
    ServerResponse::Accepted
}

fn project_by_id(state: &Arc<Mutex<RuntimeState>>, project_id: ProjectId) -> Option<Project> {
    state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .projects
        .values()
        .find(|project| project.id == project_id)
        .cloned()
}

fn cache_remote_project_name(
    state: &mut RuntimeState,
    alias: &str,
    incoming: &Project,
) -> Result<Project, ProtocolError> {
    let project = state
        .projects
        .values()
        .find(|project| project.id == incoming.id)
        .and_then(|project| ssh_remote::renamed_remote_project(project, alias, incoming))
        .ok_or_else(|| ProtocolError {
            code: "remote_project_identity_mismatch".into(),
            message: "Remote rename did not match a registered project on this SSH host".into(),
        })?;
    let previous = &state.projects[&project.root_key()];
    if previous.name != project.name {
        state.store.upsert_project(&project).map_err(|error| ProtocolError {
            code: "remote_project_cache_failed".into(),
            message: format!("The remote name was saved, but the local cache could not be updated: {error}. Reconnect or retry to synchronize it."),
        })?;
        state.projects.insert(project.root_key(), project.clone());
        state.broadcast(ServerEvent::ProjectChanged(project.clone()));
    }
    Ok(project)
}

fn rename_project_for_target(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
    name: String,
) -> ServerResponse {
    let name = name.trim().to_owned();
    if name.is_empty() {
        return protocol_error("invalid_project_name", "Project name cannot be empty");
    }
    let Some(project) = project_by_id(&state, project_id) else {
        return protocol_error("project_not_found", "Project is no longer registered");
    };
    if project.is_remote() {
        match forward_project_command(&state, &project, ClientRequest::RuntimeStatus) {
            ServerResponse::RuntimeStatus(status)
                if status
                    .capabilities
                    .iter()
                    .any(|capability| capability == "project_rename_v1") => {}
            response @ ServerResponse::Error(_) => return response,
            _ => {
                return protocol_error(
                    "remote_rename_unsupported",
                    "Update the runtime on this SSH host using Remote Runtime Setup, then retry renaming.",
                );
            }
        }
        // Contact the authority even if the cache already has this name: a
        // previous remote success may have failed to update the local cache.
        return match forward_project_command(
            &state,
            &project,
            ClientRequest::RenameProject { project_id, name },
        ) {
            ServerResponse::ProjectRenamed(incoming) => {
                if ssh_remote::renamed_remote_project(
                    &project,
                    ssh_remote::remote_alias(&project).unwrap(),
                    &incoming,
                )
                .is_none()
                {
                    return protocol_error(
                        "remote_project_identity_mismatch",
                        "Remote rename response did not match the requested project",
                    );
                }
                match cache_remote_project_name(
                    &mut state.lock().unwrap(),
                    ssh_remote::remote_alias(&project).unwrap(),
                    &incoming,
                ) {
                    Ok(project) => ServerResponse::ProjectRenamed(project),
                    Err(error) => ServerResponse::Error(error),
                }
            }
            response @ ServerResponse::Error(_) => response,
            _ => protocol_error(
                "remote_rename_failed",
                "Remote runtime returned an unexpected rename response; reconnect and retry",
            ),
        };
    }
    // Serialize persistence with project removal and other local renames.
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    let Some(mut project) = state
        .projects
        .values()
        .find(|project| project.id == project_id)
        .cloned()
    else {
        return protocol_error("project_not_found", "Project is no longer registered");
    };
    if project.name == name {
        return ServerResponse::ProjectRenamed(project);
    }
    project.name = name;
    if let Err(error) = state.store.save_local_project_rename(&project) {
        return protocol_error("project_rename_failed", error.to_string());
    }
    state.projects.insert(project.root_key(), project.clone());
    state.broadcast(ServerEvent::ProjectChanged(project.clone()));
    ServerResponse::ProjectRenamed(project)
}

fn forward_project_command(
    state: &Arc<Mutex<RuntimeState>>,
    project: &Project,
    request: ClientRequest,
) -> ServerResponse {
    let Some(alias) = ssh_remote::remote_alias(project) else {
        return protocol_error("wrong_execution_target", "project is local");
    };
    let connections = state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .remote_connections
        .clone();
    match connections.request(alias, request) {
        Ok(response) => response,
        Err(error) => protocol_error("remote_unavailable", error.to_string()),
    }
}

fn project_file_request_for_target(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
    request: ClientRequest,
) -> ServerResponse {
    let Some(project) = project_by_id(&state, project_id) else {
        return protocol_error("project_not_found", "project was not found");
    };
    if project.is_remote() {
        return match request {
            ClientRequest::ReadProjectContext { .. } => {
                let alias=ssh_remote::remote_alias(&project).unwrap();
                let connections=state.lock().unwrap().remote_connections.clone();
                match connections.request(alias,ClientRequest::RuntimeStatus) {
                    Ok(ServerResponse::RuntimeStatus(status)) if status.capabilities.iter().any(|c|c=="bounded_context_v1") => forward_project_command(&state,&project,request),
                    _=>protocol_error("unsupported_context", "Install a runtime supporting bounded project context reads on this SSH host"),
                }
            }
            ClientRequest::ListProjectDirectory { .. } | ClientRequest::ReadProjectFile { .. } => {
                forward_project_command(&state, &project, request)
            }
            ClientRequest::WriteProjectFile { .. } => protocol_error(
                "remote_source_editing_not_supported",
                "remote project files are read-only in the desktop file browser",
            ),
            _ => protocol_error("unsupported_request", "not a project file request"),
        };
    }
    match request {
        ClientRequest::ListProjectDirectory { relative_path, .. } => {
            list_project_directory(state, project_id, &relative_path)
        }
        ClientRequest::ReadProjectContext {relative_path,max_bytes,..} => read_project_context(state,project_id,&relative_path,max_bytes),
        ClientRequest::ReadProjectFile { relative_path, .. } => {
            read_project_file(state, project_id, &relative_path)
        }
        ClientRequest::WriteProjectFile {
            relative_path,
            expected_revision,
            content,
            ..
        } => write_project_file(
            state,
            project_id,
            &relative_path,
            expected_revision.as_deref(),
            &content,
        ),
        _ => protocol_error("unsupported_request", "not a project file request"),
    }
}

fn open_project_terminal_for_target(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
    columns: u16,
    rows: u16,
) -> ServerResponse {
    let Some(project) = project_by_id(&state, project_id) else {
        return protocol_error("project_not_found", "project was not found");
    };
    if !project.is_remote() {
        return open_project_terminal(state, project_id, columns, rows);
    }
    let Some(alias) = ssh_remote::remote_alias(&project).map(str::to_owned) else {
        return protocol_error(
            "wrong_execution_target",
            "remote project has no SSH host alias",
        );
    };
    ensure_remote_event_subscription(&state, &alias);
    let connections = state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .remote_connections
        .clone();
    if !connections.wait_for_terminal_events(&alias) {
        return protocol_error("terminal_events_connecting", "The remote output connection is still starting. Reconnect before opening a shell.");
    }
    state.lock().unwrap().begin_terminal_attachment(&alias);
    let response = connections.request(
        &alias,
        ClientRequest::OpenProjectTerminal {
            project_id,
            columns,
            rows,
        },
    );
    let response = match response {
        Ok(ServerResponse::ProjectTerminal(t)) if t.project_id != project_id => {
            Ok(protocol_error("terminal_identity_mismatch", "The remote runtime returned a terminal for another project."))
        }
        other => other,
    };
    let descriptor = match &response { Ok(ServerResponse::ProjectTerminal(t)) => Some(t), _ => None };
    state.lock().unwrap().finish_terminal_attachment(&alias, descriptor);
    response.unwrap_or_else(|error| protocol_error("remote_unavailable", error.to_string()))
}

fn write_project_terminal_for_target(
    state: Arc<Mutex<RuntimeState>>,
    terminal_id: Uuid,
    data: Vec<u8>,
    expires_at_ms: Option<i64>,
) -> ServerResponse {
    let remote = {
        let state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        state
            .remote_terminal_hosts
            .get(&terminal_id)
            .cloned()
            .map(|alias| (alias, state.remote_connections.clone()))
    };
    if let Some((alias, connections)) = remote {
        return connections
            .request(
                &alias,
                ClientRequest::WriteProjectTerminal { terminal_id, data, expires_at_ms },
            )
            .unwrap_or_else(|error| protocol_error("remote_unavailable", error.to_string()));
    }
    write_project_terminal(state, terminal_id, data, expires_at_ms)
}

fn resize_project_terminal_for_target(
    state: Arc<Mutex<RuntimeState>>,
    terminal_id: Uuid,
    columns: u16,
    rows: u16,
) -> ServerResponse {
    let remote = {
        let state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        state
            .remote_terminal_hosts
            .get(&terminal_id)
            .cloned()
            .map(|alias| (alias, state.remote_connections.clone()))
    };
    if let Some((alias, connections)) = remote {
        return connections
            .request(
                &alias,
                ClientRequest::ResizeProjectTerminal {
                    terminal_id,
                    columns,
                    rows,
                },
            )
            .unwrap_or_else(|error| protocol_error("remote_unavailable", error.to_string()));
    }
    resize_project_terminal(state, terminal_id, columns, rows)
}

fn close_project_terminal_for_target(
    state: Arc<Mutex<RuntimeState>>,
    terminal_id: Uuid,
) -> ServerResponse {
    let remote = {
        let state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        state
            .remote_terminal_hosts
            .get(&terminal_id).cloned()
            .map(|alias| (alias, state.remote_connections.clone()))
    };
    if let Some((alias, connections)) = remote {
        let response = connections.request(&alias, ClientRequest::CloseProjectTerminal { terminal_id })
            .unwrap_or_else(|error| protocol_error("remote_unavailable", error.to_string()));
        if matches!(response, ServerResponse::Accepted) {
            let mut locked = state.lock().unwrap();
            if locked.remote_terminal_hosts.remove(&terminal_id).is_some() {
                locked.remote_terminal_by_project.retain(|_, id| *id != terminal_id);
                locked.broadcast(ServerEvent::ProjectTerminalExited { terminal_id });
            }
        }
        return response;
    }
    close_project_terminal(state, terminal_id)
}

fn setup_terminal_request_for_target(
    state: Arc<Mutex<RuntimeState>>,
    terminal_id: Uuid,
    request: ClientRequest,
) -> ServerResponse {
    let remote = {
        let state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        state
            .remote_terminal_hosts
            .get(&terminal_id)
            .cloned()
            .map(|alias| (alias, state.remote_connections.clone()))
    };
    if let Some((alias, connections)) = remote {
        let closing = matches!(request, ClientRequest::CloseSetupTerminal { .. });
        let response = connections
            .request(&alias, request)
            .unwrap_or_else(|error| protocol_error("remote_unavailable", error.to_string()));
        if closing && matches!(response, ServerResponse::Accepted) {
            state
                .lock()
                .expect("runtime state lock should not be poisoned")
                .remote_terminal_hosts
                .remove(&terminal_id);
        }
        return response;
    }
    match request {
        ClientRequest::WriteSetupTerminal { data, .. } => {
            write_setup_terminal(state, terminal_id, data)
        }
        ClientRequest::ResizeSetupTerminal { columns, rows, .. } => {
            resize_setup_terminal(state, terminal_id, columns, rows)
        }
        ClientRequest::TakeSetupTerminalOutput { .. } => {
            take_setup_terminal_output(state, terminal_id)
        }
        ClientRequest::CloseSetupTerminal { .. } => close_setup_terminal(state, terminal_id),
        _ => protocol_error("unsupported_request", "not a setup terminal request"),
    }
}

fn open_codex_authentication(
    state: Arc<Mutex<RuntimeState>>,
    columns: u16,
    rows: u16,
) -> ServerResponse {
    let binary = active_codex_binary(&state).or_else(|| {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join(".local/bin/codex"))
            .filter(|path| path.is_file())
            .map(|path| path.to_string_lossy().into_owned())
    });
    let Some(binary) = binary else {
        return protocol_error("codex_missing", "Codex is not installed on this machine");
    };
    let mut command = CommandBuilder::new(binary);
    command.arg("login");
    command.env("TERM", "xterm-256color");
    open_setup_command(state, command, "codex_authentication", columns, rows)
}

fn open_codex_sandbox_setup(
    state: Arc<Mutex<RuntimeState>>,
    columns: u16,
    rows: u16,
) -> ServerResponse {
    if std::env::consts::OS != "linux" {
        return protocol_error(
            "codex_sandbox_setup_unsupported",
            "Codex sandbox setup is only required on Linux",
        );
    }
    const SCRIPT: &str = r#"set -eu
. /etc/os-release 2>/dev/null || true
run_as_root() {
  if [ "$(id -u)" = 0 ]; then
    "$@"
  else
    command -v sudo >/dev/null 2>&1 || { echo 'This host requires an administrator to install the Codex sandbox prerequisites.' >&2; exit 74; }
    sudo "$@"
  fi
}
if [ "$(id -u)" != 0 ]; then
  command -v sudo >/dev/null 2>&1 || { echo 'This host requires an administrator to install the Codex sandbox prerequisites.' >&2; exit 74; }
  sudo -v
fi
case "${ID:-}" in
  ubuntu|debian)
    run_as_root apt-get update
    run_as_root apt-get install -y bubblewrap
    if [ "${ID:-}" = ubuntu ] && [ "${VERSION_ID:-}" = 24.04 ] && [ -r /proc/sys/kernel/apparmor_restrict_unprivileged_userns ] && [ "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns)" = 1 ]; then
      run_as_root apt-get install -y apparmor-profiles apparmor-utils
      source_profile=/usr/share/apparmor/extra-profiles/bwrap-userns-restrict
      [ -r "$source_profile" ] || { echo 'Ubuntu bubblewrap AppArmor profile is unavailable.' >&2; exit 73; }
      run_as_root install -m 0644 "$source_profile" /etc/apparmor.d/bwrap-userns-restrict
      run_as_root apparmor_parser -r /etc/apparmor.d/bwrap-userns-restrict
    fi
    ;;
  fedora)
    run_as_root dnf install -y bubblewrap
    ;;
  *)
    echo 'Automatic Codex sandbox setup is unavailable for this Linux distribution.' >&2
    exit 72
    ;;
esac
codex_binary=$(command -v codex 2>/dev/null || true)
[ -n "$codex_binary" ] || codex_binary="$HOME/.local/bin/codex"
"$codex_binary" sandbox -P :workspace -C "$HOME" /bin/true
printf '\nCodex sandbox is ready.\n'
"#;
    let mut command = CommandBuilder::new("/bin/sh");
    command.args(["-c", SCRIPT]);
    command.env("TERM", "xterm-256color");
    open_setup_command(state, command, "codex_sandbox_setup", columns, rows)
}

fn open_setup_command(
    state: Arc<Mutex<RuntimeState>>,
    command: CommandBuilder,
    purpose: &str,
    columns: u16,
    rows: u16,
) -> ServerResponse {
    let pair = match native_pty_system().openpty(terminal_size(columns, rows)) {
        Ok(pair) => pair,
        Err(error) => return protocol_error("terminal_open_failed", error.to_string()),
    };
    let child = match pair.slave.spawn_command(command) {
        Ok(child) => child,
        Err(error) => return protocol_error("codex_auth_failed", error.to_string()),
    };
    drop(pair.slave);
    let writer = match pair.master.take_writer() {
        Ok(writer) => writer,
        Err(error) => return protocol_error("terminal_writer_failed", error.to_string()),
    };
    let reader = match pair.master.try_clone_reader() {
        Ok(reader) => reader,
        Err(error) => return protocol_error("terminal_reader_failed", error.to_string()),
    };
    let descriptor = SetupTerminal {
        id: Uuid::new_v4(),
        purpose: purpose.into(),
    };
    let output = Arc::new(Mutex::new(Vec::new()));
    let exited = Arc::new(AtomicBool::new(false));
    let reader_output = Arc::clone(&output);
    let reader_exited = Arc::clone(&exited);
    thread::spawn(move || {
        let mut reader = reader;
        let mut bytes = [0_u8; 8192];
        loop {
            match reader.read(&mut bytes) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    let mut output = reader_output
                        .lock()
                        .expect("setup terminal output lock poisoned");
                    output.extend_from_slice(&bytes[..count]);
                    if output.len() > 1024 * 1024 {
                        let excess = output.len() - 1024 * 1024;
                        output.drain(..excess);
                    }
                }
            }
        }
        reader_exited.store(true, Ordering::Release);
    });
    state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .setup_terminals
        .insert(
            descriptor.id,
            SetupTerminalRecord {
                master: Arc::new(Mutex::new(pair.master)),
                writer: Arc::new(Mutex::new(writer)),
                child,
                output,
                exited,
            },
        );
    ServerResponse::SetupTerminal(descriptor)
}

fn write_setup_terminal(
    state: Arc<Mutex<RuntimeState>>,
    terminal_id: Uuid,
    data: Vec<u8>,
) -> ServerResponse {
    let writer = state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .setup_terminals
        .get(&terminal_id)
        .map(|record| Arc::clone(&record.writer));
    let Some(writer) = writer else {
        return protocol_error("terminal_not_found", "setup terminal was not found");
    };
    match writer
        .lock()
        .expect("setup terminal writer lock poisoned")
        .write_all(&data)
    {
        Ok(()) => ServerResponse::Accepted,
        Err(error) => protocol_error("terminal_write_failed", error.to_string()),
    }
}

fn resize_setup_terminal(
    state: Arc<Mutex<RuntimeState>>,
    terminal_id: Uuid,
    columns: u16,
    rows: u16,
) -> ServerResponse {
    let master = state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .setup_terminals
        .get(&terminal_id)
        .map(|record| Arc::clone(&record.master));
    let Some(master) = master else {
        return protocol_error("terminal_not_found", "setup terminal was not found");
    };
    match master
        .lock()
        .expect("setup terminal master lock poisoned")
        .resize(terminal_size(columns, rows))
    {
        Ok(()) => ServerResponse::Accepted,
        Err(error) => protocol_error("terminal_resize_failed", error.to_string()),
    }
}

fn take_setup_terminal_output(
    state: Arc<Mutex<RuntimeState>>,
    terminal_id: Uuid,
) -> ServerResponse {
    let values = state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .setup_terminals
        .get(&terminal_id)
        .map(|record| (Arc::clone(&record.output), Arc::clone(&record.exited)));
    let Some((output, exited)) = values else {
        return protocol_error("terminal_not_found", "setup terminal was not found");
    };
    let data = std::mem::take(&mut *output.lock().expect("setup terminal output lock poisoned"));
    ServerResponse::SetupTerminalOutput(SetupTerminalOutput {
        terminal_id,
        data,
        exited: exited.load(Ordering::Acquire),
    })
}

fn close_setup_terminal(state: Arc<Mutex<RuntimeState>>, terminal_id: Uuid) -> ServerResponse {
    let terminal = state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .setup_terminals
        .remove(&terminal_id);
    if let Some(mut terminal) = terminal {
        let _ = terminal.child.kill();
    }
    ServerResponse::Accepted
}

fn delete_project_for_target(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
) -> ServerResponse {
    let Some(project) = project_by_id(&state, project_id) else {
        return protocol_error("project_not_found", "project was not found");
    };
    if project.is_remote() {
        let response = forward_project_command(
            &state,
            &project,
            ClientRequest::DeleteProject { project_id },
        );
        if !matches!(response, ServerResponse::Accepted) {
            return response;
        }
        let mut state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        if let Err(error) = state.store.delete_project(project_id) {
            return protocol_error("project_delete_failed", error.to_string());
        }
        let agent_ids = state
            .agents
            .values()
            .filter_map(|record| (record.run.project_id == project_id).then_some(record.run.id))
            .collect::<HashSet<_>>();
        state.agents.retain(|id, _| !agent_ids.contains(id));
        state
            .remote_agent_hosts
            .retain(|id, _| !agent_ids.contains(id));
        state.attention.retain(|item| {
            item.project_id != Some(project_id)
                && item.agent_id.is_none_or(|id| !agent_ids.contains(&id))
        });
        state
            .projects
            .retain(|_, candidate| candidate.id != project_id);
        state.tasks.retain(|_,t|t.project_id != project_id);
        state.releases.retain(|_, r| r.project_id != project_id);
        state.broadcast(ServerEvent::ProjectDeleted { project_id });
        return ServerResponse::Accepted;
    }
    delete_project(state, project_id)
}

fn create_remote_project(
    state: Arc<Mutex<RuntimeState>>,
    alias: String,
    name: String,
    remote_root: String,
    git_policy: ProjectGitPolicy,
) -> ServerResponse {
    let connections = state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .remote_connections
        .clone();
    let machine_id = match connections.request(&alias, ClientRequest::HostIdentityStatus) {
        Ok(ServerResponse::HostIdentity(status)) => Some(status.installation_id),
        Ok(ServerResponse::Error(error)) => return ServerResponse::Error(error),
        Ok(_) => None,
        Err(error) => return protocol_error("remote_unavailable", error.to_string()),
    };
    let Some(machine_id) = machine_id else {
        return protocol_error(
            "remote_identity_failed",
            "The remote daemon did not provide a stable machine identity.",
        );
    };
    let project = match ssh_remote::create_remote_project(
        &connections,
        &alias,
        machine_id,
        name,
        remote_root,
        git_policy,
    ) {
        Ok(project) => project,
        Err(error) => return protocol_error("remote_project_failed", error.to_string()),
    };
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    if state.projects.values().any(|existing| {
        existing.id == project.id && ssh_remote::remote_alias(existing) != Some(alias.as_str())
    }) {
        return protocol_error(
            "project_target_conflict",
            "This project identity is already registered on a different execution target",
        );
    }
    if let Err(error) = state.store.upsert_project(&project) {
        return protocol_error("project_store_failed", error.to_string());
    }
    state.projects.insert(project.root_key(), project.clone());
    state.broadcast(ServerEvent::ProjectChanged(project.clone()));
    ssh_remote::observe("remote_project_added", &alias, None);
    ServerResponse::ProjectCreated(project)
}

fn cache_remote_agent(
    state: &Arc<Mutex<RuntimeState>>,
    alias: &str,
    project: &Project,
    run: &AgentRun,
) -> bool {
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    if run.project_id != project.id
        || state
            .agents
            .get(&run.id)
            .is_some_and(|existing| existing.run.project_id != run.project_id)
    {
        return false;
    }
    state.remote_agent_hosts.insert(run.id, alias.to_owned());
    state.agents.insert(
        run.id,
        AgentRecord {
            run: run.clone(),
            project_root: project.root.clone(),
            messages: Vec::new(),
            terminal_failure: None,
        },
    );
    state.broadcast(ServerEvent::AgentChanged(run.clone()));
    true
}

fn forward_remote_start(
    state: Arc<Mutex<RuntimeState>>,
    project: Project,
    _project_name: String,
    _project_root: String,
    prompt: String,
    _mode: CodexLaunchMode,
    execution_profile: AgentExecutionProfile,
) -> ServerResponse {
    let Some(alias) = ssh_remote::remote_alias(&project).map(str::to_owned) else {
        return protocol_error("wrong_execution_target", "project is not remote");
    };
    ensure_remote_event_subscription(&state, &alias);
    let request = ClientRequest::StartRemoteCodexAppServerSession {
        project_id: project.id,
        project_name: project.name.clone(),
        project_root: project.root.to_string_lossy().into_owned(),
        prompt,
        execution_profile,
    };
    match remote_writer_request(&state, &project, request) {
        ServerResponse::AgentStarted(run) => {
            if !cache_remote_agent(&state, &alias, &project, &run) {
                return protocol_error(
                    "agent_target_conflict",
                    "Agent identity belongs to another project; the remote result was not attached",
                );
            }
            ServerResponse::AgentStarted(run)
        }
        response => response,
    }
}

fn forward_remote_resume(
    state: Arc<Mutex<RuntimeState>>,
    project: Project,
    _project_name: String,
    _project_root: String,
    thread_id: String,
    prompt: String,
    execution_profile: AgentExecutionProfile,
) -> ServerResponse {
    let Some(alias) = ssh_remote::remote_alias(&project).map(str::to_owned) else {
        return protocol_error("wrong_execution_target", "project is not remote");
    };
    ensure_remote_event_subscription(&state, &alias);
    let request = ClientRequest::ResumeRemoteCodexAppServerSession {
        project_id: project.id,
        project_name: project.name.clone(),
        project_root: project.root.to_string_lossy().into_owned(),
        thread_id,
        prompt,
        execution_profile,
    };
    match remote_writer_request(&state, &project, request) {
        ServerResponse::AgentStarted(run) => {
            if !cache_remote_agent(&state, &alias, &project, &run) {
                return protocol_error(
                    "agent_target_conflict",
                    "Agent identity belongs to another project; the remote result was not attached",
                );
            }
            ServerResponse::AgentStarted(run)
        }
        response => response,
    }
}

fn remote_agent_connection(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
) -> Option<(String, ssh_remote::RemoteConnectionManager)> {
    let guard = state.lock().unwrap();
    let project_id = guard.agents.get(&agent_id)?.run.project_id;
    let project = guard
        .projects
        .values()
        .find(|project| project.id == project_id)?;
    Some((
        ssh_remote::remote_alias(project)?.to_owned(),
        guard.remote_connections.clone(),
    ))
}

#[cfg(test)]
fn forward_or_prompt_agent(
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    prompt: String,
    execution_profile: AgentExecutionProfile,
) -> ServerResponse {
    forward_or_prompt_agent_with_options(state, agent_id, prompt, execution_profile, Default::default())
}

fn forward_or_prompt_agent_with_options(
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    prompt: String,
    execution_profile: AgentExecutionProfile,
    turn_options: ditch_core::tool_integrations::TurnOptions,
) -> ServerResponse {
    if turn_options.required_context.is_some() {
        return edition::required_turn(state, None, Some(agent_id), prompt, execution_profile, turn_options);
    }
    let remote = remote_agent_connection(&state, agent_id);
    let Some((alias, _connections)) = remote else {
        return prompt_app_server_agent_with_options(state, agent_id, prompt, execution_profile, turn_options);
    };
    ensure_remote_event_subscription(&state, &alias);
    let project = { let locked=state.lock().expect("runtime lock poisoned"); locked.agents.get(&agent_id).and_then(|r|locked.projects.values().find(|p|p.id == r.run.project_id)).cloned() };
    let Some(project)=project else { return protocol_error("project_not_found","Project unavailable"); };
    remote_writer_request(&state,&project,ClientRequest::PromptRemoteCodexAppServerAgent { agent_id,prompt,execution_profile })
}

fn forward_or_stop_agent(
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    force: bool,
) -> ServerResponse {
    let remote = remote_agent_connection(&state, agent_id);
    let Some((alias, connections)) = remote else {
        return if force {
            force_kill_agent(state, agent_id)
        } else {
            stop_agent(state, agent_id)
        };
    };
    let request = if force {
        ClientRequest::ForceKillAgent { agent_id }
    } else {
        ClientRequest::StopAgent { agent_id }
    };
    match connections.request(&alias, request) {
        Ok(response) => response,
        Err(error) => protocol_error("remote_unavailable", error.to_string()),
    }
}

fn forward_or_agent_action(
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    request: ClientRequest,
) -> ServerResponse {
    let remote = remote_agent_connection(&state, agent_id);
    if let Some((alias, connections)) = remote {
        return connections
            .request(&alias, request)
            .unwrap_or_else(|error| protocol_error("remote_unavailable", error.to_string()));
    }
    match request {
        ClientRequest::DeleteAgent { .. } => delete_agent(state, agent_id),
        ClientRequest::RenameAgent { title, .. } => rename_agent(state, agent_id, title),
        _ => protocol_error("unsupported_request", "not an agent action"),
    }
}

fn mark_attention_read_for_targets(
    state: Arc<Mutex<RuntimeState>>,
    requested: Option<Vec<Uuid>>,
) -> ServerResponse {
    let (by_host, local_ids, connections) = {
        let state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        let selected = requested
            .clone()
            .unwrap_or_else(|| state.attention.iter().map(|item| item.id).collect());
        let mut by_host: HashMap<String, Vec<Uuid>> = HashMap::new();
        let mut local = Vec::new();
        for id in selected {
            if let Some(host) = state.remote_attention_hosts.get(&id) {
                by_host.entry(host.clone()).or_default().push(id);
            } else {
                local.push(id);
            }
        }
        (by_host, local, state.remote_connections.clone())
    };
    for (alias, ids) in by_host {
        let request = if requested.is_none() {
            ClientRequest::MarkAllAttentionRead
        } else {
            ClientRequest::MarkAttentionRead { attention_ids: ids }
        };
        match connections.request(&alias, request) {
            Ok(ServerResponse::Accepted) => {}
            Ok(ServerResponse::Error(error)) => return ServerResponse::Error(error),
            Ok(_) => {
                return protocol_error("remote_protocol_error", "unexpected attention response");
            }
            Err(error) => return protocol_error("remote_unavailable", error.to_string()),
        }
    }
    if local_ids.is_empty() {
        ServerResponse::Accepted
    } else {
        mark_attention_read(state, Some(&local_ids))
    }
}

fn check_remote_project(state: Arc<Mutex<RuntimeState>>, project_id: ProjectId) -> ServerResponse {
    let Some(project) = project_by_id(&state, project_id) else {
        return protocol_error("project_not_found", "project was not found");
    };
    let Some(alias) = ssh_remote::remote_alias(&project) else {
        return protocol_error("wrong_execution_target", "project is local");
    };
    let connections = state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .remote_connections
        .clone();
    match connections.request(alias, ClientRequest::Snapshot) {
        Ok(ServerResponse::Snapshot(snapshot))
            if snapshot
                .projects
                .iter()
                .any(|remote| remote.id == project_id) =>
        {
            ServerResponse::Accepted
        }
        Ok(ServerResponse::Snapshot(_)) => protocol_error(
            "remote_project_missing",
            "The remote daemon no longer has this project registration.",
        ),
        Ok(ServerResponse::Error(error)) => ServerResponse::Error(error),
        Ok(_) => protocol_error(
            "remote_protocol_error",
            "remote daemon returned an unexpected response",
        ),
        Err(error) => protocol_error("remote_unavailable", error.to_string()),
    }
}

fn list_filesystem_directory(absolute_path: &str) -> ServerResponse {
    let path = Path::new(absolute_path);
    if !path.is_absolute() || absolute_path.len() > 4096 || absolute_path.contains('\0') {
        return protocol_error(
            "invalid_remote_path",
            "path must be an absolute directory path",
        );
    }
    let path = match path.canonicalize() {
        Ok(path) if path.is_dir() => path,
        Ok(_) => return protocol_error("not_a_directory", "path is not a directory"),
        Err(error) => return protocol_error("directory_read_failed", error.to_string()),
    };
    let mut entries = match fs::read_dir(&path) {
        Ok(entries) => entries
            .flatten()
            .take(20_000)
            .filter_map(|entry| {
                let path = entry.path();
                let link_metadata = fs::symlink_metadata(&path).ok()?;
                let metadata = fs::metadata(&path).ok()?;
                if !metadata.is_dir() {
                    return None;
                }
                Some(ditch_protocol::RemoteDirectoryEntry {
                    name: entry
                        .file_name()
                        .to_string_lossy()
                        .chars()
                        .take(1024)
                        .collect(),
                    absolute_path: path.to_string_lossy().chars().take(4096).collect(),
                    is_directory: true,
                    is_symlink: link_metadata.file_type().is_symlink(),
                })
            })
            .collect::<Vec<_>>(),
        Err(error) => return protocol_error("directory_read_failed", error.to_string()),
    };
    entries.sort_by_key(|entry| entry.name.to_lowercase());
    ServerResponse::RemoteDirectory(ditch_protocol::RemoteDirectory {
        ssh_host_alias: String::new(),
        absolute_path: path.to_string_lossy().into_owned(),
        parent_path: path
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned()),
        entries,
    })
}

fn shutdown_runtime(state: Arc<Mutex<RuntimeState>>) -> ServerResponse {
    tool_integrations::revoke_all();
    tool_integrations::native::revoke_and_drain();
    let socket_path = {
        let mut state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        edition::shutdown(&mut state);
        for control in state.acceptance_controls.values(){control.cancel.store(true,Ordering::Release);let _=control.wake.send(());}

        let children = std::mem::take(&mut state.children);
        for child in children.values() {
            signal_process_group(child.process_group_id, libc::SIGKILL);
            let _ = child
                .child
                .lock()
                .expect("child lock should not be poisoned")
                .kill();
        }
        let mut changed = Vec::new();
        for record in state.agents.values_mut() {
            if matches!(
                record.run.state,
                AgentState::Starting
                    | AgentState::Working
                    | AgentState::Stopping
                    | AgentState::AwaitingApproval
                    | AgentState::Blocked
            ) {
                record.run.state = AgentState::Interrupted;
                record.run.last_visible_action = Some("Runtime stopped by user".to_owned());
                record.run.updated_at = Utc::now();
                changed.push(record.run.id);
            }
        }
        for agent_id in changed {
            state.persist_agent(agent_id);
        }
        state.paths.socket_path.clone()
    };

    thread::spawn(move || {
        thread::sleep(std::time::Duration::from_millis(100));
        let _ = fs::remove_file(socket_path);
        std::process::exit(0);
    });

    ServerResponse::Accepted
}

fn list_agent_models(
    state: Arc<Mutex<RuntimeState>>,
    provider: AgentProvider,
    project_id: Option<ProjectId>,
) -> ServerResponse {
    if provider != AgentProvider::Codex {
        return ServerResponse::AgentModels(Vec::new());
    }
    let cwd = match project_id {
        Some(id) => match project_by_id(&state, id) {
            Some(project) => project.root,
            None => {
                return protocol_error("project_not_found", "The selected project no longer exists");
            }
        },
        None => match std::env::current_dir() {
            Ok(cwd) => cwd,
            Err(error) => return protocol_error("codex_models_failed", error.to_string()),
        },
    };
    let Some(binary) = active_codex_binary(&state) else {
        return protocol_error(
            "codex_not_found",
            "No working Codex CLI installation was found for this user",
        );
    };
    let home = state.lock().unwrap().codex_home.clone();
    match discover_codex_models(&binary, &cwd, home.as_deref()) {
        Ok(models) => ServerResponse::AgentModels(models),
        Err(error) => protocol_error("codex_models_failed", error.to_string()),
    }
}

fn terminal_size(columns: u16, rows: u16) -> PtySize {
    PtySize {
        cols: columns.clamp(2, 500),
        rows: rows.clamp(2, 300),
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn open_project_terminal(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
    columns: u16,
    rows: u16,
) -> ServerResponse {
    // Reserve creation per project without holding the runtime lock during spawn.
    let project_root = {
        let mut locked = state.lock().unwrap();
        locked.reap_project_terminals();
        let Some(project) = locked.projects.values().find(|p| p.id == project_id) else {
            return protocol_error("project_not_found", "The selected project no longer exists");
        };
        let root = project.root.clone();
        if locked.terminal_by_project.get(&project_id).and_then(|id| locked.terminals.get(id))
            .is_some_and(|t| t.output_done.load(Ordering::Acquire)) {
            return protocol_error("terminal_output_unavailable", "The existing shell's output ended. Reconnect to inspect it, or explicitly Restart Terminal.");
        }
        if let Some(existing) = locked.terminal_by_project.get(&project_id).and_then(|id| locked.terminals.get(id)).map(|t| t.descriptor.clone()) {
            // A fresh view has no historical output. This is not a gap in an
            // attached stream and must not invalidate other attached views.
            return ServerResponse::ProjectTerminal(existing);
        }
        if !locked.terminal_opening.insert(project_id) {
            return protocol_error("terminal_opening", "The project shell is already opening. Retry shortly.");
        }
        root
    };
    struct Opening(Arc<Mutex<RuntimeState>>, ProjectId);
    impl Drop for Opening {
        fn drop(&mut self) { self.0.lock().unwrap().terminal_opening.remove(&self.1); }
    }
    let _opening = Opening(state.clone(), project_id);
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_owned());
    let pair = match native_pty_system().openpty(terminal_size(columns, rows)) {
        Ok(pair) => pair,
        Err(error) => return protocol_error("terminal_open_failed", error.to_string()),
    };
    let writer = match pair.master.as_raw_fd().ok_or_else(|| io::Error::other("PTY has no Unix descriptor"))
        .and_then(project_terminal_io::Writer::new) {
        Ok(writer) => Arc::new(writer),
        Err(error) => return protocol_error("terminal_writer_failed", error.to_string()),
    };
    let mut reader = match writer.reader() {
        Ok(reader) => reader,
        Err(error) => return protocol_error("terminal_reader_failed", error.to_string()),
    };
    let mut command = CommandBuilder::new(&shell);
    command.arg("-l");
    command.cwd(&project_root);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    let child = match pair.slave.spawn_command(command) {
        Ok(child) => child,
        Err(error) => return protocol_error("terminal_spawn_failed", error.to_string()),
    };
    drop(pair.slave);
    let terminal = ProjectTerminal { id: Uuid::new_v4(), project_id, shell };
    let terminal_id = terminal.id;
    let output_done = Arc::new(AtomicBool::new(false));
    {
        let mut locked = state.lock().unwrap();
        locked.terminal_by_project.insert(project_id, terminal_id);
        locked.terminals.insert(terminal_id, ProjectTerminalRecord {
            descriptor: terminal.clone(),
            master: Arc::new(Mutex::new(pair.master)),
            writer,
            output_done: output_done.clone(),
            child,
        });
    }
    thread::spawn(move || {
        let mut buffer = [0_u8; 8192];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(bytes) => {
                    let mut locked = state.lock().unwrap();
                    if !locked.terminals.contains_key(&terminal_id) { break; }
                    locked.broadcast(ServerEvent::ProjectTerminalOutput { terminal_id, data: buffer[..bytes].to_vec() });
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if !state.lock().unwrap().terminals.contains_key(&terminal_id) { break; }
                    use std::os::fd::AsRawFd;
                    let mut descriptor = libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                    unsafe { libc::poll(&mut descriptor, 1, 100); }
                }
                Err(error) => {
                    // Linux PTYs report EIO when their slave closes.
                    if error.raw_os_error() != Some(libc::EIO) {
                        eprintln!("terminal_reader terminal={terminal_id} error_kind={:?}", error.kind());
                    }
                    break;
                }
            }
        }
        output_done.store(true, Ordering::Release);
        let mut reported = false;
        loop {
            let mut locked = state.lock().unwrap();
            let Some(terminal) = locked.terminals.get_mut(&terminal_id) else { break; };
            if matches!(terminal.child.try_wait(), Ok(Some(_))) {
                locked.remove_project_terminal(terminal_id);
                break;
            }
            if !reported {
                terminal.writer.suspend();
                locked.broadcast(ServerEvent::ProjectTerminalFailed { terminal_id });
                reported = true;
            }
            drop(locked);
            // Retain authority over a still-running shell after an I/O failure.
            // Only explicit close/restart may terminate its work.
            thread::sleep(Duration::from_millis(100));
        }
    });
    ServerResponse::ProjectTerminal(terminal)
}

fn write_project_terminal(
    state: Arc<Mutex<RuntimeState>>,
    terminal_id: Uuid,
    data: Vec<u8>,
    expires_at_ms: Option<i64>,
) -> ServerResponse {
    let writer = state.lock().unwrap().terminals.get(&terminal_id).map(|t| t.writer.clone());
    let Some(writer) = writer else {
        return protocol_error("terminal_not_found", "The terminal session is no longer active");
    };
    let remaining = expires_at_ms.map(|until| until.saturating_sub(Utc::now().timestamp_millis())).unwrap_or(2000);
    if remaining <= 0 { return protocol_error("terminal_write_expired", "Input expired before dispatch; it was not sent"); }
    let deadline = Instant::now() + Duration::from_millis(remaining as u64).min(project_terminal_io::WRITE_TIMEOUT);
    let start = Instant::now();
    match writer.write(&data, deadline) {
        Ok(()) => ServerResponse::Accepted,
        Err(code) => {
            eprintln!("terminal_write terminal={terminal_id} elapsed_ms={} outcome={code}", start.elapsed().as_millis());
            protocol_error(code, "Terminal input stopped. Reconnect and check the shell before resuming; input will not be replayed.")
        }
    }
}

fn resize_project_terminal(
    state: Arc<Mutex<RuntimeState>>,
    terminal_id: uuid::Uuid,
    columns: u16,
    rows: u16,
) -> ServerResponse {
    let master = {
        let state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        state
            .terminals
            .get(&terminal_id)
            .map(|record| Arc::clone(&record.master))
    };
    let Some(master) = master else {
        return protocol_error(
            "terminal_not_found",
            "The terminal session is no longer active",
        );
    };
    match master
        .lock()
        .expect("terminal master lock should not be poisoned")
        .resize(terminal_size(columns, rows))
    {
        Ok(()) => ServerResponse::Accepted,
        Err(error) => protocol_error("terminal_resize_failed", error.to_string()),
    }
}

fn close_project_terminal(state: Arc<Mutex<RuntimeState>>, terminal_id: Uuid) -> ServerResponse {
    match close_project_terminal_sessions(&state, &[terminal_id]) {
        Ok(()) => ServerResponse::Accepted,
        Err(error) => protocol_error("terminal_close_failed", error.to_string()),
    }
}

fn project_terminal_status_for_target(state: Arc<Mutex<RuntimeState>>, project_id: ProjectId) -> ServerResponse {
    let Some(project) = project_by_id(&state, project_id) else {
        return protocol_error("project_not_found", "The selected project no longer exists");
    };
    if let Some(alias) = ssh_remote::remote_alias(&project) {
        state.lock().unwrap().begin_terminal_attachment(alias);
        ensure_remote_event_subscription(&state, alias);
        let connections = state.lock().unwrap().remote_connections.clone();
        if !connections.wait_for_terminal_events(alias) {
            state.lock().unwrap().finish_terminal_attachment(alias, None);
            return protocol_error("terminal_events_connecting", "The remote output connection is still reconnecting. Retry shortly.");
        }
        let response = match connections.request(alias, ClientRequest::GetProjectTerminalStatus { project_id }) {
            Ok(ServerResponse::ProjectTerminalStatus { terminal: Some(ref t), .. }) if t.project_id != project_id => {
                Ok(protocol_error("terminal_identity_mismatch", "The remote runtime returned a terminal for another project."))
            }
            other => other,
        };
        let descriptor = match &response {
            Ok(ServerResponse::ProjectTerminalStatus { terminal, .. }) => terminal.as_ref(), _ => None
        };
        {
            let mut locked = state.lock().unwrap();
            if matches!(&response, Ok(ServerResponse::ProjectTerminalStatus { terminal: None, .. })) {
                if let Some(old) = locked.remote_terminal_by_project.remove(&project_id) {
                    locked.remote_terminal_hosts.remove(&old);
                }
            }
            locked.finish_terminal_attachment(alias, descriptor);
        }
        return response.unwrap_or_else(|e| protocol_error("remote_unavailable", e.to_string()));
    }
    let mut locked = state.lock().unwrap();
    locked.reap_project_terminals();
    let terminal = locked.terminal_by_project.get(&project_id).and_then(|id| locked.terminals.get(id));
    ServerResponse::ProjectTerminalStatus {
        terminal: terminal.map(|t| t.descriptor.clone()),
        input_suspended: terminal.is_some_and(|t| t.writer.suspended()),
        output_available: terminal.is_some_and(|t| !t.output_done.load(Ordering::Acquire)),
    }
}

fn resume_project_terminal_for_target(state: Arc<Mutex<RuntimeState>>, terminal_id: Uuid) -> ServerResponse {
    let (remote, connections, writer) = {
        let locked = state.lock().unwrap();
        if locked.terminal_closing.contains(&terminal_id) {
            return protocol_error("terminal_busy", "Terminal cleanup is still completing.");
        }
        if locked.terminals.get(&terminal_id).is_some_and(|t| t.output_done.load(Ordering::Acquire)) {
            return protocol_error("terminal_output_unavailable", "The shell output stream ended. Restart Terminal to replace it.");
        }
        (locked.remote_terminal_hosts.get(&terminal_id).cloned(), locked.remote_connections.clone(),
         locked.terminals.get(&terminal_id).map(|t| t.writer.clone()))
    };
    if let Some(alias) = remote {
        return connections.request(&alias, ClientRequest::ResumeProjectTerminalInput { terminal_id })
            .unwrap_or_else(|e| protocol_error("remote_unavailable", e.to_string()));
    }
    match writer.map(|w| w.resume()) {
        Some(Ok(())) => ServerResponse::Accepted,
        Some(Err(code)) => protocol_error(code, "The previous write has not finished. Retry shortly."),
        None => protocol_error("terminal_not_found", "The terminal session is no longer active"),
    }
}

fn discover_codex_models(
    binary: &str,
    cwd: &Path,
    home: Option<&Path>,
) -> io::Result<Vec<AgentModel>> {
    let mut client = app_server_client::Client::open(binary, cwd, home, None)?;
    let mut models = Vec::new();
    let mut cursor: Option<String> = None;
    let mut seen_cursors = HashSet::new();
    loop {
        let result = client.call(
            "model/list",
            serde_json::json!({"limit":100,"includeHidden":false,"cursor":cursor}),
        )?;
        for item in result
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let efforts = item
                .get("supportedReasoningEfforts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|entry| entry.get("reasoningEffort").and_then(Value::as_str))
                .map(str::to_owned)
                .collect();
            models.push(AgentModel {
                id: id.to_owned(),
                display_name: item
                    .get("displayName")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .to_owned(),
                is_default: item
                    .get("isDefault")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                default_reasoning_effort: item
                    .get("defaultReasoningEffort")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                supported_reasoning_efforts: efforts,
                context_window_tokens: item
                    .get("contextWindowTokens")
                    .or_else(|| item.get("contextWindow"))
                    .or_else(|| item.get("context_window_tokens"))
                    .and_then(|value| {
                        value
                            .as_u64()
                            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
                    }),
            });
        }
        cursor = result
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|cursor| !cursor.is_empty())
            .map(str::to_owned);
        let Some(next) = cursor.as_ref() else {
            break;
        };
        if !seen_cursors.insert(next.clone()) {
            return Err(io::Error::other(
                "Codex model discovery repeated a pagination cursor",
            ));
        }
    }
    Ok(models)
}

include!("task_runtime.rs");
include!("remote_task_handoff.rs");
include!("task_planning_runtime.rs");
include!("task_queue_runtime.rs");
#[cfg(test)]
include!("task_queue_tests.rs");
#[cfg(test)]
include!("task_planning_tests.rs");
include!("acceptance_runtime.rs");
include!("skill_runtime.rs");
include!("remote_app_server_runtime.rs");
include!("ollama_runtime.rs");

fn persist_launch_failure(
    state: &Arc<Mutex<RuntimeState>>,
    project: Project,
    mut run: AgentRun,
    user_message: AgentChatMessage,
    prompt_started: PromptClock,
    error: String,
) -> ServerResponse {
    run.state = AgentState::Failed;
    run.updated_at = Utc::now();
    run.last_visible_action = Some("Codex could not be started".to_owned());
    run.state_evidence = error.clone();
    run.finished_at = Some(run.updated_at);
    if let Some(turn_id) = user_message.turn_id {
        run.last_turn_timing = Some(prompt_started.timing(
            PromptClock::now(), turn_id, turn_id, AgentTurnOutcome::Failed,
        ));
    }
    run.resume_block_reason = run
        .native_session_id
        .is_none()
        .then_some(AgentResumeBlockReason::NoCodexThread);
    let system_message = AgentChatMessage {
        agent_id: run.id,
        id: None,
        turn_id: user_message.turn_id,
        role: AgentChatRole::System,
        text: error.clone(),
        created_at: Utc::now(),
    };
    let attention = RuntimeAttention {
        id: uuid::Uuid::new_v4(),
        kind: AttentionKind::Failed,
        agent_id: Some(run.id),
        project_id: Some(project.id),
        project_name: Some(project.name.clone()),
        agent_name: Some(agent_display_name(&run)),
        title: "Codex failed to start".to_owned(),
        body: notification_summary(&error),
        created_at: Utc::now(),
        read_at: None,
    };
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    let home = state
        .codex_home
        .as_ref()
        .map(|value| value.to_string_lossy().into_owned());
    // A linked worker may have a separate execution root. A launch failure
    // must never register that directory as the project.
    let registration = if run.task_id.is_some() {
        Ok(())
    } else {
        state.store.upsert_project(&project)
    };
    let persisted = registration.and_then(|_| {
        state.store.persist_failed_agent(
            &run,
            &user_message,
            &system_message,
            &attention,
            home.as_deref(),
        )
    });
    if let Err(store_error) = persisted {
        return protocol_error("agent_store_failed", store_error.to_string());
    }
    if run.task_id.is_none() {
        state.projects.insert(project.root_key(), project.clone());
    }
    let mut messages = state.agents.get(&run.id).map(|r| r.messages.clone()).unwrap_or_default();
    messages.extend([user_message.clone(), system_message.clone()]);
    state.agents.insert(
        run.id,
        AgentRecord {
            run: run.clone(),
            project_root: project.root.clone(),
            messages,
            terminal_failure: Some(error.clone()),
        },
    );
    state.attention.push(attention.clone());
    if run.task_id.is_none() {
        state.broadcast(ServerEvent::ProjectChanged(project));
    }
    state.broadcast(ServerEvent::AgentChanged(run));
    state.broadcast(ServerEvent::AgentMessageAppended(user_message));
    state.broadcast(ServerEvent::AgentMessageAppended(system_message));
    state.broadcast(ServerEvent::AttentionRaised(attention));
    protocol_error("codex_start_failed", error)
}

fn project_for_launch(
    state: &Arc<Mutex<RuntimeState>>,
    project_name: String,
    project_root: String,
) -> Project {
    let root = canonical_project_root(Path::new(&project_root));
    let root_key = root.to_string_lossy();
    state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .projects
        .get(root_key.as_ref())
        .cloned()
        .or_else(|| load_project_config(&root).ok())
        .unwrap_or_else(|| Project::new(project_name, root))
}

#[allow(clippy::result_large_err)]
fn verify_project_git_policy(project: &Project) -> Result<(), ServerResponse> {
    if project.git_policy == ProjectGitPolicy::AllowOutsideGit {
        return Ok(());
    }
    let is_repository = Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(&project.root)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false);
    if is_repository {
        Ok(())
    } else {
        Err(protocol_error(
            "git_repository_required",
            "This project is not inside a Git repository. Initialize Git or explicitly allow Codex outside Git.",
        ))
    }
}

fn validate_thread_project(
    state: &Arc<Mutex<RuntimeState>>,
    thread_id: &str,
    requested_root: &Path,
) -> Result<(), String> {
    let state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    let original = state
        .agents
        .values()
        .find(|record| record.run.native_session_id.as_deref() == Some(thread_id));
    match original {
        Some(record) if record.project_root != requested_root => Err(format!(
            "Codex thread {thread_id} belongs to {}, not {}. Start a new Codex session for the selected project.",
            record.project_root.display(),
            requested_root.display()
        )),
        Some(record) if record.run.origin_codex_home.as_deref() != state.codex_home.as_ref().map(|value| value.to_string_lossy()).as_deref() => Err(
            "This Codex thread was created under a different CODEX_HOME. Its history is readable, but it cannot be resumed with the current Codex account.".to_owned()
        ),
        _ => Ok(()),
    }
}

#[cfg(test)]
fn prompt_agent(
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    prompt: String,
    execution_profile: AgentExecutionProfile,
) -> ServerResponse {
    // Historical Legacy profiles remain readable. Every subsequent turn resumes
    // the saved native thread through App Server with the newly selected profile.
    prompt_app_server_agent(state, agent_id, prompt, execution_profile)
}

fn stop_agent(state: Arc<Mutex<RuntimeState>>, agent_id: AgentId) -> ServerResponse {
    if !tool_integrations::revoke(agent_id) {
        let control = state.lock().unwrap().app_server_turns.get(&agent_id).cloned();
        if let Some(control) = control { let _ = control.interrupt(); }
        return protocol_error("desktop_still_stopping", "Desktop input is still stopping. Access remains revoked; wait for native cleanup before continuing.");
    }
    let active = {
        let mut state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        if let Some(control)=state.acceptance_controls.values().find(|c|c.owner==agent_id) {control.cancel.store(true,Ordering::Release);let _=control.wake.send(());}
        let active = state.children.get(&agent_id).cloned();
        let Some(record) = state.agents.get_mut(&agent_id) else {
            return protocol_error("agent_not_found", "agent session was not found");
        };
        record.run.state = if active.is_some() {
            AgentState::Stopping
        } else {
            AgentState::Interrupted
        };
        record.run.can_stop = false;
        record.run.last_visible_action = Some(if active.is_some() {
            "Stopping Codex".to_owned()
        } else {
            "Stopped by user".to_owned()
        });
        record.run.updated_at = Utc::now();
        if active.is_none() {
            record.run.finished_at = Some(record.run.updated_at);
            record.run.resume_block_reason = record
                .run
                .native_session_id
                .is_none()
                .then_some(AgentResumeBlockReason::NoCodexThread);
        }
        let run = record.run.clone();
        state.persist_agent(agent_id);
        state.broadcast(ServerEvent::AgentChanged(run));
        active
    };

    let Some(active) = active else {
        return ServerResponse::Accepted;
    };

    if active.app_server {
        let control = state
            .lock()
            .unwrap()
            .app_server_turns
            .get(&agent_id)
            .cloned();
        if let Some(control) = control
            && control.interrupt().is_ok()
                && wait_for_run_finalization(
                    &state,
                    agent_id,
                    active.run_id,
                    Duration::from_secs(3),
                )
            {
                return ServerResponse::Accepted;
            }
    }
    signal_process(active.process_group_id, libc::SIGINT);
    let mut group_stopped = wait_for_process_group_exit(&active, STOP_INTERRUPT_GRACE);
    if !group_stopped {
        signal_process_group(active.process_group_id, libc::SIGTERM);
        group_stopped = wait_for_process_group_exit(&active, STOP_TERMINATE_GRACE);
    }
    if !group_stopped {
        signal_process_group(active.process_group_id, libc::SIGKILL);
        let _ = active
            .child
            .lock()
            .expect("child lock should not be poisoned")
            .kill();
        group_stopped = wait_for_process_group_exit(&active, STOP_KILL_GRACE);
    }

    if !group_stopped {
        return protocol_error(
            "agent_stop_failed",
            "Codex did not release its process group; this session is not safe to resume yet.",
        );
    }

    // The exit watcher drains stdout before finalizing, which preserves a
    // thread.started event that was already in flight when Stop was clicked.
    if !wait_for_run_finalization(&state, agent_id, active.run_id, Duration::from_secs(1)) {
        finalize_stopped_run(&state, agent_id, active.run_id);
    }
    ServerResponse::Accepted
}

fn force_kill_agent(state: Arc<Mutex<RuntimeState>>, agent_id: AgentId) -> ServerResponse {
    if !tool_integrations::revoke(agent_id) {
        return protocol_error("desktop_still_stopping", "Desktop input is still stopping; access remains revoked.");
    }
    {let locked=state.lock().unwrap();if let Some(control)=locked.acceptance_controls.values().find(|c|c.owner==agent_id){control.cancel.store(true,Ordering::Release);let _=control.wake.send(());}}
    let active = {
        let state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        if !state.agents.contains_key(&agent_id) {
            return protocol_error("agent_not_found", "agent session was not found");
        }
        state.children.get(&agent_id).cloned()
    };
    let Some(active) = active else {
        return protocol_error("agent_not_running", "agent session is not running");
    };
    // The PID is never supplied remotely. It comes only from the Child owned by
    // this exact agent/run token and targets its dedicated process group.
    signal_process_group(active.process_group_id, libc::SIGKILL);
    let _ = active
        .child
        .lock()
        .expect("child lock should not be poisoned")
        .kill();
    if !wait_for_process_group_exit(&active, STOP_KILL_GRACE) {
        return protocol_error(
            "agent_stop_failed",
            "The owned Codex process group did not exit.",
        );
    }
    if !wait_for_run_finalization(&state, agent_id, active.run_id, Duration::from_secs(1)) {
        finalize_stopped_run(&state, agent_id, active.run_id);
    }
    ServerResponse::Accepted
}

fn signal_process_group(process_group_id: i32, signal: i32) {
    if process_group_id > 0 {
        // SAFETY: kill with a negative PID targets the process group created
        // for this Codex launch. No pointers or shared memory are involved.
        unsafe {
            libc::kill(-process_group_id, signal);
        }
    }
}

fn signal_process(process_id: i32, signal: i32) {
    if process_id > 0 {
        // SAFETY: the PID is read directly from the Child created for this run.
        unsafe {
            libc::kill(process_id, signal);
        }
    }
}

fn process_group_exists(process_group_id: i32) -> bool {
    if process_group_id <= 0 {
        return false;
    }
    // SAFETY: signal 0 performs existence/permission checking only.
    let result = unsafe { libc::kill(-process_group_id, 0) };
    result == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn wait_for_process_group_exit(active: &ActiveAgentChild, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let _ = active
            .child
            .lock()
            .expect("child lock should not be poisoned")
            .try_wait();
        if !process_group_exists(active.process_group_id) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_run_finalization(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    run_id: uuid::Uuid,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let current = state
            .lock()
            .expect("runtime state lock should not be poisoned")
            .children
            .get(&agent_id)
            .is_some_and(|active| active.run_id == run_id);
        if !current {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn finalize_stopped_run(state: &Arc<Mutex<RuntimeState>>, agent_id: AgentId, run_id: uuid::Uuid) {
    let finished = PromptClock::now();
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    if !is_current_run(&state, agent_id, run_id) {
        return;
    }
    let started = state.children.remove(&agent_id).and_then(|child| child.prompt_started);
    clear_app_server_stream(&mut state, agent_id);
    state.app_server_turns.remove(&agent_id);
    clear_agent_permissions(&mut state, agent_id);
    let Some(record) = state.agents.get_mut(&agent_id) else {
        return;
    };
    record.run.state = AgentState::Interrupted;
    record.run.can_stop = false;
    record.run.last_visible_action = Some("Stopped by user".to_owned());
    record.run.updated_at = Utc::now();
    record.run.finished_at = Some(record.run.updated_at);
    record.run.resume_block_reason = record
        .run
        .native_session_id
        .is_none()
        .then_some(AgentResumeBlockReason::NoCodexThread);
    persist_prompt_completion(&mut state, agent_id, Some(run_id), started, finished);
    let run = state.agents[&agent_id].run.clone();
    state.broadcast(ServerEvent::AgentChanged(run));
}

fn delete_agent(state: Arc<Mutex<RuntimeState>>, agent_id: AgentId) -> ServerResponse {
    if !tool_integrations::revoke(agent_id) {
        return protocol_error("desktop_still_stopping", "Wait for desktop input to stop before deleting this session.");
    }
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    let Some(record) = state.agents.get(&agent_id) else {
        return protocol_error("agent_not_found", "agent session was not found");
    };
    if matches!(
        record.run.state,
        AgentState::Starting | AgentState::Working | AgentState::Stopping
    ) || state.children.contains_key(&agent_id)
    {
        return protocol_error(
            "agent_active",
            "Stop this agent before deleting it permanently.",
        );
    }
    if let Err(error) = state.store.delete_agent(agent_id) {
        return protocol_error("agent_delete_failed", error.to_string());
    }
    state.agents.remove(&agent_id);
    state
        .attention
        .retain(|item| item.agent_id != Some(agent_id));
    state.broadcast(ServerEvent::AgentDeleted { agent_id });
    ServerResponse::Accepted
}

fn delete_project(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ditch_core::ProjectId,
) -> ServerResponse {
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    let Some(project_key) = state
        .projects
        .iter()
        .find_map(|(key, project)| (project.id == project_id).then(|| key.clone()))
    else {
        return protocol_error("project_not_found", "project was not found");
    };
    let has_active_agent = state.agents.values().any(|record| {
        record.run.project_id == project_id
            && (record.run.can_stop
                || state.children.contains_key(&record.run.id)
                || matches!(
                    record.run.state,
                    AgentState::Starting
                        | AgentState::Working
                        | AgentState::Stopping
                        | AgentState::AwaitingApproval
                        | AgentState::Blocked
                ))
    });
    if has_active_agent || state.tasks.values().any(|task|task.project_id==project_id && state.task_live(task)) {
        return protocol_error(
            "project_active",
            "Stop this project's active agents before deleting it.",
        );
    }
    if let Err(error) = state.store.delete_project(project_id) {
        return protocol_error("project_delete_failed", error.to_string());
    }

    if let Some(terminal_id) = state.terminal_by_project.remove(&project_id)
        && let Some(mut terminal) = state.terminals.remove(&terminal_id)
    {
        let _ = terminal.child.kill();
    }
    let agent_ids = state
        .agents
        .values()
        .filter(|record| record.run.project_id == project_id)
        .map(|record| record.run.id)
        .collect::<Vec<_>>();
    for agent_id in &agent_ids {
        state.agents.remove(agent_id);
        state.children.remove(agent_id);
    }
    state.attention.retain(|item| {
        item.project_id != Some(project_id)
            && item
                .agent_id
                .is_none_or(|agent_id| !agent_ids.contains(&agent_id))
    });
    state.projects.remove(&project_key);
    state.releases.retain(|_, r| r.project_id != project_id);
    state.broadcast(ServerEvent::ProjectDeleted { project_id });
    ServerResponse::Accepted
}

fn rename_agent(
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    title: Option<String>,
) -> ServerResponse {
    let title = title.as_deref().and_then(ditch_core::normalize_session_title);
    let mut state = state.lock().expect("runtime state lock should not be poisoned");
    let Some(record) = state.agents.get(&agent_id) else {
        return protocol_error("agent_not_found", "agent session was not found");
    };
    // An empty OSS name is an explicit request to regenerate, including legacy
    // titles whose origin was not recorded. Never infer origin from title text.
    let regenerate =
        title.is_none() && record.run.execution_profile.inference_endpoint_id.is_some();
    let retry = title.is_none() && record.run.naming_failed;
    if regenerate || retry {
        let receipt = SessionNameReceipt {
            thread_id: record.run.native_session_id.clone().unwrap_or_default(),
            model: record.run.execution_profile.model.clone(),
            endpoint_id: record.run.execution_profile.inference_endpoint_id,
            generation: Uuid::new_v4(),
            force_generation: regenerate,
            ..Default::default()
        };
        let value = serde_json::to_string(&receipt).expect("serialize naming receipt");
        if state
            .store
            .set_setting(&name_receipt_key(agent_id), &value)
            .is_err()
        {
            return protocol_error("session_naming_unavailable", "Could not queue session naming");
        }
    }
    let record = state.agents.get_mut(&agent_id).unwrap();
    record.run.user_title = title;
    if regenerate || retry {
        record.run.naming_failed = false;
    }
    record.run.updated_at = Utc::now();
    let run = record.run.clone();
    state.persist_agent(agent_id);
    state.broadcast(ServerEvent::AgentChanged(run));
    ServerResponse::Accepted
}

// Historical CLI output fixtures exercise persisted-session and Stop behavior.
// Production turns use the App Server event adapter.
#[cfg(test)]
fn attach_codex_io(
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    run_id: uuid::Uuid,
    child: Arc<Mutex<Child>>,
) {
    let stdout = child
        .lock()
        .expect("child lock should not be poisoned")
        .stdout
        .take();
    let stdout_thread = if let Some(stdout) = stdout {
        let state = Arc::clone(&state);
        Some(thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(line) => handle_codex_stdout_line(&state, agent_id, Some(run_id), &line),
                    Err(error) => {
                        record_terminal_failure(
                            &state,
                            agent_id,
                            format!("Failed to read Codex output: {error}"),
                            Some(run_id),
                        );
                        break;
                    }
                }
            }
        }))
    } else {
        None
    };

    let stderr = child
        .lock()
        .expect("child lock should not be poisoned")
        .stderr
        .take();
    let stderr_thread = if let Some(stderr) = stderr {
        let state = Arc::clone(&state);
        Some(thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines() {
                match line {
                    Ok(line) => {
                        let text = line.trim();
                        if !text.is_empty() {
                            log_codex_diagnostic(&state, agent_id, "stderr", text);
                            if is_terminal_codex_stderr(text) {
                                record_terminal_failure(
                                    &state,
                                    agent_id,
                                    text.to_owned(),
                                    Some(run_id),
                                );
                            }
                        }
                    }
                    Err(error) => {
                        record_terminal_failure(
                            &state,
                            agent_id,
                            format!("Failed to read Codex diagnostics: {error}"),
                            Some(run_id),
                        );
                        break;
                    }
                }
            }
        }))
    } else {
        None
    };

    thread::spawn(move || {
        let code = loop {
            let status = child
                .lock()
                .expect("child lock should not be poisoned")
                .try_wait();
            match status {
                Ok(Some(status)) => break status.code(),
                Ok(None) => thread::sleep(std::time::Duration::from_millis(25)),
                Err(_) => break None,
            }
        };
        if let Some(reader) = stdout_thread {
            let _ = reader.join();
        }
        if let Some(reader) = stderr_thread {
            let _ = reader.join();
        }
        finish_agent(&state, agent_id, Some(run_id), code);
    });
}

#[cfg(test)]
fn handle_codex_stdout_line(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    run_id: Option<uuid::Uuid>,
    line: &str,
) {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        let text = line.trim();
        if looks_like_diagnostic(text) {
            log_codex_diagnostic(state, agent_id, "stdout", text);
        }
        return;
    };
    let Some(event_type) = value.get("type").and_then(Value::as_str) else {
        return;
    };

    match event_type {
        "turn.started" => start_agent_turn(state, agent_id, run_id),
        "thread.started" => {
            if let Some(thread_id) = value.get("thread_id").and_then(Value::as_str) {
                let codex_title =
                    codex_session_title(&value).or_else(|| codex_title_from_state(thread_id));
                let mut state = state
                    .lock()
                    .expect("runtime state lock should not be poisoned");
                if run_id.is_some_and(|run_id| !is_current_run(&state, agent_id, run_id)) {
                    return;
                }
                let Some(record) = state.agents.get_mut(&agent_id) else {
                    return;
                };
                record.run.native_session_id = Some(thread_id.to_owned());
                if let Some(title) = codex_title {
                    record.run.codex_title = Some(title);
                }
                record.run.updated_at = Utc::now();
                record.run.resume_block_reason = None;
                let run = record.run.clone();
                state.persist_agent(agent_id);
                state.broadcast(ServerEvent::AgentChanged(run));
            }
        }
        "thread.updated" | "thread.renamed" | "session.updated" => {
            if let Some(title) = codex_session_title(&value) {
                let mut state = state
                    .lock()
                    .expect("runtime state lock should not be poisoned");
                if run_id.is_some_and(|run_id| !is_current_run(&state, agent_id, run_id)) {
                    return;
                }
                let Some(record) = state.agents.get_mut(&agent_id) else {
                    return;
                };
                record.run.codex_title = Some(title);
                record.run.updated_at = Utc::now();
                let run = record.run.clone();
                state.persist_agent(agent_id);
                state.broadcast(ServerEvent::AgentChanged(run));
            }
        }
        "item.started" => {
            let action = value
                .get("item")
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str)
                .map(|kind| match kind {
                    "command_execution" => "Running a command",
                    "agent_message" => "Writing a response",
                    _ => "Processing",
                })
                .unwrap_or("Processing");
            update_agent_action(state, agent_id, action, run_id);
        }
        "item.completed" => {
            let Some(item) = value.get("item") else {
                return;
            };
            match item.get("type").and_then(Value::as_str) {
                Some("agent_message") => {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        append_message(
                            state,
                            agent_id,
                            AgentChatRole::Assistant,
                            text.trim().to_owned(),
                            run_id,
                        );
                    }
                }
                Some("command_execution") => {
                    if let Some(command) = item.get("command").and_then(Value::as_str) {
                        append_message(
                            state,
                            agent_id,
                            AgentChatRole::Tool,
                            command.trim().to_owned(),
                            run_id,
                        );
                    }
                }
                Some("error") => {
                    if let Some(message) = extract_diagnostic_message(&value) {
                        record_terminal_failure(state, agent_id, message, run_id);
                    }
                }
                _ => {}
            }
        }
        "turn.completed" => {
            let codex_title = {
                let state = state
                    .lock()
                    .expect("runtime state lock should not be poisoned");
                state
                    .agents
                    .get(&agent_id)
                    .and_then(|record| record.run.native_session_id.as_deref())
                    .and_then(codex_title_from_state)
            };
            let mut state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            if run_id.is_some_and(|run_id| !is_current_run(&state, agent_id, run_id)) {
                return;
            }
            let Some(record) = state.agents.get_mut(&agent_id) else {
                return;
            };
            if record.run.state == AgentState::Stopping {
                return;
            }
            record.run.state = AgentState::Completed;
            record.terminal_failure = None;
            record.run.last_visible_action = Some("Turn completed".to_owned());
            if let Some(title) = codex_title {
                record.run.codex_title = Some(title);
            }
            record.run.updated_at = Utc::now();
            let run = record.run.clone();
            state.persist_agent(agent_id);
            state.broadcast(ServerEvent::AgentChanged(run));
        }
        "turn.failed" | "error" => {
            let message = extract_diagnostic_message(&value)
                .unwrap_or_else(|| format!("Codex reported {event_type}"));
            if is_transient_reconnect(&message) {
                append_message(state, agent_id, AgentChatRole::System, message, run_id);
            } else {
                record_terminal_failure(state, agent_id, message, run_id);
            }
        }
        _ => {
            if let Some(message) = extract_explicit_error(&value) {
                record_terminal_failure(state, agent_id, message, run_id);
            }
        }
    }
}

#[cfg(test)]
fn codex_session_title(value: &Value) -> Option<String> {
    [
        value.get("name"),
        value.pointer("/thread/name"),
        value.pointer("/session/name"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .map(str::trim)
    .find(|title| !title.is_empty())
    .map(str::to_owned)
}

include!("session_names.rs");

#[cfg(test)]
fn looks_like_diagnostic(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.starts_with("error")
        || lower.starts_with("warning")
        || lower.contains("failed")
        || lower.contains("usage limit")
}

#[cfg(test)]
fn is_terminal_codex_stderr(text: &str) -> bool {
    text.starts_with("Error:")
        || text.starts_with("Failed to create session:")
        || text.starts_with("failed to initialize thread persistence:")
}

#[cfg(test)]
fn is_transient_reconnect(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("reconnecting...") && lower.contains("stream disconnected before completion")
}

#[cfg(test)]
fn extract_diagnostic_message(value: &Value) -> Option<String> {
    let error = value
        .get("error")
        .or_else(|| value.pointer("/item/error"))
        .or_else(|| value.pointer("/payload/error"));
    let message = error
        .and_then(|error| match error {
            Value::String(message) => Some(message.clone()),
            Value::Object(_) => error
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned),
            _ => None,
        })
        .or_else(|| {
            value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            value
                .get("item")
                .and_then(|item| item.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            value
                .get("payload")
                .and_then(|payload| payload.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    let code = error
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .or_else(|| value.get("code").and_then(Value::as_str));
    match (message, code) {
        (Some(message), Some(code)) if !message.contains(code) => {
            Some(format!("{message} (code: {code})"))
        }
        (message, _) => message,
    }
}

#[cfg(test)]
fn extract_explicit_error(value: &Value) -> Option<String> {
    if value.get("error").is_some()
        || value.pointer("/item/error").is_some()
        || value.pointer("/payload/error").is_some()
    {
        extract_diagnostic_message(value)
    } else {
        None
    }
}

fn is_current_run(state: &RuntimeState, agent_id: AgentId, run_id: uuid::Uuid) -> bool {
    state
        .children
        .get(&agent_id)
        .is_some_and(|active| active.run_id == run_id)
}

fn record_terminal_failure(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    message: String,
    run_id: Option<uuid::Uuid>,
) {
    let message = message.trim().to_owned();
    if message.is_empty() {
        return;
    }
    {
        let mut state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        if run_id.is_some_and(|run_id| !is_current_run(&state, agent_id, run_id)) {
            return;
        }
        let Some(record) = state.agents.get_mut(&agent_id) else {
            return;
        };
        if record.run.state == AgentState::Stopping {
            return;
        }
        record.terminal_failure = Some(message.clone());
        record.run.state = AgentState::Failed;
    }
    append_message(
        state,
        agent_id,
        AgentChatRole::System,
        message.clone(),
        run_id,
    );
    if is_workspace_permission_denial(&message) {
        raise_workspace_permission_attention(state, agent_id, message);
    }
}

fn is_workspace_permission_denial(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    (lower.contains("read-only sandbox")
        || lower.contains("read-only permission profile")
        || lower.contains("writing is blocked")
        || lower.contains("workspace write access"))
        && (lower.contains("reject") || lower.contains("block") || lower.contains("disabled"))
}

fn raise_workspace_permission_attention(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    body: String,
) {
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    if state.attention.iter().any(|item| {
        item.agent_id == Some(agent_id) && item.title == "Codex cannot write this project"
    }) {
        return;
    }
    let project_id = state
        .agents
        .get(&agent_id)
        .map(|record| record.run.project_id);
    let project_name = project_id.and_then(|project_id| {
        state
            .projects
            .values()
            .find(|project| project.id == project_id)
            .map(|project| project.name.clone())
    });
    let agent_name = state
        .agents
        .get(&agent_id)
        .map(|record| agent_display_name(&record.run));
    let attention = RuntimeAttention {
        id: uuid::Uuid::new_v4(),
        kind: AttentionKind::Blocked,
        agent_id: Some(agent_id),
        project_id,
        project_name,
        agent_name,
        title: "Codex cannot write this project".to_owned(),
        body: notification_summary(&body),
        created_at: Utc::now(),
        read_at: None,
    };
    if let Err(error) = state.store.upsert_attention(&attention) {
        eprintln!("{RUNTIME_IDENTITY} failed to persist attention: {error}");
    }
    state.attention.push(attention.clone());
    state.broadcast(ServerEvent::AttentionRaised(attention));
}

fn update_agent_action(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    action: &str,
    run_id: Option<uuid::Uuid>,
) {
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    if run_id.is_some_and(|run_id| !is_current_run(&state, agent_id, run_id)) {
        return;
    }
    let Some(record) = state.agents.get_mut(&agent_id) else {
        return;
    };
    if matches!(
        record.run.state,
        AgentState::Stopping | AgentState::AwaitingApproval
    ) {
        return;
    }
    record.run.last_visible_action = Some(action.to_owned());
    record.run.updated_at = Utc::now();
    let run = record.run.clone();
    state.persist_agent(agent_id);
    state.broadcast(ServerEvent::AgentChanged(run));
}

fn start_agent_turn(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    run_id: Option<uuid::Uuid>,
) {
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    if run_id.is_some_and(|run_id| !is_current_run(&state, agent_id, run_id)) {
        return;
    }
    let Some(record) = state.agents.get_mut(&agent_id) else {
        return;
    };
    if record.run.state == AgentState::Stopping {
        return;
    }
    record.terminal_failure = None;
    record.run.state = AgentState::Working;
    record.run.last_visible_action = Some("Codex is working".to_owned());
    record.run.updated_at = Utc::now();
    let run = record.run.clone();
    state.persist_agent(agent_id);
    state.broadcast(ServerEvent::AgentChanged(run));
}

fn log_codex_diagnostic(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    stream: &str,
    text: &str,
) {
    let path = state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .paths
        .logs_dir
        .join("runtime.log");
    let line = format!("{} Codex {} {stream}: {text}\n", Utc::now(), agent_id.0);
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

fn append_message(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    role: AgentChatRole,
    text: String,
    run_id: Option<uuid::Uuid>,
) {
    append_message_at(state, agent_id, role, text, run_id, Utc::now());
}

fn append_message_at(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    role: AgentChatRole,
    text: String,
    run_id: Option<Uuid>,
    created_at: DateTime<Utc>,
) {
    if text.trim().is_empty() {
        return;
    }

    let message = AgentChatMessage {
        agent_id,
        id: (role == AgentChatRole::Assistant && run_id.is_some()).then(Uuid::new_v4),
        turn_id: run_id,
        role,
        text,
        created_at,
    };

    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    if run_id.is_some_and(|run_id| !is_current_run(&state, agent_id, run_id)) {
        return;
    }
    let Some(record) = state.agents.get_mut(&agent_id) else {
        return;
    };
    record.messages.push(message.clone());
    record.run.updated_at = Utc::now();
    state.persist_message(&message);
    state.persist_agent(agent_id);
    state.broadcast(ServerEvent::AgentMessageAppended(message));
}

fn persist_prompt_completion(
    state: &mut RuntimeState,
    agent_id: AgentId,
    run_id: Option<Uuid>,
    started: Option<PromptClock>,
    finished: PromptClock,
) {
    let (Some(run_id), Some(started)) = (run_id, started) else {
        state.persist_agent(agent_id);
        return;
    };
    let Some(record) = state.agents.get_mut(&agent_id) else {
        return;
    };
    let outcome = match record.run.state {
        AgentState::Completed => AgentTurnOutcome::Completed,
        AgentState::Interrupted => AgentTurnOutcome::Interrupted,
        AgentState::Failed => AgentTurnOutcome::Failed,
        _ => {
            state.persist_agent(agent_id);
            return;
        }
    };
    let footer_message_id = record.messages.iter().rev()
        .take_while(|message| message.role != AgentChatRole::User)
        .find(|message| {
            message.turn_id == Some(run_id) && message.role == AgentChatRole::Assistant
        })
        .and_then(|message| message.id)
        .unwrap_or(run_id);
    let timing = started.timing(finished, run_id, footer_message_id, outcome);
    let mut run = record.run.clone();
    run.last_turn_timing = Some(timing.clone());
    let home = state
        .codex_home
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());
    match state.store.persist_completed_turn(
        &run, record.terminal_failure.as_deref(), home.as_deref(), &timing,
    ) {
        Ok(()) => record.run = run,
        Err(error) => {
            eprintln!("{RUNTIME_IDENTITY} failed to persist turn timing: {error}");
            state.persist_agent(agent_id);
        }
    }
}

fn finish_agent(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    run_id: Option<uuid::Uuid>,
    code: Option<i32>,
) {
    let finished = PromptClock::now();
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    if let Some(run_id) = run_id
        && !is_current_run(&state, agent_id, run_id)
    {
        return;
    }
    let acceptance_owned=state.acceptance_owners.contains(&agent_id);
    let app_server = state
        .children
        .get(&agent_id)
        .is_some_and(|active| active.app_server);
    let started = state.children.remove(&agent_id).and_then(|child| child.prompt_started);
    if app_server {
        clear_app_server_stream(&mut state, agent_id);
        state.app_server_turns.remove(&agent_id);
        clear_agent_permissions(&mut state, agent_id);
    }
    let attention = {
        let has_blocked_attention = state.attention.iter().any(|attention| {
            attention.agent_id == Some(agent_id)
                && attention.kind == AttentionKind::Blocked
                && attention.title == "Codex cannot write this project"
        });
        let project_name = state
            .agents
            .get(&agent_id)
            .and_then(|record| {
                state
                    .projects
                    .values()
                    .find(|project| project.id == record.run.project_id)
            })
            .map(|project| project.name.clone());
        let Some(record) = state.agents.get_mut(&agent_id) else {
            return;
        };
        let stopping = record.run.state == AgentState::Stopping;
        let interrupted = record.run.state == AgentState::Interrupted;
        let app_server_finished = app_server
            && matches!(
                record.run.state,
                AgentState::Completed | AgentState::Failed | AgentState::Interrupted
            );
        record.run.can_stop = false;
        if stopping {
            record.run.state = AgentState::Interrupted;
            record.run.last_visible_action = Some("Stopped by user".to_owned());
        } else if !interrupted && !app_server_finished {
            record.run.state = if record.terminal_failure.is_some() {
                AgentState::Failed
            } else {
                match code {
                    Some(0) => AgentState::Completed,
                    _ => AgentState::Failed,
                }
            };
            record.run.last_visible_action = Some(match code {
                Some(code) => format!("Codex exited with code {code}"),
                None => "Codex exited without a code".to_owned(),
            });
        }
        record.run.updated_at = Utc::now();
        record.run.finished_at = Some(record.run.updated_at);
        if !app_server_finished {
            record.run.exit_code = code;
        }
        record.run.resume_block_reason = record
            .run
            .native_session_id
            .is_none()
            .then_some(AgentResumeBlockReason::NoCodexThread);
        let attention = match record.run.state {
            AgentState::Failed if has_blocked_attention => None,
            AgentState::Failed => {
                let body = record
                    .terminal_failure
                    .clone()
                    .or_else(|| {
                        record
                            .messages
                            .iter()
                            .rev()
                            .find(|message| message.role == AgentChatRole::System)
                            .map(|message| message.text.clone())
                    })
                    .unwrap_or_else(|| {
                        record
                            .run
                            .last_visible_action
                            .clone()
                            .unwrap_or_else(|| "The agent failed".to_owned())
                    });
                Some(RuntimeAttention {
                    id: uuid::Uuid::new_v4(),
                    kind: AttentionKind::Failed,
                    agent_id: Some(agent_id),
                    project_id: Some(record.run.project_id),
                    project_name: project_name.clone(),
                    agent_name: Some(agent_display_name(&record.run)),
                    title: "Agent failed".to_owned(),
                    body: notification_summary(&body),
                    created_at: Utc::now(),
                    read_at: None,
                })
            }
            AgentState::Completed => Some(RuntimeAttention {
                id: uuid::Uuid::new_v4(),
                kind: AttentionKind::Completed,
                agent_id: Some(agent_id),
                project_id: Some(record.run.project_id),
                project_name,
                agent_name: Some(agent_display_name(&record.run)),
                title: "Agent finished".to_owned(),
                body: "Task completed successfully.".to_owned(),
                created_at: Utc::now(),
                read_at: None,
            }),
            _ => None,
        };
        attention
    };
    persist_prompt_completion(&mut state, agent_id, run_id, started, finished);
    let run = state.agents[&agent_id].run.clone();
    state.broadcast(ServerEvent::AgentChanged(run));
    if let Some(wake)=state.acceptance_waiters.get(&agent_id) {let _=wake.send(());}
    if let Some(attention) = attention.filter(|_|!acceptance_owned) {
        if let Err(error) = state.store.upsert_attention(&attention) {
            eprintln!("{RUNTIME_IDENTITY} failed to persist attention: {error}");
        }
        state.attention.push(attention.clone());
        state.broadcast(ServerEvent::AttentionRaised(attention));
    }
}

fn agent_display_name(run: &AgentRun) -> String {
    run.display_name()
}

fn notification_summary(value: &str) -> String {
    const MAX_CHARS: usize = 220;
    let compact = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= MAX_CHARS {
        return compact;
    }
    let mut summary = compact.chars().take(MAX_CHARS - 1).collect::<String>();
    summary.push('…');
    summary
}

fn canonical_project_root(root: &Path) -> PathBuf {
    root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
}

const MAX_EDITABLE_FILE_BYTES: u64 = 1024 * 1024;

#[allow(clippy::result_large_err)]
fn project_for_file_request(
    state: &Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
) -> Result<Project, ServerResponse> {
    state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .projects
        .values()
        .find(|project| project.id == project_id)
        .cloned()
        .ok_or_else(|| protocol_error("project_not_found", "project was not found"))
}

#[allow(clippy::result_large_err)]
fn resolve_project_path(project: &Project, relative_path: &str) -> Result<PathBuf, ServerResponse> {
    let relative = Path::new(relative_path);
    if relative.is_absolute()
        || relative.components().any(|component| {
            !matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        return Err(protocol_error(
            "invalid_project_path",
            "path must stay inside the selected project",
        ));
    }
    let root = project
        .root
        .canonicalize()
        .map_err(|error| protocol_error("project_path_failed", format!("project root: {error}")))?;
    let candidate = root.join(relative);
    let resolved = candidate.canonicalize().map_err(|error| {
        protocol_error("project_path_failed", format!("{relative_path}: {error}"))
    })?;
    if !resolved.starts_with(&root) {
        return Err(protocol_error(
            "project_path_outside_root",
            "path resolves outside the selected project",
        ));
    }
    Ok(resolved)
}

fn list_project_directory(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
    relative_path: &str,
) -> ServerResponse {
    let project = match project_for_file_request(&state, project_id) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let directory = match resolve_project_path(&project, relative_path) {
        Ok(path) if path.is_dir() => path,
        Ok(_) => return protocol_error("not_a_directory", "path is not a directory"),
        Err(response) => return response,
    };
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) => return protocol_error("directory_read_failed", error.to_string()),
    };
    let excluded = [
        ".git",
        ".ditch",
        ".dart_tool",
        "build",
        "target",
        "node_modules",
    ];
    let mut values = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if excluded.contains(&name.as_str()) {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let kind = if metadata.file_type().is_symlink() {
            ProjectFileKind::Symlink
        } else if metadata.is_dir() {
            ProjectFileKind::Directory
        } else if metadata.is_file() {
            ProjectFileKind::File
        } else {
            continue;
        };
        let child_path = if relative_path.is_empty() {
            name.clone()
        } else {
            format!("{relative_path}/{name}")
        };
        values.push(ProjectFileEntry {
            name,
            relative_path: child_path,
            kind,
            size: metadata.len(),
        });
    }
    values.sort_by(|left, right| {
        let left_rank = !matches!(left.kind, ProjectFileKind::Directory);
        let right_rank = !matches!(right.kind, ProjectFileKind::Directory);
        left_rank
            .cmp(&right_rank)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    ServerResponse::ProjectDirectory(ProjectDirectory {
        project_id,
        relative_path: relative_path.to_owned(),
        entries: values,
    })
}

fn read_project_context(state:Arc<Mutex<RuntimeState>>,project_id:ProjectId,relative:&str,max_bytes:u32)->ServerResponse {
    let project=match project_for_file_request(&state,project_id){Ok(p)=>p,Err(e)=>return e};
    let result=(||->Result<ProjectFile,String>{
        if !(1..=32768).contains(&max_bytes){return Err("Context reads are limited to 32 KiB".into());}
        for part in Path::new(relative).components(){let name=part.as_os_str().to_string_lossy().to_ascii_lowercase();
            if name.starts_with('.') || ["secret","credential","token","password"].iter().any(|s|name.contains(s)) || name.ends_with(".pem") || name.ends_with(".key") || name.ends_with(".env") || name.ends_with(".p12") || name.ends_with(".pfx") || name=="auth.json" || name.starts_with("id_rsa") || name.starts_with("id_ed25519"){return Err("Hidden and secret-pattern paths are excluded from context reads".into());}}
        let bytes=acceptance_evidence::read_scoped_file(&project.root,relative,max_bytes)?;
        if bytes.len()>max_bytes as usize || bytes.contains(&0){return Err("Context exceeds byte limit or contains binary data".into());}
        let content=String::from_utf8(bytes.clone()).map_err(|e|e.to_string())?;
        Ok(ProjectFile{project_id,relative_path:relative.into(),content:acceptance_evidence::redact(&content),revision:file_revision(&bytes),size:bytes.len() as u64})
    })();match result{Ok(file)=>ServerResponse::ProjectFile(file),Err(e)=>protocol_error("context_rejected",e)}
}

fn read_project_file(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
    relative_path: &str,
) -> ServerResponse {
    let project = match project_for_file_request(&state, project_id) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let path = match resolve_project_path(&project, relative_path) {
        Ok(path) if path.is_file() => path,
        Ok(_) => return protocol_error("not_a_file", "path is not a file"),
        Err(response) => return response,
    };
    let bytes = match fs::File::open(&path).and_then(|file| {
        let mut bytes=Vec::new();
        std::io::Read::take(file, MAX_EDITABLE_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    }) {
        Ok(bytes) => bytes,
        Err(error) => return protocol_error("file_read_failed", error.to_string()),
    };
    if bytes.len() as u64 > MAX_EDITABLE_FILE_BYTES {
        return protocol_error("file_too_large", "files larger than 1 MB are not editable");
    }
    let content = match String::from_utf8(bytes.clone()) {
        Ok(content) if !content.contains('\0') => content,
        _ => return protocol_error("binary_file", "only UTF-8 text files are editable"),
    };
    ServerResponse::ProjectFile(ProjectFile {
        project_id,
        relative_path: relative_path.to_owned(),
        revision: file_revision(&bytes),
        size: bytes.len() as u64,
        content,
    })
}

fn write_project_file(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
    relative_path: &str,
    expected_revision: Option<&str>,
    content: &str,
) -> ServerResponse {
    if content.len() as u64 > MAX_EDITABLE_FILE_BYTES {
        return protocol_error("file_too_large", "files larger than 1 MB are not editable");
    }
    let project = match project_for_file_request(&state, project_id) {
        Ok(project) => project,
        Err(response) => return response,
    };
    let path = match resolve_project_path(&project, relative_path) {
        Ok(path) if path.is_file() => path,
        Ok(_) => return protocol_error("not_a_file", "path is not a file"),
        Err(response) => return response,
    };
    static WRITES: Mutex<()> = Mutex::new(());
    let _write = WRITES.lock().unwrap();
    let original = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => return protocol_error("file_read_failed", error.to_string()),
    };
    if expected_revision.is_some_and(|revision| file_revision(&original) != revision) {
        return protocol_error(
            "file_changed",
            "the file changed on disk; reload it before saving",
        );
    }
    let permissions = match fs::metadata(&path) {
        Ok(metadata) => metadata.permissions(),
        Err(error) => return protocol_error("file_write_failed", error.to_string()),
    };
    let Some(parent) = path.parent() else {
        return protocol_error("file_write_failed", "file has no parent directory");
    };
    let temporary = parent.join(format!(".ditch-save-{}.tmp", uuid::Uuid::new_v4()));
    let write_result = fs::write(&temporary, content.as_bytes())
        .and_then(|_| fs::set_permissions(&temporary, permissions))
        .and_then(|_| fs::rename(&temporary, &path));
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return protocol_error("file_write_failed", error.to_string());
    }
    ServerResponse::ProjectFileSaved(ProjectFileSaved {
        project_id,
        relative_path: relative_path.to_owned(),
        revision: file_revision(content.as_bytes()),
        size: content.len() as u64,
    })
}

fn file_revision(bytes: &[u8]) -> String {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn resolve_codex_binary(preferred: Option<&str>) -> Option<String> {
    discover_codex_installations(preferred)
        .into_iter()
        .find(|installation| installation.selected)
        .or_else(|| discover_codex_installations(None).into_iter().next())
        .map(|installation| installation.path)
}

fn check_codex_readiness(binary: Option<&str>) -> CodexReadiness {
    let Some(binary) = binary else {
        return CodexReadiness {
            path: None,
            version: None,
            compatible: false,
            authenticated: false,
            update_supported: false,
            doctor_supported: false,
            issues: vec![
                "Codex CLI was not found. Install Codex for this macOS user, then check again."
                    .to_owned(),
            ],
            diagnostics: None,
        };
    };
    let executable = Path::new(binary);
    let version = executable_version(executable);
    let path = effective_path_for_binary(executable);
    let root_help = command_text(
        executable,
        &["--help"],
        Duration::from_secs(5),
        path.clone(),
    );
    let update_supported = root_help
        .as_deref()
        .is_some_and(|help| help.contains("update"));
    let doctor_supported = root_help
        .as_deref()
        .is_some_and(|help| help.contains("doctor"));
    let mut issues = Vec::new();
    if version.is_none() {
        issues.push("The selected executable did not report a Codex version.".to_owned());
    }
    if let Err(detail) = codex_argument_probe(executable, &["app-server", "--help"], path.clone()) {
        issues.push(format!("Codex App Server is unavailable: {detail}"));
    }
    if !root_help
        .as_deref()
        .is_some_and(|help| help.contains("app-server"))
    {
        issues.push(
            "The selected Codex CLI lacks app-server support required for Ditch sessions and model selection.".to_owned(),
        );
    }

    let authenticated = command_output_with_timeout(
        executable,
        &["login", "status"],
        Duration::from_secs(10),
        path.clone(),
    )
    .is_some_and(|output| output.status.success());
    if !authenticated {
        issues.push("Codex is not signed in for this user.".to_owned());
    }

    let diagnostics = (doctor_supported && authenticated).then(|| {
        command_text(
            executable,
            &["doctor", "--json"],
            Duration::from_secs(30),
            path,
        )
        .unwrap_or_else(|| "Codex diagnostics could not be completed.".to_owned())
    });
    let compatible = version.is_some()
        && !issues.iter().any(|issue| !issue.contains("not signed in"));

    CodexReadiness {
        path: Some(binary.to_owned()),
        version,
        compatible,
        authenticated,
        update_supported,
        doctor_supported,
        issues,
        diagnostics,
    }
}

fn codex_argument_probe(
    executable: &Path,
    args: &[&str],
    path: Option<OsString>,
) -> Result<(), String> {
    let output = command_output_with_timeout(executable, args, Duration::from_secs(5), path)
        .ok_or_else(|| format!("`codex {}` did not complete", args.join(" ")))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "`codex {}` failed: {}",
            args.join(" "),
            command_output_detail(&output)
        ))
    }
}

fn command_text(
    executable: &Path,
    args: &[&str],
    timeout: Duration,
    path: Option<OsString>,
) -> Option<String> {
    let output = command_output_with_timeout(executable, args, timeout, path)?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    match (stdout.is_empty(), stderr.is_empty()) {
        (false, false) => Some(format!("{stdout}\n{stderr}")),
        (false, true) => Some(stdout),
        (true, false) => Some(stderr),
        (true, true) => Some(String::new()),
    }
}

fn command_output_detail(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("Codex exited with {}", output.status)
    }
}

fn active_codex_binary(state: &Arc<Mutex<RuntimeState>>) -> Option<String> {
    let preferred = state
        .lock()
        .expect("runtime state lock should not be poisoned")
        .codex_binary
        .clone();
    if let Some(path) = preferred.as_deref()
        && is_executable_file(Path::new(path))
        && executable_version(Path::new(path)).is_some()
    {
        return preferred;
    }

    let replacement = resolve_codex_binary(preferred.as_deref());
    let mut state = state
        .lock()
        .expect("runtime state lock should not be poisoned");
    state.codex_binary = replacement.clone();
    if let Some(path) = replacement.as_deref()
        && let Err(error) = state.store.set_setting(CODEX_BINARY_SETTING, path)
    {
        eprintln!("{RUNTIME_IDENTITY} failed to persist Codex selection: {error}");
    }
    replacement
}

fn discover_codex_installations(preferred: Option<&str>) -> Vec<CodexInstallation> {
    let mut candidates = Vec::new();
    if let Some(path) = preferred {
        candidates.push(PathBuf::from(path));
    }
    if let Some(path) = login_shell_binary("codex") {
        candidates.push(path);
    }
    if let Some(path) = find_binary("codex") {
        candidates.push(PathBuf::from(path));
    }

    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.extend([
            home.join(".volta/bin/codex"),
            home.join(".asdf/shims/codex"),
            home.join(".local/share/mise/shims/codex"),
            home.join(".local/bin/codex"),
            home.join(".npm-global/bin/codex"),
            home.join(".bun/bin/codex"),
            home.join(".nix-profile/bin/codex"),
            home.join(".yarn/bin/codex"),
            home.join("Library/pnpm/codex"),
            home.join(".local/share/pnpm/codex"),
        ]);
        collect_nested_binary(
            &home.join(".nvm/versions/node"),
            "bin/codex",
            &mut candidates,
        );
        collect_nested_binary(
            &home.join(".local/share/fnm/node-versions"),
            "installation/bin/codex",
            &mut candidates,
        );
    }
    candidates.extend([
        PathBuf::from("/opt/homebrew/bin/codex"),
        PathBuf::from("/usr/local/bin/codex"),
        PathBuf::from("/opt/local/bin/codex"),
        PathBuf::from("/usr/bin/codex"),
    ]);

    let mut seen = BTreeSet::new();
    let mut installations = Vec::new();
    for candidate in candidates {
        if !is_executable_file(&candidate) {
            continue;
        }
        let identity = fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
        if !seen.insert(identity) {
            continue;
        }
        let Some(version) = executable_version(&candidate) else {
            continue;
        };
        let path = candidate.to_string_lossy().into_owned();
        installations.push(CodexInstallation {
            selected: preferred == Some(path.as_str()),
            path,
            version,
        });
    }
    installations
}

fn collect_nested_binary(root: &Path, suffix: &str, candidates: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        candidates.push(entry.path().join(suffix));
    }
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn executable_version(path: &Path) -> Option<String> {
    let output = command_output_with_timeout(
        path,
        &["--version"],
        Duration::from_secs(2),
        effective_path_for_binary(path),
    )?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!version.is_empty()).then_some(version)
}

fn login_shell_binary(name: &str) -> Option<PathBuf> {
    let shell = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|path| is_executable_file(path))
        .unwrap_or_else(|| PathBuf::from("/bin/zsh"));
    let command = format!("command -v {name}");
    let output =
        command_output_with_timeout(&shell, &["-lic", &command], Duration::from_secs(3), None)?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| line.starts_with('/'))
        .map(PathBuf::from)
        .find(|path| is_executable_file(path))
}

fn command_output_with_timeout(
    executable: &Path,
    args: &[&str],
    timeout: Duration,
    path: Option<OsString>,
) -> Option<std::process::Output> {
    let mut command = Command::new(executable);
    command.args(args);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdout_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stdout) = stdout {
            let _ = stdout.read_to_end(&mut bytes);
        }
        bytes
    });
    let stderr_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stderr) = stderr {
            let _ = stderr.read_to_end(&mut bytes);
        }
        bytes
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Err(_) => return None,
        }
    };
    Some(std::process::Output {
        status,
        stdout: stdout_reader.join().unwrap_or_default(),
        stderr: stderr_reader.join().unwrap_or_default(),
    })
}

fn effective_path_for_binary(binary: &Path) -> Option<OsString> {
    let mut paths = Vec::new();
    if let Some(parent) = binary.parent() {
        paths.push(parent.to_path_buf());
    }
    if let Some(login_path) = LOGIN_SHELL_PATH.get_or_init(login_shell_path).as_ref() {
        paths.extend(std::env::split_paths(login_path));
    }
    if let Some(current_path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&current_path));
    }
    let mut seen = BTreeSet::new();
    paths.retain(|path| seen.insert(path.clone()));
    std::env::join_paths(paths).ok()
}

fn login_shell_path() -> Option<OsString> {
    let shell = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|path| is_executable_file(path))
        .unwrap_or_else(|| PathBuf::from("/bin/zsh"));
    let output = command_output_with_timeout(
        &shell,
        &["-lic", "printf '%s\\n' \"$PATH\""],
        Duration::from_secs(3),
        None,
    )?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.contains('/') && line.contains(':'))
        .filter(|line| !line.is_empty())
        .map(OsString::from)
}

fn find_binary(name: &str) -> Option<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let static_candidates = [
        home.as_ref()
            .map(|home| home.join(".nvm/current/bin").join(name)),
        home.as_ref()
            .map(|home| home.join(".npm-global/bin").join(name)),
        home.as_ref().map(|home| home.join(".local/bin").join(name)),
        Some(PathBuf::from("/opt/homebrew/bin").join(name)),
        Some(PathBuf::from("/usr/local/bin").join(name)),
        Some(PathBuf::from("/usr/bin").join(name)),
    ];

    if let Some(candidate) = static_candidates
        .into_iter()
        .flatten()
        .find(|candidate| candidate.is_file())
    {
        return Some(candidate.to_string_lossy().into_owned());
    }

    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|path| path.join(name))
        .find(|candidate| candidate.is_file())
        .map(|path| path.to_string_lossy().into_owned())
}

fn protocol_error(code: impl Into<String>, message: impl Into<String>) -> ServerResponse {
    ServerResponse::Error(ProtocolError {
        code: code.into(),
        message: message.into(),
    })
}

fn commercial_activation_error(error: UpgradeError) -> ServerResponse {
    match error {
        UpgradeError::Relay { code, message } => protocol_error(code, message),
        UpgradeError::Network(message) => {
            protocol_error("commercial_activation_network_failed", message)
        }
        UpgradeError::InvalidResponse(message) => {
            protocol_error("commercial_activation_invalid_response", message)
        }
        error => protocol_error("commercial_activation_failed", error.to_string()),
    }
}

fn apply_commercial_activation(
    state: Arc<Mutex<RuntimeState>>,
    entitlement: ditch_upgrade::EntitlementSummary,
) -> ServerResponse {
    match edition::accept_commercial_entitlement(state, entitlement.clone()) {
        Ok(()) => ServerResponse::CommercialEntitlement(entitlement),
        Err(_) => protocol_error("commercial_activation_sync_pending",
            "Relay saved the activation. Reopen License & Plans to synchronize this Mac."),
    }
}

static ACTIVATION: Mutex<()> = Mutex::new(());
const PENDING_LICENSE: &str = "commercial_pending_license_activation";

fn activate_commercial_license(
    state: Arc<Mutex<RuntimeState>>,
    key: &LicenseKey,
    operation_id: Option<Uuid>,
    expected_generation: Option<u64>,
    enable_disabled: bool,
) -> ServerResponse {
    // License submissions are serialized independently of normal runtime work.
    let Ok(_activation) = ACTIVATION.try_lock() else {
        return protocol_error("commercial_activation_pending", "License activation is already in progress.");
    };
    let identity = state.lock().unwrap().installation_identity.clone();
    submit_commercial_license(&state, &identity, key, operation_id, expected_generation,
        enable_disabled, PENDING_LICENSE, |entitlement| {
            finish_commercial_license(Arc::clone(&state), entitlement, PENDING_LICENSE)
        })
}

// The caller holds ACTIVATION across identity selection, receipt lookup and commit.
#[allow(clippy::too_many_arguments)]
fn submit_commercial_license(
    state: &Arc<Mutex<RuntimeState>>,
    identity: &InstallationIdentity,
    key: &LicenseKey,
    operation_id: Option<Uuid>,
    expected_generation: Option<u64>,
    enable_disabled: bool,
    setting: &str,
    finish: impl FnOnce(ditch_upgrade::EntitlementSummary) -> ServerResponse,
) -> ServerResponse {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Pending {
        operation: Uuid,
        installation: Uuid,
        generation: u64,
        #[serde(default)]
        origin: Option<String>,
        #[serde(default)]
        enable_disabled: bool,
    }
    let saved = {
        let runtime = state.lock().unwrap();
        if runtime.remote_runtime {
            return protocol_error("wrong_execution_target", "Activate Commercial on the Mac.");
        }
        let Ok(saved) = runtime.store.setting(setting) else {
            return protocol_error("commercial_activation_failed", "Could not read the pending activation.");
        };
        saved
    };
    let backend = match HttpUpgradeBackend::official() {
        Ok(backend) => backend,
        Err(error) => return commercial_activation_error(error),
    };
    let pending = if let Some(saved) = saved.filter(|saved| !saved.is_empty()) {
        let Ok(pending) = serde_json::from_str::<Pending>(&saved) else {
            return protocol_error("commercial_activation_failed", "The pending activation could not be read.");
        };
        if pending.installation != identity.installation_id()
            || pending.origin.as_deref().is_some_and(|origin| origin != ditch_upgrade::CONFIGURED_UPGRADE_API_ORIGIN) {
            return protocol_error("commercial_activation_failed", "The pending activation belongs to another installation.");
        }
        match backend.license_operation(identity, pending.operation) {
            Ok(entitlement) => return finish(entitlement),
            Err(UpgradeError::Relay { code, .. }) if code == "operation_unknown" => {
                if pending.enable_disabled != enable_disabled || expected_generation.is_some_and(|g| g != pending.generation) {
                    let _ = state.lock().unwrap().store.set_setting(setting, "");
                    return protocol_error("authority_changed", "Reload License & Plans before retrying.");
                }
                pending
            }
            Err(error) => {
                if matches!(&error, UpgradeError::Relay { code, .. } if code == "authority_changed") {
                    let _ = state.lock().unwrap().store.set_setting(setting, "");
                }
                return commercial_activation_error(error);
            }
        }
    } else {
        let installation = match backend.commercial_installation(identity) {
            Ok(current) => current,
            Err(error) => return commercial_activation_error(error),
        };
        if expected_generation.is_some_and(|g| g != installation.authority_generation)
            || enable_disabled != (installation.machine_state == "disabled") {
            return protocol_error("authority_changed", "Reload License & Plans before retrying.");
        }
        let pending = Pending {
            origin: Some(ditch_upgrade::CONFIGURED_UPGRADE_API_ORIGIN.into()),
            enable_disabled,
            operation: operation_id.unwrap_or_else(Uuid::new_v4),
            installation: identity.installation_id(),
            generation: installation.authority_generation,
        };
        let saved = serde_json::to_string(&pending).expect("pending activation serializes");
        if state.lock().unwrap().store.set_setting(setting, &saved).is_err() {
            return protocol_error("commercial_activation_failed", "Could not save the pending activation.");
        }
        pending
    };
    match backend.activate_license_with_recovery(identity, pending.operation, pending.generation, key, pending.enable_disabled) {
        Ok(entitlement) => finish(entitlement),
        Err(error) => {
            if matches!(&error, UpgradeError::Network(_) | UpgradeError::InvalidResponse(_))
                && let Ok(entitlement) = backend.license_operation(identity, pending.operation)
            {
                return finish(entitlement);
            }
            if matches!(&error, UpgradeError::Relay { code, .. }
                if matches!(code.as_str(), "machine_removed" | "replacement_key_required" | "license_invalid" | "commercial_required" | "owner_conflict" |
                    "mac_slot_unavailable" | "authority_changed" | "license_first_mac_required" | "operation_conflict"))
            {
                let _ = state.lock().unwrap().store.set_setting(setting, "");
            }
            commercial_activation_error(error)
        }
    }
}

fn finish_commercial_license(
    state: Arc<Mutex<RuntimeState>>,
    entitlement: ditch_upgrade::EntitlementSummary,
    setting: &str,
) -> ServerResponse {
    let response = apply_commercial_activation(Arc::clone(&state), entitlement);
    if matches!(&response, ServerResponse::CommercialEntitlement(_)) {
        let _ = state.lock().unwrap().store.set_setting(setting, "");
    }
    response
}

fn commercial_service_error(default_code: &'static str, error: UpgradeError) -> ServerResponse {
    match error {
        UpgradeError::Relay { code, message } if code == "official_build_required" => {
            protocol_error(code, message)
        }
        error => protocol_error(default_code, error.to_string()),
    }
}

fn commercial_release_error(error: UpgradeError) -> ServerResponse {
    let code = match &error {
        UpgradeError::Network(_) => "commercial_release_network_failed",
        UpgradeError::Relay { code, .. } if code == "release_unavailable" => {
            "commercial_release_unavailable"
        }
        UpgradeError::Relay { code, .. } if code == "device_not_licensed" => {
            "commercial_device_not_licensed"
        }
        UpgradeError::Relay { .. } | UpgradeError::Rejected => "commercial_release_rejected",
        UpgradeError::Expired => "commercial_release_authorization_expired",
        UpgradeError::Downgrade => "commercial_release_downgrade_refused",
        UpgradeError::Incompatible => "commercial_release_incompatible",
        UpgradeError::ManifestSignature => "commercial_release_signature_invalid",
        UpgradeError::Digest | UpgradeError::Size => "commercial_release_artifact_invalid",
        UpgradeError::ApplicationIdentity => "commercial_release_identity_invalid",
        UpgradeError::InvalidResponse(message)
            if message.contains("not configured for official release artifacts")
                || message.contains("Apple Team ID is not configured") =>
        {
            "commercial_release_verification_not_configured"
        }
        UpgradeError::InvalidResponse(_) => "commercial_release_invalid",
        UpgradeError::Io(_) => "commercial_release_staging_failed",
    };
    protocol_error(code, error.to_string())
}

trait ProjectRootKey {
    fn root_key(&self) -> String;
}

impl ProjectRootKey for Project {
    fn root_key(&self) -> String {
        match &self.execution_target {
            ProjectExecutionTarget::Local => self.root.to_string_lossy().into_owned(),
            ProjectExecutionTarget::Remote {
                remote_machine_id, ..
            } => {
                format!(
                    "remote://{remote_machine_id}{}",
                    self.root.to_string_lossy()
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_errors_distinguish_transport_response_and_relay_failures() {
        for (error, expected) in [
            (
                UpgradeError::Network("connection failed".to_owned()),
                "commercial_activation_network_failed",
            ),
            (
                UpgradeError::InvalidResponse("missing field".to_owned()),
                "commercial_activation_invalid_response",
            ),
            (
                UpgradeError::Relay {
                    code: "mac_slot_unavailable".to_owned(),
                    message: "No slot available".to_owned(),
                },
                "mac_slot_unavailable",
            ),
            (UpgradeError::Rejected, "commercial_activation_failed"),
        ] {
            let ServerResponse::Error(error) = commercial_activation_error(error) else {
                panic!("expected an activation error");
            };
            assert_eq!(error.code, expected);
        }
    }

    #[test]
    fn remote_folder_browser_lists_directories_and_not_files() {
        let root = std::env::temp_dir().join(format!("ditch-browser-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("project")).unwrap();
        fs::write(root.join("notes.txt"), "not a project folder").unwrap();

        let response = list_filesystem_directory(&root.to_string_lossy());
        let ServerResponse::RemoteDirectory(directory) = response else {
            panic!("expected a directory response");
        };
        assert_eq!(
            directory
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["project"]
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn remote_terminal_events_are_forwarded_only_for_the_owning_host() {
        let mut runtime = test_runtime();
        let terminal_id = Uuid::new_v4();
        runtime
            .remote_terminal_hosts
            .insert(terminal_id, "dev-box".to_owned());
        let (tx, rx) = mpsc::sync_channel(2048);
        runtime.subscribers.push(tx);
        let state = Arc::new(Mutex::new(runtime));

        forward_remote_event(
            &state,
            "other-box",
            ServerEvent::ProjectTerminalOutput {
                terminal_id,
                data: b"wrong host".to_vec(),
            },
        );
        assert!(rx.try_recv().is_err());

        forward_remote_event(
            &state,
            "dev-box",
            ServerEvent::ProjectTerminalOutput {
                terminal_id,
                data: b"remote shell".to_vec(),
            },
        );
        let line = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(line.contains("ProjectTerminalOutput"));
        assert!(line.contains(&terminal_id.to_string()));
        assert!(line.contains("114,101,109,111,116,101,32,115,104,101,108,108"));
    }

    #[test]
    fn codex_readiness_checks_capabilities_and_authentication() {
        let root = std::env::temp_dir().join(format!("ditch-codex-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let binary = root.join("codex");
        fs::write(
            &binary,
            r#"#!/bin/sh
case "$1 $2 $3" in
  "--version  ") echo "codex-cli 1.2.3" ;;
  "--help  ") echo "app-server doctor update login" ;;
  "app-server --help ") echo "App Server" ;;
  "login status ") echo "Logged in" ;;
  "doctor --json ") echo '{}' ;;
  *) exit 2 ;;
esac
"#,
        )
        .unwrap();
        let mut permissions = fs::metadata(&binary).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&binary, permissions).unwrap();

        let readiness = check_codex_readiness(Some(&binary.to_string_lossy()));

        assert!(readiness.compatible);
        assert!(readiness.authenticated);
        assert!(readiness.update_supported);
        assert!(readiness.doctor_supported);
        assert!(readiness.issues.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn codex_readiness_rejects_a_genuinely_incompatible_cli() {
        let root = std::env::temp_dir().join(format!("ditch-codex-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let binary = root.join("codex");
        fs::write(
            &binary,
            r#"#!/bin/sh
case "$1 $2 $3" in
  "--version  ") echo "codex-cli 0.1.0" ;;
  "--help  ") echo "exec login" ;;
  "exec --help ") echo "--json --color --skip-git-repo-check" ;;
  "exec resume --help") echo "resume" ;;
  "login status ") echo "Logged in" ;;
  *) echo "unexpected argument" >&2; exit 2 ;;
esac
"#,
        )
        .unwrap();
        let mut permissions = fs::metadata(&binary).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&binary, permissions).unwrap();

        let readiness = check_codex_readiness(Some(&binary.to_string_lossy()));

        assert!(!readiness.compatible);
        assert!(
            readiness
                .issues
                .iter()
                .any(|issue| issue.contains("lacks app-server support"))
        );
        assert!(
            readiness
                .issues
                .iter()
                .any(|issue| issue.contains("unexpected argument"))
        );
        fs::remove_dir_all(root).unwrap();
    }

    include!("remote_recovery_tests.rs");
    include!("session_name_tests.rs");
    include!("project_rename_tests.rs");
    include!("model_discovery_tests.rs");

    pub(super) fn test_runtime() -> RuntimeState {
        let root = std::env::temp_dir().join(format!("ditchd-test-{}", uuid::Uuid::new_v4()));
        let paths = AppPaths {
            data_dir: root.clone(),
            database_path: root.join("ditch.sqlite3"),
            socket_path: root.join("ditchd.sock"),
            logs_dir: root.join("logs"),
            scrollback_dir: root.join("scrollback"),
        };
        ensure_app_dirs(&paths).expect("test app directories should be created");
        RuntimeState::new(paths, false).expect("test runtime should initialize")
    }

    #[test]
    fn separate_registries_reuse_shared_project_metadata_without_copying_app_state() {
        let first = Arc::new(Mutex::new(test_runtime()));
        let second = Arc::new(Mutex::new(test_runtime()));
        let root = first.lock().unwrap().paths.data_dir.join("shared-project");
        std::fs::create_dir_all(&root).unwrap();
        let add = || ClientRequest::CreateProject {
            name: "Shared project".into(), root: root.to_string_lossy().into(),
            git_policy: ProjectGitPolicy::AllowOutsideGit,
        };
        let ServerResponse::ProjectCreated(a) = handle_request(add(), first.clone()) else { panic!("first registration failed") };
        let ServerResponse::ProjectCreated(b) = handle_request(add(), second.clone()) else { panic!("second registration failed") };
        assert_eq!(a.id,b.id);
        assert_eq!(load_project_config(&root).unwrap().id,a.id);
        assert!(root.join(".ditch/project.json").is_file());
        assert!(!root.join(".ditch-staging").exists());
        assert_ne!(first.lock().unwrap().paths.database_path, second.lock().unwrap().paths.database_path);
        first.lock().unwrap().store.set_setting("isolation-probe","first-only").unwrap();
        assert!(second.lock().unwrap().store.setting("isolation-probe").unwrap().is_none());
    }

    #[test]
    fn local_runtime_rejects_the_internal_ssh_app_server_launch() {
        let state = Arc::new(Mutex::new(test_runtime()));
        let response = handle_request(
            ClientRequest::StartRemoteCodexAppServerSession {
                project_id: ProjectId::new(),
                project_name: "Remote".to_owned(),
                project_root: "/srv/remote".to_owned(),
                prompt: "test".to_owned(),
                execution_profile: AgentExecutionProfile::default(),
            },
            state,
        );
        let ServerResponse::Error(error) = response else {
            panic!("local runtime must reject the SSH-only launch");
        };
        assert_eq!(error.code, "ssh_app_server_only");
    }

    #[test]
    fn attention_subscribers_only_receive_attention_events() {
        let mut state = test_runtime();
        let (all_tx, all_rx) = mpsc::sync_channel(2048);
        let (attention_tx, attention_rx) = mpsc::channel();
        state.subscribers.push(all_tx);
        state.attention_subscribers.push(attention_tx);

        state.broadcast(ServerEvent::RuntimeStatusChanged(state.runtime_status()));
        assert!(
            all_rx
                .recv_timeout(std::time::Duration::from_secs(1))
                .expect("general subscriber should receive status")
                .contains("RuntimeStatusChanged")
        );
        assert!(matches!(
            attention_rx.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));

        let attention_id = uuid::Uuid::new_v4();
        state.broadcast(ServerEvent::AttentionDismissed { attention_id });
        assert!(
            all_rx
                .recv_timeout(std::time::Duration::from_secs(1))
                .expect("general subscriber should receive attention")
                .contains(&attention_id.to_string())
        );
        assert!(
            attention_rx
                .recv_timeout(std::time::Duration::from_secs(1))
                .expect("attention subscriber should receive attention")
                .contains(&attention_id.to_string())
        );
    }

    #[test]
    fn attention_subscription_starts_with_a_compact_attention_snapshot() {
        let state = Arc::new(Mutex::new(test_runtime()));
        let (server, client) = UnixStream::pair().expect("fixture stream should open");
        let subscription_state = Arc::clone(&state);
        let subscription = thread::spawn(move || subscribe_attention(server, subscription_state));

        client
            .set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .expect("fixture timeout should apply");
        let mut reader = BufReader::new(client);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("initial attention event should be readable");
        let event: Value = serde_json::from_str(&line).expect("event should be valid JSON");
        assert!(
            event
                .pointer("/body/event/AttentionSnapshotReplaced")
                .is_some()
        );
        assert!(!line.contains("\"projects\""));
        assert!(!line.contains("\"messages\""));
        assert!(line.len() < 512);

        state
            .lock()
            .expect("runtime state lock should not be poisoned")
            .attention_subscribers
            .clear();
        subscription
            .join()
            .expect("subscription thread should stop")
            .expect("subscription should close cleanly");
    }

    #[test]
    fn marking_attention_read_updates_status_and_persists() {
        let mut runtime = test_runtime();
        let attention = RuntimeAttention {
            id: uuid::Uuid::new_v4(),
            kind: AttentionKind::Completed,
            agent_id: None,
            project_id: None,
            project_name: None,
            agent_name: None,
            title: "Finished".to_owned(),
            body: "The agent completed".to_owned(),
            created_at: Utc::now(),
            read_at: None,
        };
        let other_attention = RuntimeAttention {
            id: uuid::Uuid::new_v4(),
            title: "Another result".to_owned(),
            ..attention.clone()
        };
        runtime.store.upsert_attention(&attention).unwrap();
        runtime.store.upsert_attention(&other_attention).unwrap();
        runtime.attention.push(attention.clone());
        runtime.attention.push(other_attention.clone());
        assert_eq!(runtime.runtime_status().unread_attention_count, 2);
        let state = Arc::new(Mutex::new(runtime));

        let response = handle_request(
            ClientRequest::MarkAttentionRead {
                attention_ids: vec![attention.id],
            },
            Arc::clone(&state),
        );

        assert!(matches!(response, ServerResponse::Accepted));
        {
            let state = state.lock().expect("fixture state should lock");
            assert_eq!(state.runtime_status().unread_attention_count, 1);
            assert!(state.attention[0].read_at.is_some());
            assert!(state.attention[1].read_at.is_none());
            let persisted = state.store.load().expect("persisted state should load");
            assert!(
                persisted
                    .attention
                    .iter()
                    .find(|item| item.id == attention.id)
                    .unwrap()
                    .read_at
                    .is_some()
            );
            assert!(
                persisted
                    .attention
                    .iter()
                    .find(|item| item.id == other_attention.id)
                    .unwrap()
                    .read_at
                    .is_none()
            );
        }

        let response = handle_request(ClientRequest::MarkAllAttentionRead, Arc::clone(&state));
        assert!(matches!(response, ServerResponse::Accepted));
        assert_eq!(
            state
                .lock()
                .expect("fixture state should lock")
                .runtime_status()
                .unread_attention_count,
            0
        );
    }

    #[test]
    fn live_runtime_socket_is_never_removed() {
        let path = std::env::temp_dir().join(format!(
            "ditchd-live-{}-{}.sock",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let listener = UnixListener::bind(&path).expect("fixture socket should bind");

        let error = remove_stale_socket(&path).expect_err("live socket must be preserved");

        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
        assert!(path.exists());
        drop(listener);
        fs::remove_file(path).expect("fixture socket should be removed");
    }

    #[test]
    fn workspace_permission_denials_are_recognized() {
        assert!(is_workspace_permission_denial(
            "patch rejected: writing is blocked by read-only sandbox; rejected by user approval settings"
        ));
        assert!(!is_workspace_permission_denial("Codex exited with code 1"));
    }

    #[test]
    fn reconnect_retries_are_not_terminal_failures() {
        assert!(is_transient_reconnect(
            "Reconnecting... 2/5 (stream disconnected before completion: Broken pipe)"
        ));
        assert!(!is_transient_reconnect("stream disconnected permanently"));
    }

    #[test]
    fn active_writer_stderr_is_promoted_to_a_visible_terminal_failure() {
        assert!(is_terminal_codex_stderr(
            "Error: thread/resume: thread 123 already has an active writer"
        ));
        assert!(!is_terminal_codex_stderr(
            "2026-08-20 ERROR codex_core::tools::router: apply_patch failed"
        ));
    }

    #[test]
    fn stopping_run_still_accepts_an_in_flight_thread_id() {
        let mut runtime = test_runtime();
        let project = Project::new("Fixture", "/tmp/fixture-stopping-thread");
        runtime.store.upsert_project(&project).unwrap();
        runtime.projects.insert(project.root_key(), project.clone());
        let agent_id = AgentId::new();
        let now = Utc::now();
        runtime.agents.insert(
            agent_id,
            AgentRecord {
                run: AgentRun {
                    coordinator_group: None,
                    id: agent_id,
                    provider: AgentProvider::Codex,
                    state: AgentState::Stopping,
                    can_stop: false,
                    launch_mode: CodexLaunchMode::Exec,
                    execution_profile: AgentExecutionProfile::default(),
                    project_id: project.id,
                    task_id: None,
                    pane_id: None,
                    native_session_id: None,
                    codex_title: None,
                    provisional_title: None,
                    naming_failed: false,
                    user_title: None,
                    origin_codex_home: None,
                    current_prompt: Some("start".to_owned()),
                    last_visible_action: Some("Stopping Codex".to_owned()),
                    state_confidence: 1.0,
                    state_evidence: "fixture".to_owned(),
                    started_at: now,
                    updated_at: now,
                    finished_at: None,
                    last_turn_timing: None,
                    exit_code: None,
                    resume_block_reason: None,
                },
                project_root: project.root,
                messages: Vec::new(),
                terminal_failure: None,
            },
        );
        let mut command = Command::new("sleep");
        command.arg("30");
        command.process_group(0);
        let child = Arc::new(Mutex::new(command.spawn().unwrap()));
        let process_group_id = child.lock().unwrap().id() as i32;
        let run_id = uuid::Uuid::new_v4();
        runtime.children.insert(
            agent_id,
            ActiveAgentChild {
                run_id,
                process_group_id,
                child: Arc::clone(&child),
                app_server: false,
                prompt_started: None,
            },
        );
        let state = Arc::new(Mutex::new(runtime));

        handle_codex_stdout_line(
            &state,
            agent_id,
            Some(run_id),
            r#"{"type":"thread.started","thread_id":"thread-arrived-during-stop"}"#,
        );

        let state_guard = state.lock().unwrap();
        assert_eq!(
            state_guard.agents[&agent_id]
                .run
                .native_session_id
                .as_deref(),
            Some("thread-arrived-during-stop")
        );
        assert_eq!(
            state_guard.agents[&agent_id].run.state,
            AgentState::Stopping
        );
        drop(state_guard);
        signal_process_group(process_group_id, libc::SIGKILL);
        let _ = child.lock().unwrap().wait();
    }

    #[test]
    fn stop_agent_waits_until_the_codex_process_group_exits() {
        let mut runtime = test_runtime();
        let project = Project::new("Fixture", "/tmp/fixture-stop");
        runtime.store.upsert_project(&project).unwrap();
        runtime.projects.insert(project.root_key(), project.clone());
        let agent_id = AgentId::new();
        let now = Utc::now();
        runtime.agents.insert(
            agent_id,
            AgentRecord {
                run: AgentRun {
                    coordinator_group: None,
                    id: agent_id,
                    provider: AgentProvider::Codex,
                    state: AgentState::Working,
                    can_stop: false,
                    launch_mode: CodexLaunchMode::Exec,
                    execution_profile: AgentExecutionProfile::default(),
                    project_id: project.id,
                    task_id: None,
                    pane_id: None,
                    native_session_id: Some("thread-stop".to_owned()),
                    codex_title: Some("Stop test".to_owned()),
                    provisional_title: None,
                    naming_failed: false,
                    user_title: None,
                    origin_codex_home: None,
                    current_prompt: Some("keep working".to_owned()),
                    last_visible_action: None,
                    state_confidence: 1.0,
                    state_evidence: "fixture".to_owned(),
                    started_at: now,
                    updated_at: now,
                    finished_at: None,
                    last_turn_timing: None,
                    exit_code: None,
                    resume_block_reason: None,
                },
                project_root: project.root,
                messages: Vec::new(),
                terminal_failure: None,
            },
        );
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30 & wait"]);
        command.process_group(0);
        let child = Arc::new(Mutex::new(
            command.spawn().expect("fixture child should start"),
        ));
        let process_group_id = child.lock().unwrap().id() as i32;
        let run_id = uuid::Uuid::new_v4();
        runtime.agents.get_mut(&agent_id).unwrap().run.can_stop = true;
        runtime.children.insert(
            agent_id,
            ActiveAgentChild {
                run_id,
                process_group_id,
                child: Arc::clone(&child),
                app_server: false,
                prompt_started: None,
            },
        );
        let state = Arc::new(Mutex::new(runtime));
        attach_codex_io(Arc::clone(&state), agent_id, run_id, child);

        let started = std::time::Instant::now();
        let response = stop_agent(Arc::clone(&state), agent_id);

        assert!(matches!(response, ServerResponse::Accepted));
        assert!(started.elapsed() < std::time::Duration::from_secs(4));
        let state = state.lock().expect("fixture state should lock");
        assert_eq!(state.agents[&agent_id].run.state, AgentState::Interrupted);
        assert_eq!(
            state.agents[&agent_id].run.last_visible_action.as_deref(),
            Some("Stopped by user")
        );
        assert!(!state.children.contains_key(&agent_id));
        assert!(state.attention.is_empty());
        assert!(!process_group_exists(process_group_id));
    }

    #[test]
    fn delete_project_removes_runtime_state_but_preserves_user_files() {
        let mut runtime = test_runtime();
        let project_root =
            std::env::temp_dir().join(format!("ditchd-delete-project-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&project_root).unwrap();
        fs::write(project_root.join("keep-me.txt"), "user data").unwrap();
        let project = Project::new("Fixture", &project_root);
        runtime.store.upsert_project(&project).unwrap();
        runtime.projects.insert(project.root_key(), project.clone());
        let state = Arc::new(Mutex::new(runtime));

        let response = delete_project(Arc::clone(&state), project.id);

        assert!(matches!(response, ServerResponse::Accepted));
        let state = state.lock().unwrap();
        assert!(state.projects.is_empty());
        assert!(state.store.load().unwrap().projects.is_empty());
        assert_eq!(
            fs::read_to_string(project_root.join("keep-me.txt")).unwrap(),
            "user data"
        );
        drop(state);
        fs::remove_dir_all(project_root).unwrap();
    }

    #[test]
    fn failed_agent_creates_attention_with_stderr_detail() {
        let mut runtime = test_runtime();
        let project = Project::new("Fixture", "/tmp/fixture");
        runtime.store.upsert_project(&project).unwrap();
        runtime.projects.insert(project.root_key(), project.clone());
        let agent_id = AgentId::new();
        let now = Utc::now();
        runtime.agents.insert(
            agent_id,
            AgentRecord {
                run: AgentRun {
                    coordinator_group: None,
                    id: agent_id,
                    provider: AgentProvider::Codex,
                    state: AgentState::Working,
                    can_stop: false,
                    launch_mode: CodexLaunchMode::Exec,
                    execution_profile: AgentExecutionProfile::default(),
                    project_id: project.id,
                    task_id: None,
                    pane_id: None,
                    native_session_id: None,
                    codex_title: None,
                    provisional_title: None,
                    naming_failed: false,
                    user_title: None,
                    origin_codex_home: None,
                    current_prompt: Some("test".to_owned()),
                    last_visible_action: None,
                    state_confidence: 1.0,
                    state_evidence: "fixture".to_owned(),
                    started_at: now,
                    updated_at: now,
                    finished_at: None,
                    last_turn_timing: None,
                    exit_code: None,
                    resume_block_reason: None,
                },
                project_root: project.root,
                messages: vec![AgentChatMessage {
                    agent_id,
                    id: None,
                    turn_id: None,
                    role: AgentChatRole::System,
                    text: "fixture failure".to_owned(),
                    created_at: now,
                }],
                terminal_failure: None,
            },
        );
        let state = Arc::new(Mutex::new(runtime));

        finish_agent(&state, agent_id, None, Some(1));

        let response = prompt_agent(
            Arc::clone(&state),
            agent_id,
            "retry".to_owned(),
            AgentExecutionProfile::default(),
        );
        assert!(matches!(
            response,
            ServerResponse::Error(ProtocolError { ref code, .. }) if code == "agent_not_resumable"
        ));

        let state = state.lock().expect("fixture state should lock");
        assert_eq!(state.agents[&agent_id].run.state, AgentState::Failed);
        assert_eq!(state.agents[&agent_id].run.exit_code, Some(1));
        assert!(state.agents[&agent_id].run.finished_at.is_some());
        assert_eq!(
            state.agents[&agent_id].run.resume_block_reason,
            Some(AgentResumeBlockReason::NoCodexThread)
        );
        assert_eq!(state.agents.len(), 1);
        assert_eq!(state.attention.len(), 1);
        assert_eq!(state.attention[0].body, "fixture failure");
        assert_eq!(state.attention[0].project_id, Some(project.id));
        let persisted = state.store.load().expect("persisted state should load");
        assert_eq!(persisted.agents.len(), 1);
        assert_eq!(persisted.agents[0].run.exit_code, Some(1));
        assert_eq!(
            persisted.agents[0].run.resume_block_reason,
            Some(AgentResumeBlockReason::NoCodexThread)
        );
    }

    #[test]
    fn completed_agent_creates_project_scoped_attention() {
        let mut runtime = test_runtime();
        let project = Project::new("Fixture", "/tmp/fixture-completed");
        runtime.store.upsert_project(&project).unwrap();
        runtime.projects.insert(project.root_key(), project.clone());
        let agent_id = AgentId::new();
        let now = Utc::now();
        runtime.agents.insert(
            agent_id,
            AgentRecord {
                run: AgentRun {
                    coordinator_group: None,
                    id: agent_id,
                    provider: AgentProvider::Codex,
                    state: AgentState::Working,
                    can_stop: false,
                    launch_mode: CodexLaunchMode::Exec,
                    execution_profile: AgentExecutionProfile::default(),
                    project_id: project.id,
                    task_id: None,
                    pane_id: None,
                    native_session_id: Some("thread-completed".to_owned()),
                    codex_title: Some("Notification test".to_owned()),
                    provisional_title: None,
                    naming_failed: false,
                    user_title: None,
                    origin_codex_home: None,
                    current_prompt: Some("finish soon".to_owned()),
                    last_visible_action: None,
                    state_confidence: 1.0,
                    state_evidence: "fixture".to_owned(),
                    started_at: now,
                    updated_at: now,
                    finished_at: None,
                    last_turn_timing: None,
                    exit_code: None,
                    resume_block_reason: None,
                },
                project_root: project.root,
                messages: Vec::new(),
                terminal_failure: None,
            },
        );
        let state = Arc::new(Mutex::new(runtime));

        finish_agent(&state, agent_id, None, Some(0));

        let state = state.lock().expect("fixture state should lock");
        assert_eq!(state.agents[&agent_id].run.state, AgentState::Completed);
        assert_eq!(state.attention.len(), 1);
        assert_eq!(state.attention[0].kind, AttentionKind::Completed);
        assert_eq!(state.attention[0].agent_id, Some(agent_id));
        assert_eq!(state.attention[0].project_id, Some(project.id));
        assert_eq!(state.attention[0].project_name.as_deref(), Some("Fixture"));
        assert_eq!(
            state.attention[0].agent_name.as_deref(),
            Some("Notification test")
        );
        let persisted = state.store.load().expect("persisted state should load");
        assert_eq!(persisted.attention.len(), 1);
        assert_eq!(persisted.attention[0].kind, AttentionKind::Completed);
    }

    #[test]
    fn assistant_and_tool_text_cannot_create_false_permission_failures() {
        let mut runtime = test_runtime();
        let project = Project::new("Safe project", "/tmp/safe-content");
        runtime.store.upsert_project(&project).unwrap();
        runtime.projects.insert(project.root_key(), project.clone());
        let agent_id = AgentId::new();
        let now = Utc::now();
        runtime.agents.insert(
            agent_id,
            AgentRecord {
                run: AgentRun {
                    coordinator_group: None,
                    id: agent_id,
                    provider: AgentProvider::Codex,
                    state: AgentState::Working,
                    can_stop: false,
                    launch_mode: CodexLaunchMode::Exec,
                    execution_profile: AgentExecutionProfile::default(),
                    project_id: project.id,
                    task_id: None,
                    pane_id: None,
                    native_session_id: Some("thread-safe".to_owned()),
                    codex_title: Some("Safety test".to_owned()),
                    provisional_title: None,
                    naming_failed: false,
                    user_title: None,
                    origin_codex_home: None,
                    current_prompt: Some("explain the detector".to_owned()),
                    last_visible_action: None,
                    state_confidence: 1.0,
                    state_evidence: "fixture".to_owned(),
                    started_at: now,
                    updated_at: now,
                    finished_at: None,
                    last_turn_timing: None,
                    exit_code: None,
                    resume_block_reason: None,
                },
                project_root: project.root,
                messages: Vec::new(),
                terminal_failure: None,
            },
        );
        let state = Arc::new(Mutex::new(runtime));

        handle_codex_stdout_line(
            &state,
            agent_id,
            None,
            r#"{"type":"item.completed","item":{"type":"command_execution","command":"patch source containing writing is blocked by a read-only sandbox and block"}}"#,
        );
        handle_codex_stdout_line(
            &state,
            agent_id,
            None,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"This answer discusses workspace_permission_denial and writing is blocked, but reports no failure."}}"#,
        );
        handle_codex_stdout_line(&state, agent_id, None, r#"{"type":"turn.completed"}"#);
        finish_agent(&state, agent_id, None, Some(0));

        let state = state.lock().expect("fixture state should lock");
        assert_eq!(state.agents[&agent_id].run.state, AgentState::Completed);
        assert!(state.agents[&agent_id].terminal_failure.is_none());
        assert_eq!(state.attention.len(), 1);
        assert_eq!(state.attention[0].kind, AttentionKind::Completed);
        assert_eq!(
            state
                .agents
                .get(&agent_id)
                .unwrap()
                .messages
                .iter()
                .filter(|message| message.role == AgentChatRole::System)
                .count(),
            0
        );
    }

    #[test]
    fn structured_turn_failure_is_visible_in_chat_and_attention() {
        let mut runtime = test_runtime();
        let project = Project::new("Fixture", "/tmp/fixture");
        runtime.store.upsert_project(&project).unwrap();
        runtime.projects.insert(project.root_key(), project.clone());
        let agent_id = AgentId::new();
        let now = Utc::now();
        runtime.agents.insert(
            agent_id,
            AgentRecord {
                run: AgentRun {
                    coordinator_group: None,
                    id: agent_id,
                    provider: AgentProvider::Codex,
                    state: AgentState::Working,
                    can_stop: false,
                    launch_mode: CodexLaunchMode::Exec,
                    execution_profile: AgentExecutionProfile::default(),
                    project_id: project.id,
                    task_id: None,
                    pane_id: None,
                    native_session_id: Some("thread-quota".to_owned()),
                    codex_title: None,
                    provisional_title: None,
                    naming_failed: false,
                    user_title: None,
                    origin_codex_home: None,
                    current_prompt: Some("test".to_owned()),
                    last_visible_action: None,
                    state_confidence: 1.0,
                    state_evidence: "fixture".to_owned(),
                    started_at: now,
                    updated_at: now,
                    finished_at: None,
                    last_turn_timing: None,
                    exit_code: None,
                    resume_block_reason: None,
                },
                project_root: project.root,
                messages: Vec::new(),
                terminal_failure: None,
            },
        );
        let state = Arc::new(Mutex::new(runtime));

        handle_codex_stdout_line(
            &state,
            agent_id,
            None,
            r#"{"type":"task_complete","payload":{"error":{"message":"You've hit your usage limit.","code":"usage_limit_exceeded"}}}"#,
        );
        finish_agent(&state, agent_id, None, Some(1));

        let state = state.lock().expect("fixture state should lock");
        assert_eq!(state.agents[&agent_id].messages.len(), 1);
        assert_eq!(
            state.agents[&agent_id].messages[0].text,
            "You've hit your usage limit. (code: usage_limit_exceeded)"
        );
        assert_eq!(
            state.attention[0].body,
            "You've hit your usage limit. (code: usage_limit_exceeded)"
        );
    }

    #[test]
    fn codex_thread_cannot_resume_in_another_project() {
        let mut runtime = test_runtime();
        let project = Project::new("Original", "/tmp/original");
        runtime.store.upsert_project(&project).unwrap();
        runtime.projects.insert(project.root_key(), project.clone());
        let agent_id = AgentId::new();
        let now = Utc::now();
        runtime.agents.insert(
            agent_id,
            AgentRecord {
                run: AgentRun {
                    coordinator_group: None,
                    id: agent_id,
                    provider: AgentProvider::Codex,
                    state: AgentState::Failed,
                    can_stop: false,
                    launch_mode: CodexLaunchMode::Exec,
                    execution_profile: AgentExecutionProfile::default(),
                    project_id: project.id,
                    task_id: None,
                    pane_id: None,
                    native_session_id: Some("thread-123".to_owned()),
                    codex_title: None,
                    provisional_title: None,
                    naming_failed: false,
                    user_title: None,
                    origin_codex_home: None,
                    current_prompt: None,
                    last_visible_action: None,
                    state_confidence: 1.0,
                    state_evidence: "fixture".to_owned(),
                    started_at: now,
                    updated_at: now,
                    finished_at: None,
                    last_turn_timing: None,
                    exit_code: None,
                    resume_block_reason: None,
                },
                project_root: project.root,
                messages: Vec::new(),
                terminal_failure: None,
            },
        );
        let state = Arc::new(Mutex::new(runtime));

        let error = validate_thread_project(&state, "thread-123", Path::new("/tmp/other"))
            .expect_err("cross-project resume must fail");

        assert!(error.contains("belongs to /tmp/original, not /tmp/other"));
    }

    #[test]
    fn project_files_are_scoped_readable_and_revision_safe() {
        let mut runtime = test_runtime();
        let root = runtime.paths.data_dir.join("editable-project");
        fs::create_dir_all(root.join("lib")).expect("fixture directory should exist");
        fs::write(root.join("README.md"), "before\n").expect("fixture file should exist");
        fs::write(root.join("lib/main.dart"), "void main() {}\n")
            .expect("nested fixture should exist");
        fs::create_dir_all(root.join(".git")).expect("excluded fixture should exist");
        let project = Project::new("Editable", &root);
        runtime.store.upsert_project(&project).unwrap();
        runtime.projects.insert(project.root_key(), project.clone());
        let state = Arc::new(Mutex::new(runtime));

        let ServerResponse::ProjectDirectory(directory) =
            list_project_directory(Arc::clone(&state), project.id, "")
        else {
            panic!("root directory should list");
        };
        assert_eq!(
            directory
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["lib", "README.md"]
        );

        let ServerResponse::ProjectFile(file) =
            read_project_file(Arc::clone(&state), project.id, "README.md")
        else {
            panic!("text file should open");
        };
        assert_eq!(file.content, "before\n");
        let stale_revision = file.revision.clone();
        let ServerResponse::ProjectFileSaved(saved) = write_project_file(
            Arc::clone(&state),
            project.id,
            "README.md",
            Some(&file.revision),
            "after\n",
        ) else {
            panic!("matching revision should save");
        };
        assert_ne!(saved.revision, stale_revision);
        assert_eq!(
            fs::read_to_string(root.join("README.md")).unwrap(),
            "after\n"
        );

        assert!(matches!(
            write_project_file(
                Arc::clone(&state),
                project.id,
                "README.md",
                Some(&stale_revision),
                "overwrite\n",
            ),
            ServerResponse::Error(ProtocolError { ref code, .. }) if code == "file_changed"
        ));
        assert!(matches!(
            read_project_file(state, project.id, "../outside.txt"),
            ServerResponse::Error(ProtocolError { ref code, .. }) if code == "invalid_project_path"
        ));
    }

    #[test]
    fn commercial_upgrade_is_deferred_without_stopping_active_agents() {
        assert!(commercial_upgrade_deferred(0).is_none());
        assert!(matches!(
            commercial_upgrade_deferred(2),
            Some(ServerResponse::Error(ProtocolError { ref code, ref message }))
                if code == "commercial_upgrade_deferred"
                    && message.contains("2 active agents")
                    && message.contains("not interrupt")
        ));
    }
}

#[cfg(test)]
include!("task_tests.rs");
#[cfg(test)]
include!("remote_task_handoff_tests.rs");

#[cfg(test)]
include!("skill_tests.rs");

#[cfg(test)]
include!("acceptance_tests.rs");

/// Shared registration for local additions and completed clones.
fn register_local_project(
    state: &Arc<Mutex<RuntimeState>>,
    project: Project,
) -> Result<Project, ProtocolError> {
    ensure_project_metadata(&project).map_err(|error| ProtocolError {
        code: "project_metadata_failed".into(),
        message: error.to_string(),
    })?;
    save_project_config(&project).map_err(|error| ProtocolError {
        code: "project_config_failed".into(),
        message: error.to_string(),
    })?;
    let mut state = state.lock().expect("runtime state lock");
    state
        .store
        .upsert_project(&project)
        .map_err(|error| ProtocolError {
            code: "project_store_failed".into(),
            message: error.to_string(),
        })?;
    state.projects.insert(project.root_key(), project.clone());
    state.broadcast(ServerEvent::ProjectChanged(project.clone()));
    Ok(project)
}
