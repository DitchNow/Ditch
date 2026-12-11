// Included in the shared runtime tests: these run in both editions.
#[test]
fn session_title_live_updates_preserve_manual_rename_and_ignore_stale_or_duplicate_events() {
    let mut runtime = test_runtime();
    let id = recovery_agent(&mut runtime);
    runtime.agents.get_mut(&id).unwrap().run.user_title = Some("My name".into());
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    child.wait().unwrap();
    let run_id = Uuid::new_v4();
    runtime.children.insert(
        id,
        ActiveAgentChild {
            run_id,
            process_group_id: child.id() as i32,
            child: Arc::new(Mutex::new(child)),
            app_server: true,
            prompt_started: None,
        },
    );
    let (tx, rx) = mpsc::sync_channel(2048);
    runtime.subscribers.push(tx);
    let state = Arc::new(Mutex::new(runtime));
    assert!(!handle_remote_app_server_event(
        &state,
        id,
        Uuid::new_v4(),
        codex_app_server::Event::Title("Stale name".into()),
    ));
    assert!(state.lock().unwrap().agents[&id].run.codex_title.is_none());
    assert!(!handle_remote_app_server_event(
        &state,
        id,
        run_id,
        codex_app_server::Event::Title(" Fix\n login ".into()),
    ));
    {
        let locked = state.lock().unwrap();
        assert_eq!(
            locked.agents[&id].run.codex_title.as_deref(),
            Some("Fix login")
        );
        assert_eq!(agent_display_name(&locked.agents[&id].run), "My name");
    }
    assert!(rx.try_recv().is_ok());
    assert!(!handle_remote_app_server_event(
        &state,
        id,
        run_id,
        codex_app_server::Event::Title("Fix login".into()),
    ));
    assert!(!handle_remote_app_server_event(&state, id, run_id, codex_app_server::Event::Title("  ".into())));
    assert!(rx.try_recv().is_err());
}

#[test]
fn session_title_restart_replaces_legacy_prompt_and_preserves_manual_title() {
    let mut runtime = test_runtime();
    let id = recovery_agent(&mut runtime);
    let home = runtime.paths.data_dir.join("codex-name-fixture");
    fs::create_dir_all(&home).unwrap();
    let db = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE threads (id TEXT PRIMARY KEY, name TEXT, title TEXT);
        INSERT INTO threads VALUES ('saved-thread', NULL, 'The full initial prompt');",
    )
    .unwrap();
    let record = runtime.agents.get_mut(&id).unwrap();
    record.run.origin_codex_home = Some(home.to_string_lossy().into_owned());
    record.run.codex_title = Some("The full initial prompt".into());
    record.run.user_title = Some("My title".into());
    // Persist with the fixture home, as the production runtime does.
    runtime.codex_home = Some(home.clone());
    runtime.persist_agent(id);
    let paths = runtime.paths.clone();
    drop(runtime);
    let runtime = RuntimeState::new(paths.clone(), false).unwrap();
    assert!(runtime.agents[&id].run.codex_title.is_none());
    assert_eq!(agent_display_name(&runtime.agents[&id].run), "My title");
    drop(runtime);
    db.execute("UPDATE threads SET name = 'Fix login'", [])
        .unwrap();
    let runtime = RuntimeState::new(paths, false).unwrap();
    assert_eq!(
        runtime.agents[&id].run.codex_title.as_deref(),
        Some("Fix login")
    );
}

#[test]
fn session_title_arrives_after_turn_without_rewriting_manual_name_or_rebroadcasting() {
    let mut runtime = test_runtime();
    let id = recovery_agent(&mut runtime);
    let home = runtime.paths.data_dir.join("codex-name-fixture");
    fs::create_dir_all(&home).unwrap();
    let db = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE threads (id TEXT PRIMARY KEY, name TEXT, title TEXT);
        INSERT INTO threads VALUES ('saved-thread', NULL, 'The full initial prompt');",
    )
    .unwrap();
    let record = runtime.agents.get_mut(&id).unwrap();
    record.run.origin_codex_home = Some(home.to_string_lossy().into_owned());
    record.run.user_title = Some("My own name".into());
    record.run.state = AgentState::Completed;
    record.run.can_stop = false;
    let (tx, rx) = mpsc::sync_channel(2048);
    runtime.subscribers.push(tx);
    let state = Arc::new(Mutex::new(runtime));
    refresh_session_names(&state);
    assert!(state.lock().unwrap().agents[&id].run.codex_title.is_none());
    assert!(rx.try_recv().is_err());
    db.execute("UPDATE threads SET name = ?1", ["🙂".repeat(200)])
        .unwrap();
    refresh_session_names(&state);
    {
        let locked = state.lock().unwrap();
        let run = &locked.agents[&id].run;
        assert_eq!(
            run.codex_title.as_ref().unwrap().encode_utf16().count(),
            240
        );
        assert_eq!(agent_display_name(run), "My own name");
        let saved = locked.store.load().unwrap();
        assert_eq!(
            saved
                .agents
                .iter()
                .find(|a| a.run.id == id)
                .unwrap()
                .run
                .codex_title,
            Some("🙂".repeat(120))
        );
    }
    let envelope: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
    assert_eq!(
        envelope.pointer("/body/event/AgentChanged/id"),
        Some(&serde_json::json!(id))
    );
    refresh_session_names(&state);
    assert!(rx.try_recv().is_err());
}

