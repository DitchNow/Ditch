// Admission and idle checks share RuntimeState's lock with writer reservations.
// The maintenance exit deliberately does not use shutdown_runtime: that path
// cancels work and kills agent process groups.
impl RuntimeState {
    fn remove_project_terminal(&mut self, id: Uuid) -> Option<ProjectTerminalRecord> {
        let terminal = self.terminals.remove(&id)?;
        terminal.writer.cancel();
        if self.terminal_by_project.get(&terminal.descriptor.project_id) == Some(&id) {
            self.terminal_by_project.remove(&terminal.descriptor.project_id);
        }
        self.broadcast(ServerEvent::ProjectTerminalExited { terminal_id: id });
        Some(terminal)
    }

    fn reap_project_terminals(&mut self) {
        let exited: Vec<_> = self
            .terminals
            .iter_mut()
            .filter_map(|(id, terminal)| {
                (terminal.output_done.load(Ordering::Acquire) && matches!(terminal.child.try_wait(), Ok(Some(_)))).then_some(*id)
            })
            .collect();
        for id in exited {
            self.remove_project_terminal(id);
        }
        self.setup_terminals
            .retain(|_, terminal| !terminal.exited.load(Ordering::Acquire));
    }
    fn remote_maintenance_active(&self) -> bool {
        self.remote_maintenance.is_some_and(|(_, until)| {
            until > Instant::now() || remote_lifecycle::upgrade_lock_held(&self.paths)
        })
    }

    fn remote_upgrade_busy(&mut self) -> bool {
        self.reap_project_terminals();
        self.reap_orphan_writers();
        self.runtime_status().active_session_count != 0
            || self.remote_mutations != 0
            || self.terminal_cleanup_active
            || !self.children.is_empty()
            || !self.app_server_turns.is_empty()
            || !self.acceptance_controls.is_empty()
            || !self.writer_leases.is_empty()
            || !self.orphan_writer_groups.is_empty()
            || !self.remote_launching.is_empty()
            || !self.setup_terminals.is_empty()
    }

}

// Snapshot ownership under the state lock; process inspection/signalling and
// reaping must never hold that lock. Only captured terminal IDs are removed.
fn close_project_terminal_sessions(state: &Arc<Mutex<RuntimeState>>, ids: &[Uuid]) -> io::Result<()> {
    let owned = {
        let mut locked = state.lock().unwrap();
        if ids.iter().any(|id| locked.terminal_closing.contains(id)) {
            return Err(io::Error::other("Terminal cleanup is already completing"));
        }
        let owned = ids.iter().filter_map(|id| locked.terminals.get(id).map(|terminal| {
            terminal.writer.suspend();
            (*id, terminal.child.process_id())
        })).collect::<Vec<_>>();
        locked.terminal_closing.extend(owned.iter().map(|(id, _)| *id));
        owned
    };
    struct Closing<'a>(&'a Arc<Mutex<RuntimeState>>, &'a [(Uuid, Option<u32>)]);
    impl Drop for Closing<'_> {
        fn drop(&mut self) {
            let mut locked = self.0.lock().unwrap();
            for (id, _) in self.1 { locked.terminal_closing.remove(id); }
        }
    }
    let _closing = Closing(state, &owned);
    let all = remote_process::processes()?;
    let mut roots = Vec::new();
    for (_, pid) in &owned {
        let pid = pid.ok_or_else(|| io::Error::other("Cannot identify Ditch terminal process"))?;
        if let Some(process) = all.iter().find(|p| p.pid == pid && p.state != 'Z') {
            if process.parent != std::process::id() || process.session != pid {
                return Err(io::Error::other("Ditch terminal ownership changed"));
            }
            roots.push(process.clone());
        }
    }
    remote_process::close_terminal_sessions(&roots)?;
    let removed = {
        let mut locked = state.lock().unwrap();
        owned.iter().filter_map(|(id, _)| locked.remove_project_terminal(*id)).collect::<Vec<_>>()
    };
    for mut terminal in removed { thread::spawn(move || { let _ = terminal.child.wait(); }); }
    Ok(())
}

#[cfg(test)]
mod maintenance_tests {
    use super::*;

