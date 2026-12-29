// Shared local/SSH adapter for Codex App Server, using the runtime
// durable agent state, approval controls, and event helpers.

/// Runtime-only input. A caller that has already composed project context
/// suppresses both optional contributions. No client-supplied flag or marker.
pub(crate) struct TurnInput {
    pub(crate) prompt: String,
    pub(crate) supplied_context: Option<String>,
}

impl From<String> for TurnInput {
    fn from(prompt: String) -> Self {
        Self { prompt, supplied_context: None }
    }
}

fn start_app_server_session(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
    project_name: String,
    project_root: String,
    resume_thread: Option<String>,
    prompt: String,
    execution_profile: AgentExecutionProfile,
) -> ServerResponse {
    start_app_server_session_with_options(state, project_id, project_name, project_root, resume_thread, prompt, execution_profile, Default::default())
}

fn start_app_server_session_with_options(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
    project_name: String,
    project_root: String,
    resume_thread: Option<String>,
    prompt: String,
    execution_profile: AgentExecutionProfile,
    turn_options: ditch_core::tool_integrations::TurnOptions,
) -> ServerResponse {
    start_remote_app_server_session_linked(
        state,
        project_id,
        project_name,
        project_root,
        resume_thread,
        prompt,
        execution_profile,
        None,
        turn_options,
    )
}