pub(super) fn recovery_agent(runtime: &mut RuntimeState) -> AgentId {
    let project = Project::new("Recovery fixture", runtime.paths.data_dir.join("project"));
    runtime.store.upsert_project(&project).unwrap();
    runtime.projects.insert(project.root_key(), project.clone());
    let now = Utc::now();
    let run = AgentRun {
        coordinator_group: None,
        id: AgentId::new(),
        provider: AgentProvider::Codex,
        state: AgentState::Working,
        can_stop: true,
        launch_mode: CodexLaunchMode::Exec,
        execution_profile: AgentExecutionProfile::default(),
        project_id: project.id,
        task_id: None,
        pane_id: None,
        native_session_id: Some("saved-thread".into()),
        codex_title: None,
        provisional_title: None,
        naming_failed: false,
        user_title: None,
        origin_codex_home: None,
        current_prompt: Some("original prompt".into()),
        last_visible_action: None,
        state_confidence: 1.0,
        state_evidence: "fixture".into(),
        started_at: now,
        updated_at: now,
        finished_at: None,
        last_turn_timing: None,
        exit_code: None,
        resume_block_reason: None,
    };
    let message = AgentChatMessage {
        agent_id: run.id,
        id: None,
        turn_id: None,
        role: AgentChatRole::User,
        text: "original prompt".into(),
        created_at: now,
    };
    runtime
        .store
        .persist_new_agent(&run, &message, None)
        .unwrap();
    let id = run.id;
    runtime.agents.insert(
        id,
        AgentRecord {
            run,
            project_root: project.root,
            messages: vec![message],
            terminal_failure: None,
        },
    );
    id
}