    #[test]
    fn agent_reservation_defers_terminal_closure_until_work_finishes() {
        let mut runtime = tests::test_runtime();
        runtime.remote_runtime = true;
        let instance = runtime.instance_id;
        let project = Project::new("Reserved terminal", &runtime.paths.data_dir);
        runtime.projects.insert(project.root_key(), project.clone());
        let pair = native_pty_system().openpty(terminal_size(80, 24)).unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", "trap '' HUP; exec sleep 30"]);
        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let pid = child.process_id().unwrap();
        let id = Uuid::new_v4();
        let writer = project_terminal_io::Writer::new(pair.master.as_raw_fd().unwrap()).unwrap();
        runtime.terminals.insert(
            id,
            ProjectTerminalRecord {
                descriptor: ProjectTerminal {
                    id,
                    project_id: project.id,
                    shell: "/bin/sh".into(),
                },
                master: Arc::new(Mutex::new(pair.master)),
                writer: Arc::new(writer),
                output_done: Arc::new(AtomicBool::new(true)),
                child,
            },
        );
        runtime.terminal_by_project.insert(project.id, id);
        let state = Arc::new(Mutex::new(runtime));
        let reservation = WriterGuard::acquire(
            &state,
            AgentId::default(),
            &project,
            &AgentExecutionProfile::default(),
        )
        .unwrap();
        let token = Uuid::new_v4();
        assert!(matches!(
            remote_maintenance_request(state.clone(), instance, token, "begin"),
            ServerResponse::Error(_)
        ));
        assert!(
            state
                .lock()
                .unwrap()
                .terminals
                .get_mut(&id)
                .unwrap()
                .child
                .try_wait()
                .unwrap()
                .is_none()
        );
        drop(reservation);
        assert!(matches!(
            remote_maintenance_request(state.clone(), instance, token, "begin"),
            ServerResponse::Accepted
        ));
        assert!(state.lock().unwrap().terminals.is_empty());
        assert!(state.lock().unwrap().terminal_by_project.is_empty());
        let until = Instant::now() + Duration::from_secs(2);
        while remote_process::processes()
            .unwrap()
            .iter()
            .any(|p| p.pid == pid && p.state != 'Z')
        {
            assert!(
                Instant::now() < until,
                "terminal command survived maintenance"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn exited_terminal_record_is_reaped_without_removing_its_project() {
        let mut runtime = tests::test_runtime();
        let project = Project::new("Terminal cleanup", &runtime.paths.data_dir);
        runtime.projects.insert(project.root_key(), project.clone());
        let pair = native_pty_system().openpty(terminal_size(80, 24)).unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", "exit 0"]);
        let mut child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        child.wait().unwrap();
        let descriptor = ProjectTerminal {
            id: uuid::Uuid::new_v4(),
            project_id: project.id,
            shell: "/bin/sh".into(),
        };
        let id = descriptor.id;
        let writer = project_terminal_io::Writer::new(pair.master.as_raw_fd().unwrap()).unwrap();
        runtime.terminals.insert(
            id,
            ProjectTerminalRecord {
                descriptor,
                master: Arc::new(Mutex::new(pair.master)),
                writer: Arc::new(writer),
                output_done: Arc::new(AtomicBool::new(true)),
                child,
            },
        );
        runtime.terminal_by_project.insert(project.id, id);
        assert!(!runtime.remote_upgrade_busy());
        assert!(runtime.terminals.is_empty());
        assert!(!runtime.terminal_by_project.contains_key(&project.id));
        assert!(runtime.projects.contains_key(&project.root_key()));
    }

    #[test]
    fn maintenance_defers_busy_runtime_and_closes_mutation_admission_atomically() {
        let mut runtime = tests::test_runtime();
        runtime.remote_runtime = true;
        let instance = runtime.instance_id;
        let state = Arc::new(Mutex::new(runtime));
        let token = Uuid::new_v4();
        let request = ClientRequest::Shutdown;
        let in_flight = RemoteMutationGuard::acquire(&state, &request).unwrap();
        assert!(matches!(
            remote_maintenance_request(state.clone(), instance, token, "begin"),
            ServerResponse::Error(_)
        ));
        drop(in_flight);
        assert!(matches!(
            remote_maintenance_request(state.clone(), instance, token, "begin"),
            ServerResponse::Accepted
        ));
        assert!(RemoteMutationGuard::acquire(&state, &request).is_err());
        assert!(RemoteMutationGuard::acquire(&state, &ClientRequest::RuntimeStatus).is_ok());
        assert!(matches!(
            remote_maintenance_request(state.clone(), instance, Uuid::new_v4(), "cancel"),
            ServerResponse::Error(_)
        ));
        assert!(matches!(
            remote_maintenance_request(state.clone(), Uuid::new_v4(), token, "cancel"),
            ServerResponse::Error(_)
        ));
        assert!(matches!(
            remote_maintenance_request(state.clone(), instance, token, "cancel"),
            ServerResponse::Accepted
        ));
        assert!(RemoteMutationGuard::acquire(&state, &request).is_ok());
    }

    #[test]
    fn maintenance_blocks_writer_reservations_and_recovers_expired_lease() {
        let mut runtime = tests::test_runtime();
        runtime.remote_runtime = true;
        let project = Project::new("Maintenance", &runtime.paths.data_dir);
        let profile = AgentExecutionProfile::default();
        let token = Uuid::new_v4();
        runtime.remote_maintenance = Some((token, Instant::now() + Duration::from_secs(60)));
        let state = Arc::new(Mutex::new(runtime));
        assert!(WriterGuard::acquire(&state, AgentId::default(), &project, &profile).is_err());
        state.lock().unwrap().remote_maintenance =
            Some((token, Instant::now() - Duration::from_secs(1)));
        let writer = WriterGuard::acquire(&state, AgentId::default(), &project, &profile).unwrap();
        assert!(state.lock().unwrap().remote_upgrade_busy());
        drop(writer);
        assert!(!state.lock().unwrap().remote_upgrade_busy());
    }
}

struct RemoteMutationGuard(Option<Arc<Mutex<RuntimeState>>>);
impl RemoteMutationGuard {
    fn acquire(state: &Arc<Mutex<RuntimeState>>, request: &ClientRequest) -> Result<Self, String> {
        if matches!(
            request,
            ClientRequest::RemoteRuntimeMaintenance { .. }
                | ClientRequest::Health
                | ClientRequest::GetProjectTerminalStatus { .. }
                | ClientRequest::CloseProjectTerminal { .. }
                | ClientRequest::RuntimeStatus
                | ClientRequest::HostIdentityStatus
                | ClientRequest::Snapshot
                | ClientRequest::ListProjects
                | ClientRequest::ListAgentMessages { .. }
                | ClientRequest::SubscribeEvents { .. }
                | ClientRequest::SubscribeEventsSince { .. }
                | ClientRequest::SubscribeAttention
        ) {
            return Ok(Self(None));
        }
        Self::background_work(state)
    }

    fn background_work(state: &Arc<Mutex<RuntimeState>>) -> Result<Self, String> {
        let mut locked = state.lock().unwrap();
        if !locked.remote_runtime {
            return Ok(Self(None));
        }
        if locked.remote_maintenance_active() {
            return Err(
                "Remote runtime is being upgraded. No new work can start until repair finishes."
                    .into(),
            );
        }
        locked.remote_mutations += 1;
        Ok(Self(Some(Arc::clone(state))))
    }
}
impl Drop for RemoteMutationGuard {
    fn drop(&mut self) {
        if let Some(state) = &self.0 {
            state.lock().unwrap().remote_mutations -= 1;
        }
    }
}

fn remote_maintenance_request(
    state: Arc<Mutex<RuntimeState>>,
    instance: Uuid,
    token: Uuid,
    action: &str,
) -> ServerResponse {
    let mut locked = state.lock().unwrap();
    if !locked.remote_runtime || instance != locked.instance_id {
        return protocol_error(
            "runtime_identity_changed",
            "The remote daemon changed; retry repair.",
        );
    }
    if action == "begin" {
        if locked.remote_maintenance_active()
            && locked.remote_maintenance.map(|v| v.0) != Some(token)
        {
            return protocol_error("upgrade_in_progress", "Another repair owns this runtime.");
        }
        if locked.remote_upgrade_busy() {
            return protocol_error(
                "runtime_busy",
                "Waiting for remote agents, terminal sessions, or pending operations to finish.",
            );
        }
        locked.remote_maintenance = Some((token, Instant::now() + Duration::from_secs(180)));
        locked.terminal_cleanup_active = true;
        let ids = locked.terminals.keys().copied().collect::<Vec<_>>();
        drop(locked);
        let result = close_project_terminal_sessions(&state, &ids);
        let mut locked = state.lock().unwrap();
        locked.terminal_cleanup_active = false;
        if let Err(error) = result {
            locked.remote_maintenance = None;
            return protocol_error("terminal_close_failed", error.to_string());
        }
        return ServerResponse::Accepted;
    }
    if !locked.remote_maintenance_active() || locked.remote_maintenance.map(|v| v.0) != Some(token)
    {
        return protocol_error(
            "maintenance_expired",
            "Maintenance ownership expired; retry repair.",
        );
    }
    match action {
        "cancel" => {
            if locked.terminal_cleanup_active {
                return protocol_error("runtime_busy", "Terminal cleanup is still completing.");
            }
            locked.remote_maintenance = None;
            ServerResponse::Accepted
        }
        "exit" => {
            if locked.remote_upgrade_busy() {
                return protocol_error(
                    "runtime_busy",
                    "Runtime is no longer idle; nothing was stopped.",
                );
            }
            // Keep admission closed through process exit. Kernel cleanup releases
            // the daemon lock; the replacement owns socket cleanup on startup.
            locked.remote_maintenance = Some((token, Instant::now() + Duration::from_secs(3600)));
            thread::spawn(|| {
                thread::sleep(Duration::from_millis(150));
                std::process::exit(0);
            });
            ServerResponse::Accepted
        }
        _ => protocol_error("invalid_maintenance_action", "Unknown maintenance action."),
    }
}
