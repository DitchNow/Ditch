//! Codex App Server transport shared by local and SSH-hosted projects.
//!
//! Each runtime starts one stdio App Server process per active turn, translates its
//! JSON-RPC events into the stable Ditch protocol, and closes the process when
//! the turn finishes. A later prompt resumes the persisted Codex thread in a
//! fresh App Server process.

use chrono::Utc;
use ditch_core::{
    AgentApprovalPreset, AgentExecutionProfile, AgentId, PermissionActionKind, PermissionRequest,
    ProjectId,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

const INITIALIZE_ID: &str = "ditch:initialize";
const THREAD_ID: &str = "ditch:thread";
const TURN_ID: &str = "ditch:turn";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionDecision {
    ApproveOnce,
    ApproveForSession,
    Deny,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    ThreadReady(String),
    EffectiveModel(String),
    Title(String),
    ProviderUsage(Value),
    SkillsChanged,
    AssistantDelta(String),
    TurnStarted,
    Action(String),
    AssistantMessage(String),
    ToolMessage(String),
    ApprovalRequested(PermissionRequest),
    TurnCompleted {
        status: String,
        error: Option<String>,
    },
    Diagnostic(String),
    Failed(String),
    OutputClosed,
    PermissionResolved(Uuid),
}

#[derive(Clone)]
pub struct ActiveTurn {
    writer: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<HashMap<Uuid, PendingApproval>>>,
    active_ids: Arc<Mutex<Option<(String, String)>>>,
}

#[derive(Clone)]
struct PendingApproval {
    rpc_id: Value,
    kind: ApprovalKind,
    item_id: Option<String>,
    response: Option<Value>,
    sent_at: Option<Instant>,
}

#[derive(Clone)]
enum ApprovalKind {
    Decision,
    Permissions(Value),
    Questions(Vec<ditch_core::AgentQuestion>),
}

pub struct SpawnedTurn {
    pub child: Arc<Mutex<Child>>,
    pub control: ActiveTurn,
}

pub struct Launch<'a> {
    pub desktop_setup: Option<&'a crate::tool_integrations::Preparation>,
    pub inference_provider: Option<&'a crate::ollama::ResolvedOllamaProvider>,
    pub restricted: bool,
    pub protected_roots: Vec<std::path::PathBuf>,
    pub remote: bool,
    pub extra_roots: &'a [std::path::PathBuf],
    pub on_spawn: Option<&'a dyn Fn(i32) -> io::Result<()>>,
    pub binary: &'a str,
    pub cwd: &'a Path,
    pub project_id: ProjectId,
    pub agent_id: AgentId,
    pub prompt: &'a str,
    pub resume_thread: Option<&'a str>,
    pub execution_profile: &'a AgentExecutionProfile,
    pub codex_home: Option<OsString>,
}

impl ActiveTurn {
    pub fn response_pending(&self, request_id: Uuid) -> bool {
        self.pending
            .lock()
            .unwrap()
            .get(&request_id)
            .is_some_and(|entry| entry.response.is_some())
    }

    pub fn answer(
        &self,
        request_id: Uuid,
        answers: std::collections::BTreeMap<String, Vec<String>>,
    ) -> io::Result<()> {
        let mut pending = self.pending.lock().unwrap();
        let entry = pending
            .get(&request_id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Question expired"))?;
        let ApprovalKind::Questions(questions) = &entry.kind else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Not a question",
            ));
        };
        if answers.len() != questions.len()
            || questions.iter().any(|question| {
                answers.get(&question.id).is_none_or(|values| {
                    values.is_empty()
                        || values.len() > 20
                        || values
                            .iter()
                            .any(|v| v.trim().is_empty() || v.len() > 20_000)
                })
            })
        {
            return Err(io::Error::new(
                // A validation failure is retryable only before any response
                // has been reserved, including by another connected client.
                if entry.response.is_some() {
                    io::ErrorKind::AlreadyExists
                } else {
                    io::ErrorKind::InvalidInput
                },
                "Answer each requested question",
            ));
        }
        let values = answers
            .into_iter()
            .map(|(id, answers)| (id, json!({"answers":answers})))
            .collect::<serde_json::Map<_, _>>();
        let response = json!({"answers":values});
        send_approval_response(
            &self.writer,
            pending.get_mut(&request_id).unwrap(),
            response,
        )
    }

    pub fn interrupt(&self) -> io::Result<()> {
        let (thread_id, turn_id) = self
            .active_ids
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "Turn has not started"))?;
        write_message(
            &self.writer,
            &json!({"id":"ditch:interrupt","method":"turn/interrupt",
            "params":{"threadId":thread_id,"turnId":turn_id}}),
        )
    }

    pub fn respond(&self, request_id: Uuid, decision: PermissionDecision) -> io::Result<()> {
        let mut entries = self.pending.lock().unwrap();
        let pending = entries
            .get_mut(&request_id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "approval request expired"))?;
        let result = match pending.kind {
            ApprovalKind::Questions(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "This request needs answers, not an approval",
                ));
            }
            ApprovalKind::Decision => json!({
                "decision": match decision {
                    PermissionDecision::ApproveOnce => "accept",
                    PermissionDecision::ApproveForSession => "acceptForSession",
                    PermissionDecision::Deny => "cancel",
                }
            }),
            ApprovalKind::Permissions(ref requested) => json!({
                "permissions": if decision == PermissionDecision::Deny {
                    json!({})
                } else {
                    requested.clone()
                },
                "scope": if decision == PermissionDecision::ApproveForSession {
                    "session"
                } else {
                    "turn"
                }
            }),
        };
        send_approval_response(&self.writer, pending, result)
    }
}

fn send_approval_response(
    writer: &Arc<Mutex<ChildStdin>>,
    pending: &mut PendingApproval,
    result: Value,
) -> io::Result<()> {
    if let Some(previous) = &pending.response {
        return if previous == &result {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "A different response is already awaiting confirmation",
            ))
        };
    }
    // Reserve before writing: a partial write must never be blindly repeated.
    pending.response = Some(result.clone());
    pending.sent_at = Some(Instant::now());
    write_message(writer, &json!({"id":pending.rpc_id,"result":result}))
        .map_err(|_| io::Error::other("Response delivery is uncertain; check request status"))
}

// Discover in the execution process (including SSH), without changing the
// user's config or enabling interactive tools in hidden planning/naming jobs.
fn supports_default_questions(client: &mut crate::app_server_client::Client) -> bool {
    let mut cursor = None;
    for _ in 0..8 {
        let Ok(page) = client.call_timeout(
            "experimentalFeature/list",
            json!({"limit":100,"cursor":cursor}),
            Duration::from_secs(5),
        ) else {
            return false;
        };
        if page["data"].as_array().is_some_and(|features| {
            features.iter().any(|feature| {
                feature["name"] == "default_mode_request_user_input"
                    && matches!(
                        feature["stage"].as_str(),
                        Some("underDevelopment" | "beta" | "stable")
                    )
            })
        }) {
            return true;
        }
        let next = page["nextCursor"].as_str().map(str::to_owned);
        if next.is_none() || next == cursor {
            return false;
        }
        cursor = next;
    }
    false
}

fn configure_user_questions(params: &mut Value) {
    params["config"]["features"]["default_mode_request_user_input"] = json!(true);
    let existing = params["developerInstructions"].as_str().unwrap_or("");
    params["developerInstructions"] = json!(format!(
        "{existing}\nDitch renders request_user_input as an inline question card. When you need the user's answer or a choice to proceed, use request_user_input instead of presenting selectable choices only as a Markdown list. Keep ordinary explanations as text. Never use a clarification answer to bypass permission approvals."
    ));
}

// Check the actual thread response before tool discovery or turn/start. Missing
// metadata is not confirmation. Never reflect returned values into diagnostics:
// a remote server can put credentials or conversation content in those fields.
fn verify_oss_thread_binding(result: &Value, provider: &str, model: &str) -> io::Result<()> {
    for (paths, expected, label) in [
        (
            ["/thread/modelProvider", "/modelProvider"],
            provider,
            "provider",
        ),
        (["/model", "/thread/model"], model, "model"),
    ] {
        let mut confirmed = false;
        for path in paths {
            if let Some(actual) = result.pointer(path) {
                if actual.as_str() != Some(expected) {
                    return Err(io::Error::other(format!(
                        "OSS inference binding: Codex returned a different or invalid {label}; no model turn was started"
                    )));
                }
                confirmed = true;
            }
        }
        if !confirmed {
            return Err(io::Error::other(format!(
                "OSS inference binding: Codex did not confirm the selected {label}; no model turn was started"
            )));
        }
    }
    Ok(())
}