#[allow(clippy::too_many_arguments)]
fn start_remote_app_server_session_linked(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
    project_name: String,
    project_root: String,
    resume_thread: Option<String>,
    input: impl Into<TurnInput>,
    execution_profile: AgentExecutionProfile,
    binding: Option<(TaskId, AgentId)>,
    turn_options: ditch_core::tool_integrations::TurnOptions,
) -> ServerResponse {
    let TurnInput { prompt, supplied_context } = input.into();
    let project = {
        let state = state
            .lock()
            .expect("runtime state lock should not be poisoned");

        let Some(project) = state
            .projects
            .values()
            .find(|project| project.id == project_id)
            .cloned()
            .or_else(|| {
                (!state.remote_runtime).then(|| {
                    let root = canonical_project_root(Path::new(&project_root));
                    let mut project = load_project_config(&root)
                        .unwrap_or_else(|_| Project::new(project_name.clone(), root));
                    project.id = project_id;
                    project
                })
            })
        else {
            return protocol_error("project_not_found", "project was not found");
        };
        project
    };
    let registered_root = project.root.clone();
    let project = match binding {
        Some((task_id, _)) => match edition::resolve_task(&state.lock().unwrap(), task_id, &project) {
            Ok(p) => p,
            Err(e) => return protocol_error("task_workspace", e),
        },
        None => project,
    };
    let separate = registered_root != project.root;
    if project.name != project_name
        || project.root != canonical_project_root(Path::new(&project_root))
    {
        return protocol_error(
            "project_identity_mismatch",
            "The project identity does not match this runtime",
        );
    }
    if let Some(thread_id) = resume_thread.as_deref()
        && let Err(message) = validate_thread_project(&state, thread_id, &project.root)
    {
        return protocol_error("codex_thread_project_mismatch", message);
    }
    if let Some(thread_id) = resume_thread.as_deref() {
        let guard = state.lock().unwrap();
        let saved = guard
            .agents
            .values()
            .find(|r| r.run.native_session_id.as_deref() == Some(thread_id));
        let expected = saved.and_then(|r| r.run.execution_profile.inference_endpoint_id);
        if let Err(message) =
            validate_inference_binding(expected, execution_profile.inference_endpoint_id)
        {
            return protocol_error("inference_endpoint_mismatch", message);
        }
    }
    let prompt_started = PromptClock::now();
    let inference_provider = match resolve_ollama_profile(&state, &execution_profile) {
        Ok(p) => p,
        Err(message) => return protocol_error("inference_endpoint_unavailable", message),
    };
    if !separate && let Err(error) = ensure_project_metadata(&project) {
        return protocol_error("project_metadata_failed", error.to_string());
    }
    if let Err(error) = verify_project_git_policy(&project) {
        return error;
    }

    if !separate {
        let mut guard = state.lock().unwrap();
        if let Err(error) = guard.store.upsert_project(&project) {
            return protocol_error("project_store_failed", error.to_string());
        }
        guard.projects.insert(project.root_key(), project.clone());
        guard.broadcast(ServerEvent::ProjectChanged(project.clone()));
    }
    let previous = binding.and_then(|(_, id)| state.lock().unwrap().agents.get(&id).cloned());
    let remote = state.lock().unwrap().remote_runtime;
    if separate && (remote || !execution_profile.skills.is_empty()
        || execution_profile.approval == ditch_core::AgentApprovalPreset::FullAccess) {
        return protocol_error("task_workspace", "This task requires a local, restricted session without extra roots.");
    }
    let mut execution_profile = execution_profile;
    execution_profile.transport = ditch_core::AgentTransport::AppServer;
    let now = Utc::now();
    let mut run = AgentRun {
        coordinator_group: None,
        id: binding.map(|b| b.1).unwrap_or_default(),
        provider: AgentProvider::Codex,
        state: AgentState::Starting,
        can_stop: false,
        launch_mode: CodexLaunchMode::Exec,
        execution_profile: execution_profile.clone(),
        project_id: project.id,
        task_id: binding.map(|b| b.0),
        pane_id: None,
        native_session_id: resume_thread.clone(),
        codex_title: None,
        provisional_title: execution_profile.inference_endpoint_id.and_then(|_| {
            ditch_core::normalize_session_title(
                &prompt
                    .split_whitespace()
                    .take(10)
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        }),
        naming_failed: false,
        user_title: None,
        origin_codex_home: state
            .lock()
            .unwrap()
            .codex_home
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        current_prompt: Some(prompt.clone()),
        last_visible_action: Some(if resume_thread.is_some() {
            "Resuming Codex App Server".to_owned()
        } else {
            "Starting Codex App Server".to_owned()
        }),
        state_confidence: 0.9,
        state_evidence: "The runtime accepted an App Server session.".to_owned(),
        started_at: now,
        updated_at: now,
        finished_at: None,
        last_turn_timing: None,
        exit_code: None,
        resume_block_reason: None,
    };
    if let Some(previous) = &previous {
        run.started_at = previous.run.started_at;
        run.codex_title = previous.run.codex_title.clone();
        run.provisional_title = previous.run.provisional_title.clone();
        run.naming_failed = previous.run.naming_failed;
        run.user_title = previous.run.user_title.clone();
        run.last_turn_timing = previous.run.last_turn_timing.clone();
    }
    run.coordinator_group = state.lock().unwrap().agent_coordinator_group(run.id);
    let writer = match WriterGuard::acquire(&state, run.id, &project, &execution_profile) {
        Ok(w) => w,
        Err(e) => return protocol_error("workspace_busy", e),
    };
    if let Err(error) = validate_selected_skills(&state, &project, &execution_profile.skills) {
        return protocol_error("skill_unavailable", error);
    }
    let extra_roots = selected_skill_roots(&execution_profile.skills);
    let before_turn = match binding.map(|(id, _)| id) {
        Some(id) => match edition::board_launch(&state, id) {
            Ok(check) => check,
            Err(reason) => return protocol_error("task_precondition", reason),
        },
        None => None,
    };
    let run_id = Uuid::new_v4();
    let user_message = AgentChatMessage {
        agent_id: run.id,
        id: Some(run_id),
        turn_id: Some(run_id),
        role: AgentChatRole::User,
        text: prompt.clone(),
        created_at: prompt_started.utc,
    };
    let Some(binary) = active_codex_binary(&state) else {
        return persist_launch_failure(
            &state,
            project,
            run,
            user_message,
            prompt_started,
            "No working Codex CLI installation was found for this project.".to_owned(),
        );
    };
    let codex_home = state
        .lock()
        .unwrap()
        .codex_home
        .as_ref()
        .map(|p| p.as_os_str().to_owned());
    let (event_tx, event_rx) = mpsc::channel();
    let restricted = separate || edition::restricted_agent(&state.lock().unwrap(), run.id);
    let protected_roots = {
        let s = state.lock().unwrap();
        let mut roots = vec![s.paths.data_dir.clone()];
        if let Some(home) = s.codex_home.clone().or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex"))) {
            roots.push(home);
        }
        if separate { roots.push(registered_root.clone()); }
        roots
    };
    let desktop_setup = match tool_integrations::prepare(&state, run.id, run_id, &execution_profile, turn_options,
        if binding.is_some() || restricted { ditch_core::tool_integrations::InvocationPurpose::Worker } else { ditch_core::tool_integrations::InvocationPurpose::User }) {
        Ok(setup) => setup,
        Err(reason) => return persist_launch_failure(&state, project, run, user_message, prompt_started,
            format!("Ditch desktop setup failed: {reason}. No model turn was started.")),
    };
    let desktop = desktop_setup.lease();
    let turn_tool = if supplied_context.is_some() || remote || restricted || binding.is_some() || !edition::context_destination(&state.lock().unwrap(), project.id, inference_provider.as_ref()) {
        None
    } else {
        edition::turn_tool(&state, project.id, &project.root, run.id, run_id)
    };
    let spawned = match codex_app_server::spawn_turn_with_tool(
        turn_tool,
        before_turn,
        codex_app_server::Launch {
            desktop_setup: Some(&desktop_setup),
            inference_provider: inference_provider.as_ref(),
            restricted,
            protected_roots,
            remote,
            extra_roots: &extra_roots,
            on_spawn: Some(&|pid| writer.started(pid)),
            binary: &binary,
            cwd: &project.root,
            project_id: project.id,
            agent_id: run.id,
            prompt: supplied_context.map(|data| format!("{prompt}\n{data}"))
                .or_else(|| edition::turn_context(&state, project.id, &project.root, &prompt))
                .as_deref().unwrap_or(&prompt),
            resume_thread: resume_thread.as_deref(),
            execution_profile: &execution_profile,
            codex_home,
        },
        event_tx,
    ) {
        Ok(spawned) => spawned,
        Err(error) => {
            if let Some(desktop) = &desktop { desktop.drain(); }
            return persist_launch_failure(
                &state,
                project,
                run,
                user_message,
                prompt_started,
                format!("Failed to start Codex App Server: {error}"),
            );
        }
    };
    let process_group_id = spawned
        .child
        .lock()
        .expect("child lock should not be poisoned")
        .id() as i32;
    run.state = AgentState::Working;
    run.can_stop = true;
    run.updated_at = Utc::now();
    run.state_evidence = "Codex App Server is running for this project.".to_owned();

    {
        let mut state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        let home = state
            .codex_home
            .as_ref()
            .map(|value| value.to_string_lossy().into_owned());
        if let Err(error) = state
            .store
            .persist_new_agent(&run, &user_message, home.as_deref())
        {
            let _ = spawned
                .child
                .lock()
                .expect("child lock should not be poisoned")
                .kill();
            return protocol_error("agent_store_failed", error.to_string());
        }
        state.agents.insert(
            run.id,
            AgentRecord {
                run: run.clone(),
                project_root: project.root.clone(),
                messages: {
                    let mut messages = previous.as_ref().map(|p| p.messages.clone()).unwrap_or_default();
                    messages.push(user_message.clone());
                    messages
                },
                terminal_failure: None,
            },
        );
        state.children.insert(
            run.id,
            ActiveAgentChild {
                run_id,
                process_group_id,
                child: Arc::clone(&spawned.child),
                app_server: true,
                prompt_started: Some(prompt_started),
            },
        );
        state.app_server_turns.insert(run.id, spawned.control);
        state.broadcast(ServerEvent::AgentChanged(run.clone()));
        state.broadcast(ServerEvent::AgentMessageAppended(user_message));
    }
    writer.retain();
    attach_remote_app_server_turn(state, run.id, run_id, spawned.child, event_rx);
    ServerResponse::AgentStarted(run)
}