#[test]
fn rejoin_backfills_all_pages_without_launching_or_reprompting() {
    let mut runtime = test_runtime();
    let id = recovery_agent(&mut runtime);
    for index in 0..405 {
        runtime.persist_message(&AgentChatMessage {
            agent_id: id,
            id: None,
            turn_id: None,
            role: AgentChatRole::Assistant,
            text: format!("message {index}"),
            created_at: Utc::now(),
        });
    }
    let state = Arc::new(Mutex::new(runtime));
    let mut cursor = 0;
    let mut collected = Vec::new();
    loop {
        let ServerResponse::AgentRejoined {
            messages,
            next_sequence,
            has_more,
            agent,
            ..
        } = handle_request(
            ClientRequest::RejoinAgent {
                agent_id: id,
                after_sequence: cursor,
                pending_turn_ids: vec![],
            },
            state.clone(),
        )
        else {
            panic!("rejoin failed")
        };
        assert_eq!(agent.native_session_id.as_deref(), Some("saved-thread"));
        assert!(messages.len() <= 200);
        assert!(next_sequence > cursor);
        collected.extend(messages.into_iter().map(|message| message.sequence));
        cursor = next_sequence;
        if !has_more {
            break;
        }
    }
    assert_eq!(collected.len(), 406);
    assert!(collected.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(state.lock().unwrap().children.is_empty());
    assert_eq!(
        state.lock().unwrap().agents[&id]
            .run
            .current_prompt
            .as_deref(),
        Some("original prompt")
    );
}

#[test]
fn operation_receipt_survives_restart_and_rejects_changed_payload() {
    let runtime = test_runtime();
    let paths = runtime.paths.clone();
    let state = Arc::new(Mutex::new(runtime));
    let id = Uuid::new_v4();
    let target = AgentId::new();
    let first = handle_operation(
        id,
        ClientRequest::StopAgent { agent_id: target },
        state.clone(),
    );
    assert_eq!(
        handle_operation(
            id,
            ClientRequest::StopAgent { agent_id: target },
            state.clone()
        ),
        first
    );
    drop(state);
    let state = Arc::new(Mutex::new(RuntimeState::new(paths, false).unwrap()));
    assert_eq!(
        handle_operation(
            id,
            ClientRequest::StopAgent { agent_id: target },
            state.clone()
        ),
        first
    );
    assert!(
        matches!(handle_operation(id, ClientRequest::ForceKillAgent { agent_id: target }, state.clone()), ServerResponse::Error(error) if error.code == "operation_conflict")
    );
    let uncertain = Uuid::new_v4();
    state
        .lock()
        .unwrap()
        .store
        .reserve_operation(uncertain, "hash")
        .unwrap();
    assert!(
        matches!(handle_request(ClientRequest::GetOperationOutcome { request_id: uncertain }, state), ServerResponse::OperationOutcome { state, response: None, .. } if state == "unknown")
    );
}

#[test]
fn event_replay_is_bounded_and_slow_subscribers_are_disconnected() {
    let mut runtime = test_runtime();
    let (tx, _rx) = mpsc::sync_channel(1);
    runtime.subscribers.push(tx);
    for _ in 0..2100 {
        runtime.broadcast(ServerEvent::RuntimeStatusChanged(runtime.runtime_status()));
    }
    assert!(runtime.subscribers.is_empty());
    assert!(runtime.event_replay.len() <= 2048);
    assert!(runtime.event_replay_bytes <= 8 * 1024 * 1024);
    assert_eq!(
        runtime.event_replay.back().unwrap().0,
        runtime.next_sequence - 1
    );
}

#[test]
fn terminal_snapshot_poll_does_not_consume_streamed_output() {
    let mut runtime = test_runtime();
    let epoch = Uuid::new_v4();
    runtime.remote_event_cursors.insert("fixture".into(), (epoch, 2));
    let mut snapshot = runtime.snapshot();
    snapshot.event_epoch = epoch;
    snapshot.event_sequence = 10;
    reconcile_remote_snapshot_locked(&mut runtime, "fixture", &[], epoch, snapshot, 0);
    assert_eq!(runtime.remote_event_cursors["fixture"], (epoch, 2));
    assert_eq!(runtime.remote_snapshot_cursors["fixture"], (epoch, 10));
    let id = Uuid::new_v4();
    runtime.remote_terminal_hosts.insert(id, "fixture".into());
    let before = runtime.next_sequence;
    forward_remote_event_locked(&mut runtime, "fixture", ServerEvent::ProjectTerminalOutput { terminal_id: id, data: vec![65] });
    assert_eq!(runtime.next_sequence, before + 1);
}

#[test]
fn terminal_remote_snapshots_only_report_loss_for_an_explicit_failed_replay() {
    let mut runtime = test_runtime();
    let first = Uuid::new_v4();
    let other = Uuid::new_v4();
    let epoch = Uuid::new_v4();
    runtime.remote_terminal_hosts.insert(first, "first".into());
    runtime.remote_terminal_hosts.insert(other, "other".into());
    let state = Arc::new(Mutex::new(runtime));
    for sequence in 1..=100 {
        let snapshot = state.lock().unwrap().snapshot();
        apply_remote_stream_event(&state, "first", epoch, sequence,
            ServerEvent::SnapshotReplaced(snapshot), false);
    }
    {
        let locked = state.lock().unwrap();
        assert!(!locked.event_replay.iter().any(|(_, frame)| frame.contains("ProjectTerminalOutputGap")));
        assert!(locked.event_replay.iter().all(|(_, frame)| {
            let frame: Value = serde_json::from_str(frame).unwrap();
            frame["body"]["subscription_reset"] == false
        }));
    }
    let snapshot = state.lock().unwrap().snapshot();
    apply_remote_stream_event(&state, "first", epoch, 200,
        ServerEvent::SnapshotReplaced(snapshot), true);
    let locked = state.lock().unwrap();
    let gaps = locked.event_replay.iter().filter_map(|(_, frame)| {
        let frame: Value = serde_json::from_str(frame).unwrap();
        frame["body"]["event"]["ProjectTerminalOutputGap"]["terminal_id"].as_str().map(str::to_owned)
    }).collect::<Vec<_>>();
    assert_eq!(gaps, vec![first.to_string()]);
    assert_eq!(locked.remote_terminal_hosts[&other], "other");
}

#[test]
fn terminal_replay_snapshot_is_not_a_subscription_reset() {
    let mut runtime = test_runtime();
    let epoch = runtime.instance_id;
    runtime.broadcast(ServerEvent::RuntimeStatusChanged(runtime.runtime_status()));
    runtime.broadcast(ServerEvent::SnapshotReplaced(runtime.snapshot()));
    let state = Arc::new(Mutex::new(runtime));
    let (writer, reader) = UnixStream::pair().unwrap();
    reader.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let cloned = state.clone();
    let task = thread::spawn(move || subscribe_since(writer, cloned, Some((epoch, 1))));
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let frame: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(frame["body"]["subscription_reset"], false);
    assert!(frame["body"]["event"]["SnapshotReplaced"].is_object());
    state.lock().unwrap().subscribers.clear();
    assert!(task.join().unwrap().is_ok());
}

#[test]
fn terminal_attachment_retains_output_and_exit_until_ownership_is_known() {
    let mut runtime = test_runtime();
    let terminal = ProjectTerminal { id: Uuid::new_v4(), project_id: ProjectId::new(), shell: "sh".into() };
    runtime.begin_terminal_attachment("fixture");
    let before = runtime.next_sequence;
    forward_remote_event_locked(&mut runtime, "fixture", ServerEvent::ProjectTerminalOutput { terminal_id: terminal.id, data: vec![65, 66] });
    forward_remote_event_locked(&mut runtime, "fixture", ServerEvent::ProjectTerminalExited { terminal_id: terminal.id });
    assert_eq!(runtime.next_sequence, before);
    runtime.finish_terminal_attachment("fixture", Some(&terminal));
    assert_eq!(runtime.next_sequence, before + 2);
    assert!(!runtime.remote_terminal_hosts.contains_key(&terminal.id));
    assert!(runtime.remote_terminal_attachments.is_empty());
}

#[test]
fn terminal_attachment_flood_is_bounded_and_announces_a_gap() {
    let mut runtime = test_runtime();
    let terminal = ProjectTerminal { id: Uuid::new_v4(), project_id: ProjectId::new(), shell: "sh".into() };
    runtime.begin_terminal_attachment("fixture");
    for _ in 0..100 {
        forward_remote_event_locked(&mut runtime, "fixture", ServerEvent::ProjectTerminalOutput { terminal_id: terminal.id, data: vec![65; 8192] });
    }
    assert!(runtime.remote_terminal_attachments["fixture"].bytes <= 256 * 1024);
    forward_remote_event_locked(&mut runtime, "fixture", ServerEvent::ProjectTerminalExited { terminal_id: terminal.id });
    runtime.finish_terminal_attachment("fixture", Some(&terminal));
    assert!(runtime.event_replay.iter().any(|(_, frame)| frame.contains("ProjectTerminalOutputGap")));
    assert!(!runtime.remote_terminal_hosts.contains_key(&terminal.id));
    assert!(runtime.event_replay.back().unwrap().1.contains("ProjectTerminalExited"));
}

#[test]
fn terminal_status_lookup_never_spawns_a_shell() {
    let mut runtime = test_runtime();
    let project = Project::new("Status", &runtime.paths.data_dir);
    runtime.projects.insert(project.root_key(), project.clone());
    let state = Arc::new(Mutex::new(runtime));
    assert!(matches!(project_terminal_status_for_target(state.clone(), project.id),
        ServerResponse::ProjectTerminalStatus { terminal: None, input_suspended: false, .. }));
    assert!(state.lock().unwrap().terminals.is_empty());
}

#[test]
fn terminal_subscription_announces_readiness_even_with_an_empty_replay() {
    let runtime = test_runtime();
    let cursor = (runtime.instance_id, runtime.next_sequence - 1);
    let state = Arc::new(Mutex::new(runtime));
    let (writer, reader) = UnixStream::pair().unwrap();
    reader.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let cloned = state.clone();
    let task = thread::spawn(move || subscribe_since(writer, cloned, Some(cursor)));
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let envelope: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(envelope["body"]["event"], "Heartbeat");
    assert_eq!(envelope["body"]["sequence"], cursor.1);
    state.lock().unwrap().subscribers.clear();
    assert!(task.join().unwrap().is_ok());
}

#[test]
fn terminal_stalled_pty_does_not_block_health_or_close() {
    let mut runtime = test_runtime();
    let project = Project::new("Blocked PTY", &runtime.paths.data_dir);
    let pair = native_pty_system().openpty(terminal_size(80, 24)).unwrap();
    let fd = pair.master.as_raw_fd().unwrap();
    let mut termios = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::tcgetattr(fd, &mut termios) }, 0);
    unsafe { libc::cfmakeraw(&mut termios); }
    assert_eq!(unsafe { libc::tcsetattr(fd, libc::TCSANOW, &termios) }, 0);
    let mut command = CommandBuilder::new("/bin/sh");
    command.args(["-c", "exec sleep 30"]);
    let child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let writer = Arc::new(project_terminal_io::Writer::new(fd).unwrap());
    let id = Uuid::new_v4();
    runtime.terminal_by_project.insert(project.id, id);
    runtime.terminals.insert(id, ProjectTerminalRecord {
        descriptor: ProjectTerminal { id, project_id: project.id, shell: "sh".into() },
        master: Arc::new(Mutex::new(pair.master)), writer,
        output_done: Arc::new(AtomicBool::new(false)), child,
    });
    let (tx, rx) = mpsc::sync_channel(10);
    runtime.subscribers.push(tx);
    let state = Arc::new(Mutex::new(runtime));
    let cloned = state.clone();
    let write = thread::spawn(move || write_project_terminal(cloned, id, vec![65; 65536], None));
    thread::sleep(Duration::from_millis(30));
    let start = Instant::now();
    assert!(matches!(handle_request(ClientRequest::Health, state.clone()), ServerResponse::Health(_)));
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(matches!(close_project_terminal(state.clone(), id), ServerResponse::Accepted));
    assert!(matches!(write.join().unwrap(), ServerResponse::Error(_)));
    assert!(state.lock().unwrap().terminals.is_empty());
    assert!(state.lock().unwrap().terminal_closing.is_empty());
    assert_eq!(rx.try_iter().filter(|frame| frame.contains("ProjectTerminalExited")).count(), 1);
    assert!(matches!(close_project_terminal(state, id), ServerResponse::Accepted));
}

