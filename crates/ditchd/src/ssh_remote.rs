use ditch_core::{Project, ProjectExecutionTarget, ProjectGitPolicy};
use ditch_protocol::{
    ClientRequest, Envelope, RemoteCheckState, RemoteDirectory, RemoteRuntimeHandshake,
    RemoteSetupCheck, RemoteSetupStatus, ServerEvent, ServerResponse,
};
use ditch_ssh::{
    AskpassGuard, NewSshHost, ResolvedSshHost, SshError, SshHostSummary, append_config_entry,
    base_ssh_command, bridge_command, configure_askpass, default_config_path, discover_hosts,
    load_password, render_config_entry, resolve_host, run_fixed_admin_authenticated, save_password,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

thread_local! {
    static OPERATION_ID: std::cell::Cell<Option<Uuid>> = const { std::cell::Cell::new(None) };
}

/// One user command keeps its receipt identity through the Mac's SSH dispatch.
/// The guard restores nested calls and unwinding; read-only calls use fresh IDs.
pub fn with_operation_id<T>(id: Uuid, run: impl FnOnce() -> T) -> T {
    struct Reset(Option<Uuid>);
    impl Drop for Reset {
        fn drop(&mut self) {
            OPERATION_ID.set(self.0);
        }
    }
    let _reset = Reset(OPERATION_ID.replace(Some(id)));
    run()
}

fn preflight_script() -> String {
    PREFLIGHT_SCRIPT.replace("$HOME/.ditch/", &format!("$HOME/{}/", ditch_product::deployment::REMOTE_DIRECTORY))
}

fn runtime_identity_matches(status: &ditch_protocol::RuntimeStatus) -> bool {
    (status.deployment_environment == ditch_product::deployment::ENVIRONMENT
        || (status.deployment_environment.is_empty() && ditch_product::deployment::ENVIRONMENT == "production"))
        && status.edition == super::RUNTIME_EDITION
}

const PREFLIGHT_SCRIPT: &str = r#"set -eu
printf 'home\t%s\n' "$HOME"
printf 'os\t%s\n' "$(uname -s 2>/dev/null || printf unknown)"
printf 'arch\t%s\n' "$(uname -m 2>/dev/null || printf unknown)"
if command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; then printf 'service\tsystemd-user\n';
elif [ "$(uname -s 2>/dev/null || true)" = Darwin ] && command -v launchctl >/dev/null 2>&1; then printf 'service\tlaunchd-user\n';
else printf 'service\tunavailable\n'; fi
if [ "$(uname -s 2>/dev/null || true)" = Linux ] && command -v loginctl >/dev/null 2>&1; then
  printf 'persistence\t%s\n' "$(loginctl show-user "$(id -un)" -p Linger --value 2>/dev/null || printf unknown)"
else printf 'persistence\tnot-applicable\n'; fi
if command -v git >/dev/null 2>&1; then printf 'git\t%s\n' "$(git --version 2>/dev/null | head -n 1)"; else printf 'git\tmissing\n'; fi
codex_binary=$(command -v codex 2>/dev/null || true)
[ -n "$codex_binary" ] || [ ! -x "$HOME/.local/bin/codex" ] || codex_binary="$HOME/.local/bin/codex"
if [ -n "$codex_binary" ]; then
  printf 'codex\t%s\n' "$("$codex_binary" --version 2>/dev/null | head -n 1)"
  if "$codex_binary" login status >/dev/null 2>&1; then printf 'codex_auth\tready\n'; else printf 'codex_auth\trequired\n'; fi
  if [ "$(uname -s 2>/dev/null || true)" != Linux ]; then printf 'codex_sandbox\tready\n';
  elif "$codex_binary" sandbox -P :workspace -C "$HOME" /bin/true >/dev/null 2>&1; then printf 'codex_sandbox\tready\n';
  else printf 'codex_sandbox\tunavailable\n'; fi
else printf 'codex\tmissing\n'; printf 'codex_auth\tunavailable\n'; fi
if [ -x "$HOME/.ditch/bin/current/ditchd" ]; then
  printf 'runtime\t%s\n' "$("$HOME/.ditch/bin/current/ditchd" version-json 2>/dev/null || printf invalid)"
else printf 'runtime\tmissing\n'; fi
if command -v apt-get >/dev/null 2>&1; then printf 'package_manager\tapt\n';
elif command -v dnf >/dev/null 2>&1; then printf 'package_manager\tdnf\n';
elif command -v yum >/dev/null 2>&1; then printf 'package_manager\tyum\n';
elif command -v zypper >/dev/null 2>&1; then printf 'package_manager\tzypper\n';
elif command -v brew >/dev/null 2>&1; then printf 'package_manager\tbrew\n';
else printf 'package_manager\tunknown\n'; fi
"#;

#[cfg(test)]
type TestRpc =
    Arc<dyn Fn(&str, Uuid, ClientRequest) -> Result<ServerResponse, SshError> + Send + Sync>;

#[derive(Clone, Default)]
pub struct RemoteConnectionManager {
    #[cfg(test)]
    pub test_rpc: Option<TestRpc>,
    bridges: Arc<Mutex<HashMap<String, Arc<Mutex<Bridge>>>>>,
    interactive_bridges: Arc<Mutex<HashMap<String, Arc<Mutex<Bridge>>>>>,
    interactive_queues: Arc<Mutex<HashMap<String, Arc<Mutex<InteractiveQueue>>>>>,

    session_passwords: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    event_cancellations: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    event_readiness: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    event_cursors: Arc<Mutex<HashMap<String, (Uuid, u64)>>>,
    maintenance_hosts: Arc<Mutex<HashSet<String>>>,
    updates: Arc<Mutex<HashMap<String, RequestedUpdate>>>,
}

include!("remote_updates.rs");

struct RemoteMaintenanceGuard {
    hosts: Arc<Mutex<HashSet<String>>>,
    identity: String,
}

fn maintenance_identity(host: &ResolvedSshHost) -> String {
    // SSH aliases for the same configured host/account share admission.
    serde_json::to_string(&(&host.hostname, &host.user, host.port)).unwrap()
}
impl Drop for RemoteMaintenanceGuard {
    fn drop(&mut self) {
        self.hosts.lock().unwrap().remove(&self.identity);
    }
}

#[derive(Default)]
struct InteractiveQueue {
    waiting: VecDeque<(Uuid, String)>,
    active: bool,
    cancelled: bool,
    last_terminal: Option<String>,
    last_wait_diagnostic: Option<Instant>,
}

struct InteractivePermit(Arc<Mutex<InteractiveQueue>>, String);
impl Drop for InteractivePermit {
    fn drop(&mut self) {
        let mut queue = self.0.lock().unwrap();
        queue.active = false;
        queue.last_terminal = Some(self.1.clone());
    }
}

fn admit_interactive(queue: Arc<Mutex<InteractiveQueue>>, terminal: String, deadline: Instant) -> Result<InteractivePermit, SshError> {
    let ticket = Uuid::new_v4();
    let queued_at = Instant::now();
    {
        let mut locked = queue.lock().unwrap();
        if locked.waiting.len() >= 32 {
            return Err(SshError::Failed("Terminal request queue is full; input was not sent".into()));
        }
        locked.waiting.push_back((ticket, terminal.clone()));
    }
    loop {
        {
            let mut locked = queue.lock().unwrap();
            if locked.cancelled || Instant::now() >= deadline {
                locked.waiting.retain(|(id, _)| *id != ticket);
                log_interactive_wait(&mut locked, &terminal, queued_at, "not_dispatched");
                return Err(SshError::Timeout);
            }
            // Round-robin across terminals, FIFO within each terminal.
            let next = locked.waiting.iter().position(|(_, key)| Some(key) != locked.last_terminal.as_ref()).unwrap_or(0);
            if !locked.active && locked.waiting.get(next).is_some_and(|(id, _)| *id == ticket) {
                locked.waiting.remove(next);
                locked.active = true;
                log_interactive_wait(&mut locked, &terminal, queued_at, "admitted");
                drop(locked);
                return Ok(InteractivePermit(queue, terminal));
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn log_interactive_wait(queue: &mut InteractiveQueue, terminal: &str, queued_at: Instant, outcome: &str) {
    if queued_at.elapsed() < Duration::from_millis(100)
        || queue.last_wait_diagnostic.is_some_and(|last| last.elapsed() < Duration::from_secs(1)) {
        return;
    }
    queue.last_wait_diagnostic = Some(Instant::now());
    eprintln!("terminal_bridge_queue terminal={terminal} pending={} wait_ms={} outcome={outcome}",
        queue.waiting.len(), queued_at.elapsed().as_millis());
}

fn terminal_request_key(request: &ClientRequest) -> Option<String> {
    match request {
        ClientRequest::WriteProjectTerminal { terminal_id, .. }
        | ClientRequest::ResizeProjectTerminal { terminal_id, .. }
        | ClientRequest::CloseProjectTerminal { terminal_id }
        | ClientRequest::ResumeProjectTerminalInput { terminal_id } => Some(terminal_id.to_string()),
        ClientRequest::OpenProjectTerminal { project_id, .. }
        | ClientRequest::GetProjectTerminalStatus { project_id } => Some(format!("{project_id:?}")),
        _ => None,
    }
}

struct Bridge {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    buffered: Vec<u8>,
    verified: bool,
    clock_offset_ms: i64,
    _askpass: Option<AskpassGuard>,
}

#[derive(Deserialize)]
struct RemoteSequencedEvent {
    #[serde(default)]
    subscription_reset: Option<bool>,
    #[serde(default)]
    epoch: Uuid,
    sequence: u64,
    event: ServerEvent,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl RemoteConnectionManager {
    fn begin_maintenance(&self, host: &ResolvedSshHost) -> Result<RemoteMaintenanceGuard, SshError> {
        let identity = maintenance_identity(host);
        if !self.maintenance_hosts.lock().unwrap().insert(identity.clone()) {
            return Err(SshError::Failed("Another repair is already running for this remote account.".into()));
        }
        Ok(RemoteMaintenanceGuard { hosts: Arc::clone(&self.maintenance_hosts), identity })
    }
    pub fn remember_session_password(&self, alias: &str, password: Vec<u8>) {
        if let Some(mut old) = self
            .session_passwords
            .lock()
            .unwrap()
            .insert(alias.to_owned(), password)
        {
            old.fill(0);
        }
    }

    pub(crate) fn password_for(&self, resolved: &ResolvedSshHost) -> Option<Vec<u8>> {
        self.session_passwords
            .lock()
            .unwrap()
            .get(&resolved.alias)
            .cloned()
            .or_else(|| load_password(&resolved.credential_id()).ok().flatten())
    }

    fn bridge(&self, alias: &str, interactive: bool) -> Result<Arc<Mutex<Bridge>>, SshError> {
        let bridges = if interactive { &self.interactive_bridges } else { &self.bridges };
        if let Some(value) = bridges.lock().unwrap().get(alias).cloned() {
            return Ok(value);
        }
        let resolved = resolve_host(alias)?;
        observe("remote_host_connect_started", alias, Some("bridge"));
        let mut command = bridge_command(alias)?;
        let (prompts, guard) =
            configure_askpass(&mut command, self.password_for(&resolved), false)?;
        let mut child = command
            .spawn()
            .map_err(|error| SshError::Failed(error.to_string()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| SshError::Failed("SSH bridge has no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| SshError::Failed("SSH bridge has no stdout".into()))?;
        if let Some(mut stderr) = child.stderr.take() {
            std::thread::spawn(move || {
                // Drain to prevent transport backpressure. SSH diagnostics are
                // intentionally not copied into runtime logs because prompts
                // can contain private host/user details.
                let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            });
        }
        if let Some(prompt) = prompts.host_key_prompt() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SshError::Failed(prompt));
        }
        nonblocking(&stdin)?;
        nonblocking(&stdout)?;
        let value = Arc::new(Mutex::new(Bridge {
            child,
            stdin,
            stdout,
            buffered: Vec::new(),
            verified: false,
            clock_offset_ms: 0,
            _askpass: Some(guard),
        }));
        let value = bridges
            .lock()
            .unwrap()
            .entry(alias.to_owned())
            .or_insert(value)
            .clone();
        observe("remote_daemon_connected", alias, None);
        Ok(value)
    }

    pub fn request(&self, alias: &str, request: ClientRequest) -> Result<ServerResponse, SshError> {
        let needs_ollama = request_needs_ollama(&request);
        let terminal_key = terminal_request_key(&request);
        let interactive = terminal_key.is_some();
        let read_only = matches!(
            request,
            ClientRequest::Health
                | ClientRequest::GetProjectTerminalStatus { .. }
                | ClientRequest::RuntimeStatus
                | ClientRequest::Snapshot
                | ClientRequest::HostIdentityStatus
                | ClientRequest::ListProjects
                | ClientRequest::ListAgentMessages { .. }
                | ClientRequest::RejoinAgent { .. }
                | ClientRequest::GetOperationOutcome { .. }
                | ClientRequest::GetPermissionRequest { .. }
                | ClientRequest::ListFilesystemDirectory { .. }
                | ClientRequest::Ollama(ditch_core::ollama::OllamaRequest {
                    operation: ditch_core::ollama::OllamaOperation::List,
                    ..
                })
        );
        // Pause this Mac's schedulers too, including the legacy maintenance
        // window. Status/rejoin and explicit stop controls remain available.
        if matches!(request, ClientRequest::StartRemoteCodexAppServerSession { .. }
            | ClientRequest::ResumeRemoteCodexAppServerSession { .. }
            | ClientRequest::PromptRemoteCodexAppServerAgent { .. }
            | ClientRequest::StartCodexSession { .. } | ClientRequest::ResumeCodexSession { .. }
            | ClientRequest::PromptAgent { .. } | ClientRequest::OpenProjectTerminal { .. })
            && !self.maintenance_hosts.lock().unwrap().is_empty()
        {
            let identity = maintenance_identity(&resolve_host(alias)?);
            if self.maintenance_hosts.lock().unwrap().contains(&identity) {
                return Err(SshError::Failed("Remote runtime repair is in progress; new work is temporarily paused.".into()));
            }
        }
        // Recovery controls must remain usable for already-running older sessions.
        // Only new turns need the policy/model/confirmation contract.
        let needs_session_controls = matches!(
            request,
            ClientRequest::StartRemoteCodexAppServerSession { .. }
                | ClientRequest::ResumeRemoteCodexAppServerSession { .. }
                | ClientRequest::PromptRemoteCodexAppServerAgent { .. }
                | ClientRequest::StartCodexSession { .. }
                | ClientRequest::ResumeCodexSession { .. }
                | ClientRequest::PromptAgent { .. }
        );
        let operation_id = if read_only {
            Uuid::new_v4()
        } else {
            OPERATION_ID.get().unwrap_or_else(Uuid::new_v4)
        };
        #[cfg(test)]
        if let Some(rpc) = &self.test_rpc {
            return rpc(alias, operation_id, request);
        }
        let budget = match &request {
            ClientRequest::WriteProjectTerminal { expires_at_ms: Some(until), .. } => {
                let left = until.saturating_sub(chrono::Utc::now().timestamp_millis());
                if left <= 0 { return Ok(super::protocol_error("terminal_write_expired", "Input expired before dispatch; it was not sent")); }
                Duration::from_millis(left as u64).min(Duration::from_secs(5))
            }
            _ => Duration::from_secs(if interactive { 5 } else { 30 }),
        };
        let deadline = Instant::now() + budget;
        let _permit = if let Some(key) = terminal_key {
            let queue = self.interactive_queues.lock().unwrap().entry(alias.to_owned()).or_default().clone();
            match admit_interactive(queue, key, deadline) {
                Ok(permit) => Some(permit),
                Err(_) => return Ok(super::protocol_error("terminal_not_dispatched",
                    "Terminal input was not sent because the interactive queue is unavailable. Reconnect before typing again.")),
            }
        } else { None };
        let entry = match self.bridge(alias, interactive) {
            Ok(entry) => entry,
            Err(_) if interactive => return Ok(super::protocol_error("terminal_not_dispatched",
                "Terminal input was not sent because its connection could not be opened.")),
            Err(error) => return Err(error),
        };
        let mut dispatched = false;
        let mut acquired = false;
        let mut result = (|| {
            if _permit.as_ref().is_some_and(|permit| permit.0.lock().unwrap().cancelled) {
                return Err(SshError::Failed("Terminal connection was replaced before dispatch".into()));
            }
            let mut bridge = loop {
                if Instant::now() >= deadline { return Err(SshError::Timeout); }
                match entry.try_lock() {
                    Ok(bridge) => break bridge,
                    Err(std::sync::TryLockError::Poisoned(_)) => {
                        return Err(SshError::Failed("SSH bridge lock failed".into()));
                    }
                    Err(_) if Instant::now() >= deadline => return Err(SshError::Timeout),
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            };
            acquired = true;
            if (!read_only || needs_ollama || interactive || ditch_product::deployment::ENVIRONMENT == "staging")
                && (!bridge.verified || needs_session_controls || needs_ollama)
            {
                match bridge.exchange(ClientRequest::RuntimeStatus, deadline, true)? {
                    ServerResponse::RuntimeStatus(status) if !runtime_identity_matches(&status) => {
                        return Err(SshError::Failed("Remote runtime environment or edition does not match this app. No command was sent.".into()));
                    }
                    ServerResponse::RuntimeStatus(status)
                        if status
                            .capabilities
                            .iter()
                            .any(|c| c == "remote_runtime_protocol_v4")
                            && (!interactive || status.capabilities.iter().any(|c| c == "project_terminal_io_v1"))
                            && (!needs_ollama
                                || status
                                    .capabilities
                                    .iter()
                                    .any(|c| c == crate::ollama::CAPABILITY))
                            && (!needs_session_controls
                                || status
                                    .capabilities
                                    .iter()
                                    .any(|c| c == "app_server_sessions_v2")) =>
                    {
                        bridge.verified = true
                    }
                    _ if interactive => return Ok(super::protocol_error("terminal_upgrade_required",
                        "Upgrade the remote runtime to use reliable terminal input and recovery.")),
                    _ => {
                        return Err(SshError::Failed(
                            "Remote runtime upgrade required before sending commands".into(),
                        ));
                    }
                }
            }
            if Instant::now() >= deadline { return Err(SshError::Timeout); }
            dispatched = true;
            bridge.exchange_with_id(operation_id, request, deadline, read_only && !interactive)
        })();
        if interactive && result.is_ok() && !self.interactive_bridges.lock().unwrap()
            .get(alias).is_some_and(|current| Arc::ptr_eq(current, &entry)) {
            result = Err(SshError::Failed("Terminal connection was replaced; reconnect to reconcile its state".into()));
        }
        if result.is_err() && acquired {
            // An expired request must never evict a replacement connection.
            let mut bridges = if interactive { self.interactive_bridges.lock().unwrap() } else { self.bridges.lock().unwrap() };
            if bridges
                .get(alias)
                .is_some_and(|current| Arc::ptr_eq(current, &entry))
            {
                bridges.remove(alias);
            }
        }
        if result.is_err() && !interactive && !read_only && dispatched {
            // Only query the receipt after losing an acknowledgement. Retrying
            // the mutation itself could submit the user's prompt twice.
            if let Ok(ServerResponse::OperationOutcome {
                state,
                response: Some(response),
                ..
            }) = self.request(
                alias,
                ClientRequest::GetOperationOutcome {
                    request_id: operation_id,
                },
            ) && state == "completed"
                && let Ok(response) = serde_json::from_value(response)
            {
                return Ok(response);
            }
        }
        if result.is_err() && !interactive && !read_only && dispatched {
            return Ok(super::protocol_error(
                "operation_outcome_unknown",
                format!(
                    "Operation {operation_id} may have reached the remote runtime; reconnect and check its receipt before sending new work"
                ),
            ));
        }
        if result.is_err() && interactive && !dispatched {
            return Ok(super::protocol_error("terminal_not_dispatched",
                "The terminal request expired or failed before dispatch; input was not sent."));
        }
        if result.is_err() && interactive && dispatched && !read_only {
            return Ok(super::protocol_error("terminal_delivery_unknown",
                "Terminal delivery is uncertain. Reconnect and inspect the shell before resuming; input will not be replayed."));
        }
        result
    }

    pub fn wait_for_terminal_events(&self, alias: &str) -> bool {
        #[cfg(test)]
        if self.test_rpc.is_some() { return true; }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if self.event_readiness.lock().unwrap().get(alias).is_some_and(|ready| ready.load(Ordering::Acquire)) {
                return true;
            }
            if Instant::now() >= deadline { return false; }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Opens a dedicated typed event subscription over OpenSSH. This is a
    /// second bridge process because a subscription is intentionally
    /// long-lived, while request/response RPCs remain serialized on the
    /// shared bridge. Neither bridge owns the remote daemon or its children.
    pub fn stream_events(
        &self,
        alias: &str,
        mut on_event: impl FnMut(Uuid, u64, ServerEvent, bool),
    ) -> Result<(), SshError> {
        let resolved = resolve_host(alias)?;
        let mut command = bridge_command(alias)?;
        let (prompts, guard) =
            configure_askpass(&mut command, self.password_for(&resolved), false)?;
        let mut child = command
            .spawn()
            .map_err(|error| SshError::Failed(error.to_string()))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| SshError::Failed("SSH event bridge has no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| SshError::Failed("SSH event bridge has no stdout".into()))?;
        if let Some(mut stderr) = child.stderr.take() {
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            });
        }
        if let Some(prompt) = prompts.host_key_prompt() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SshError::Failed(prompt));
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        self.event_readiness.lock().unwrap().insert(alias.to_owned(), ready.clone());
        if let Some(old) = self
            .event_cancellations
            .lock()
            .unwrap()
            .insert(alias.to_owned(), cancel.clone())
        {
            old.store(true, Ordering::Relaxed);
        }
        let cursor = self.event_cursors.lock().unwrap().get(alias).copied();
        let request = cursor.map_or(
            ClientRequest::SubscribeEvents { since_sequence: 0 },
            |(epoch, sequence)| ClientRequest::SubscribeEventsSince { epoch, sequence },
        );
        let result = (|| {
            nonblocking(&stdin)?;
            let mut stdout = stdout;
            nonblocking(&stdout)?;
            let mut buffered = Vec::new();
            if ditch_product::deployment::ENVIRONMENT == "staging" {
                let hello = Envelope::new(ClientRequest::RuntimeStatus);
                let mut bytes = serde_json::to_vec(&hello).map_err(|e| SshError::Failed(e.to_string()))?;
                bytes.push(b'\n');
                let deadline = Instant::now() + Duration::from_secs(15);
                write_frame(&mut stdin, &bytes, deadline)?;
                let line = read_frame(&mut stdout, &mut buffered, deadline, Some(&cancel))?;
                let reply: Envelope<ServerResponse> = serde_json::from_slice(&line)
                    .map_err(|e| SshError::Failed(e.to_string()))?;
                if reply.id != hello.id || reply.protocol_version != ditch_protocol::PROTOCOL_VERSION
                    || !matches!(reply.body, ServerResponse::RuntimeStatus(ref status) if runtime_identity_matches(status)) {
                    return Err(SshError::Failed("Remote event stream does not belong to this staging runtime.".into()));
                }
            }
            let mut bytes = serde_json::to_vec(&Envelope::new(request))
                .map_err(|error| SshError::Failed(error.to_string()))?;
            bytes.push(b'\n');
            write_frame(&mut stdin, &bytes, Instant::now() + Duration::from_secs(15))?;
            let mut last = cursor;
            let mut first_event = true;
            loop {
                let line = read_frame(
                    &mut stdout,
                    &mut buffered,
                    Instant::now() + Duration::from_secs(30),
                    Some(&cancel),
                )?;
                let envelope = serde_json::from_slice::<Envelope<RemoteSequencedEvent>>(&line)
                    .map_err(|error| {
                        SshError::Failed(format!("invalid remote daemon event: {error}"))
                    })?;
                let event = envelope.body;
                ready.store(true, Ordering::Release);
                if matches!(event.event, ServerEvent::Heartbeat) {
                    first_event = false;
                    continue;
                }
                let snapshot = matches!(event.event, ServerEvent::SnapshotReplaced(_));
                let reset = snapshot && event.subscription_reset.unwrap_or(first_event);
                first_event = false;
                if !reset && let Some((epoch, sequence)) = last {
                    if event.epoch == epoch && event.sequence <= sequence { continue; }
                    if event.epoch != epoch || event.sequence != sequence + 1 {
                        // Retain the last accepted cursor and try replay first.
                        return Err(SshError::Failed(
                            "Remote event discontinuity; replay required".into(),
                        ));
                    }
                }
                on_event(event.epoch, event.sequence, event.event, reset && last.is_some());
                last = Some((event.epoch, event.sequence));
                self.event_cursors
                    .lock()
                    .unwrap()
                    .insert(alias.to_owned(), last.unwrap());
            }
        })();
        ready.store(false, Ordering::Release);
        {
            let mut readiness = self.event_readiness.lock().unwrap();
            if readiness.get(alias).is_some_and(|current| Arc::ptr_eq(current, &ready)) {
                readiness.remove(alias);
            }
        }
        drop(guard);
        let _ = child.kill();
        let _ = child.wait();
        result
    }

    pub fn disconnect(&self, alias: &str) {
        if let Some(ready) = self.event_readiness.lock().unwrap().remove(alias) { ready.store(false, Ordering::Release); }
        self.bridges.lock().unwrap().remove(alias);
        self.interactive_bridges.lock().unwrap().remove(alias);
        if let Some(queue) = self.interactive_queues.lock().unwrap().remove(alias) {
            queue.lock().unwrap().cancelled = true;
        }
        if let Some(cancel) = self.event_cancellations.lock().unwrap().remove(alias) {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Bridge {
    fn exchange(
        &mut self,
        request: ClientRequest,
        deadline: Instant,
        legacy_read: bool,
    ) -> Result<ServerResponse, SshError> {
        self.exchange_with_id(Uuid::new_v4(), request, deadline, legacy_read)
    }

    fn exchange_with_id(
        &mut self,
        id: Uuid,
        request: ClientRequest,
        deadline: Instant,
        legacy_read: bool,
    ) -> Result<ServerResponse, SshError> {
        if Instant::now() >= deadline { return Err(SshError::Timeout); }
        let mut request = request;
        if let ClientRequest::WriteProjectTerminal { expires_at_ms: Some(until), .. } = &mut request {
            *until = until.saturating_add(self.clock_offset_ms);
        }
        let mut envelope = Envelope::new(request);
        envelope.id = id;
        let mut bytes =
            serde_json::to_vec(&envelope).map_err(|error| SshError::Failed(error.to_string()))?;
        bytes.push(b'\n');
        write_frame(&mut self.stdin, &bytes, deadline).map_err(|error| {
            if legacy_read {
                error
            } else {
                SshError::Failed(format!(
                    "Operation {id} outcome unknown after transport failure: {error}"
                ))
            }
        })?;
        let line = read_frame(&mut self.stdout, &mut self.buffered, deadline, None).map_err(|error| {
            if legacy_read { error } else { SshError::Failed(format!("Operation {} outcome unknown after transport failure: {error}. Rejoin before sending new work.", envelope.id)) }
        })?;
        let response: Envelope<ServerResponse> = serde_json::from_slice(&line)
            .map_err(|error| SshError::Failed(format!("Invalid SSH response: {error}")))?;
        if response.protocol_version != ditch_protocol::PROTOCOL_VERSION
            || (!legacy_read && response.id != envelope.id)
        {
            return Err(SshError::Failed("SSH response correlation mismatch".into()));
        }
        self.clock_offset_ms = response.sent_at.timestamp_millis().saturating_sub(chrono::Utc::now().timestamp_millis());
        Ok(response.body)
    }
}

fn nonblocking(io: &impl AsRawFd) -> Result<(), SshError> {
    let fd = io.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn wait_fd(
    fd: i32,
    events: i16,
    deadline: Instant,
    cancelled: Option<&AtomicBool>,
) -> Result<(), SshError> {
    loop {
        if cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(SshError::Failed("SSH connection replaced".into()));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(SshError::Timeout);
        }
        let mut descriptor = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let ready =
            unsafe { libc::poll(&mut descriptor, 1, left.as_millis().clamp(1, 200) as i32) };
        if ready > 0 {
            return Ok(());
        }
        if ready < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return Err(std::io::Error::last_os_error().into());
        }
    }
}

fn write_frame(
    writer: &mut (impl Write + AsRawFd),
    mut bytes: &[u8],
    deadline: Instant,
) -> Result<(), SshError> {
    while !bytes.is_empty() {
        wait_fd(writer.as_raw_fd(), libc::POLLOUT, deadline, None)?;
        match writer.write(bytes) {
            Ok(0) => return Err(SshError::Failed("SSH write disconnected".into())),
            Ok(count) => bytes = &bytes[count..],
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn read_frame(
    reader: &mut (impl Read + AsRawFd),
    buffered: &mut Vec<u8>,
    deadline: Instant,
    cancelled: Option<&AtomicBool>,
) -> Result<Vec<u8>, SshError> {
    loop {
        if cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(SshError::Failed("SSH connection replaced".into()));
        }
        if let Some(end) = buffered.iter().position(|byte| *byte == b'\n') {
            return Ok(buffered.drain(..=end).collect());
        }
        if buffered.len() > 4 * 1024 * 1024 {
            return Err(SshError::Failed("SSH frame exceeds limit".into()));
        }
        wait_fd(reader.as_raw_fd(), libc::POLLIN, deadline, cancelled)?;
        let mut chunk = [0; 8192];
        match reader.read(&mut chunk) {
            Ok(0) => return Err(SshError::Failed("SSH stream disconnected".into())),
            Ok(count) => buffered.extend_from_slice(&chunk[..count]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

pub fn ssh_hosts() -> Result<Vec<SshHostSummary>, SshError> {
    discover_hosts(&default_config_path())
}

pub fn ssh_host(alias: &str) -> Result<ResolvedSshHost, SshError> {
    resolve_host(alias)
}

pub fn preview_host(host: &NewSshHost) -> Result<String, SshError> {
    render_config_entry(host)
}

pub fn add_host(host: &NewSshHost) -> Result<(), SshError> {
    append_config_entry(&default_config_path(), host)
}

pub fn check_setup(
    connections: &RemoteConnectionManager,
    alias: &str,
    password: Option<String>,
    remember_password: bool,
    trust_unknown_host: bool,
) -> Result<RemoteSetupStatus, SshError> {
    observe("remote_host_connect_started", alias, Some("preflight"));
    let resolved = resolve_host(alias)?;
    let supplied = password.map(String::into_bytes);
    let credential = supplied
        .clone()
        .or_else(|| connections.password_for(&resolved));
    let (output, prompts) =
        run_fixed_admin_authenticated(alias, &preflight_script(), credential, trust_unknown_host)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        return Ok(failed_setup(
            alias,
            "Host key changed. Stop and verify the host's known_hosts entry before reconnecting.",
            Some(stderr.chars().take(4096).collect()),
        ));
    }
    if !output.status.success() {
        if let Some(prompt) = prompts.host_key_prompt() {
            return Ok(RemoteSetupStatus {
                ssh_host_alias: alias.to_owned(),
                remote_machine_id: None,
                ready: false,
                connection_state: "host_key_confirmation_required".into(),
                home_directory: None,
                checks: vec![check(
                    "ssh",
                    "SSH",
                    RemoteCheckState::AuthenticationRequired,
                    "Trust this host key to continue",
                    Some(prompt.clone()),
                )],
                handshake: empty_handshake(),
                host_key_fingerprint: fingerprint(&prompt),
                last_error: None,
            });
        }
        observe("remote_host_offline", alias, Some("preflight_failed"));
        return Ok(failed_setup(
            alias,
            "SSH authentication failed or the host is unavailable.",
            Some(stderr.chars().take(4096).collect()),
        ));
    }
    if let Some(secret) = supplied {
        connections.remember_session_password(alias, secret.clone());
        if remember_password {
            save_password(&resolved.credential_id(), &secret)?;
        }
    }
    let values = parse_preflight(&output.stdout);
    check_setup_from_preflight(connections, alias, values)
}

// Keep setup evaluation shared with tests so they exercise the resulting
// connection state and host identity lookup, not just capability predicates.
fn check_setup_from_preflight(
    connections: &RemoteConnectionManager,
    alias: &str,
    values: HashMap<String, String>,
) -> Result<RemoteSetupStatus, SshError> {
    let os = values.get("os").cloned().unwrap_or_default();
    let arch = values.get("arch").cloned().unwrap_or_default();
    let supported = matches!(os.as_str(), "Linux" | "Darwin")
        && matches!(
            (os.as_str(), arch.as_str()),
            ("Linux", "x86_64" | "aarch64" | "arm64") | ("Darwin", "arm64" | "x86_64")
        );
    let runtime_value = values
        .get("runtime")
        .cloned()
        .unwrap_or_else(|| "missing".into());
    observe("remote_host_connected", alias, None);
    if runtime_value == "missing" {
        observe("remote_runtime_missing", alias, None);
    }
    let runtime_json = serde_json::from_str::<serde_json::Value>(&runtime_value).ok();
    let server_version = runtime_json
        .as_ref()
        .and_then(|value| value.get("version"))
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    let server_protocol = runtime_json
        .as_ref()
        .and_then(|value| value.get("remote_runtime_protocol_version"))
        .and_then(|value| value.as_u64())
        .and_then(|value| u16::try_from(value).ok());
    let server_build = runtime_json
        .as_ref()
        .and_then(|value| value.get("build_identifier"))
        .and_then(|value| value.as_str());
    let local_build = option_env!("DITCH_BUILD_IDENTIFIER").unwrap_or(env!("CARGO_PKG_VERSION"));
    let exact = server_version.as_deref() == Some(env!("CARGO_PKG_VERSION"))
        && server_protocol == Some(ditch_protocol::REMOTE_RUNTIME_PROTOCOL_VERSION)
        && server_build == Some(local_build);
    // Older runtimes omit the environment in version-json. Validate those using
    // RuntimeStatus before accepting the connection; never infer staging from a path.
    let environment_matches = runtime_json.as_ref()
        .and_then(|v| v.get("deployment_environment")).and_then(|v| v.as_str())
        .is_none_or(|environment| environment == ditch_product::deployment::ENVIRONMENT);
    let compatible = environment_matches
        && server_protocol == Some(ditch_protocol::REMOTE_RUNTIME_PROTOCOL_VERSION);
    let staging = ditch_product::deployment::ENVIRONMENT == "staging";
    let server_number = runtime_json.as_ref().and_then(|v| v.get("build_number"))
        .and_then(|v| v.as_str()).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let local_number = option_env!("DITCH_BUILD_NUMBER").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let newer = !staging && server_number > local_number && server_number > 0;
    let mut checks = vec![
        check(
            "ssh",
            "SSH",
            RemoteCheckState::Ready,
            "Connected securely",
            None,
        ),
        check(
            "platform",
            "Platform",
            if supported {
                RemoteCheckState::Ready
            } else {
                RemoteCheckState::Failed
            },
            &format!("{os} {arch}"),
            None,
        ),
        check(
            "runtime",
            if staging { "Ditch Staging Runtime" } else { "Ditch Runtime" },
            if !environment_matches {
                RemoteCheckState::Failed
            } else if exact || (compatible && (newer || staging)) {
                RemoteCheckState::Ready
            } else if newer {
                RemoteCheckState::Failed
            } else if runtime_value == "missing" {
                RemoteCheckState::Missing
            } else {
                RemoteCheckState::InstallAvailable
            },
            if !environment_matches {
                "Runtime belongs to another environment"
            } else if staging && compatible {
                "Compatible staging runtime installed"
            } else if exact {
                "Exact version installed"
            } else if newer && compatible {
                "Compatible newer runtime installed"
            } else if newer {
                "Update this Mac's Ditch app to connect to the newer remote runtime"
            } else if runtime_value == "missing" {
                "Not installed"
            } else {
                "Version update required"
            },
            None,
        ),
    ];
    if staging && compatible && !exact {
        checks.push(check("runtime_update", "Staging runtime update", RemoteCheckState::InstallAvailable,
            "Install / Repair to use this app's runtime build", None));
    }
    let git = values.get("git").map(String::as_str).unwrap_or("missing");
    let package_manager = values
        .get("package_manager")
        .map(String::as_str)
        .unwrap_or("unknown");
    let git_instructions = match package_manager {
        "apt" => Some("sudo apt-get update && sudo apt-get install git"),
        "dnf" => Some("sudo dnf install git"),
        "yum" => Some("sudo yum install git"),
        "zypper" => Some("sudo zypper install git"),
        "brew" => Some("brew install git"),
        _ => None,
    }
    .map(str::to_owned);
    checks.push(check(
        "git",
        "Git",
        if git == "missing" {
            if package_manager == "brew" {
                RemoteCheckState::InstallAvailable
            } else {
                RemoteCheckState::ManualActionRequired
            }
        } else {
            RemoteCheckState::Ready
        },
        git,
        git_instructions,
    ));
    let codex = values.get("codex").map(String::as_str).unwrap_or("missing");
    checks.push(check(
        "codex",
        "Codex",
        if codex == "missing" {
            RemoteCheckState::InstallAvailable
        } else {
            RemoteCheckState::Ready
        },
        codex,
        None,
    ));
    let codex_sandbox = values
        .get("codex_sandbox")
        .map(String::as_str)
        .unwrap_or("unavailable");
    let sandbox_install_available =
        os == "Linux" && codex != "missing" && matches!(package_manager, "apt" | "dnf");
    checks.push(check(
        "codex_sandbox",
        "Codex Sandbox",
        if codex_sandbox == "ready" {
            RemoteCheckState::Ready
        } else if sandbox_install_available {
            RemoteCheckState::InstallAvailable
        } else {
            RemoteCheckState::ManualActionRequired
        },
        if codex_sandbox == "ready" {
            "Ready"
        } else if sandbox_install_available {
            "Optional sandboxed mode can be configured on this host"
        } else {
            "Interactive App Server approvals remain available without it"
        },
        (codex_sandbox != "ready").then(|| {
            "Bubblewrap is optional for SSH projects. Without it, Ditch uses Codex App Server's interactive approval flow and commands run with the SSH user's permissions.".to_owned()
        }),
    ));
    let persistence = values
        .get("persistence")
        .map(String::as_str)
        .unwrap_or("unknown");
    let persistent = os != "Linux" || persistence.eq_ignore_ascii_case("yes");
    checks.push(check(
        "persistence",
        "Automatic Startup",
        RemoteCheckState::Ready,
        if persistent {
            "Available"
        } else {
            "Optional; Ditch starts the runtime automatically when connecting over SSH"
        },
        None,
    ));
    let codex_auth = values
        .get("codex_auth")
        .map(String::as_str)
        .unwrap_or("unavailable");
    checks.push(check(
        "codex_auth",
        "Codex Authentication",
        match codex_auth {
            "ready" => RemoteCheckState::Ready,
            "required" => RemoteCheckState::AuthenticationRequired,
            _ => RemoteCheckState::ManualActionRequired,
        },
        codex_auth,
        None,
    ));
    let service = values
        .get("service")
        .map(String::as_str)
        .unwrap_or("unavailable");
    checks.push(check(
        "service",
        "Optional Startup Service",
        RemoteCheckState::Ready,
        if service == "unavailable" {
            "Not installed; SSH starts the runtime automatically"
        } else {
            service
        },
        None,
    ));

    let mut machine_id = None;
    let mut daemon_epoch = None;
    let mut daemon_ready = false;
    let mut oss_capable = false;
    let mut runtime_error = None;
    if compatible {
        connections.disconnect(alias);
        match connections.request(alias, ClientRequest::RuntimeStatus) {
            Ok(ServerResponse::RuntimeStatus(status)) => {
                oss_capable = status
                    .capabilities
                    .iter()
                    .any(|c| c == "app_server_sessions_v2")
                    && runtime_identity_matches(&status);
                daemon_ready = oss_capable
                    && status
                        .capabilities
                        .iter()
                        .any(|c| c == "remote_runtime_protocol_v4");
                daemon_epoch = Some(status.instance_id);
                if !daemon_ready {
                    runtime_error = Some(if !runtime_identity_matches(&status) {
                        "Remote runtime environment or edition does not match this app".to_owned()
                    } else {
                        "Remote runtime lacks required capabilities; use Install / Repair".to_owned()
                    });
                }
            }
            Err(error) => runtime_error = Some(error.to_string()),
            _ => runtime_error = Some("Remote runtime returned an unexpected setup response".into()),
        }
        if daemon_ready && let Ok(ServerResponse::HostIdentity(status)) =
            connections.request(alias, ClientRequest::HostIdentityStatus)
        {
            machine_id = Some(status.installation_id);
        }
    }
    if let Some(error) = &runtime_error {
        if let Some(runtime) = checks.iter_mut().find(|item| item.key == "runtime") {
            runtime.state = RemoteCheckState::InstallAvailable;
            runtime.detail = error.clone();
        }
    }
    let ready = desktop_project_setup_ready(
        supported,
        compatible,
        git != "missing",
        codex != "missing",
        codex_auth == "ready",
        daemon_ready && machine_id.is_some(),
    );
    checks.push(check(
        "oss_execution",
        "OSS execution",
        if oss_capable
            && desktop_project_setup_ready(
                supported,
                compatible,
                git != "missing",
                codex != "missing",
                true,
                daemon_ready && machine_id.is_some(),
            )
        {
            RemoteCheckState::Ready
        } else {
            RemoteCheckState::ManualActionRequired
        },
        "Requires a compatible runtime and Codex; ChatGPT login is optional for OSS models",
        None,
    ));
    Ok(RemoteSetupStatus {
        ssh_host_alias: alias.to_owned(),
        remote_machine_id: machine_id,
        ready,
        connection_state: if daemon_ready {
            "connected"
        } else {
            "setup_required"
        }
        .into(),
        home_directory: values.get("home").cloned(),
        checks,
        handshake: RemoteRuntimeHandshake {
            client_version: env!("CARGO_PKG_VERSION").into(),
            server_version,
            protocol_version: server_protocol.unwrap_or(0),
            build_identifier: runtime_json
                .as_ref()
                .and_then(|value| value.get("build_identifier"))
                .and_then(|value| value.as_str())
                .map(str::to_owned),
            daemon_epoch,
            os: Some(os),
            architecture: Some(arch),
        },
        host_key_fingerprint: None,
        last_error: runtime_error,
    })
}

fn request_needs_ollama(request: &ClientRequest) -> bool {
    match request {
        ClientRequest::Ollama(_) => true,
        ClientRequest::StartRemoteCodexAppServerSession {
            execution_profile, ..
        }
        | ClientRequest::ResumeRemoteCodexAppServerSession {
            execution_profile, ..
        }
        | ClientRequest::PromptRemoteCodexAppServerAgent {
            execution_profile, ..
        }
        | ClientRequest::StartCodexSession {
            execution_profile, ..
        }
        | ClientRequest::ResumeCodexSession {
            execution_profile, ..
        }
        | ClientRequest::PromptAgent {
            execution_profile, ..
        } => execution_profile.inference_endpoint_id.is_some(),
        ClientRequest::TaskRequest(request) => match &request.operation {
            ditch_core::TaskOperation::Start {
                execution_profile, ..
            }
            | ditch_core::TaskOperation::Enqueue {
                execution_profile, ..
            } => execution_profile.inference_endpoint_id.is_some(),
            _ => false,
        },
        _ => false,
    }
}

fn desktop_project_setup_ready(
    supported: bool,
    exact_runtime: bool,
    git_ready: bool,
    codex_ready: bool,
    codex_authenticated: bool,
    daemon_ready: bool,
) -> bool {
    supported && exact_runtime && git_ready && codex_ready && codex_authenticated && daemon_ready
}

/// Fixed user-local Codex setup action using OpenAI's current standalone
/// installer. Local Codex credentials and CODEX_HOME are never transferred.
pub fn install_remote_codex(
    connections: &RemoteConnectionManager,
    alias: &str,
) -> Result<RemoteSetupStatus, SshError> {
    observe("remote_codex_install_started", alias, None);
    const SCRIPT: &str = r#"set -eu
command -v curl >/dev/null 2>&1 || { echo 'curl is required to install Codex' >&2; exit 61; }
installer=$(mktemp "${TMPDIR:-/tmp}/ditch-codex-install.XXXXXX")
trap 'rm -f "$installer"' EXIT HUP INT TERM
curl --proto '=https' --tlsv1.2 -fsSL https://chatgpt.com/codex/install.sh -o "$installer"
chmod 700 "$installer"
sh "$installer"
[ -x "$HOME/.local/bin/codex" ] || command -v codex >/dev/null 2>&1
"#;
    let resolved = resolve_host(alias)?;
    let (output, _) =
        run_fixed_admin_authenticated(alias, SCRIPT, connections.password_for(&resolved), false)?;
    if !output.status.success() {
        return Err(SshError::Failed(
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(4096)
                .collect(),
        ));
    }
    check_setup(connections, alias, None, false, false)
}

/// Homebrew is the only v1 automatic Git path that is predictably user-owned.
/// Linux package managers remain explicit manual instructions because Ditch
/// never silently invokes sudo or handles sudo credentials.
pub fn install_remote_git(
    connections: &RemoteConnectionManager,
    alias: &str,
) -> Result<RemoteSetupStatus, SshError> {
    observe("remote_git_install_started", alias, None);
    const SCRIPT: &str = r#"set -eu
command -v brew >/dev/null 2>&1 || { echo 'Automatic Git installation is only available with Homebrew; use the setup instructions for this host.' >&2; exit 62; }
brew install git
git --version
"#;
    let resolved = resolve_host(alias)?;
    let (output, _) =
        run_fixed_admin_authenticated(alias, SCRIPT, connections.password_for(&resolved), false)?;
    if !output.status.success() {
        return Err(SshError::Failed(
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(4096)
                .collect(),
        ));
    }
    check_setup(connections, alias, None, false, false)
}

struct StagedRuntime {
    target: String,
    checksum: String,
    upload: String,
}

fn install_remote_runtime(
    connections: &RemoteConnectionManager,
    alias: &str,
    staged: &mut Option<StagedRuntime>,
) -> Result<RemoteSetupStatus, SshError> {
    observe("remote_runtime_install_started", alias, None);
    let resolved = resolve_host(alias)?;
    let _maintenance = connections.begin_maintenance(&resolved)?;
    if staged.is_none() {
    let (preflight, _) = run_fixed_admin_authenticated(
        alias,
        &preflight_script(),
        connections.password_for(&resolved),
        false,
    )?;
    if !preflight.status.success() {
        return Err(SshError::Failed(
            "SSH authentication is required before installing the runtime".into(),
        ));
    }
    let values = parse_preflight(&preflight.stdout);
    let target = remote_target(
        values.get("os").map(String::as_str).unwrap_or(""),
        values.get("arch").map(String::as_str).unwrap_or(""),
    )?;
    let artifact = locate_artifact(target)?;
    let checksum = format!("{:x}", Sha256::digest(fs::read(&artifact)?));
    verify_artifact_metadata(&artifact, target, &checksum)?;
    let remote_upload = format!(
        "/tmp/.ditch-runtime-{}-{}",
        env!("CARGO_PKG_VERSION"),
        Uuid::new_v4()
    );
    upload_artifact(connections, &resolved, &artifact, &remote_upload)?;
    *staged = Some(StagedRuntime { target: target.into(), checksum, upload: remote_upload });
    }
    let staged = staged.as_ref().unwrap();

    let mut command = base_ssh_command(alias)?;
    command.args([
        "sh",
        "-s",
        "--",
        &staged.target,
        &staged.checksum,
        &staged.upload,
        "automatic",
    ]);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (_prompts, guard) =
        configure_askpass(&mut command, connections.password_for(&resolved), false)?;
    let mut child = command
        .spawn()
        .map_err(|error| SshError::Failed(error.to_string()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(INSTALL_SCRIPT.as_bytes())?;
    }
    let output = ditch_ssh::wait_output(child, Duration::from_secs(150));
    drop(guard);
    let output = output?;
    if !output.status.success() {
        return Err(SshError::Failed(
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(4096)
                .collect(),
        ));
    }
    connections.disconnect(alias);
    let status = check_setup(connections, alias, None, false, false)?;
    if status.connection_state == "connected" {
        Ok(status)
    } else {
        Err(SshError::Failed(format!(
            "Runtime activation completed, but desktop reconnection failed: {}. The verified installation was retained.",
            status.last_error.as_deref().unwrap_or("runtime handshake did not match this app")
        )))
    }
}

fn remote_target(os: &str, arch: &str) -> Result<&'static str, SshError> {
    match (os, arch) {
        ("Linux", "x86_64") => Ok("x86_64-unknown-linux-gnu"),
        ("Linux", "aarch64" | "arm64") => Ok("aarch64-unknown-linux-gnu"),
        ("Darwin", "arm64") => Ok("aarch64-apple-darwin"),
        ("Darwin", "x86_64") => Ok("x86_64-apple-darwin"),
        _ => Err(SshError::UnsupportedConfig(format!(
            "unsupported remote platform {os} {arch}"
        ))),
    }
}

fn locate_artifact(target: &str) -> Result<PathBuf, SshError> {
    let mut candidates = Vec::new();
    if let Some(directory) = std::env::var_os("DITCH_REMOTE_ARTIFACT_DIR") {
        candidates.push(PathBuf::from(directory).join(format!("ditchd-{target}")));
    }
    if let Ok(current) = std::env::current_exe()
        && let Some(directory) = current.parent()
    {
        candidates.push(
            directory
                .parent()
                .unwrap_or(directory)
                .join("Resources/RemoteRuntimes")
                .join(format!("ditchd-{target}")),
        );
        candidates.push(directory.join(format!("ditchd-remote-{target}")));
    }
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("ditchd must be in a workspace");
    candidates.push(workspace.join(format!("dist/remote/{}/{}/ditchd-{target}",
        ditch_product::deployment::ENVIRONMENT, env!("CARGO_PKG_VERSION"))));
    // Legacy unscoped outputs are production-only and still require a manifest.
    if ditch_product::deployment::ENVIRONMENT == "production" {
        candidates.push(workspace.join(format!("target/{target}/release/ditchd")));
        if target == host_target() {
            candidates.push(workspace.join("target/release/ditchd"));
            candidates.push(workspace.join("target/debug/ditchd"));
        }
    }
    select_artifact(candidates, target)
}

fn select_artifact(candidates: Vec<PathBuf>, target: &str) -> Result<PathBuf, SshError> {
    for path in candidates {
        if !path.is_file() || !path.parent().unwrap().join("remote-artifacts.json").is_file() {
            continue;
        }
        let checksum = format!("{:x}", Sha256::digest(fs::read(&path)?));
        verify_artifact_metadata(&path, target, &checksum)?;
        return Ok(path);
    }
    let environment = ditch_product::deployment::ENVIRONMENT;
    let instruction = if environment == "staging" {
        format!("Rebuild using DITCH_REMOTE_TARGETS=\"{target}\" ./scripts/macos-app staging run.")
    } else {
        "Build matching artifacts with scripts/build-remote-artifacts and rebuild the app.".into()
    };
    Err(SshError::Failed(format!(
        "No verified {environment} runtime artifact is available for {target}. {instruction}"
    )))
}

fn verify_artifact_metadata(artifact: &Path, target: &str, checksum: &str) -> Result<(), SshError> {
    let manifest = artifact
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("remote-artifacts.json");
    if manifest.is_file() {
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(manifest)?).map_err(|error| {
                SshError::Failed(format!("invalid remote artifact manifest: {error}"))
            })?;
        if value.get("version").and_then(|value| value.as_str()) != Some(env!("CARGO_PKG_VERSION"))
        {
            return Err(SshError::Failed(
                "remote artifact manifest version does not match this Ditch build".into(),
            ));
        }
        // Older production artifacts had no environment field. Never adopt those in staging.
        let environment = value.get("deployment_environment").and_then(|v| v.as_str()).unwrap_or("production");
        if environment != ditch_product::deployment::ENVIRONMENT {
            return Err(SshError::Failed("remote artifact belongs to the other environment".into()));
        }
        if value.get("edition").and_then(|value| value.as_str()) != Some(crate::RUNTIME_EDITION) {
            return Err(SshError::Failed(format!(
                "remote artifact manifest edition does not match this {} build",
                crate::RUNTIME_EDITION
            )));
        }
        let local_build =
            option_env!("DITCH_BUILD_IDENTIFIER").unwrap_or(env!("CARGO_PKG_VERSION"));
        if value
            .get("build_identifier")
            .and_then(|value| value.as_str())
            != Some(local_build)
        {
            return Err(SshError::Failed(
                "remote artifact manifest build identifier does not match this Ditch build".into(),
            ));
        }
        if value
            .get("remote_runtime_protocol_version")
            .and_then(|value| value.as_u64())
            != Some(u64::from(ditch_protocol::REMOTE_RUNTIME_PROTOCOL_VERSION))
        {
            return Err(SshError::Failed(
                "remote artifact manifest protocol does not match this Ditch build".into(),
            ));
        }
        let artifact_name = artifact
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let valid = value
            .get("artifacts")
            .and_then(|value| value.as_array())
            .is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry.get("target").and_then(|value| value.as_str()) == Some(target)
                        && entry.get("artifact").and_then(|value| value.as_str())
                            == Some(artifact_name)
                        && entry.get("sha256").and_then(|value| value.as_str()) == Some(checksum)
                })
            });
        if !valid {
            return Err(SshError::Failed(
                "remote artifact checksum is not present in the exact-version manifest".into(),
            ));
        }
        return Ok(());
    }
    Err(SshError::Failed(
        "remote runtime installation requires an exact release artifact manifest".into(),
    ))
}

fn host_target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        _ => "unsupported",
    }
}

fn upload_artifact(
    connections: &RemoteConnectionManager,
    resolved: &ResolvedSshHost,
    artifact: &Path,
    remote_upload: &str,
) -> Result<(), SshError> {
    let mut command = Command::new("/usr/bin/scp");
    command.args([
        "-q",
        "-o",
        "PreferredAuthentications=publickey,password",
        "-o",
        "KbdInteractiveAuthentication=no",
        "-o",
        "ConnectTimeout=15",
        "--",
    ]);
    command.arg(artifact);
    command.arg(format!("{}:{remote_upload}", resolved.alias));
    command.stdout(Stdio::null()).stderr(Stdio::piped());
    let (_prompts, guard) =
        configure_askpass(&mut command, connections.password_for(resolved), false)?;
    let child = command
        .spawn()
        .map_err(|error| SshError::Failed(error.to_string()))?;
    let output = ditch_ssh::wait_output(child, Duration::from_secs(120));
    drop(guard);
    let output = output?;
    if output.status.success() {
        Ok(())
    } else {
        Err(SshError::Failed(
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(4096)
                .collect(),
        ))
    }
}

fn parse_preflight(bytes: &[u8]) -> HashMap<String, String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

fn check(
    key: &str,
    label: &str,
    state: RemoteCheckState,
    detail: &str,
    technical_detail: Option<String>,
) -> RemoteSetupCheck {
    RemoteSetupCheck {
        key: key.into(),
        label: label.into(),
        state,
        detail: detail.into(),
        technical_detail,
    }
}

fn empty_handshake() -> RemoteRuntimeHandshake {
    RemoteRuntimeHandshake {
        client_version: env!("CARGO_PKG_VERSION").into(),
        server_version: None,
        protocol_version: ditch_protocol::REMOTE_RUNTIME_PROTOCOL_VERSION,
        build_identifier: None,
        daemon_epoch: None,
        os: None,
        architecture: None,
    }
}

fn failed_setup(alias: &str, message: &str, detail: Option<String>) -> RemoteSetupStatus {
    RemoteSetupStatus {
        ssh_host_alias: alias.into(),
        remote_machine_id: None,
        ready: false,
        connection_state: "offline".into(),
        home_directory: None,
        checks: vec![check(
            "ssh",
            "SSH",
            RemoteCheckState::Failed,
            message,
            detail.clone(),
        )],
        handshake: empty_handshake(),
        host_key_fingerprint: None,
        last_error: detail.or_else(|| Some(message.into())),
    }
}

fn fingerprint(prompt: &str) -> Option<String> {
    let start = prompt.find("SHA256:")?;
    Some(
        prompt[start..]
            .split_whitespace()
            .next()?
            .trim_matches(['.', '\'', '"'])
            .to_owned(),
    )
}

pub fn list_remote_directory(
    connections: &RemoteConnectionManager,
    alias: &str,
    absolute_path: &str,
) -> Result<RemoteDirectory, SshError> {
    if !absolute_path.starts_with('/') || absolute_path.len() > 4096 || absolute_path.contains('\0')
    {
        return Err(SshError::Failed(
            "remote path must be an absolute path".into(),
        ));
    }
    match connections.request(
        alias,
        ClientRequest::ListFilesystemDirectory {
            absolute_path: absolute_path.to_owned(),
        },
    )? {
        ServerResponse::RemoteDirectory(mut directory) => {
            directory.ssh_host_alias = alias.to_owned();
            Ok(directory)
        }
        ServerResponse::Error(error) => Err(SshError::Failed(error.message)),
        _ => Err(SshError::Failed(
            "remote daemon returned an unexpected directory response".into(),
        )),
    }
}

pub fn wrap_remote_project(mut project: Project, alias: &str, machine_id: Uuid) -> Project {
    project.execution_target = ProjectExecutionTarget::Remote {
        remote_machine_id: machine_id,
        ssh_host_alias: alias.to_owned(),
    };
    project
}

pub fn remote_alias(project: &Project) -> Option<&str> {
    match &project.execution_target {
        ProjectExecutionTarget::Remote { ssh_host_alias, .. } => Some(ssh_host_alias),
        ProjectExecutionTarget::Local => None,
    }
}

/// Accept only the owning daemon's local project identity. Copying just the
/// name retains the client's SSH alias, machine identity and other metadata.
pub fn renamed_remote_project(
    existing: &Project,
    alias: &str,
    incoming: &Project,
) -> Option<Project> {
    if remote_alias(existing) != Some(alias)
        || existing.id != incoming.id
        || existing.root != incoming.root
        || incoming.is_remote()
        || incoming.name.trim().is_empty()
    {
        return None;
    }
    let mut updated = existing.clone();
    updated.name = incoming.name.clone();
    Some(updated)
}

pub fn create_remote_project(
    connections: &RemoteConnectionManager,
    alias: &str,
    machine_id: Uuid,
    name: String,
    root: String,
    git_policy: ProjectGitPolicy,
) -> Result<Project, SshError> {
    match connections.request(
        alias,
        ClientRequest::CreateProject {
            name,
            root,
            git_policy,
        },
    )? {
        ServerResponse::ProjectCreated(project) => {
            Ok(wrap_remote_project(project, alias, machine_id))
        }
        ServerResponse::Error(error) => Err(SshError::Failed(error.message)),
        _ => Err(SshError::Failed(
            "remote daemon returned an unexpected project response".into(),
        )),
    }
}

const INSTALL_SCRIPT: &str = r#"set -eu
umask 077
target=$1
expected=$2
upload=$3
legacy=$4
if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$upload" | awk '{print $1}')
elif command -v shasum >/dev/null 2>&1; then
  actual=$(shasum -a 256 "$upload" | awk '{print $1}')
else
  echo 'No SHA-256 utility is available' >&2
  exit 41
fi
[ "$actual" = "$expected" ] || { echo 'Runtime artifact checksum mismatch' >&2; exit 42; }
chmod 700 "$upload"
# The replacement itself manages activation on the host. Its persistent journal
# allows a subsequent repair to recover an interrupted SSH invocation.
"$upload" upgrade-remote "$target" "$expected" "$legacy"
"#;

pub fn observe(event: &str, alias: &str, detail: Option<&str>) {
    eprintln!(
        "{}",
        serde_json::json!({
            "event": event,
            "ssh_host_alias": alias,
            "detail": detail,
            "timestamp": chrono::Utc::now(),
        })
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal_fixture_bridge(drop_ack: bool) -> Arc<Mutex<Bridge>> {
        let script = r#"import json,sys,time
for line in sys.stdin:
    request=json.loads(line)
    if sys.argv[1] == 'drop':
        time.sleep(0.1)
        sys.exit(0)
    print(json.dumps({'protocol_version':1,'id':request['id'],'sent_at':request['sent_at'],'body':'Accepted'}),flush=True)
"#;
        let mut child = Command::new("python3").args(["-u", "-c", script, if drop_ack { "drop" } else { "reply" }])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        nonblocking(&stdin).unwrap(); nonblocking(&stdout).unwrap();
        Arc::new(Mutex::new(Bridge { child, stdin, stdout, buffered: Vec::new(), verified: true, clock_offset_ms: 0, _askpass: None }))
    }

    fn terminal_fixture_request(lifetime_ms: i64) -> ClientRequest {
        ClientRequest::WriteProjectTerminal { terminal_id: Uuid::new_v4(), data: vec![65],
            expires_at_ms: Some(chrono::Utc::now().timestamp_millis() + lifetime_ms) }
    }

    #[test]
    fn terminal_interactive_bridge_is_not_blocked_by_background_rpc() {
        let manager = RemoteConnectionManager::default();
        let background = terminal_fixture_bridge(false);
        manager.bridges.lock().unwrap().insert("fixture".into(), background.clone());
        manager.interactive_bridges.lock().unwrap().insert("fixture".into(), terminal_fixture_bridge(false));
        let _blocked = background.lock().unwrap();
        let start = Instant::now();
        assert!(matches!(manager.request("fixture", terminal_fixture_request(1000)), Ok(ServerResponse::Accepted)));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn terminal_expired_waiter_does_not_evict_a_healthy_bridge() {
        let manager = RemoteConnectionManager::default();
        let entry = terminal_fixture_bridge(false);
        manager.interactive_bridges.lock().unwrap().insert("fixture".into(), entry.clone());
        let _busy = entry.lock().unwrap();
        assert!(matches!(manager.request("fixture", terminal_fixture_request(30)), Ok(ServerResponse::Error(error)) if error.code == "terminal_not_dispatched"));
        assert!(Arc::ptr_eq(&manager.interactive_bridges.lock().unwrap()["fixture"], &entry));
    }

    #[test]
    fn terminal_lost_ack_does_not_query_agent_receipts_or_evict_replacement() {
        let manager = RemoteConnectionManager::default();
        let background = terminal_fixture_bridge(false);
        manager.bridges.lock().unwrap().insert("fixture".into(), background.clone());
        let _blocked_receipts = background.lock().unwrap();
        let old = terminal_fixture_bridge(true);
        manager.interactive_bridges.lock().unwrap().insert("fixture".into(), old.clone());
        let cloned = manager.clone();
        let request = terminal_fixture_request(1000);
        let task = std::thread::spawn(move || cloned.request("fixture", request));
        let deadline = Instant::now() + Duration::from_secs(1);
        while old.try_lock().is_ok() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let replacement = terminal_fixture_bridge(false);
        manager.interactive_bridges.lock().unwrap().insert("fixture".into(), replacement.clone());
        assert!(matches!(task.join().unwrap(), Ok(ServerResponse::Error(error)) if error.code == "terminal_delivery_unknown"));
        assert!(Arc::ptr_eq(&manager.interactive_bridges.lock().unwrap()["fixture"], &replacement));
    }

    #[test]
    fn terminal_scheduler_bounds_and_cancels_waiters() {
        let queue = Arc::new(Mutex::new(InteractiveQueue::default()));
        let _active = admit_interactive(queue.clone(), "first".into(), Instant::now() + Duration::from_secs(1)).unwrap();
        assert!(admit_interactive(queue.clone(), "second".into(), Instant::now() + Duration::from_millis(10)).is_err());
        assert!(queue.lock().unwrap().waiting.is_empty());
        queue.lock().unwrap().cancelled = true;
        assert!(admit_interactive(queue.clone(), "third".into(), Instant::now() + Duration::from_secs(1)).is_err());
    }

    #[test]
    fn repair_admission_is_shared_across_aliases_and_released_on_error() {
        let connections = RemoteConnectionManager::default();
        let mut host = ResolvedSshHost {
            alias: "first".into(), hostname: "fixture.invalid".into(), user: "fixture".into(),
            port: 22, identity_files: vec![], preferred_authentications: vec![],
        };
        let guard = connections.begin_maintenance(&host).unwrap();
        host.alias = "second".into();
        assert!(connections.clone().begin_maintenance(&host).is_err());
        assert!(connections.maintenance_hosts.lock().unwrap().contains(&maintenance_identity(&host)));
        drop(guard);
        assert!(connections.begin_maintenance(&host).is_ok());
        assert!(connections.maintenance_hosts.lock().unwrap().is_empty());
    }

    #[test]
    fn silent_stream_deadlines_and_cancellation_are_bounded() {
        use std::os::unix::net::UnixStream;
        let (_writer, mut reader) = UnixStream::pair().unwrap();
        nonblocking(&reader).unwrap();
        let now = Instant::now();
        assert!(matches!(
            read_frame(
                &mut reader,
                &mut Vec::new(),
                now + Duration::from_millis(30),
                None
            ),
            Err(SshError::Timeout)
        ));
        assert!(now.elapsed() < Duration::from_secs(1));
        let cancelled = AtomicBool::new(true);
        assert!(
            read_frame(
                &mut reader,
                &mut Vec::new(),
                Instant::now() + Duration::from_secs(30),
                Some(&cancelled)
            )
            .is_err()
        );
    }

    #[test]
    fn framed_stream_keeps_coalesced_messages_and_detects_hangup() {
        use std::os::unix::net::UnixStream;
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        nonblocking(&reader).unwrap();
        writer.write_all(b"one\ntwo\n").unwrap();
        drop(writer);
        let mut buffer = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(1);
        assert_eq!(
            read_frame(&mut reader, &mut buffer, deadline, None).unwrap(),
            b"one\n"
        );
        assert_eq!(
            read_frame(&mut reader, &mut buffer, deadline, None).unwrap(),
            b"two\n"
        );
        assert!(read_frame(&mut reader, &mut buffer, deadline, None).is_err());
    }

    #[test]
    fn fingerprint_is_taken_from_the_openssh_prompt() {
        assert_eq!(
            fingerprint(
                "The authenticity of host x can't be established. ED25519 key fingerprint is SHA256:abc123. Continue?"
            ),
            Some("SHA256:abc123".into())
        );
    }

    #[test]
    fn infrastructure_setup_keeps_sandbox_readiness_profile_specific() {
        assert!(desktop_project_setup_ready(
            true, true, true, true, true, true
        ));
    }

    fn setup_runtime_fixture() -> ditch_protocol::RuntimeStatus {
        serde_json::from_value(serde_json::json!({
            "identity": "fixture", "pid": 1, "socket_path": "fixture",
            "active_session_count": 0,
            "edition": super::super::RUNTIME_EDITION,
            "deployment_environment": ditch_product::deployment::ENVIRONMENT,
            "instance_id": Uuid::new_v4(),
            "capabilities": ["remote_runtime_protocol_v4", "app_server_sessions_v2"]
        })).unwrap()
    }

    fn evaluate_setup_fixture(
        reply: ServerResponse,
        authenticated: bool,
        identity_available: bool,
    ) -> (RemoteSetupStatus, Vec<&'static str>, Uuid) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let installation_id = Uuid::new_v4();
        let connections = RemoteConnectionManager {
            test_rpc: Some(Arc::new(move |_, _, request| match request {
                ClientRequest::RuntimeStatus => {
                    recorded.lock().unwrap().push("runtime");
                    Ok(reply.clone())
                }
                ClientRequest::HostIdentityStatus => {
                    recorded.lock().unwrap().push("identity");
                    if !identity_available {
                        return Err(SshError::Failed("Host identity unavailable".into()));
                    }
                    Ok(ServerResponse::HostIdentity(ditch_protocol::HostIdentityStatus {
                        installation_id,
                        signing_public_key: "fixture".into(),
                        key_version: 1,
                    }))
                }
                _ => panic!("Setup must only request runtime status and host identity"),
            })),
            ..Default::default()
        };
        let values = HashMap::from([
            ("os".into(), "Linux".into()),
            ("arch".into(), "x86_64".into()),
            ("home".into(), "/home/fixture".into()),
            ("git".into(), "git version fixture".into()),
            ("codex".into(), "codex-cli fixture".into()),
            ("codex_auth".into(), if authenticated { "ready" } else { "required" }.into()),
            ("runtime".into(), serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "build_identifier": local_build(),
                "deployment_environment": ditch_product::deployment::ENVIRONMENT,
                "remote_runtime_protocol_version": ditch_protocol::REMOTE_RUNTIME_PROTOCOL_VERSION
            }).to_string()),
        ]);
        let setup = check_setup_from_preflight(&connections, "fixture", values).unwrap();
        let calls = calls.lock().unwrap().clone();
        (setup, calls, installation_id)
    }

    #[test]
    fn setup_accepts_compatible_runtime_and_reads_host_identity() {
        let runtime = setup_runtime_fixture();
        let epoch = runtime.instance_id;
        let (setup, calls, installation_id) =
            evaluate_setup_fixture(ServerResponse::RuntimeStatus(runtime), true, true);
        assert_eq!(calls, ["runtime", "identity"]);
        assert_eq!(setup.connection_state, "connected");
        assert!(setup.ready);
        assert_eq!(setup.remote_machine_id, Some(installation_id));
        assert_eq!(setup.handshake.daemon_epoch, Some(epoch));
        assert_eq!(setup.last_error, None);
        for key in ["runtime", "oss_execution"] {
            assert_eq!(setup.checks.iter().find(|c| c.key == key).unwrap().state, RemoteCheckState::Ready);
        }
    }

    #[test]
    fn setup_rejects_each_missing_required_runtime_capability() {
        for missing in ["remote_runtime_protocol_v4", "app_server_sessions_v2"] {
            let mut runtime = setup_runtime_fixture();
            runtime.capabilities.retain(|c| c != missing);
            let (setup, calls, _) =
                evaluate_setup_fixture(ServerResponse::RuntimeStatus(runtime), true, true);
            assert_eq!(calls, ["runtime"], "{missing}");
            assert!(!setup.ready, "{missing}");
            assert_eq!(setup.connection_state, "setup_required");
            assert!(setup.remote_machine_id.is_none());
            assert!(setup.last_error.as_deref().unwrap().contains("lacks required capabilities"));
            assert_eq!(setup.checks.iter().find(|c| c.key == "runtime").unwrap().state, RemoteCheckState::InstallAvailable);
        }
    }

    #[test]
    fn setup_rejects_runtime_identity_mismatches() {
        for wrong_environment in [false, true] {
            let mut runtime = setup_runtime_fixture();
            if wrong_environment {
                runtime.deployment_environment = "another-environment".into();
            } else {
                runtime.edition = "another-edition".into();
            }
            let (setup, calls, _) =
                evaluate_setup_fixture(ServerResponse::RuntimeStatus(runtime), true, true);
            assert_eq!(calls, ["runtime"]);
            assert!(!setup.ready);
            assert_eq!(setup.connection_state, "setup_required");
            assert!(setup.last_error.as_deref().unwrap().contains("environment or edition"));
        }
    }

    #[test]
    fn setup_keeps_authentication_separate_from_runtime_readiness() {
        let (setup, calls, _) = evaluate_setup_fixture(
            ServerResponse::RuntimeStatus(setup_runtime_fixture()), false, true,
        );
        assert_eq!(calls, ["runtime", "identity"]);
        assert_eq!(setup.connection_state, "connected");
        assert!(!setup.ready);
        assert_eq!(setup.last_error, None);
        assert_eq!(setup.checks.iter().find(|c| c.key == "codex_auth").unwrap().state, RemoteCheckState::AuthenticationRequired);
        assert_eq!(setup.checks.iter().find(|c| c.key == "oss_execution").unwrap().state, RemoteCheckState::Ready);
    }

    #[test]
    fn setup_requires_host_identity_before_project_readiness() {
        let (setup, calls, _) = evaluate_setup_fixture(
            ServerResponse::RuntimeStatus(setup_runtime_fixture()), true, false,
        );
        assert_eq!(calls, ["runtime", "identity"]);
        assert!(!setup.ready);
        assert!(setup.remote_machine_id.is_none());
    }

    #[test]
    fn setup_rejects_unexpected_runtime_response() {
        let (setup, calls, _) = evaluate_setup_fixture(ServerResponse::Accepted, true, true);
        assert_eq!(calls, ["runtime"]);
        assert!(!setup.ready);
        assert_eq!(setup.connection_state, "setup_required");
        assert!(setup.last_error.as_deref().unwrap().contains("unexpected setup response"));
    }

    #[test]
    fn remote_identity_checks_environment_and_edition_without_build_number_gating() {
        let mut status: ditch_protocol::RuntimeStatus = serde_json::from_value(serde_json::json!({
            "identity": "fixture", "pid": 1, "socket_path": "fixture", "active_session_count": 0,
            "edition": super::super::RUNTIME_EDITION,
            "deployment_environment": ditch_product::deployment::ENVIRONMENT,
            "build_number": "99999", "build_identifier": "different-source"
        })).unwrap();
        assert!(runtime_identity_matches(&status));
        status.deployment_environment = if ditch_product::deployment::ENVIRONMENT == "staging" { "production" } else { "staging" }.into();
        assert!(!runtime_identity_matches(&status));
        status.deployment_environment.clear();
        assert_eq!(runtime_identity_matches(&status), ditch_product::deployment::ENVIRONMENT == "production");
        status.deployment_environment = ditch_product::deployment::ENVIRONMENT.into();
        status.edition = "another-edition".into();
        assert!(!runtime_identity_matches(&status));
    }

    #[test]
    fn artifact_manifest_must_match_the_exact_build_and_remote_protocol() {
        let root = std::env::temp_dir().join(format!("ditch-artifact-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let artifact = root.join("ditchd-x86_64-unknown-linux-gnu");
        fs::write(&artifact, b"runtime").unwrap();
        let checksum = format!("{:x}", Sha256::digest(b"runtime"));
        let local_build =
            option_env!("DITCH_BUILD_IDENTIFIER").unwrap_or(env!("CARGO_PKG_VERSION"));
        fs::write(
            root.join("remote-artifacts.json"),
            serde_json::to_vec(&serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "edition": crate::RUNTIME_EDITION,
                "deployment_environment": ditch_product::deployment::ENVIRONMENT,
                "build_identifier": local_build,
                "community_revision": "0123456789012345678901234567890123456789",
                "remote_runtime_protocol_version": ditch_protocol::REMOTE_RUNTIME_PROTOCOL_VERSION,
                "artifacts": [{
                    "target": "x86_64-unknown-linux-gnu",
                    "sha256": checksum,
                    "artifact": "ditchd-x86_64-unknown-linux-gnu"
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(verify_artifact_metadata(&artifact, "x86_64-unknown-linux-gnu", &checksum).is_ok());
        let unverified = root.join("native-without-manifest/ditchd");
        fs::create_dir_all(unverified.parent().unwrap()).unwrap();
        fs::write(&unverified, b"unverified").unwrap();
        assert_eq!(select_artifact(vec![unverified.clone(), artifact.clone()], "x86_64-unknown-linux-gnu").unwrap(), artifact);
        assert!(select_artifact(vec![unverified], "x86_64-unknown-linux-gnu").is_err());
        assert!(verify_artifact_metadata(&artifact, "x86_64-unknown-linux-gnu", "wrong-checksum").is_err());

        let manifest_path = root.join("remote-artifacts.json");
        let mut wrong_environment: serde_json::Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        wrong_environment["deployment_environment"] = serde_json::json!(if ditch_product::deployment::ENVIRONMENT == "staging" { "production" } else { "staging" });
        fs::write(&manifest_path,serde_json::to_vec(&wrong_environment).unwrap()).unwrap();
        assert!(verify_artifact_metadata(&artifact, "x86_64-unknown-linux-gnu", &checksum).is_err());
        let mismatched = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "edition": crate::RUNTIME_EDITION,
                "deployment_environment": ditch_product::deployment::ENVIRONMENT,
            "build_identifier": local_build,
            "community_revision": "0123456789012345678901234567890123456789",
            "remote_runtime_protocol_version": ditch_protocol::REMOTE_RUNTIME_PROTOCOL_VERSION + 1,
            "artifacts": []
        });
        fs::write(
            root.join("remote-artifacts.json"),
            serde_json::to_vec(&mismatched).unwrap(),
        )
        .unwrap();
        assert!(
            verify_artifact_metadata(&artifact, "x86_64-unknown-linux-gnu", &checksum).is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn remote_project_keeps_remote_identity_separate_from_path() {
        let remote_id = Uuid::new_v4();
        let project = wrap_remote_project(Project::new("API", "/srv/api"), "dev-box", remote_id);
        assert_eq!(project.root, PathBuf::from("/srv/api"));
        assert!(project.is_remote());
        assert_eq!(remote_alias(&project), Some("dev-box"));
    }
}