type Orientation = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// A read-only extension scoped to one native turn. No ambient tools in Community.
#[derive(Clone)]
pub struct TurnTool {
    pub declaration: Value,
    pub orient: Orientation,
    pub query: Arc<dyn Fn(Value) -> Option<String> + Send + Sync>,
    pub authorized: Arc<dyn Fn(bool) -> bool + Send + Sync>,
    pub delivered: Arc<dyn Fn(bool, bool) + Send + Sync>,
}

#[cfg(test)]
pub fn spawn_turn(launch: Launch<'_>, events: Sender<Event>) -> io::Result<SpawnedTurn> {
    spawn_turn_with_tool(None, None, launch, events)
}

/// Optional last check after thread negotiation, immediately before sending work.
pub(crate) type BeforeTurn = Box<dyn Fn(AgentId) -> bool + Send>;

pub fn spawn_turn_with_tool(
    mut tool: Option<TurnTool>,
    before_turn: Option<BeforeTurn>,
    launch: Launch<'_>,
    events: Sender<Event>,
) -> io::Result<SpawnedTurn> {
    let desktop = if launch.inference_provider.is_some()
        && launch.execution_profile.approval == ditch_core::AgentApprovalPreset::FullAccess
        && !launch.remote && !launch.restricted {
        launch.desktop_setup.and_then(crate::tool_integrations::Preparation::lease)
    } else { None };
    let home = launch.codex_home.as_ref().map(std::path::Path::new);
    let mut client = crate::app_server_client::Client::open_with_provider(
        launch.binary,
        launch.cwd,
        home,
        launch.on_spawn,
        launch.inference_provider,
    )?;
    client.set_roots(launch.extra_roots)?;
    let user_questions = supports_default_questions(&mut client);
    // Discovery must happen in the same process that will load the thread.
    if !launch.execution_profile.skills.is_empty() {
        let catalog = client.call(
            "skills/list",
            json!({"cwds":[launch.cwd],"forceReload":true}),
        )?;
        for skill in &launch.execution_profile.skills {
            let found = catalog["data"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|entry| entry["skills"].as_array().into_iter().flatten())
                .any(|entry| {
                    entry["path"].as_str() == skill.path.to_str() && entry["enabled"] == true
                });
            if !found {
                return Err(io::Error::other(format!(
                    "Selected skill {} is unavailable to this App Server",
                    skill.name
                )));
            }
        }
    }
    let (approval_policy, sandbox, mut sandbox_policy) =
        execution_policy(launch.execution_profile, launch.cwd, launch.remote);
    let mut thread_params = json!({
        "cwd": launch.cwd, "approvalPolicy": approval_policy, "approvalsReviewer":"user",
        "sandbox":sandbox, "serviceName":"the_ditch",
        "config":{"features":{"multi_agent":false,"collab":false},"web_search":"live","tools":{"web_search":true},"sandbox_workspace_write":{"writable_roots":[launch.cwd],"exclude_slash_tmp":true,"exclude_tmpdir_env_var":true,"network_access":true}}
    });
    let mut oss_policy = None;
    if let Some(provider) = launch.inference_provider {
        // Scope the OSS tool catalog to this child/thread; keep the original home
        // and native thread identity so existing history remains resumable.
        let config = client.call("config/read", json!({"includeLayers":false}))?;
        if config["config"]["model_context_window"].as_u64()
            != Some(u64::from(provider.context_window))
            || config["config"]["model_auto_compact_token_limit"].as_u64()
                != Some(u64::from(provider.context_window * 3 / 4))
        {
            return Err(io::Error::other(
                "Codex did not accept the verified OSS context budget. Update Codex on this execution host before continuing.",
            ));
        }
        let plugins = client.call(
            "plugin/list",
            json!({"cwds":[launch.cwd],"forceRefetch":false,"marketplaceKinds":["local"]}),
        )?;
        let policy = crate::oss_tool_policy::OssToolPolicy::discover(
            &config["config"],
            &plugins,
            desktop.as_ref().map(|d| d.config()),
        ).with_unavailable_reason(launch.desktop_setup.map(|s| s.reason()).unwrap_or("notPrepared"));
        policy.apply_thread(&mut thread_params);
        if desktop.as_ref().is_some_and(|d| d.verification_target.is_some()) {
            crate::oss_tool_policy::apply_desktop_verification(&mut thread_params);
        }
        oss_policy = Some(policy);
        let catalog = client.call(
            "skills/list",
            json!({"cwds":[launch.cwd],"forceReload":true}),
        )?;
        let mut disabled_skills = config["config"]["skills"]["config"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        disabled_skills.extend(
            catalog["data"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|entry| entry["skills"].as_array().into_iter().flatten())
                .filter_map(|skill| skill["path"].as_str())
                .filter(|path| {
                    !Path::new(path).starts_with(launch.cwd)
                        && !launch
                            .execution_profile
                            .skills
                            .iter()
                            .any(|s| s.path == Path::new(path))
                })
                .map(|path| json!({"path":path,"enabled":false})),
        );
        thread_params["config"]["skills"]["config"] = json!(disabled_skills);
    }
    if launch.restricted {
        let config = client.call("config/read", json!({"includeLayers":false}))?;
        let mut disabled = serde_json::Map::new();
        if let Some(servers) = config["config"]["mcp_servers"].as_object() {
            for name in servers.keys() {
                disabled.insert(name.clone(), json!({"enabled":false}));
            }
        }
        thread_params["config"]["mcp_servers"] = json!(disabled);
        thread_params["config"]["features"] =
            json!({"multi_agent":false,"collab":false,"apps":false});
        if !launch.remote {
            let scope_name = format!("task_scope_{}", launch.agent_id.0.simple());
            let mut filesystem = serde_json::Map::new();
            for path in [
                Path::new(launch.binary).to_path_buf(),
                std::fs::canonicalize(launch.binary)?,
            ] {
                if let Some(parent) = path.parent() {
                    filesystem.insert(parent.to_string_lossy().into_owned(), json!("read"));
                }
            }
            filesystem.insert(":minimal".into(), json!("read"));
            filesystem.insert(launch.cwd.to_string_lossy().into_owned(), json!("write"));
            for root in launch
                .execution_profile
                .skills
                .iter()
                .filter_map(|skill| skill.path.parent())
            {
                filesystem.insert(root.to_string_lossy().into_owned(), json!("read"));
            }
            for name in [".git", ".codex", ".agents"] {
                filesystem.insert(
                    launch.cwd.join(name).to_string_lossy().into_owned(),
                    json!("read"),
                );
            }
            if let Ok(executable) = std::env::current_exe()
                && let Some(bundle) = executable
                    .ancestors()
                    .filter(|p| p.extension().is_some_and(|e| e == "app"))
                    .last()
            {
                filesystem.insert(bundle.to_string_lossy().into_owned(), json!("deny"));
            }
            for root in &launch.protected_roots {
                filesystem.insert(root.to_string_lossy().into_owned(), json!("deny"));
            }
            thread_params["config"]["permissions"] =
                json!({scope_name.clone():{"filesystem":filesystem,"network":{"enabled":true}}});
            thread_params.as_object_mut().unwrap().remove("sandbox");
            thread_params["config"]["default_permissions"] = json!(scope_name);
            sandbox_policy = json!({"inheritPermissions":scope_name});
        }
        sandbox_policy["outputSchema"] = json!({"type":"object","additionalProperties":false,
        "required":["summary","changes","checks","remaining_work"],"properties":{
            "summary":{"type":"string"},"changes":{"type":"array","items":{"type":"string"}},
            "checks":{"type":"array","items":{"type":"string"}},"remaining_work":{"type":"array","items":{"type":"string"}}
        }});
    }
    // Apply after restricted/OSS policy composition so neither replaces this
    // feature or the existing developer instructions. Both start and resume use it.
    if user_questions {
        configure_user_questions(&mut thread_params);
    }
    if let Some(model) = launch.execution_profile.model.as_deref() {
        thread_params["model"] = json!(model);
    }
    let expected_provider = launch.inference_provider.map(|p| p.endpoint.provider_key());
    let secret = launch
        .inference_provider
        .and_then(|p| p.token.as_ref())
        .map(|t| t.0.clone());
    if let Some(provider) = &expected_provider {
        thread_params["modelProvider"] = json!(provider);
        // Ollama does not provide OpenAI's hosted web-search tool.
        thread_params["config"]["web_search"] = json!("disabled");
        thread_params["config"]["tools"]["web_search"] = json!(false);
    }
    if !client.server_agent.split_whitespace().any(|v| v.ends_with("/0.179.0")) {
        tool = None;
    }
    if expected_provider.is_none() && launch.resume_thread.is_none() && let Some(t) = &tool {
        thread_params["dynamicTools"] = json!([t.declaration]);
    }
    let method = if let Some(thread_id) = launch.resume_thread {
        thread_params["threadId"] = json!(thread_id);
        "thread/resume"
    } else {
        "thread/start"
    };
    // Verify the named thread connection first. Codex's broad inventory query
    // can launch a separate helper even when threadId is supplied.
    let mut initial_response = if let Some(policy) = &oss_policy {
        // Preserve the thread correlation ID for guarded text attachments.
        let result = client.call_with_id(method, thread_params, STARTUP_TIMEOUT, json!(THREAD_ID))?;
        let provider = launch
            .inference_provider
            .expect("OSS policy requires a provider");
        verify_oss_thread_binding(&result, &provider.endpoint.provider_key(), &provider.model)?;
        let thread = result["thread"]["id"]
            .as_str()
            .ok_or_else(|| io::Error::other("Codex did not return an OSS thread ID"))?;
        if let Some(desktop) = &desktop {
            desktop.bind_thread(thread);
        }
        let discovery_deadline = Instant::now() + STARTUP_TIMEOUT;
        let execution_adapter = if let Some(desktop) = &desktop {
            policy.verify_thread_adapter(
                &mut client,
                thread,
                discovery_deadline.saturating_duration_since(Instant::now()),
            )?;
            Some(desktop.authenticated_adapter()?)
        } else { None };
        let mut servers = Vec::new();
        let mut cursor = Value::Null;
        for page in 0..100 {
            let inventory = client.call_timeout(
                "mcpServerStatus/list",
                json!({"threadId":thread,"cursor":cursor,"limit":100}),
                discovery_deadline.saturating_duration_since(Instant::now()),
            )?;
            servers.extend(
                inventory["data"]
                    .as_array()
                    .ok_or_else(|| io::Error::other("Codex did not return a thread tool inventory"))?
                    .iter()
                    .cloned(),
            );
            cursor = inventory["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
            if page == 99 {
                return Err(io::Error::other("Codex tool inventory pagination did not finish"));
            }
        }
        policy.verify_inventory(&servers)?;
        if let (Some(desktop), Some(pid)) = (&desktop, execution_adapter) {
            desktop.confirm_registered(pid)?;
        }
        let _ = events.send(Event::Diagnostic(format!("Ditch OSS turn setup {}", json!({
            "agent_id": launch.agent_id,
            "run_id": desktop.as_ref().map(|d| d.run_id),
            "thread_id": thread,
            "resumed": launch.resume_thread.is_some(),
            "endpoint_id": provider.endpoint.id,
            "model": provider.model,
            "policy_version": crate::oss_tool_policy::POLICY_VERSION,
            "desktop_state": launch.desktop_setup.map(|s| s.reason()).unwrap_or("notPrepared"),
            "verification_target": desktop.as_ref().and_then(|d| d.verification_target).map(|t| t.bundle_identifier()),
            "adapter_pid": execution_adapter,
            "catalogue_verified": true,
            "desktop_tools": desktop.as_ref().map(|_| ditch_core::tool_integrations::desktop_tool_schemas()
                .into_iter().map(|t| t.0).collect::<Vec<_>>()).unwrap_or_default(),
            "instructions_submitted": true,
            "inference_delivery_verified": false,
        }))));
        Some(json!({"id":THREAD_ID,"result":result}).to_string())
    } else {
        client.send(&json!({"id":THREAD_ID,"method":method,"params":thread_params}))?;
        None
    };
    let child = client.child.take().unwrap();
    let writer = client.writer.take().expect("App Server input");
    let incoming = client.incoming.take().unwrap();
    let pending = Arc::new(Mutex::new(HashMap::new()));
    let skills = launch.execution_profile.skills.clone();
    let active_ids = Arc::new(Mutex::new(None));
    let reader_writer = Arc::downgrade(&writer);
    let reader_pending = Arc::clone(&pending);
    let reader_ids = Arc::clone(&active_ids);
    let mut prompt = launch.prompt.to_owned();
    let cwd = launch.cwd.to_path_buf();
    let model = launch.execution_profile.model.clone();
    let effort = launch.execution_profile.reasoning_effort.clone();
    let project_id = launch.project_id;
    let agent_id = launch.agent_id;
    let expected_thread = launch.resume_thread.map(str::to_owned);
    let reader_events = events.clone();
    std::thread::spawn(move || {
        let mut waiting_for = Some(THREAD_ID);
        let mut thread_id: Option<String> = None;
        let mut deadline = Instant::now() + STARTUP_TIMEOUT;
        let mut gate = TurnEventGate::default();
        let mut calls = std::collections::HashSet::new();
        let mut destination_ok = false;
        let mut attached = false;
        let mut closed = false;
        loop {
            if reader_pending
                .lock()
                .unwrap()
                .values()
                .any(|entry: &PendingApproval| {
                    entry
                        .sent_at
                        .is_some_and(|at| at.elapsed() > Duration::from_secs(30))
                })
            {
                let _ = reader_events.send(Event::Failed("Codex did not confirm the approval response within 30 seconds. The turn was stopped; rejoin before continuing.".into()));
                break;
            }
            if let Some(step) = waiting_for
                && Instant::now() >= deadline
            {
                let _ = reader_events.send(Event::Failed(format!(
                    "Codex App Server timed out waiting for {}",
                    step
                )));
                break;
            }
            let line = match initial_response.take().map(|line| Ok(Ok(line))).unwrap_or_else(|| incoming.recv_timeout(Duration::from_millis(100))) {
                Ok(Ok(line)) => line,
                Ok(Err(error)) => {
                    let _ = reader_events.send(Event::Failed(error.to_string()));
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(step) = waiting_for
                        && Instant::now() >= deadline
                    {
                        let _ = reader_events.send(Event::Failed(format!(
                            "Codex App Server timed out waiting for {}",
                            step
                        )));
                        break;
                    }
                    continue;
                }
            };
            let line = if let Some(secret) = &secret {
                line.replace(secret, "[redacted]")
            } else {
                line
            };
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                if value["method"] == "item/tool/call" && !value["id"].is_null() {
                    let p = &value["params"];
                    let call = p["callId"].as_str().unwrap_or("");
                    let allowed = !closed && expected_provider.is_none() && destination_ok && !call.is_empty() && call.len() <= 128
                        && calls.len() < 8 && line.len() <= 8192
                        && p["namespace"].is_null()
                        && gate.thread.is_some() && gate.turn.is_some()
                        && p["threadId"].as_str() == gate.thread.as_deref()
                        && p["turnId"].as_str() == gate.turn.as_deref()
                        && tool.as_ref().is_some_and(|t| p["tool"] == t.declaration["name"]);
                    if allowed && !calls.insert(call.to_string()) { continue; }
                    let callback = tool.clone().filter(|_| allowed);
                    let writer = reader_writer.clone();
                    let active = reader_ids.clone();
                    let expected = (gate.thread.clone(), gate.turn.clone());
                    let respond = move || {
                        let start = Instant::now();
                        let result = callback.as_ref().and_then(|t| (t.query)(value["params"]["arguments"].clone()))
                            .filter(|_|start.elapsed() < Duration::from_secs(5));
                        if allowed &&
                            !active.lock().unwrap().as_ref().is_some_and(|(thread,turn)| expected.0.as_ref()==Some(thread) && expected.1.as_ref()==Some(turn)) {return;}
                        if let Some(w) = writer.upgrade() {
                            let result = result.filter(|_|callback.as_ref().is_some_and(|t|(t.authorized)(true)));
                            let payload = if value["params"]["supportedResultFormat"] == "structuredContent" {
                                match result.as_deref().and_then(|s|serde_json::from_str::<Value>(s).ok()) {
                                    Some(data) => json!({"success":true,"structuredContent":data}),
                                    None => json!({"success":false,"errorMessage":"Unavailable for this turn"}),
                                }
                            } else {
                                json!({"success":result.is_some(),"contentItems":[{"type":"inputText",
                                    "text":result.as_deref().unwrap_or("Unavailable for this turn")}]})
                            };
                            let sent=write_message(&w, &json!({"id":value["id"],"result":payload})).is_ok();
                            if let Some(t)=callback { (t.delivered)(true,sent && result.is_some()); }
                        }
                    };
                    if allowed { std::thread::spawn(respond); } else { respond(); }
                    continue;
                }
                if !gate.accept(&value) {
                    continue;
                }
                if value.get("method").is_none()
                    && value.get("id").and_then(Value::as_str) == Some(THREAD_ID)
                {
                    let expected = expected_provider.as_deref().unwrap_or("openai");
                    destination_ok = value.pointer("/result/thread/modelProvider")
                        .or_else(||value.pointer("/result/modelProvider")).and_then(Value::as_str)==Some(expected)
                        && value.pointer("/result/modelProvider").is_none_or(|v| v == expected);
                    if destination_ok && let Some(t) = &tool {
                        let query=t.orient.clone();
                        let original=prompt.clone();
                        let (tx,rx)=mpsc::sync_channel(1);
                        std::thread::spawn(move || { let _=tx.send(query(&original)); });
                        if let Ok(Some(updated))=rx.recv_timeout(Duration::from_millis(850))
                            && (t.authorized)(false) {
                            prompt = updated;
                            attached = true;
                        }
                    }
                    thread_id = value
                        .pointer("/result/thread/id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if let (Some(desktop), Some(thread)) = (&desktop, &thread_id) {
                        desktop.bind_thread(thread);
                    }
                }
                if let (Some(thread), Some(turn)) = (
                    thread_id.as_ref(),
                    value
                        .pointer("/result/turn/id")
                        .or_else(|| value.pointer("/params/turn/id"))
                        .and_then(Value::as_str),
                ) {
                    *reader_ids.lock().unwrap() = Some((thread.clone(), turn.to_owned()));
                    if let Some(desktop) = &desktop { desktop.bind_turn(turn); }
                }
                if value["method"]=="turn/completed" || value["id"]=="ditch:interrupt" {
                    closed=true;
                    *reader_ids.lock().unwrap()=None;
                }
                if value.get("method").is_none()
                    && value.get("id").and_then(Value::as_str) == Some("ditch:interrupt")
                {
                    if let Some(error) = rpc_error(&value) {
                        let _ = reader_events
                            .send(Event::Diagnostic(format!("Interrupt failed: {error}")));
                    }
                    continue;
                }
            }
            // Responses and server-initiated requests have independent ID spaces.
            // Only consume a response to the currently outstanding startup step.
            if let Ok(value) = serde_json::from_str::<Value>(&line)
                && value.get("method").is_none()
            {
                let response_id = value.get("id").and_then(Value::as_str);
                if response_id.is_none() || response_id != waiting_for {
                    continue;
                }
                if rpc_error(&value).is_none() {
                    waiting_for = match response_id {
                        Some(INITIALIZE_ID) => Some(THREAD_ID),
                        Some(THREAD_ID) => Some(TURN_ID),
                        _ => None,
                    };
                    deadline = Instant::now() + STARTUP_TIMEOUT;
                }
            }
            handle_line_with_policy(
                &line,
                &reader_writer,
                &reader_pending,
                &reader_events,
                project_id,
                agent_id,
                &cwd,
                &prompt,
                model.as_deref(),
                effort.as_deref(),
                approval_policy,
                &sandbox_policy,
                &skills,
                oss_policy.as_ref(),
                if attached { tool.as_ref() } else { None },
                before_turn.as_ref().map(|check| (check, expected_thread.as_deref())),
            );
        }
        *reader_ids.lock().unwrap()=None;
        if let Some(desktop) = &desktop { desktop.drain(); }
        let _ = reader_events.send(Event::OutputClosed);
    });

    Ok(SpawnedTurn {
        child,
        control: ActiveTurn {
            writer,
            pending,
            active_ids,
        },
    })
}

#[derive(Default)]
struct TurnEventGate {
    thread_response: bool,
    thread: Option<String>,
    turn: Option<String>,
}
impl TurnEventGate {
    fn accept(&mut self, value: &Value) -> bool {
        if value.get("method").is_none() {
            match value.get("id").and_then(Value::as_str) {
                Some(THREAD_ID) => {
                    if self.thread_response {
                        return false;
                    }
                    self.thread_response = true;
                    self.thread = value
                        .pointer("/result/thread/id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                Some(TURN_ID) => {
                    if self.thread.is_none() {
                        return false;
                    }
                    self.turn = value
                        .pointer("/result/turn/id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                _ => {}
            }
            return true;
        }
        let method = value["method"].as_str().unwrap_or("");
        if (method.starts_with("turn/") || method.starts_with("item/")) && self.thread.is_none() {
            return false;
        }
        if let Some(thread) = value.pointer("/params/threadId").and_then(Value::as_str)
            && self.thread.as_deref() != Some(thread)
        {
            return false;
        }
        let turn = value
            .pointer("/params/turnId")
            .or_else(|| value.pointer("/params/turn/id"))
            .and_then(Value::as_str);
        if let (Some(expected), Some(actual)) = (&self.turn, turn)
            && expected != actual
        {
            return false;
        }
        if method == "turn/started" {
            self.turn = turn.map(str::to_owned);
        }
        true
    }
}

pub fn execution_policy(
    profile: &AgentExecutionProfile,
    cwd: &Path,
    _remote: bool,
) -> (&'static str, &'static str, Value) {
    match profile.approval {
        AgentApprovalPreset::FullAccess => (
            "never",
            "danger-full-access",
            json!({"type":"dangerFullAccess"}),
        ),
        _ => (
            if profile.approval == AgentApprovalPreset::Ask {
                "on-request"
            } else {
                "never"
            },
            "workspace-write",
            json!({"type":"workspaceWrite","writableRoots":[cwd],"networkAccess":true,"excludeSlashTmp":true,"excludeTmpdirEnvVar":true}),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn handle_line(
    line: &str,
    writer: &Weak<Mutex<ChildStdin>>,
    pending: &Arc<Mutex<HashMap<Uuid, PendingApproval>>>,
    events: &Sender<Event>,
    project_id: ProjectId,
    agent_id: AgentId,
    cwd: &Path,
    prompt: &str,
    model: Option<&str>,
    effort: Option<&str>,
    approval_policy: &str,
    sandbox_policy: &Value,
    skills: &[ditch_core::SkillBinding],
) {
    handle_line_with_policy(line, writer, pending, events, project_id, agent_id,
        cwd, prompt, model, effort, approval_policy, sandbox_policy, skills, None, None, None);
}

#[allow(clippy::too_many_arguments)]
fn handle_line_with_policy(
    line: &str,
    writer: &Weak<Mutex<ChildStdin>>,
    pending: &Arc<Mutex<HashMap<Uuid, PendingApproval>>>,
    events: &Sender<Event>,
    project_id: ProjectId,
    agent_id: AgentId,
    cwd: &Path,
    prompt: &str,
    model: Option<&str>,
    effort: Option<&str>,
    approval_policy: &str,
    sandbox_policy: &Value,
    skills: &[ditch_core::SkillBinding],
    oss_policy: Option<&crate::oss_tool_policy::OssToolPolicy>,
    attachment: Option<&TurnTool>,
    before_turn: Option<(&BeforeTurn, Option<&str>)>,
) {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        let text = line.trim();
        if !text.is_empty() {
            let _ = events.send(Event::Diagnostic(text.to_owned()));
        }
        return;
    };

    if value.get("method").is_none() && value.get("id").and_then(Value::as_str) == Some(THREAD_ID) {
        if let Some(error) = rpc_error(&value) {
            let _ = events.send(Event::Failed(error));
            return;
        }
        let Some(thread_id) = value.pointer("/result/thread/id").and_then(Value::as_str) else {
            let _ = events.send(Event::Failed(
                "Codex App Server did not return a thread id".to_owned(),
            ));
            return;
        };
        if let Some(model) = value.pointer("/result/model").and_then(Value::as_str) {
            let _ = events.send(Event::EffectiveModel(model.to_owned()));
        }
        if before_turn.is_none() {
            let _ = events.send(Event::ThreadReady(thread_id.to_owned()));
        }
        if let Some(name) = value.pointer("/result/thread/name").and_then(Value::as_str)
            .and_then(ditch_core::normalize_session_title)
        {
            let _ = events.send(Event::Title(name));
        }
        let Some(writer) = writer.upgrade() else {
            return;
        };
        let mut params = json!({
            "threadId": thread_id,
            "input": [{"type": "text", "text": prompt}],
            "cwd": cwd.to_string_lossy(),
            "approvalPolicy": approval_policy,
            "approvalsReviewer": "user",
            "sandboxPolicy": sandbox_policy
        });
        if let Some(expected) = sandbox_policy.get("inheritPermissions") {
            if value["result"]["activePermissionProfile"]["id"] != *expected {
                let _ = events.send(Event::Failed(
                    "App Server did not confirm the restricted execution profile".into(),
                ));
                return;
            }
            params.as_object_mut().unwrap().remove("sandboxPolicy");
        }
        if let Some(schema) = sandbox_policy.get("outputSchema") {
            params["outputSchema"] = schema.clone();
            if let Some(policy) = params
                .get_mut("sandboxPolicy")
                .and_then(Value::as_object_mut)
            {
                policy.remove("outputSchema");
            }
        }
        for skill in skills {
            let matches = crate::skill_files::read_tree(skill.path.parent().unwrap_or(cwd))
                .and_then(|f| crate::skill_files::validate_files(&f))
                .is_ok_and(|v| v.0 == skill.content_hash);
            if !matches {
                let _ = events.send(Event::Failed(format!(
                    "Selected skill {} changed immediately before the turn; no turn was sent",
                    skill.name
                )));
                return;
            }
            params["input"]
                .as_array_mut()
                .unwrap()
                .push(json!({"type":"skill","name":skill.name,"path":skill.path}));
        }
        if let Some(model) = model {
            params["model"] = Value::String(model.to_owned());
        }
        if let Some(effort) = effort {
            params["effort"] = Value::String(effort.to_owned());
        }
        if let Some(policy) = oss_policy { policy.apply_turn(&mut params); }
        if attachment.is_some_and(|t|!(t.authorized)(false)) {
            let _=events.send(Event::Failed("Context access changed before send. Review the session.".into()));
            return;
        }
        let message = json!({"id": TURN_ID, "method": "turn/start", "params": params});
        let written = if let Some((check, expected)) = before_turn {
            let written = write_checked(&writer, &message, || {
                !thread_id.trim().is_empty()
                    && expected.is_none_or(|id| id == thread_id)
                    && check(agent_id)
            });
            if written.is_ok() {
                let _ = events.send(Event::ThreadReady(thread_id.to_owned()));
            }
            written
        } else {
            write_message(&writer, &message)
        };
        if let Some(t)=attachment { (t.delivered)(false,written.is_ok()); }
        if let Err(error) = written {
            let _ = events.send(Event::Failed(format!(
                "Failed to start Codex App Server turn: {error}"
            )));
        }
        return;
    }
    if value.get("method").is_none() && value.get("id").and_then(Value::as_str) == Some(TURN_ID) {
        if let Some(error) = rpc_error(&value) {
            let _ = events.send(Event::Failed(error));
        }
        return;
    }

    let Some(method) = value.get("method").and_then(Value::as_str) else {
        return;
    };
    let params = value.get("params").unwrap_or(&Value::Null);
    match method {
        "serverRequest/resolved" => {
            if let Some(rpc_id) = params.get("requestId") {
                let mut pending = pending.lock().unwrap();
                let ids = pending
                    .iter()
                    .filter_map(|(id, entry)| (&entry.rpc_id == rpc_id).then_some(*id))
                    .collect::<Vec<_>>();
                for id in ids {
                    pending.remove(&id);
                    let _ = events.send(Event::PermissionResolved(id));
                }
            }
        }
        "skills/changed" => {
            let _ = events.send(Event::SkillsChanged);
        }
        "thread/tokenUsage/updated" => {
            let usage = &params["tokenUsage"];
            let mut result = serde_json::Map::new();
            for scope in ["last", "total"] {
                let mut values = serde_json::Map::new();
                for key in [
                    "totalTokens",
                    "inputTokens",
                    "cachedInputTokens",
                    "outputTokens",
                    "reasoningOutputTokens",
                ] {
                    if let Some(number) = usage[scope][key].as_u64() {
                        values.insert(key.into(), json!(number));
                    }
                }
                result.insert(scope.into(), Value::Object(values));
            }
            let _ = events.send(Event::ProviderUsage(Value::Object(result)));
        }
        "thread/name/updated" => {
            if let Some(name) = params
                .get("threadName")
                .or_else(|| params.get("name"))
                .and_then(Value::as_str)
            {
                let _ = events.send(Event::Title(name.into()));
            }
        }
        "item/agentMessage/delta" => {
            if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                let _ = events.send(Event::AssistantDelta(delta.into()));
            }
        }
        "turn/started" => {
            let _ = events.send(Event::TurnStarted);
        }
        "item/started" => {
            let kind = params.pointer("/item/type").and_then(Value::as_str);
            let action = match kind {
                Some("commandExecution") => "Running a command",
                Some("fileChange") => "Changing project files",
                Some("agentMessage") => "Writing a response",
                Some("webSearch") => "Searching the web",
                _ => "Codex is working",
            };
            let _ = events.send(Event::Action(action.to_owned()));
        }
        "item/completed" => {
            if let Some(item) = params.pointer("/item/id").and_then(Value::as_str) {
                let mut pending = pending.lock().unwrap();
                let ids: Vec<_> = pending
                    .iter()
                    .filter_map(|(id, entry)| {
                        (entry.item_id.as_deref() == Some(item)).then_some(*id)
                    })
                    .collect();
                for id in ids {
                    pending.remove(&id);
                    let _ = events.send(Event::PermissionResolved(id));
                }
            }
            handle_completed_item(params, events);
        }

        "item/commandExecution/outputDelta" | "item/mcpToolCall/progress" => {
            let _ = events.send(Event::Action("Receiving tool output".into()));
        }
        "item/commandExecution/requestApproval" => {
            queue_approval(
                &value,
                pending,
                events,
                project_id,
                agent_id,
                PermissionActionKind::RunCommand,
                ApprovalKind::Decision,
            );
        }
        "item/fileChange/requestApproval" => {
            queue_approval(
                &value,
                pending,
                events,
                project_id,
                agent_id,
                PermissionActionKind::EditFiles,
                ApprovalKind::Decision,
            );
        }
        "item/tool/requestUserInput" | "tool/requestUserInput" => {
            let mut raw = params.get("questions").cloned().unwrap_or(Value::Null);
            // Some App Server versions encode an open question's options as null.
            if let Some(questions) = raw.as_array_mut() {
                for question in questions {
                    if question.get("options") == Some(&Value::Null) {
                        question.as_object_mut().unwrap().remove("options");
                    }
                }
            }
            match serde_json::from_value::<Vec<ditch_core::AgentQuestion>>(raw) {
                Ok(questions) if valid_questions(&questions) => {
                    queue_approval(
                        &value,
                        pending,
                        events,
                        project_id,
                        agent_id,
                        PermissionActionKind::AnswerQuestion,
                        ApprovalKind::Questions(questions),
                    );
                }
                _ => {
                    if let Some(writer) = writer.upgrade() {
                        let _ = write_message(
                            &writer,
                            &json!({"id":value.get("id"),"error":{"code":-32602,"message":"Invalid questions"}}),
                        );
                    }
                }
            }
        }
        "item/permissions/requestApproval" => {
            let requested = params
                .get("permissions")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let action = if requested
                .pointer("/network/enabled")
                .and_then(Value::as_bool)
                == Some(true)
            {
                PermissionActionKind::AccessNetwork
            } else {
                PermissionActionKind::EditFiles
            };
            queue_approval(
                &value,
                pending,
                events,
                project_id,
                agent_id,
                action,
                ApprovalKind::Permissions(requested),
            );
        }
        "turn/completed" => {
            let status = params
                .pointer("/turn/status")
                .and_then(Value::as_str)
                .unwrap_or("failed")
                .to_owned();
            let error = params
                .pointer("/turn/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let _ = events.send(Event::TurnCompleted { status, error });
        }
        "error" => {
            if let Some(message) = params.pointer("/error/message").and_then(Value::as_str) {
                let event = if params.get("willRetry").and_then(Value::as_bool) == Some(true) {
                    Event::Action(format!("Codex reconnecting: {message}"))
                } else {
                    Event::Failed(message.to_owned())
                };
                let _ = events.send(event);
            }
        }
        "warning" | "configWarning" => {
            let message = params
                .get("message")
                .or_else(|| params.get("summary"))
                .and_then(Value::as_str)
                .unwrap_or("Codex App Server warning");
            let _ = events.send(Event::Diagnostic(message.to_owned()));
        }
        _ => {
            if let Some(id) = value.get("id") {
                if let Some(writer) = writer.upgrade() {
                    let _ = write_message(
                        &writer,
                        &json!({"id":id,"error":{"code":-32601,"message":"Ditch does not support this interactive request"}}),
                    );
                }
                let _ = events.send(Event::Failed(format!(
                    "Unsupported interactive App Server request: {method}"
                )));
            }
        }
    }
}

fn valid_questions(questions: &[ditch_core::AgentQuestion]) -> bool {
    let mut ids = std::collections::HashSet::new();
    !questions.is_empty()
        && questions.len() <= 3
        && questions.iter().all(|q| {
            !q.id.trim().is_empty()
                && ids.insert(&q.id)
                && !q.question.trim().is_empty()
                && q.options.iter().all(|o| !o.label.trim().is_empty())
        })
}

fn handle_completed_item(params: &Value, events: &Sender<Event>) {
    let Some(item) = params.get("item") else {
        return;
    };
    match item.get("type").and_then(Value::as_str) {
        Some("agentMessage") => {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                let _ = events.send(Event::AssistantMessage(text.trim().to_owned()));
            }
        }
        Some("commandExecution") => {
            let command = item
                .get("command")
                .map(display_json_text)
                .unwrap_or_default();
            if !command.trim().is_empty() {
                let _ = events.send(Event::ToolMessage(command));
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn queue_approval(
    value: &Value,
    pending: &Arc<Mutex<HashMap<Uuid, PendingApproval>>>,
    events: &Sender<Event>,
    project_id: ProjectId,
    agent_id: AgentId,
    mut action: PermissionActionKind,
    kind: ApprovalKind,
) {
    let Some(rpc_id) = value.get("id").cloned() else {
        let _ = events.send(Event::Failed(
            "Codex App Server sent an approval without a request id".to_owned(),
        ));
        return;
    };
    if pending
        .lock()
        .unwrap()
        .values()
        .any(|entry| entry.rpc_id == rpc_id)
    {
        return;
    }
    let params = value.get("params").unwrap_or(&Value::Null);
    let command = params.get("command").map(display_json_text);
    let network = params.get("networkApprovalContext");
    if network.is_some() {
        action = PermissionActionKind::AccessNetwork;
    }
    let target = network
        .and_then(|value| value.get("host"))
        .and_then(Value::as_str)
        .or_else(|| params.get("grantRoot").and_then(Value::as_str))
        .or_else(|| params.get("cwd").and_then(Value::as_str))
        .or(command.as_deref())
        .unwrap_or("Project")
        .to_owned();
    let summary = params
        .get("reason")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| match action {
            PermissionActionKind::AnswerQuestion => {
                "Codex needs your answer to continue".to_owned()
            }
            PermissionActionKind::AccessNetwork => "Codex requests network access".to_owned(),
            PermissionActionKind::EditFiles => {
                "Codex requests permission to change project files".to_owned()
            }
            _ => "Codex requests permission to run a command".to_owned(),
        });
    let request_id = Uuid::new_v4();
    let questions = match &kind {
        ApprovalKind::Questions(questions) => questions.clone(),
        _ => Vec::new(),
    };
    pending.lock().unwrap().insert(
        request_id,
        PendingApproval {
            rpc_id,
            kind,
            item_id: params
                .get("itemId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            response: None,
            sent_at: None,
        },
    );
    let _ = events.send(Event::ApprovalRequested(PermissionRequest {
        id: request_id,
        questions,
        response_pending: false,
        project_id,
        agent_id: Some(agent_id),
        action,
        summary,
        target,
        command,
        created_at: Utc::now(),
        expires_at: None,
    }));
}

fn display_json_text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Array(values) => values
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        other => other.to_string(),
    }
}

fn rpc_error(value: &Value) -> Option<String> {
    value.get("error").map(|error| {
        error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Codex App Server request failed")
            .to_owned()
    })
}

fn write_message(writer: &Arc<Mutex<ChildStdin>>, value: &Value) -> io::Result<()> {
    write_checked(writer, value, || true)
}

fn write_checked(
    writer: &Arc<Mutex<ChildStdin>>,
    value: &Value,
    authorized: impl Fn() -> bool,
) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut writer = loop {
        match writer.try_lock() {
            Ok(writer) => break writer,
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(io::Error::other("App Server writer lock was poisoned"));
            }
            Err(_) if Instant::now() >= deadline => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "App Server writer busy",
                ));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let fd = writer.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    let mut remaining = bytes.as_slice();
    while !remaining.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "App Server stopped reading input",
            ));
        }
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pollfd, 1, left.as_millis().clamp(1, 100) as i32) };
        if ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return Err(io::Error::last_os_error());
        }
        if ready <= 0 {
            continue;
        }
        // A busy writer or a full pipe can delay delivery for seconds. Check
        // after that wait, including retries until the first byte leaves.
        if remaining.len() == bytes.len() && !authorized() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Task authorization changed during setup. No turn was sent.",
            ));
        }
        match writer.write(remaining) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "App Server input closed",
                ));
            }
            Ok(count) => remaining = &remaining[count..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ditch_core::AgentApprovalPreset;
    use std::fs;
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn event_gate_rejects_stale_and_out_of_order_events() {
        let mut gate = TurnEventGate::default();
        assert!(!gate.accept(&json!({"method":"item/completed","params":{}})));
        assert!(!gate.accept(&json!({"id":TURN_ID,"result":{"turn":{"id":"early"}}})));
        assert!(gate.accept(&json!({"id":THREAD_ID,"result":{"thread":{"id":"thread"}}})));
        assert!(!gate.accept(&json!({"id":THREAD_ID,"result":{"thread":{"id":"duplicate"}}})));
        assert!(gate.accept(&json!({"id":TURN_ID,"result":{"turn":{"id":"turn"}}})));
        assert!(!gate.accept(&json!({"method":"item/completed","params":{"threadId":"other"}})));
        assert!(!gate.accept(&json!({"method":"turn/completed","params":{"turnId":"old"}})));
        assert!(gate.accept(&json!({"id":THREAD_ID,"method":"item/commandExecution/requestApproval","params":{"threadId":"thread","turnId":"turn"}})));
        assert!(gate.accept(
            &json!({"method":"turn/completed","params":{"threadId":"thread","turnId":"turn"}})
        ));
    }

    fn ids() -> (ProjectId, AgentId) {
        (ProjectId::new(), AgentId::new())
    }

    #[test]
    fn guarded_turn_checks_the_resumed_thread_and_never_writes_on_denial() {
        let (project, agent) = ids();
        for (expected, allow) in [(None, false), (Some("other"), true), (Some("target"), true)] {
            let mut child = Command::new("/bin/cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn().unwrap();
            let writer = Arc::new(Mutex::new(child.stdin.take().unwrap()));
            let (events, rx) = mpsc::channel();
            let guard: BeforeTurn = Box::new(move |actual| actual == agent && allow);
            handle_line_with_policy(
                &json!({"id":THREAD_ID,"result":{"thread":{"id":"target"}}}).to_string(),
                &Arc::downgrade(&writer), &Default::default(), &events, project, agent,
                Path::new("/"), "private task", None, None, "never", &json!({}), &[],
                None, None, Some((&guard, expected)),
            );
            drop(writer);
            let output = child.wait_with_output().unwrap();
            if expected == Some("target") {
                assert!(matches!(rx.try_recv(), Ok(Event::ThreadReady(_))));
                let request: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(request["method"], "turn/start");
            } else {
                assert!(matches!(rx.try_recv(), Ok(Event::Failed(_))));
                assert!(output.stdout.is_empty());
            }
        }
    }

    #[test]
    fn session_title_uses_thread_name_on_start_or_resume_never_preview() {
        for name in [None, Some(""), Some(" Fix\n login ")] {
            let (project_id, agent_id) = ids();
            let pending = Arc::new(Mutex::new(HashMap::new()));
            let (tx, rx) = mpsc::channel();
            let response = json!({"id": THREAD_ID, "result": {"thread": {
                "id": "thread", "name": name, "title": "secret prompt", "preview": "secret prompt"
            }}}).to_string();
            handle_line(&response, &Weak::new(), &pending, &tx, project_id, agent_id,
                Path::new("/tmp"), "secret prompt", None, None, "on-request",
                &json!({"type": "workspaceWrite"}), &[]);
            assert!(matches!(rx.try_recv().unwrap(), Event::ThreadReady(id) if id == "thread"));
            if name == Some(" Fix\n login ") {
                assert!(matches!(rx.try_recv().unwrap(), Event::Title(title) if title == "Fix login"));
            }
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn server_approval_ids_never_collide_with_client_responses() {
        for rpc_id in [
            json!(0),
            json!(1),
            json!(2),
            json!(3),
            json!(77),
            json!("ditch:initialize"),
        ] {
            let (project_id, agent_id) = ids();
            let pending = Arc::new(Mutex::new(HashMap::new()));
            let (tx, rx) = mpsc::channel();
            let request = json!({"id":rpc_id,"method":"item/commandExecution/requestApproval",
                "params":{"command":"cat README.md","cwd":"/tmp"}})
            .to_string();
            for _ in 0..2 {
                handle_line(
                    &request,
                    &Weak::new(),
                    &pending,
                    &tx,
                    project_id,
                    agent_id,
                    Path::new("/tmp"),
                    "",
                    None,
                    None,
                    "on-request",
                    &json!({"type":"workspaceWrite"}),
                    &[],
                );
            }
            assert!(
                matches!(rx.try_recv(), Ok(Event::ApprovalRequested(_))),
                "{rpc_id}"
            );
            assert!(rx.try_recv().is_err(), "duplicate request {rpc_id}");
            assert_eq!(pending.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn questions_require_complete_answers_and_use_server_request_id() {
        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let writer = Arc::new(Mutex::new(child.stdin.take().unwrap()));
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let control = ActiveTurn {
            writer: writer.clone(),
            pending: pending.clone(),
            active_ids: Arc::new(Mutex::new(None)),
        };
        let (tx, rx) = mpsc::channel();
        handle_line(&json!({"id":1,"method":"item/tool/requestUserInput","params":{"questions":[
            {"id":"choice","header":"Select","question":"Which path?","options":[{"label":"A","description":"First"}]},
            {"id":"note","header":"Note","question":"Any details?","isSecret":true}
        ]}}).to_string(), &Arc::downgrade(&writer), &pending, &tx, ProjectId::new(), AgentId::new(), Path::new("/tmp"), "", None, None, "untrusted", &json!({"type":"workspaceWrite"}), &[]);
        let Event::ApprovalRequested(request) = rx.recv().unwrap() else {
            panic!("missing questions")
        };
        assert_eq!(request.questions.len(), 2);
        assert!(
            control
                .respond(request.id, PermissionDecision::ApproveOnce)
                .is_err()
        );
        assert!(
            control
                .answer(
                    request.id,
                    std::collections::BTreeMap::from([("choice".into(), vec!["A".into()])])
                )
                .is_err()
        );
        assert!(pending.lock().unwrap().contains_key(&request.id));
        assert!(
            control
                .answer(
                    request.id,
                    std::collections::BTreeMap::from([
                        ("choice".into(), vec![" ".into()]),
                        ("note".into(), vec!["note".into()]),
                    ])
                )
                .is_err()
        );
        assert!(!control.response_pending(request.id));
        control
            .answer(
                request.id,
                std::collections::BTreeMap::from([
                    ("choice".into(), vec!["A".into()]),
                    ("note".into(), vec!["Keep it simple".into()]),
                ]),
            )
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], 1);
        assert_eq!(
            response["result"]["answers"]["note"]["answers"][0],
            "Keep it simple"
        );
        assert!(pending.lock().unwrap()[&request.id].response.is_some());
        assert!(control.answer(request.id, Default::default()).is_err());
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn question_write_failure_reserves_the_response_without_retrying() {
        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let writer = Arc::new(Mutex::new(child.stdin.take().unwrap()));
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let control = ActiveTurn {
            writer: writer.clone(),
            pending: pending.clone(),
            active_ids: Arc::new(Mutex::new(None)),
        };
        let (tx, rx) = mpsc::channel();
        handle_line(
            &json!({"id":"question","method":"item/tool/requestUserInput","params":{
                "questions":[{"id":"answer","header":"Details","question":"What happened?"}]
            }})
            .to_string(),
            &Arc::downgrade(&writer),
            &pending,
            &tx,
            ProjectId::new(),
            AgentId::new(),
            Path::new("/tmp"),
            "",
            None,
            None,
            "never",
            &json!({"type":"workspaceWrite"}),
            &[],
        );
        let Event::ApprovalRequested(request) = rx.recv().unwrap() else {
            panic!("missing question")
        };
        child.kill().unwrap();
        child.wait().unwrap();
        let answers = std::collections::BTreeMap::from([("answer".into(), vec!["Details".into()])]);
        let error = control.answer(request.id, answers.clone()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(control.response_pending(request.id));
        assert_eq!(
            control
                .answer(request.id, Default::default())
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        // An identical retry is acknowledged from the reservation, without
        // writing again to the broken pipe. Different answers remain blocked.
        assert!(control.answer(request.id, answers).is_ok());
        assert_eq!(
            control
                .answer(
                    request.id,
                    std::collections::BTreeMap::from([("answer".into(), vec!["Changed".into()]),])
                )
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn question_policy_composes_with_oss_and_restricted_settings() {
        let mut params = json!({"developerInstructions":"Existing tool policy",
            "config":{"features":{"apps":false,"multi_agent":false},"default_permissions":"task_scope"},
            "approvalPolicy":"never","modelProvider":"oss"});
        configure_user_questions(&mut params);
        assert_eq!(
            params["config"]["features"]["default_mode_request_user_input"],
            true
        );
        assert_eq!(params["config"]["features"]["apps"], false);
        assert_eq!(params["config"]["default_permissions"], "task_scope");
        assert_eq!(params["approvalPolicy"], "never");
        assert!(
            params["developerInstructions"]
                .as_str()
                .unwrap()
                .starts_with("Existing tool policy")
        );
    }

    #[test]
    fn question_schema_accepts_open_questions_and_rejects_duplicate_ids() {
        let questions: Vec<ditch_core::AgentQuestion> = serde_json::from_value(json!([
            {"id":"a","header":"Details","question":"What happened?"}
        ]))
        .unwrap();
        assert!(valid_questions(&questions));
        assert!(!valid_questions(&[
            questions[0].clone(),
            questions[0].clone()
        ]));
        assert!(!valid_questions(&[]));
        let (tx, rx) = mpsc::channel();
        handle_line(&json!({"id":"open","method":"tool/requestUserInput","params":{
            "questions":[{"id":"a","header":"Details","question":"What happened?","options":null}]
        }}).to_string(), &Weak::new(), &Arc::new(Mutex::new(HashMap::new())),
            &tx, ProjectId::new(), AgentId::new(), Path::new("/tmp"), "", None, None,
            "never", &json!({"type":"workspaceWrite"}), &[]);
        assert!(matches!(rx.try_recv(), Ok(Event::ApprovalRequested(p)) if p.questions.len() == 1));
    }

    #[test]
    fn retryable_errors_do_not_end_a_turn() {
        let (tx, rx) = mpsc::channel();
        handle_line(
            r#"{"method":"error","params":{"willRetry":true,"error":{"message":"connection lost"}}}"#,
            &Weak::new(),
            &Arc::new(Mutex::new(HashMap::new())),
            &tx,
            ProjectId::new(),
            AgentId::new(),
            Path::new("/tmp"),
            "",
            None,
            None,
            "untrusted",
            &json!({"type":"workspaceWrite"}),
            &[],
        );
        assert!(matches!(rx.try_recv(), Ok(Event::Action(_))));
    }

    #[test]
    fn execution_profiles_preserve_the_selected_approval_and_sandbox() {
        for (approval, expected) in [
            (AgentApprovalPreset::Ask, ("on-request", "workspace-write")),
            (
                AgentApprovalPreset::ApproveForMe,
                ("never", "workspace-write"),
            ),
            (
                AgentApprovalPreset::FullAccess,
                ("never", "danger-full-access"),
            ),
        ] {
            for remote in [false, true] {
                let (approval, sandbox, _) = execution_policy(
                    &AgentExecutionProfile {
                        approval: approval.clone(),
                        ..Default::default()
                    },
                    Path::new("/project"),
                    remote,
                );
                assert_eq!((approval, sandbox), expected);
            }
        }
    }

    #[test]
    fn command_approval_is_translated_to_a_ditch_permission_request() {
        let (project_id, agent_id) = ids();
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = mpsc::channel();
        handle_line(
            r#"{"id":44,"method":"item/commandExecution/requestApproval","params":{"reason":"Install dependencies","command":"npm install","cwd":"/srv/app"}}"#,
            &Weak::new(),
            &pending,
            &tx,
            project_id,
            agent_id,
            Path::new("/srv/app"),
            "build",
            None,
            None,
            "untrusted",
            &json!({"type":"dangerFullAccess"}),
            &[],
        );
        let Event::ApprovalRequested(request) = rx.recv().unwrap() else {
            panic!("expected approval event");
        };
        assert_eq!(request.project_id, project_id);
        assert_eq!(request.agent_id, Some(agent_id));
        assert_eq!(request.command.as_deref(), Some("npm install"));
        assert_eq!(request.target, "/srv/app");
        assert!(pending.lock().unwrap().contains_key(&request.id));
    }

    #[test]
    fn completed_agent_message_uses_the_authoritative_item_text() {
        let (project_id, agent_id) = ids();
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = mpsc::channel();
        handle_line(
            r#"{"method":"item/completed","params":{"item":{"type":"agentMessage","text":"Done."}}}"#,
            &Weak::new(),
            &pending,
            &tx,
            project_id,
            agent_id,
            Path::new("/srv/app"),
            "build",
            None,
            None,
            "untrusted",
            &json!({"type":"dangerFullAccess"}),
            &[],
        );
        assert_eq!(
            rx.recv().unwrap(),
            Event::AssistantMessage("Done.".to_owned())
        );
    }

    #[test]
    fn stdio_turn_round_trips_an_app_server_approval() {
        let root = std::env::temp_dir().join(format!("ditch-app-server-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let binary = root.join("fake-codex");
        let capture = root.join("approval.json");
        let thread_capture = root.join("thread.json");
        let turn_capture = root.join("turn.json");
        fs::write(
            &binary,
            format!(
                r#"#!/bin/sh
read initialize
printf '%s\n' '{{"id":1,"result":{{"userAgent":"fake"}}}}'
read initialized
read features
printf '%s\n' '{{"id":2,"result":{{"data":[{{"name":"default_mode_request_user_input","stage":"underDevelopment"}}],"nextCursor":null}}}}'
read thread_start
printf '%s\n' "$thread_start" > '{}'
printf '%s\n' '{{"id":"ditch:thread","result":{{"thread":{{"id":"thr_remote"}}}}}}'
read turn_start
printf '%s\n' '{{"id":"ditch:turn","result":{{}}}}'
printf '%s\n' "$turn_start" > '{}'
printf '%s\n' '{{"method":"turn/started","params":{{"turn":{{"id":"turn_remote","status":"inProgress","items":[]}}}}}}'
printf '%s\n' '{{"id":77,"method":"item/commandExecution/requestApproval","params":{{"threadId":"thr_remote","turnId":"turn_remote","itemId":"item_1","reason":"Run tests","command":"cargo test","cwd":"/srv/app"}}}}'
read approval
printf '%s\n' "$approval" > '{}'
printf '%s\n' '{{"method":"item/completed","params":{{"item":{{"type":"agentMessage","id":"msg_1","text":"Tests passed."}}}}}}'
printf '%s\n' '{{"method":"turn/completed","params":{{"turn":{{"id":"turn_remote","status":"completed","items":[]}}}}}}'
"#,
                thread_capture.display(),
                turn_capture.display(),
                capture.display()
            ),
        )
        .unwrap();
        let mut permissions = fs::metadata(&binary).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&binary, permissions).unwrap();

        let (project_id, agent_id) = ids();
        let profile = AgentExecutionProfile::default();
        let (tx, rx) = mpsc::channel();
        let spawned = spawn_turn(
            Launch {
                desktop_setup: None,
                inference_provider: None,
                restricted: false,
                protected_roots: vec![],
                remote: true,
                extra_roots: &[],
                on_spawn: None,
                binary: binary.to_str().unwrap(),
                cwd: &root,
                project_id,
                agent_id,
                prompt: "Run tests",
                resume_thread: None,
                execution_profile: &profile,
                codex_home: None,
            },
            tx,
        )
        .unwrap();

        let mut request_id = None;
        let mut completed = false;
        for _ in 0..8 {
            match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
                Event::ApprovalRequested(request) => {
                    request_id = Some(request.id);
                    spawned
                        .control
                        .respond(request.id, PermissionDecision::ApproveForSession)
                        .unwrap();
                }
                Event::TurnCompleted { status, error } => {
                    assert_eq!(status, "completed");
                    assert_eq!(error, None);
                    completed = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(request_id.is_some());
        assert!(completed);
        let response: Value = serde_json::from_slice(&fs::read(&capture).unwrap()).unwrap();
        assert_eq!(response.get("id").and_then(Value::as_i64), Some(77));
        assert_eq!(
            response.pointer("/result/decision").and_then(Value::as_str),
            Some("acceptForSession")
        );
        let thread_request: Value =
            serde_json::from_slice(&fs::read(&thread_capture).unwrap()).unwrap();
        assert_eq!(
            thread_request
                .pointer("/params/approvalPolicy")
                .and_then(Value::as_str),
            Some("never")
        );
        assert_eq!(
            thread_request
                .pointer("/params/sandbox")
                .and_then(Value::as_str),
            Some("workspace-write")
        );
        let turn_request: Value =
            serde_json::from_slice(&fs::read(&turn_capture).unwrap()).unwrap();
        assert_eq!(
            turn_request
                .pointer("/params/sandboxPolicy/type")
                .and_then(Value::as_str),
            Some("workspaceWrite")
        );
        let _ = spawned.child.lock().unwrap().wait();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn broken_resume_reports_transport_error_before_output_closed() {
        let root = std::env::temp_dir().join(format!("ditch-broken-resume-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let binary = root.join("fake-codex");
        fs::write(&binary, r#"#!/bin/sh
read initialize
printf '%s\n' '{"id":1,"result":{}}'
read initialized
read features
printf '%s\n' '{"id":2,"result":{"data":[],"nextCursor":null}}'
read resume
printf '%s' '{"id":"ditch:thread","result":'
"#).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let (project_id, agent_id) = ids();
        let (tx, rx) = mpsc::channel();
        let spawned = spawn_turn(
            Launch {
                desktop_setup: None,
                inference_provider: None,
                restricted: false,
                protected_roots: vec![],
                remote: false,
                extra_roots: &[],
                on_spawn: None,
                binary: binary.to_str().unwrap(),
                cwd: &root,
                project_id,
                agent_id,
                prompt: "Continue",
                resume_thread: Some("old-thread"),
                execution_profile: &AgentExecutionProfile::default(),
                codex_home: None,
            },
            tx,
        )
        .unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::Failed("Codex App Server output ended in the middle of a message".into())
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            Event::OutputClosed
        );
        spawned.child.lock().unwrap().wait().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    /// Opt-in against an installed Codex or an SSH wrapper. Uses only a disposable
    /// project/home supplied by the caller, never a pre-existing Ditch session.
    #[test]
    #[ignore = "requires an authenticated isolated Codex home; see docs/runtime-sessions.md"]
    fn live_app_server_session_smoke() {
        let binary = std::env::var("DITCH_TEST_CODEX_BINARY").expect("set test executable");
        let root = std::env::var("DITCH_TEST_PROJECT_ROOT").expect("set disposable project root");
        let home = std::env::var_os("DITCH_TEST_CODEX_HOME");
        let mut thread = std::env::var("DITCH_TEST_RESUME_THREAD").ok();
        for (index, approval, model, prompt) in [
            (
                0,
                AgentApprovalPreset::ApproveForMe,
                "gpt-6-astra",
                "Run printf DITCH_SESSION_SMOKE in the project shell, then say done. Do not inspect any files or use other tools.",
            ),
            (
                1,
                AgentApprovalPreset::Ask,
                "gpt-5.6-sol",
                "For this approval integration test, run only printf DITCH_SESSION_SMOKE with sandbox_permissions=require_escalated and justification 'Ditch approval smoke test'. The test client will approve it. Do not inspect any files or run other commands.",
            ),
            (
                2,
                AgentApprovalPreset::ApproveForMe,
                "gpt-6-astra",
                "Say hello.",
            ),
        ] {
            let profile = AgentExecutionProfile {
                approval,
                model: Some(model.into()),
                ..Default::default()
            };
            let (tx, rx) = mpsc::channel();
            let spawned = spawn_turn(
                Launch {
                    desktop_setup: None,
                    inference_provider: None,
                    binary: &binary,
                    cwd: Path::new(&root),
                    project_id: ProjectId::new(),
                    agent_id: AgentId::new(),
                    prompt,
                    resume_thread: thread.as_deref(),
                    execution_profile: &profile,
                    restricted: false,
                    protected_roots: vec![],
                    remote: false,
                    extra_roots: &[],
                    on_spawn: None,
                    codex_home: home.clone(),
                },
                tx,
            )
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(120);
            let mut approved = false;
            let mut confirmed = false;
            let mut effective = None;
            let mut terminal = None;
            while Instant::now() < deadline {
                match rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(Event::ThreadReady(id)) => {
                        if let Some(previous) = &thread {
                            assert_eq!(previous, &id);
                        }
                        thread = Some(id);
                    }
                    Ok(Event::EffectiveModel(id)) => effective = Some(id),
                    Ok(Event::TurnStarted) if index == 2 => spawned.control.interrupt().unwrap(),
                    Ok(Event::ApprovalRequested(request)) => {
                        assert_eq!(index, 1, "Approve for me requested permission");
                        let command = request.command.as_deref().unwrap_or("");
                        assert!(
                            command.contains("printf") && command.contains("DITCH_SESSION_SMOKE"),
                            "unexpected smoke command: {command}"
                        );
                        spawned
                            .control
                            .respond(request.id, PermissionDecision::ApproveOnce)
                            .unwrap();
                        approved = true;
                    }
                    Ok(Event::PermissionResolved(_)) => confirmed = true,
                    Ok(Event::TurnCompleted { status, error }) => {
                        terminal = Some((status, error));
                        break;
                    }
                    Ok(Event::Failed(error)) => {
                        terminal = Some(("failed".into(), Some(error)));
                        break;
                    }
                    Ok(Event::OutputClosed) => break,
                    _ => {}
                }
            }
            let mut child = spawned.child.lock().unwrap();
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(effective.as_deref(), Some(model));
            let (status, error) = terminal.expect("live turn timed out");
            assert_eq!(error, None);
            assert_eq!(
                status,
                if index == 2 {
                    "interrupted"
                } else {
                    "completed"
                }
            );
            if index == 1 {
                assert!(
                    approved && confirmed,
                    "approval and its confirmation must both arrive"
                );
            }
            eprintln!(
                "live turn {index}: model={model}, status={status}, approval={approved}, confirmed={confirmed}"
            );
        }
    }
}