#[test]
fn event_subscription_replays_in_order_and_replaces_an_old_epoch() {
    for old_epoch in [false, true] {
        let mut runtime = test_runtime();
        let epoch = runtime.instance_id;
        runtime.broadcast(ServerEvent::RuntimeStatusChanged(runtime.runtime_status()));
        runtime.broadcast(ServerEvent::RuntimeStatusChanged(runtime.runtime_status()));
        let state = Arc::new(Mutex::new(runtime));
        let (writer, reader) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let cloned = state.clone();
        let task = thread::spawn(move || {
            subscribe_since(
                writer,
                cloned,
                Some((if old_epoch { Uuid::new_v4() } else { epoch }, 1)),
            )
        });
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let frame: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(frame["body"]["sequence"], 2);
        assert_eq!(frame["body"]["epoch"], epoch.to_string());
        assert_eq!(frame["body"]["subscription_reset"], old_epoch);
        assert_eq!(
            frame["body"]["event"].get("SnapshotReplaced").is_some(),
            old_epoch
        );
        state.lock().unwrap().subscribers.clear();
        assert!(task.join().unwrap().is_ok());
    }
}

#[test]
fn app_server_drains_final_output_before_processing_child_exit() {
    let mut runtime = test_runtime();
    let id = recovery_agent(&mut runtime);
    let child = Arc::new(Mutex::new(
        Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap(),
    ));
    // The process has already exited before the supervisor sees stdout events.
    child.lock().unwrap().wait().unwrap();
    let run_id = Uuid::new_v4();
    runtime.children.insert(
        id,
        ActiveAgentChild {
            run_id,
            process_group_id: child.lock().unwrap().id() as i32,
            child: child.clone(),
            app_server: true,
            prompt_started: None,
        },
    );
    let (events_tx, events_rx) = mpsc::sync_channel(32);
    runtime.subscribers.push(events_tx);
    let state = Arc::new(Mutex::new(runtime));
    let (tx, rx) = mpsc::channel();
    tx.send(codex_app_server::Event::AssistantDelta("final ".into())).unwrap();
    tx.send(codex_app_server::Event::AssistantDelta("answer".into())).unwrap();
    tx.send(codex_app_server::Event::AssistantMessage(
        "final answer".into(),
    ))
    .unwrap();
    tx.send(codex_app_server::Event::TurnCompleted {
        status: "completed".into(),
        error: None,
    })
    .unwrap();
    tx.send(codex_app_server::Event::OutputClosed).unwrap();
    drop(tx);
    attach_remote_app_server_turn(state.clone(), id, run_id, child, rx);
    let deadline = Instant::now() + Duration::from_secs(2);
    while state.lock().unwrap().children.contains_key(&id) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    let guard = state.lock().unwrap();
    assert!(!guard.children.contains_key(&id));
    assert_eq!(guard.agents[&id].run.state, AgentState::Completed);
    let answer = guard.agents[&id].messages.last().unwrap();
    assert_eq!(answer.text, "final answer");
    let streamed_at: Vec<Value> = events_rx.try_iter().filter_map(|line| {
        let frame: Value = serde_json::from_str(&line).unwrap();
        frame.pointer("/body/event/AgentStreamingText/created_at").cloned()
    }).collect();
    assert_eq!(streamed_at, vec![serde_json::json!(answer.created_at); 2]);
}