struct RemoteLaunchReservation {
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
}
impl Drop for RemoteLaunchReservation {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.remote_launching.remove(&self.agent_id);
        }
    }
}

fn prompt_app_server_agent(
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    prompt: String,
    execution_profile: AgentExecutionProfile,
) -> ServerResponse {
    prompt_app_server_agent_with_options(state, agent_id, prompt, execution_profile, Default::default())
}

fn prompt_app_server_agent_with_options(
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    input: impl Into<TurnInput>,
    execution_profile: AgentExecutionProfile,
    turn_options: ditch_core::tool_integrations::TurnOptions,
) -> ServerResponse {
    let TurnInput { prompt, supplied_context } = input.into();
    let mut execution_profile = execution_profile;
    {
        let guard = state.lock().unwrap();
        if guard.acceptance_owners.contains(&agent_id) {
            return protocol_error("attempt_active", "Use Cancel loop before changing its worker prompt.");
        }
        if let Some(record) = guard.agents.get(&agent_id) {
            execution_profile.skills = record.run.execution_profile.skills.clone();
        }
    }
    // turn/completed can reach the UI before the app-server process has closed
    // its thread writer. Let an immediate next prompt wait for that bounded
    // cleanup instead of failing with agent_busy or racing thread/resume.
    let finalizing = {
        let guard = state.lock().unwrap();
        guard
            .children
            .get(&agent_id)
            .filter(|child| child.app_server)
            .filter(|_| {
                guard.agents.get(&agent_id).is_some_and(|record| {
                    matches!(
                        record.run.state,
                        AgentState::Completed | AgentState::Failed | AgentState::Interrupted
                    )
                })
            })
            .map(|child| child.run_id)
    };
    if let Some(run_id) = finalizing
        && !wait_for_run_finalization(&state, agent_id, run_id, Duration::from_secs(3))
    {
        return protocol_error(
            "agent_finalizing",
            "The previous turn is still closing; try again shortly",
        );
    }
    let (project_id, project_root, thread_id) = {
        let mut state = state
            .lock()
            .expect("runtime state lock should not be poisoned");

        let Some(record) = state.agents.get(&agent_id) else {
            return protocol_error("agent_not_found", "agent session was not found");
        };
        if let Err(message) = validate_inference_binding(
            record.run.execution_profile.inference_endpoint_id,
            execution_profile.inference_endpoint_id,
        ) {
            return protocol_error("inference_endpoint_mismatch", message);
        }
        if state.children.contains_key(&agent_id) || state.remote_launching.contains(&agent_id) {
            return protocol_error("agent_busy", "agent session is already working");
        }
        let Some(thread_id) = record.run.native_session_id.clone() else {
            return protocol_error(
                "agent_not_resumable",
                "This session has no saved Codex thread. Start a new agent instead.",
            );
        };
        if record.run.origin_codex_home
            != state
                .codex_home
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
        {
            return protocol_error(
                "codex_home_mismatch",
                "Resume this session with its original Codex home",
            );
        }
        let target = (
            record.run.project_id,
            record.project_root.clone(),
            thread_id,
        );
        state.remote_launching.insert(agent_id);
        target
    };
    let _reservation = RemoteLaunchReservation {
        state: state.clone(),
        agent_id,
    };
    let prompt_started = PromptClock::now();
    let inference_provider = match resolve_ollama_profile(&state, &execution_profile) {
        Ok(p) => p,
        Err(message) => return protocol_error("inference_endpoint_unavailable", message),
    };
    let remote = state.lock().unwrap().remote_runtime;
    execution_profile.transport = ditch_core::AgentTransport::AppServer;
    let Some(project) = project_by_id(&state, project_id) else {
        return protocol_error("project_not_found", "Project not registered");
    };
    let task_id = state.lock().unwrap().agents.get(&agent_id).and_then(|a| a.run.task_id);
    let registered_root = project.root.clone();
    let project = match task_id {
        Some(id) => match edition::resolve_task(&state.lock().unwrap(), id, &project) {
            Ok(p) => p,
            Err(e) => return protocol_error("task_workspace", e),
        },
        None => project,
    };
    let separate = registered_root != project.root;
    if separate && (remote || !execution_profile.skills.is_empty()
        || execution_profile.approval == ditch_core::AgentApprovalPreset::FullAccess) {
        return protocol_error("task_workspace", "This task requires a local, restricted session without extra roots.");
    }
    if project_root != project.root {
        return protocol_error("task_workspace", "Session workspace changed. Review the assignment.");
    }
    let writer = match WriterGuard::acquire_direct_prompt(&state, agent_id, &project, &execution_profile) {
        Ok(w) => w,
        Err(e) => return protocol_error("workspace_busy", e),
    };
    let Some(binary) = active_codex_binary(&state) else {
        return protocol_error(
            "codex_not_found",
            "No working Codex CLI installation was found for this project",
        );
    };
    execution_profile.skills = state.lock().unwrap().agents[&agent_id]
        .run
        .execution_profile
        .skills
        .clone();
    if let Err(error) = validate_selected_skills(&state, &project, &execution_profile.skills) {
        return protocol_error("skill_unavailable", error);
    }
    let extra_roots = selected_skill_roots(&execution_profile.skills);
    let codex_home = state
        .lock()
        .unwrap()
        .codex_home
        .as_ref()
        .map(|p| p.as_os_str().to_owned());
    let (event_tx, event_rx) = mpsc::channel();
    let restricted = registered_root != project_root || edition::restricted_agent(&state.lock().unwrap(), agent_id);
    let protected_roots = {
        let s = state.lock().unwrap();
        let mut roots = vec![s.paths.data_dir.clone()];
        if let Some(home) = s.codex_home.clone().or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex"))) {
            roots.push(home);
        }
        if separate { roots.push(registered_root.clone()); }
        roots
    };
    let run_id = uuid::Uuid::new_v4();
    let before_turn = match task_id {
        Some(id) => match edition::board_launch(&state, id) {
            Ok(check) => check,
            Err(reason) => return protocol_error("task_precondition", reason),
        },
        None => None,
    };
    let is_worker = task_id.is_some();
    let desktop_setup = match tool_integrations::prepare(&state, agent_id, run_id, &execution_profile, turn_options,
        if is_worker || restricted { ditch_core::tool_integrations::InvocationPurpose::Worker } else { ditch_core::tool_integrations::InvocationPurpose::User }) {
        Ok(setup) => setup,
        Err(reason) => {
            let message = format!("Ditch desktop setup failed: {reason}. No model turn was started.");
            record_terminal_failure(&state, agent_id, message.clone(), None);
            return protocol_error("desktop_setup_failed", message);
        }
    };
    let desktop = desktop_setup.lease();
    let turn_tool = if supplied_context.is_some() || remote || restricted || is_worker || !edition::context_destination(&state.lock().unwrap(), project_id, inference_provider.as_ref()) {
        None
    } else {
        edition::turn_tool(&state, project_id, &project_root, agent_id, run_id)
    };
    let spawned = match codex_app_server::spawn_turn_with_tool(
        turn_tool,
        before_turn,
        codex_app_server::Launch {
            desktop_setup: Some(&desktop_setup),
            inference_provider: inference_provider.as_ref(),
            restricted,
            protected_roots,
            remote,
            extra_roots: &extra_roots,
            on_spawn: Some(&|pid| writer.started(pid)),
            binary: &binary,
            cwd: &project_root,
            project_id,
            agent_id,
            prompt: supplied_context.map(|data| format!("{prompt}\n{data}"))
                .or_else(|| edition::turn_context(&state, project_id, &project_root, &prompt))
                .as_deref().unwrap_or(&prompt),
            resume_thread: Some(&thread_id),
            execution_profile: &execution_profile,
            codex_home,
        },
        event_tx,
    ) {
        Ok(spawned) => spawned,
        Err(error) => {
            if let Some(desktop) = &desktop { desktop.drain(); }
            let message = format!("Failed to start Codex App Server: {error}");
            record_terminal_failure(&state, agent_id, message.clone(), None);
            return protocol_error("codex_start_failed", message);
        }
    };
    let user_message = AgentChatMessage {
        agent_id,
        id: Some(run_id),
        turn_id: Some(run_id),
        role: AgentChatRole::User,
        text: prompt.clone(),
        created_at: prompt_started.utc,
    };
    let process_group_id = spawned
        .child
        .lock()
        .expect("child lock should not be poisoned")
        .id() as i32;
    {
        let mut state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        let Some(record) = state.agents.get_mut(&agent_id) else {
            let _ = spawned.child.lock().map(|mut child| child.kill());
            return protocol_error("agent_not_found", "agent session was not found");
        };
        record.run.state = AgentState::Working;
        record.run.can_stop = true;
        record.run.execution_profile = execution_profile;
        record.run.current_prompt = Some(prompt);
        record.run.last_visible_action = Some("Prompt sent to Codex App Server".to_owned());
        record.run.updated_at = Utc::now();
        record.run.finished_at = None;
        record.run.exit_code = None;
        record.run.resume_block_reason = None;
        record.terminal_failure = None;
        record.messages.push(user_message.clone());
        let run = record.run.clone();
        state.persist_message(&user_message);
        state.persist_agent(agent_id);
        state.children.insert(
            agent_id,
            ActiveAgentChild {
                run_id,
                process_group_id,
                child: Arc::clone(&spawned.child),
                app_server: true,
                prompt_started: Some(prompt_started),
            },
        );
        state.app_server_turns.insert(agent_id, spawned.control);
        state.broadcast(ServerEvent::AgentChanged(run));
        state.broadcast(ServerEvent::AgentMessageAppended(user_message));
    }
    writer.retain();
    attach_remote_app_server_turn(state, agent_id, run_id, spawned.child, event_rx);
    ServerResponse::Accepted
}