#[test]
fn remote_daemon_has_one_owner_and_reconnect_reuses_live_socket() {
    let mut runtime = test_runtime();
    runtime.paths.socket_path = std::env::temp_dir().join(format!("ds-{}.sock", &Uuid::new_v4().simple().to_string()[..8]));
    let owner = remote_daemon_lock(&runtime.paths).unwrap();
    assert_eq!(
        remote_daemon_lock(&runtime.paths).unwrap_err().kind(),
        io::ErrorKind::AddrInUse
    );
    let listener = UnixListener::bind(&runtime.paths.socket_path).unwrap();
    ensure_remote_daemon(&runtime.paths).unwrap();
    // Still the original listener; bootstrap did not remove or replace it.
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_ok());
    drop(owner);
    assert!(remote_daemon_lock(&runtime.paths).is_ok());
    drop(listener);
    fs::remove_file(&runtime.paths.socket_path).unwrap();
    fs::remove_file(runtime.paths.socket_path.with_extension("lock")).unwrap();
}

#[test]
fn removed_registered_project_cannot_fall_back_to_a_local_launch() {
    let runtime = Arc::new(Mutex::new(test_runtime()));
    let response = handle_request(
        ClientRequest::StartCodexSession {
            turn_options: Default::default(),
            project_id: Some(ProjectId::new()),
            project_name: "removed remote".into(),
            project_root: "/tmp".into(),
            prompt: "must not execute".into(),
            mode: CodexLaunchMode::Exec,
            execution_profile: AgentExecutionProfile::default(),
        },
        runtime.clone(),
    );
    assert!(matches!(response, ServerResponse::Error(e) if e.code == "project_not_found"));
    assert!(runtime.lock().unwrap().children.is_empty());
}

#[test]
fn another_ssh_host_cannot_replace_an_existing_agent_identity() {
    let mut runtime = test_runtime();
    let agent = recovery_agent(&mut runtime);
    let original = runtime.agents[&agent].run.clone();
    let project = ssh_remote::wrap_remote_project(
        Project::new("Other host", "/srv/other"),
        "other-host",
        Uuid::new_v4(),
    );
    runtime.projects.insert(project.root_key(), project.clone());
    let mut conflicting = original.clone();
    conflicting.project_id = project.id;
    forward_remote_event_locked(
        &mut runtime,
        "other-host",
        ServerEvent::AgentChanged(conflicting.clone()),
    );
    assert_eq!(runtime.agents[&agent].run.project_id, original.project_id);
    let state = Arc::new(Mutex::new(runtime));
    assert!(!cache_remote_agent(
        &state,
        "other-host",
        &project,
        &conflicting
    ));
    assert!(
        !state
            .lock()
            .unwrap()
            .remote_agent_hosts
            .contains_key(&agent)
    );
}

fn wait_for_session(state: &Arc<Mutex<RuntimeState>>, check: impl Fn(&RuntimeState) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if check(&state.lock().unwrap()) {
            return;
        }
        assert!(Instant::now() < deadline, "session transition timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn local_and_remote_app_server_approval_rejoin_model_and_stop_lifecycle() {
    for remote in [false, true] {
        let mut runtime = test_runtime();
        runtime.remote_runtime = remote;
        let root = runtime.paths.data_dir.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let binary = root.join("fake-codex");
        if remote {
            // Also exercise an older execution host that ignores excludeTurns.
            fs::write(root.join("legacy-resume-history"), "").unwrap();
        }
        fs::write(&binary, r#"#!/usr/bin/python3
import json, pathlib, sys, time
if '--version' in sys.argv:
    print('codex-cli 0.154.0'); sys.exit(0)
def read(): return json.loads(sys.stdin.readline())
def send(v): print(json.dumps(v), flush=True)
initialize=read(); send({'id':initialize['id'],'result':{}})
read(); request=read()
assert request['method']=='experimentalFeature/list'
send({'id':request['id'],'result':{'data':[{'name':'default_mode_request_user_input','stage':'underDevelopment'}]}})
request=read()
with open('requests.jsonl','a') as f: f.write(json.dumps(request)+'\n')
assert request['method'] in ['thread/start','thread/resume']
history=[]
if request['method']=='thread/resume':
    assert request['params']['threadId']=='fixture-thread'
    # A long saved thread exceeds the former 4 MiB transport limit unless
    # the client requests metadata only. Codex keeps this history internally.
    history=[{'text':'x'*(12*1024*1024)}] if pathlib.Path('legacy-resume-history').exists() or not request['params'].get('excludeTurns') else []
    assert request['params'].get('excludeTurns') is True
send({'id':'ditch:thread','result':{'thread':{'id':'fixture-thread','turns':history},'model':request['params']['model']}})
turn=read()
with open('requests.jsonl','a') as f: f.write(json.dumps(turn)+'\n')
prompt=turn['params']['input'][0]['text']
send({'id':'ditch:turn','result':{'turn':{'id':'fixture-turn'}}})
send({'method':'turn/started','params':{'turn':{'id':'fixture-turn'}}})
if prompt=='ask':
    for i in [1,2]:
        send({'id':i,'method':'item/commandExecution/requestApproval','params':{'itemId':str(i),'command':'printf test'}})
        answer=read()
        assert answer['id']==i
        assert answer['result']['decision']==('accept' if i==1 else 'acceptForSession')
        time.sleep(0.2)
        send({'method':'serverRequest/resolved','params':{'requestId':i}})
if prompt=='stop':
    send({'id':3,'method':'item/commandExecution/requestApproval','params':{'itemId':'3','command':'printf stop'}})
    interrupt=read()
    assert interrupt['method']=='turn/interrupt'
    assert interrupt['params']=={'threadId':'fixture-thread','turnId':'fixture-turn'}
    send({'id':interrupt['id'],'result':{}})
if prompt=='cancel':
    send({'id':4,'method':'item/commandExecution/requestApproval','params':{'itemId':'4','command':'printf cancel'}})
    answer=read(); assert answer['result']['decision']=='cancel'
    interrupt=read(); assert interrupt['method']=='turn/interrupt'
    send({'id':interrupt['id'],'result':{}})
if prompt!='fail':
    send({'method':'item/completed','params':{'item':{'type':'agentMessage','id':'progress','text':'Intermediate update'}}})
    send({'method':'item/agentMessage/delta','params':{'delta':'Progress'}})
    send({'method':'item/completed','params':{'item':{'type':'agentMessage','id':'message','text':'Fixture done'}}})
status='failed' if prompt=='fail' else 'interrupted' if prompt in ['stop','cancel'] else 'completed'
send({'method':'turn/completed','params':{'turn':{'status':status}}})
time.sleep(0.3) # Keep the thread writer alive briefly after turn completion.
"#).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        runtime.codex_binary = Some(binary.to_string_lossy().into_owned());
        let mut project = Project::new("Lifecycle fixture", &root);
        project.git_policy = ProjectGitPolicy::AllowOutsideGit;
        runtime.store.upsert_project(&project).unwrap();
        runtime.projects.insert(project.root_key(), project.clone());
        let state = Arc::new(Mutex::new(runtime));
        let response = handle_request(
            ClientRequest::StartCodexSession {
                turn_options: Default::default(),
                project_id: Some(project.id),
                project_name: project.name.clone(),
                project_root: root.to_string_lossy().into_owned(),
                prompt: "ask".into(),
                mode: CodexLaunchMode::Exec,
                execution_profile: AgentExecutionProfile {
                    // Old clients and saved profiles cannot create another CLI turn.
                    transport: ditch_core::AgentTransport::Legacy,
                    model: Some("model-a".into()),
                    approval: AgentApprovalPreset::Ask,
                    ..Default::default()
                },
            },
            state.clone(),
        );
        let ServerResponse::AgentStarted(run) = response else {
            panic!("start failed: {response:?}");
        };
        let id = run.id;
        assert_eq!(run.execution_profile.transport, ditch_core::AgentTransport::AppServer);
        wait_for_session(&state, |s| s.pending_permissions.len() == 1);
        assert!(handle_remote_app_server_event(
            &state,
            id,
            Uuid::new_v4(),
            codex_app_server::Event::Failed("late old failure".into())
        ));
        assert_eq!(state.lock().unwrap().pending_permissions.len(), 1);
        assert!(state.lock().unwrap().app_server_turns.contains_key(&id));
        let first = *state
            .lock()
            .unwrap()
            .pending_permissions
            .keys()
            .next()
            .unwrap();
        assert_eq!(
            respond_permission_for_target(
                state.clone(),
                first,
                codex_app_server::PermissionDecision::ApproveOnce
            ),
            ServerResponse::Accepted
        );
        // Mac/UI reconnect must see a response in flight, not an already-resolved request.
        let ServerResponse::AgentRejoined { permissions, .. } = handle_request(
            ClientRequest::RejoinAgent {
                agent_id: id,
                after_sequence: 0,
                pending_turn_ids: vec![],
            },
            state.clone(),
        ) else {
            panic!("rejoin failed");
        };
        assert!(
            permissions
                .iter()
                .any(|p| p.id == first && p.response_pending)
        );
        assert_eq!(
            state.lock().unwrap().agents[&id].run.state,
            AgentState::AwaitingApproval
        );
        // Replaying a response while confirmation is pending cannot write it twice.
        assert_eq!(
            respond_permission_for_target(
                state.clone(),
                first,
                codex_app_server::PermissionDecision::ApproveOnce
            ),
            ServerResponse::Accepted
        );
        wait_for_session(&state, |s| {
            !s.pending_permissions.contains_key(&first) && s.pending_permissions.len() == 1
        });
        let second = *state
            .lock()
            .unwrap()
            .pending_permissions
            .keys()
            .next()
            .unwrap();
        assert_ne!(first, second);
        assert_eq!(
            respond_permission_for_target(
                state.clone(),
                second,
                codex_app_server::PermissionDecision::ApproveForSession
            ),
            ServerResponse::Accepted
        );
        wait_for_session(&state, |s| s.agents[&id].run.state == AgentState::Completed);
        assert!(state.lock().unwrap().children.contains_key(&id));
        assert_eq!(
            state.lock().unwrap().agents[&id].run.state,
            AgentState::Completed
        );
        // Simulate a persisted conversation from before App Server. The next
        // prompt must preserve its thread, identity, title, and transcript.
        let (history_len, first_timing) = {
            let mut guard = state.lock().unwrap();
            let record = guard.agents.get_mut(&id).unwrap();
            let timing = record.run.last_turn_timing.clone().unwrap();
            assert_eq!(timing.outcome, AgentTurnOutcome::Completed);
            assert!(timing.elapsed_ms >= 200, "duration includes approval waits");
            let reply = record.messages.last().unwrap();
            assert_eq!(reply.text, "Fixture done");
            assert_eq!(reply.id, Some(timing.footer_message_id));
            assert_eq!(record.messages[0].created_at, timing.started_at);
            record.run.execution_profile.transport = ditch_core::AgentTransport::Legacy;
            record.run.user_title = Some("Saved conversation".into());
            let len = record.messages.len();
            guard.persist_agent(id);
            (len, timing)
        };
        let mut previous_turn = first_timing.turn_id;
        for (prompt, approval, model) in [
            ("automatic", AgentApprovalPreset::ApproveForMe, "model-b"),
            ("stop", AgentApprovalPreset::Ask, "model-b"),
            ("cancel", AgentApprovalPreset::FullAccess, "model-a"),
            ("fail", AgentApprovalPreset::FullAccess, "model-a"),
        ] {
            assert_eq!(
                handle_request(
                    ClientRequest::PromptAgent {
                        turn_options: Default::default(),
                        agent_id: id,
                        prompt: prompt.into(),
                        execution_profile: AgentExecutionProfile {
                    transport: ditch_core::AgentTransport::AppServer,
                            model: Some(model.into()),
                            approval,
                            ..Default::default()
                        }
                    },
                    state.clone()
                ),
                ServerResponse::Accepted
            );
            if prompt == "stop" || prompt == "cancel" {
                wait_for_session(&state, |s| s.pending_permissions.len() == 1);
                if prompt == "stop" {
                    assert_eq!(stop_agent(state.clone(), id), ServerResponse::Accepted);
                } else {
                    let request = *state
                        .lock()
                        .unwrap()
                        .pending_permissions
                        .keys()
                        .next()
                        .unwrap();
                    assert_eq!(
                        respond_permission_for_target(
                            state.clone(),
                            request,
                            codex_app_server::PermissionDecision::Deny
                        ),
                        ServerResponse::Accepted
                    );
                }
            }
            wait_for_session(&state, |s| !s.children.contains_key(&id));
            let guard = state.lock().unwrap();
            assert_eq!(guard.agents[&id].run.execution_profile.transport, ditch_core::AgentTransport::AppServer);
            assert_eq!(guard.agents[&id].run.user_title.as_deref(), Some("Saved conversation"));
            assert!(guard.agents[&id].messages.len() > history_len);
            assert!(guard.pending_permissions.is_empty());
            assert!(
                !guard
                    .attention
                    .iter()
                    .any(|a| a.kind == AttentionKind::ApprovalRequired)
            );
            assert_eq!(
                guard.agents[&id].run.native_session_id.as_deref(),
                Some("fixture-thread")
            );
            assert_eq!(
                guard.agents[&id].run.execution_profile.model.as_deref(),
                Some(model)
            );
            let (expected_state, outcome) = match prompt {
                "automatic" => (AgentState::Completed, AgentTurnOutcome::Completed),
                "fail" => (AgentState::Failed, AgentTurnOutcome::Failed),
                _ => (AgentState::Interrupted, AgentTurnOutcome::Interrupted),
            };
            let record = &guard.agents[&id];
            assert_eq!(record.run.state, expected_state);
            let timing = record.run.last_turn_timing.as_ref().unwrap();
            assert_eq!(timing.outcome, outcome);
            assert_ne!(timing.turn_id, previous_turn);
            previous_turn = timing.turn_id;
            let footer = record.messages.iter().find(|message| {
                message.id == Some(timing.footer_message_id)
            }).unwrap();
            assert_eq!(footer.turn_id, Some(timing.turn_id));
            assert_eq!(footer.text, if prompt == "fail" { "fail" } else { "Fixture done" });
        }
        // A reconnect beyond the reply's sequence still recovers its timing,
        // even after later turns have replaced AgentRun's latest summary.
        let ServerResponse::AgentRejoined { messages, turn_timings, .. } = handle_request(
            ClientRequest::RejoinAgent {
                agent_id: id,
                after_sequence: 1000,
                pending_turn_ids: vec![first_timing.turn_id],
            },
            state.clone(),
        ) else {
            panic!("rejoin failed");
        };
        assert!(messages.is_empty());
        assert_eq!(turn_timings, vec![first_timing.clone()]);
        let paths = state.lock().unwrap().paths.clone();
        let history = DitchStore::open(&paths).unwrap()
            .list_agent_messages(id, None, 100).unwrap();
        assert_eq!(history.turn_timings.len(), 5);
        assert_eq!(history.turn_timings[0], first_timing);
        let requests: Vec<Value> = fs::read_to_string(root.join("requests.jsonl"))
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        for (index, (policy, model, sandbox)) in [
            ("on-request", "model-a", "workspaceWrite"),
            ("never", "model-b", "workspaceWrite"),
            ("on-request", "model-b", "workspaceWrite"),
            ("never", "model-a", "dangerFullAccess"),
            ("never", "model-a", "dangerFullAccess"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(requests[index * 2]["params"]["approvalPolicy"], policy);
            assert_eq!(requests[index * 2 + 1]["params"]["approvalPolicy"], policy);
            assert_eq!(requests[index * 2 + 1]["params"]["model"], model);
            assert_eq!(
                requests[index * 2 + 1]["params"]["sandboxPolicy"]["type"],
                sandbox
            );
        }
    }
}

#[test]
fn local_and_remote_questions_validate_rejoin_and_resume_the_same_turn() {
    for remote in [false, true] {
        let mut runtime = test_runtime();
        runtime.remote_runtime = remote;
        let root = runtime.paths.data_dir.join("question-workspace");
        fs::create_dir_all(&root).unwrap();
        let binary = root.join("fake-codex");
        fs::write(&binary, r#"#!/usr/bin/python3
import json,sys,time,pathlib
if '--version' in sys.argv: print('codex-cli 0.166.0');sys.exit(0)
def read(): return json.loads(sys.stdin.readline())
def send(v): print(json.dumps(v),flush=True)
v=read();send({'id':v['id'],'result':{}})
read()
v=read();assert v['method']=='experimentalFeature/list'
send({'id':v['id'],'result':{'data':[],'nextCursor':'second-page'}})
v=read();assert v['params']['cursor']=='second-page'
send({'id':v['id'],'result':{'data':[{'name':'default_mode_request_user_input','stage':'underDevelopment'}]}})
v=read();assert v['params']['config']['features']['default_mode_request_user_input'] is True
send({'id':v['id'],'result':{'thread':{'id':'question-thread'}}})
v=read();send({'id':v['id'],'result':{'turn':{'id':'question-turn'}}})
send({'method':'turn/started','params':{'turn':{'id':'question-turn'}}})
send({'id':'native-question','method':'item/tool/requestUserInput','params':{
 'threadId':'question-thread','turnId':'question-turn','itemId':'question-item','questions':[
 {'id':'choice','header':'Result','question':'What happens when you submit?','isOther':True,'options':[
 {'label':'Error','description':'The form shows an error'},{'label':'No email','description':'Success but no email arrives'},
 {'label':'Anti-bot','description':'Verification does not complete'}]},
 {'id':'details','header':'Details','question':'Any details?','options':None}]}})
answer=read()
assert answer['id']=='native-question'
assert answer['result']['answers']=={'choice':{'answers':['No email']},'details':{'answers':['Only on mobile']}}
pathlib.Path('answer.json').write_text(json.dumps(answer))
time.sleep(0.3)
send({'method':'serverRequest/resolved','params':{'threadId':'question-thread','requestId':'native-question'}})
send({'method':'item/completed','params':{'item':{'type':'agentMessage','id':'done','text':'Continuing with your answer'}}})
send({'method':'turn/completed','params':{'turn':{'status':'completed'}}})
time.sleep(0.1)
"#).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        runtime.codex_binary = Some(binary.to_string_lossy().into_owned());
        let mut project = Project::new("Questions", &root);
        project.git_policy = ProjectGitPolicy::AllowOutsideGit;
        runtime.store.upsert_project(&project).unwrap();
        runtime.projects.insert(project.root_key(), project.clone());
        let state = Arc::new(Mutex::new(runtime));
        let response = handle_request(
            ClientRequest::StartCodexSession {
                turn_options: Default::default(),
                project_id: Some(project.id),
                project_name: project.name.clone(),
                project_root: root.to_string_lossy().into(),
                prompt: "Diagnose the form".into(),
                mode: CodexLaunchMode::Exec,
                execution_profile: AgentExecutionProfile::default(),
            },
            state.clone(),
        );
        let ServerResponse::AgentStarted(run) = response else {
            panic!("{response:?}");
        };
        wait_for_session(&state, |s| s.pending_permissions.len() == 1);
        let id = *state
            .lock()
            .unwrap()
            .pending_permissions
            .keys()
            .next()
            .unwrap();
        let was_unconfined = state.lock().unwrap().writer_leases[&run.id].unconfined;
        assert!(matches!(respond_permission_for_target(state.clone(), id,
            codex_app_server::PermissionDecision::ApproveOnce), ServerResponse::Error(e) if e.code == "invalid_answers"));
        assert_eq!(
            state.lock().unwrap().writer_leases[&run.id].unconfined,
            was_unconfined
        );
        assert!(
            matches!(answer_agent_questions(state.clone(), id, Default::default()),
            ServerResponse::Error(e) if e.code == "invalid_answers")
        );
        assert!(!state.lock().unwrap().pending_permissions[&id].response_pending);
        let answers = std::collections::BTreeMap::from([
            ("choice".into(), vec!["No email".into()]),
            ("details".into(), vec!["Only on mobile".into()]),
        ]);
        assert_eq!(
            answer_agent_questions(state.clone(), id, answers.clone()),
            ServerResponse::Accepted
        );
        assert_eq!(
            answer_agent_questions(state.clone(), id, answers),
            ServerResponse::Accepted
        );
        let ServerResponse::AgentRejoined { permissions, .. } = handle_request(
            ClientRequest::RejoinAgent {
                agent_id: run.id,
                after_sequence: 0,
                pending_turn_ids: vec![],
            },
            state.clone(),
        ) else {
            panic!("rejoin failed");
        };
        assert!(
            permissions
                .iter()
                .any(|p| p.id == id && p.response_pending && p.questions.len() == 2)
        );
        wait_for_session(&state, |s| {
            s.agents[&run.id].run.state == AgentState::Completed
        });
        assert!(state.lock().unwrap().pending_permissions.is_empty());
        assert!(
            state.lock().unwrap().agents[&run.id]
                .messages
                .iter()
                .any(|m| m.text == "Continuing with your answer")
        );
        assert!(
            matches!(answer_agent_questions(state.clone(), id, Default::default()),
            ServerResponse::Error(e) if e.code == "permission_not_found")
        );
        assert!(root.join("answer.json").exists());
        wait_for_session(&state, |s| !s.children.contains_key(&run.id));
    }
}