fn attach_remote_app_server_turn(
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    run_id: uuid::Uuid,
    child: Arc<Mutex<Child>>,
    events: mpsc::Receiver<codex_app_server::Event>,
) {
    thread::spawn(move || {
        let mut terminal = false;
        let mut cleanup_started = None;
        let mut output_closed = false;
        loop {
            match events.recv_timeout(Duration::from_millis(25)) {
                Ok(codex_app_server::Event::OutputClosed) => output_closed = true,
                Ok(event) => {
                    if !terminal {
                        terminal = handle_remote_app_server_event(&state, agent_id, run_id, event);
                        if terminal {
                            cleanup_started = Some(Instant::now());
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => output_closed = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            let exited = child.lock().unwrap().try_wait();
            if let Ok(Some(status)) = exited {
                if output_closed {
                    if !terminal {
                        record_terminal_failure(
                            &state,
                            agent_id,
                            "Codex App Server exited before completing its turn".to_owned(),
                            Some(run_id),
                        );
                    }
                    finish_agent(&state, agent_id, Some(run_id), status.code());
                    break;
                }
                cleanup_started.get_or_insert_with(Instant::now);
            }
            if output_closed && !terminal {
                record_terminal_failure(
                    &state,
                    agent_id,
                    "Codex App Server output disconnected before turn completion".to_owned(),
                    Some(run_id),
                );
                let mut guard = state.lock().unwrap();
                if is_current_run(&guard, agent_id, run_id) {
                    guard.app_server_turns.remove(&agent_id);
                }
                terminal = true;
                cleanup_started = Some(Instant::now());
            }
            if cleanup_started.is_some_and(|at| at.elapsed() > Duration::from_secs(2)) {
                // This is our own process group, retained until output was drained.
                let mut process = child.lock().unwrap();
                if matches!(process.try_wait(), Ok(None)) {
                    unsafe {
                        libc::kill(-(process.id() as i32), libc::SIGKILL);
                    }
                }
                drop(process);
                let code = child
                    .lock()
                    .unwrap()
                    .wait()
                    .ok()
                    .and_then(|status| status.code());
                finish_agent(&state, agent_id, Some(run_id), code);
                break;
            }
        }
        tool_integrations::revoke_run(agent_id, run_id);
    });
}

fn clear_app_server_stream(state: &mut RuntimeState, agent_id: AgentId) -> Option<DateTime<Utc>> {
    let (_, created_at) = state.app_server_streams.remove(&agent_id)?;
    state.broadcast(ServerEvent::AgentStreamingText {
        agent_id,
        text: String::new(),
        created_at: None,
    });
    Some(created_at)
}

fn handle_remote_app_server_event(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    run_id: uuid::Uuid,
    event: codex_app_server::Event,
) -> bool {
    let cleanup_state = Arc::clone(state);
    match event {
        codex_app_server::Event::OutputClosed => return true,
        codex_app_server::Event::PermissionResolved(id) => {
            let mut state = state.lock().unwrap();
            if !is_current_run(&state, agent_id, run_id) {
                return true;
            }
            state.app_server_permission_agents.remove(&id);
            state.pending_permissions.remove(&id);
            resolve_permission_attention(&mut state, id);
            let waiting = state
                .pending_permissions
                .values()
                .any(|request| request.agent_id == Some(agent_id));
            if !waiting
                && let Some(record) = state.agents.get_mut(&agent_id)
                && record.run.state == AgentState::AwaitingApproval
            {
                record.run.state = AgentState::Working;
                record.run.updated_at = Utc::now();
                record.run.last_visible_action = Some("Agent request resolved".into());
                let run = record.run.clone();
                state.persist_agent(agent_id);
                state.broadcast(ServerEvent::AgentChanged(run));
            }
        }
        codex_app_server::Event::EffectiveModel(model) => {
            let mut guard = state.lock().unwrap();
            if !is_current_run(&guard, agent_id, run_id) {
                return true;
            }
            if let Some(record) = guard.agents.get_mut(&agent_id) {
                record.run.execution_profile.model = Some(model);
                let run = record.run.clone();
                guard.persist_agent(agent_id);
                guard.broadcast(ServerEvent::AgentChanged(run));
            }
        }
        codex_app_server::Event::SkillsChanged => {
            let mut locked = state.lock().unwrap();
            if !is_current_run(&locked, agent_id, run_id) {
                return true;
            }
            let project_id = locked.agents.get(&agent_id).map(|r| r.run.project_id);
            locked.broadcast(ServerEvent::SkillsChanged { project_id });
        }
        codex_app_server::Event::ProviderUsage(usage) => {
            let mut locked = state.lock().unwrap();
            if !is_current_run(&locked, agent_id, run_id) {
                return false;
            }
            if let Some(id) = locked.agents.get(&agent_id).and_then(|r| r.run.task_id)
                && let Some(mut task) = locked.tasks.get(&id).cloned()
                && let Some(attempt) = task
                    .acceptance
                    .attempts
                    .last_mut()
                    .filter(|a| a.result.active())
            {
                attempt.provider_usage = Some(usage);
                let _ = acceptance_save(&mut locked, task, "provider_usage");
            }
        }
        codex_app_server::Event::Title(title) => {
            let Some(title) = ditch_core::normalize_session_title(&title) else {
                return false;
            };
            let mut locked = state.lock().unwrap();
            if !is_current_run(&locked, agent_id, run_id) {
                return false;
            }
            if let Some(record) = locked.agents.get_mut(&agent_id) {
                if record.run.codex_title.as_deref() == Some(&title) {
                    return false;
                }
                record.run.codex_title = Some(title);
                record.run.naming_failed = false;
                let run = record.run.clone();
                locked.persist_agent(agent_id);
                locked.broadcast(ServerEvent::AgentChanged(run));
            }
        }
        codex_app_server::Event::AssistantDelta(text) => {
            if text.is_empty() {
                return false;
            }
            let mut locked = state.lock().unwrap();
            if !is_current_run(&locked, agent_id, run_id) {
                return true;
            }
            let (stream, created_at) = locked.app_server_streams.entry(agent_id)
                .or_insert_with(|| (String::new(), Utc::now()));
            if stream.len() < 65536 {
                stream.extend(text.chars().take(65536 - stream.len()));
            }
            let text = stream.clone();
            let created_at = Some(*created_at);
            locked.broadcast(ServerEvent::AgentStreamingText { agent_id, text, created_at });
        }
        codex_app_server::Event::ThreadReady(thread_id) => {
            let mut state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            if !is_current_run(&state, agent_id, run_id) {
                return true;
            }
            let Some(record) = state.agents.get_mut(&agent_id) else {
                return true;
            };
            if let Some(title) = codex_title_from_state_at(&thread_id, record.run.origin_codex_home.as_deref()) {
                record.run.codex_title = Some(title);
            }
            record.run.native_session_id = Some(thread_id);
            record.run.resume_block_reason = None;
            record.run.updated_at = Utc::now();
            let run = record.run.clone();
            state.persist_agent(agent_id);
            state.broadcast(ServerEvent::AgentChanged(run));
        }
        codex_app_server::Event::TurnStarted => start_agent_turn(state, agent_id, Some(run_id)),
        codex_app_server::Event::Action(action) => {
            update_agent_action(state, agent_id, &action, Some(run_id));
        }
        codex_app_server::Event::AssistantMessage(text) => {
            let created_at = {
                let mut locked = state.lock().unwrap();
                if !is_current_run(&locked, agent_id, run_id) {
                    return true;
                }
                clear_app_server_stream(&mut locked, agent_id).unwrap_or_else(Utc::now)
            };
            append_message_at(
                state,
                agent_id,
                AgentChatRole::Assistant,
                text,
                Some(run_id),
                created_at,
            );
        }
        codex_app_server::Event::ToolMessage(text) => {
            append_message(state, agent_id, AgentChatRole::Tool, text, Some(run_id))
        }
        codex_app_server::Event::ApprovalRequested(request) => {
            let mut state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            if !is_current_run(&state, agent_id, run_id) {
                return true;
            }
            state
                .app_server_permission_agents
                .insert(request.id, agent_id);
            state
                .pending_permissions
                .insert(request.id, request.clone());
            let Some(record) = state.agents.get_mut(&agent_id) else {
                return true;
            };
            record.run.state = AgentState::AwaitingApproval;
            record.run.last_visible_action = Some(request.summary.clone());
            record.run.updated_at = Utc::now();
            let run = record.run.clone();
            state.persist_agent(agent_id);
            state.broadcast(ServerEvent::AgentChanged(run));
            let attention = RuntimeAttention {
                id: request.id,
                kind: AttentionKind::ApprovalRequired,
                agent_id: Some(agent_id),
                project_id: Some(request.project_id),
                project_name: None,
                agent_name: None,
                title: if request.action == ditch_core::PermissionActionKind::AnswerQuestion {
                    "Agent needs your answer"
                } else { "Agent needs permission" }.into(),
                body: "Review the pending request to continue this turn.".into(),
                created_at: request.created_at,
                read_at: None,
            };
            if state.store.upsert_attention(&attention).is_ok() {
                state.attention.push(attention.clone());
                state.broadcast(ServerEvent::AttentionRaised(attention));
            }
            state.broadcast(ServerEvent::PermissionRequested(request));
        }
        codex_app_server::Event::TurnCompleted { status, error } => {
            let finished = PromptClock::now();
            tool_integrations::revoke_run(agent_id, run_id);
            if let Some(error) = error {
                record_terminal_failure(state, agent_id, error, Some(run_id));
            }
            let mut state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            if !is_current_run(&state, agent_id, run_id) {
                return true;
            }
            if let Some(active) = state.children.get(&agent_id) {
                let group = active.process_group_id;
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(500));
                    let locked = cleanup_state.lock().unwrap();
                    if is_current_run(&locked, agent_id, run_id) && process_group_exists(group) {
                        signal_process_group(group, libc::SIGKILL);
                    }
                });
            }
            clear_app_server_stream(&mut state, agent_id);
            state.app_server_turns.remove(&agent_id);
            clear_agent_permissions(&mut state, agent_id);
            let Some(record) = state.agents.get_mut(&agent_id) else {
                return true;
            };
            if let Some(title) = record
                .run
                .native_session_id
                .as_deref()
                .and_then(|id| codex_title_from_state_at(id, record.run.origin_codex_home.as_deref()))
            {
                record.run.codex_title = Some(title);
            }
            record.run.can_stop = false;
            record.run.updated_at = Utc::now();
            record.run.finished_at = Some(record.run.updated_at);
            record.run.state = match status.as_str() {
                "completed" => AgentState::Completed,
                "interrupted" => AgentState::Interrupted,
                _ => AgentState::Failed,
            };
            record.run.exit_code = Some(if record.run.state == AgentState::Completed {
                0
            } else {
                1
            });
            record.run.last_visible_action = Some(
                match record.run.state {
                    AgentState::Completed => "Turn completed",
                    AgentState::Interrupted => "Turn interrupted",
                    _ => "Turn failed",
                }
                .to_owned(),
            );
            let started = state.children.get_mut(&agent_id)
                .and_then(|child| child.prompt_started.take());
            persist_prompt_completion(&mut state, agent_id, Some(run_id), started, finished);
            let run = state.agents[&agent_id].run.clone();
            state.broadcast(ServerEvent::AgentChanged(run));
            return true;
        }
        codex_app_server::Event::Diagnostic(message) => {
            log_codex_diagnostic(state, agent_id, "app-server", &message);
        }
        codex_app_server::Event::Failed(message) => {
            let finished = PromptClock::now();
            record_terminal_failure(state, agent_id, message, Some(run_id));
            let mut state = state
                .lock()
                .expect("runtime state lock should not be poisoned");
            if !is_current_run(&state, agent_id, run_id) {
                return true;
            }
            clear_app_server_stream(&mut state, agent_id);
            state.app_server_turns.remove(&agent_id);
            clear_agent_permissions(&mut state, agent_id);
            if state.agents.get(&agent_id).is_some_and(|record| record.run.state == AgentState::Failed) {
                let started = state.children.get_mut(&agent_id)
                    .and_then(|child| child.prompt_started.take());
                persist_prompt_completion(&mut state, agent_id, Some(run_id), started, finished);
                let run = state.agents[&agent_id].run.clone();
                state.broadcast(ServerEvent::AgentChanged(run));
            }
            return true;
        }
    }
    false
}

include!("agent_interaction_runtime.rs");

fn start_remote_app_server_session(
    state: Arc<Mutex<RuntimeState>>,
    project_id: ProjectId,
    project_name: String,
    project_root: String,
    thread: Option<String>,
    prompt: String,
    profile: AgentExecutionProfile,
) -> ServerResponse {
    if !state.lock().unwrap().remote_runtime {
        return protocol_error(
            "ssh_app_server_only",
            "Internal SSH launches require a remote runtime",
        );
    }
    start_app_server_session(
        state,
        project_id,
        project_name,
        project_root,
        thread,
        prompt,
        profile,
    )
}
fn prompt_remote_app_server_agent(
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    prompt: String,
    profile: AgentExecutionProfile,
) -> ServerResponse {
    if !state.lock().unwrap().remote_runtime {
        return protocol_error(
            "ssh_app_server_only",
            "Internal SSH prompts require a remote runtime",
        );
    }
    prompt_app_server_agent(state, agent_id, prompt, profile)
}
