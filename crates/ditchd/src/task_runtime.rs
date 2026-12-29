use ditch_core::{
    Task, TaskAction, TaskActor, TaskAudit, TaskColumn, TaskCondition, TaskError, TaskErrorCode,
    TaskId, TaskOperation, TaskRequest, TaskResponse, WorkspaceLease,
};

fn task_error(code: TaskErrorCode, message: impl Into<String>) -> ServerResponse {
    ServerResponse::TaskResponse(TaskResponse::Error(TaskError::new(code, message)))
}

/// Shared admission path for native Backlog creation and selected issue imports.
fn new_backlog_task(
    project_id: ProjectId,
    draft: ditch_core::TaskDraft,
    order: i64,
    remote_pending: bool,
) -> Result<Task, TaskError> {
    let mut task = Task::new(project_id, draft, order)?;
    task.state = ditch_core::TaskState::Backlog;
    task.remote_pending = remote_pending;
    Ok(task)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriterAdmission {
    TaskLaunch,
    DirectPrompt,
}

/// A reservation exists before spawning, closing the concurrent-start race.
struct WriterGuard {
    state: Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    retained: bool,
    process_group: std::cell::Cell<Option<i32>>,
}
impl WriterGuard {
    fn acquire(
        state: &Arc<Mutex<RuntimeState>>,
        agent_id: AgentId,
        project: &Project,
        profile: &AgentExecutionProfile,
    ) -> Result<Self, String> {
        let group = state.lock().unwrap().agent_coordinator_group(agent_id);
        Self::acquire_for_group(state, agent_id, project, profile, group)
    }
    fn acquire_for_group(
        state: &Arc<Mutex<RuntimeState>>,
        agent_id: AgentId,
        project: &Project,
        profile: &AgentExecutionProfile,
        coordinator_group: Option<uuid::Uuid>,
    ) -> Result<Self, String> {
        Self::acquire_with_intent(
            state, agent_id, project, profile, coordinator_group, WriterAdmission::TaskLaunch,
        )
    }
    fn acquire_direct_prompt(
        state: &Arc<Mutex<RuntimeState>>,
        agent_id: AgentId,
        project: &Project,
        profile: &AgentExecutionProfile,
    ) -> Result<Self, String> {
        Self::acquire_with_intent(
            state, agent_id, project, profile, None, WriterAdmission::DirectPrompt,
        )
    }
    fn acquire_with_intent(
        state: &Arc<Mutex<RuntimeState>>,
        agent_id: AgentId,
        project: &Project,
        profile: &AgentExecutionProfile,
        coordinator_group: Option<uuid::Uuid>,
        intent: WriterAdmission,
    ) -> Result<Self, String> {
        let root = if project.is_remote() {
            project.root.clone()
        } else {
            fs::canonicalize(&project.root)
                .map_err(|e| format!("Cannot resolve project workspace: {e}"))?
        };
        #[cfg(target_os = "macos")]
        let root = if project.is_remote() {
            root
        } else {
            PathBuf::from(root.to_string_lossy().to_lowercase())
        };
        let mut locked = state.lock().expect("runtime state lock poisoned");
        if locked.remote_maintenance_active() {
            return Err("Remote runtime is being upgraded; retry when repair finishes.".into());
        }
        locked.reap_orphan_writers();
        // Resolve ownership and reserve the writer under the same lock as queue claims.
        let coordinator_group = locked.agent_coordinator_group(agent_id).or(coordinator_group);
        let direct = intent == WriterAdmission::DirectPrompt;
        if direct && locked.acceptance_owners.contains(&agent_id) {
            return Err("Use Cancel loop before changing its worker prompt.".into());
        }
        if direct && locked.tasks.values().any(|task| {
            task.condition == TaskCondition::Queued
                && (task.assigned_agent_id == Some(agent_id)
                    || task.execution_queue.as_ref().is_some_and(|q| q.agent_id == Some(agent_id))
                    || (task.execution_queue.is_some() && task.continue_agent_id == Some(agent_id)))
        }) {
            return Err("This agent is reserved for a pending task launch.".into());
        }
        // Durable ownership applies even when a board conversation is opened directly.
        // Independent manual agents do not consume the board's serial execution slot.
        if board_agent_owned(&locked, agent_id)
            && board_execution_busy(&locked, project, Some(agent_id))
        {
            return Err("Another board task is already running in this project.".into());
        }
        if locked.acceptance_owners.contains(&agent_id)
            && locked.writer_leases.contains_key(&agent_id)
            && !locked.children.contains_key(&agent_id)
        {
            return Ok(Self {
                state: Arc::clone(state),
                agent_id,
                retained: true,
                process_group: std::cell::Cell::new(None),
            });
        }
        let target = match &project.execution_target {
            ProjectExecutionTarget::Local => "local".into(),
            ProjectExecutionTarget::Remote {
                remote_machine_id, ..
            } => remote_machine_id.to_string(),
        };
        let lease = WorkspaceLease {
            coordinator_group,
            target,
            root,
            unconfined: locked.remote_runtime
                || project.is_remote()
                || profile.approval == AgentApprovalPreset::FullAccess,
        };
        if locked.children.contains_key(&agent_id)
            || locked.agents.get(&agent_id).is_some_and(|a| a.run.can_stop)
            || locked.writer_leases.contains_key(&agent_id)
            || locked
                .writer_leases
                .values()
                .any(|other| lease.conflicts(other))
        {
            return Err("This agent is still active, or Ditchmaster already has a worker in this project. Wait for it to finish or stop it.".into());
        }
        if let Some(task_id) = locked
            .tasks
            .values()
            .find(|t| t.assigned_agent_id == Some(agent_id) && t.condition == TaskCondition::Queued)
            .map(|t| t.id)
            .or_else(|| locked.agents.get(&agent_id).and_then(|r| r.run.task_id))
        {
            let task = locked
                .tasks
                .get(&task_id)
                .ok_or("The linked task is unavailable.")?;
            let registered = locked.projects.values().find(|p| p.id == task.project_id)
                .ok_or("The linked project is unavailable.")?;
            if task.project_id != project.id || edition::resolve_task(&locked,task.id,registered)?.root != project.root {
                return Err("The linked task belongs to another project.".into());
            }
            // Conversation turns do not authorize board transitions. Coordinator
            // workers retain the task-managed admission policy.
            if (!direct || coordinator_group.is_some())
                && (task.column() != TaskColumn::InProgress
                    || task.archived
                    || task.assigned_agent_id != Some(agent_id))
            {
                return Err(
                    "Use Request Changes or reopen the linked task before sending more work."
                        .into(),
                );
            }
        }
        locked
            .store
            .reserve_writer(agent_id, &lease)
            .map_err(|e| e.to_string())?;
        locked.writer_leases.insert(agent_id, lease);
        Ok(Self {
            state: Arc::clone(state),
            agent_id,
            retained: false,
            process_group: std::cell::Cell::new(None),
        })
    }
    fn started(&self, pid: i32) -> io::Result<()> {
        self.process_group.set(Some(pid));
        self.state
            .lock()
            .expect("runtime lock poisoned")
            .store
            .writer_started(self.agent_id, pid)
            .map_err(io::Error::other)
    }
    fn retain(mut self) {
        self.retained = true;
    }
    fn retain_as(mut self, agent_id: AgentId) {
        let mut state = self.state.lock().expect("runtime state lock poisoned");
        if state.store.transfer_writer(self.agent_id, agent_id).is_ok()
            && let Some(lease) = state.writer_leases.remove(&self.agent_id)
        {
            state.writer_leases.insert(agent_id, lease);
        }
        self.retained = true;
    }
}
impl Drop for WriterGuard {
    fn drop(&mut self) {
        if !self.retained {
            if let Some(pid) = self
                .process_group
                .get()
                .filter(|pid| process_group_exists(*pid))
            {
                signal_process_group(pid, libc::SIGKILL);
                self.state
                    .lock()
                    .expect("runtime lock poisoned")
                    .orphan_writer_groups
                    .insert(self.agent_id, pid);
            } else {
                self.state
                    .lock()
                    .expect("runtime state lock poisoned")
                    .release_writer(self.agent_id);
            }
        }
    }
}

impl RuntimeState {
    fn agent_coordinator_group(&self, id: AgentId) -> Option<uuid::Uuid> {
        self.tasks
            .values()
            .find(|t| t.assigned_agent_id == Some(id) && t.coordinator_group.is_some())
            .and_then(|t| t.coordinator_group)
            .or_else(|| self.agents.get(&id).and_then(|a| a.run.coordinator_group))
    }
    fn continuation_thread(
        &self,
        task: &Task,
        profile: &AgentExecutionProfile,
    ) -> Result<Option<String>, String> {
        let Some(id) = task.continue_agent_id else {
            return Ok(None);
        };
        let record = self
            .agents
            .get(&id)
            .ok_or("The selected conversation no longer exists; choose a new agent")?;
        let run = &record.run;
        if task.coordinator_group.is_none()
            || run.coordinator_group != task.coordinator_group
            || run.project_id != task.project_id
        {
            return Err(
                "Continue requires a Ditchmaster agent from the same group and project".into(),
            );
        }
        if run.can_stop
            || self.children.contains_key(&id)
            || self.writer_leases.contains_key(&id)
            || self.tasks.values().any(|other| {
                other.id != task.id
                    && other.assigned_agent_id == Some(id)
                    && matches!(
                        other.condition,
                        TaskCondition::Queued
                            | TaskCondition::Running
                            | TaskCondition::AwaitingApproval
                    )
            })
        {
            return Err("The selected conversation is still active".into());
        }
        if let Some(p) = self.projects.values().find(|p| p.id == task.project_id && !p.is_remote())
            && record.project_root != edition::resolve_task(self, task.id, p)?.root {
            return Err("The conversation belongs to a different workspace. Choose a new agent.".into());
        }
        let original = &run.execution_profile;
        let same_skills = original.skills.len() == profile.skills.len()
            && original.skills.iter().zip(&profile.skills).all(|(a, b)| {
                a.identity == b.identity
                    && a.path == b.path
                    && a.content_hash == b.content_hash
                    && a.revision == b.revision
            });
        if original.model != profile.model
            || original.inference_endpoint_id != profile.inference_endpoint_id
            || original.reasoning_effort != profile.reasoning_effort
            || original.approval != profile.approval
            || !same_skills
            || run.resume_block_reason.is_some()
        {
            return Err("The selected conversation cannot resume with these execution settings; choose a new agent".into());
        }
        let home = self
            .codex_home
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        // A desktop projection cannot compare its account path with an SSH host's.
        // The authoritative host validates its own home immediately before launch.
        let remote_project = self
            .projects
            .values()
            .any(|p| p.id == task.project_id && p.is_remote());
        if !remote_project && run.origin_codex_home != home {
            return Err("The selected conversation belongs to a different Codex account; choose a new agent".into());
        }
        run.native_session_id.clone().map(Some).ok_or_else(|| {
            "The selected conversation has no resumable thread; choose a new agent".into()
        })
    }
    fn release_writer(&mut self, id: AgentId) {
        if self.acceptance_owners.contains(&id)
            || self.tasks.values().any(|t| {
                t.assigned_agent_id == Some(id)
                    && matches!(
                        t.condition,
                        TaskCondition::Queued
                            | TaskCondition::Running
                            | TaskCondition::AwaitingApproval
                    )
                    && self
                        .projects
                        .values()
                        .any(|p| p.id == t.project_id && p.is_remote())
            })
        {
            return;
        }
        // The leader can exit while a helper still owns this process group.
        // Keep its lease until the remaining children have actually stopped.
        let Ok(reservations) = self.store.writer_reservations() else {
            return;
        };
        if let Some(pid) = reservations
            .into_iter()
            .find_map(|(owner, _, pid)| (owner == id).then_some(pid).flatten())
            .filter(|pid| process_group_exists(*pid))
        {
            if !self.validator_owners.contains(&id) {
                signal_process_group(pid, libc::SIGKILL);
            }
            self.orphan_writer_groups.insert(id, pid);
            return;
        }
        if self.store.release_writer(id).is_ok() {
            self.validator_owners.remove(&id);
            self.writer_leases.remove(&id);
            self.orphan_writer_groups.remove(&id);
        }
    }
    fn reap_orphan_writers(&mut self) {
        let exited: Vec<_> = self
            .orphan_writer_groups
            .iter()
            .filter_map(|(id, pid)| (!process_group_exists(*pid)).then_some(*id))
            .collect();
        for id in exited {
            self.release_writer(id);
            self.sync_agent_task(id);
        }
    }

    fn task_live(&self, task: &Task) -> bool {
        if task.waiting_in_queue() { return false; }
        self.acceptance_controls.contains_key(&task.id)
            || task.assigned_agent_id.is_some_and(|id| {
                self.agents.get(&id).is_none_or(|a| a.run.task_id == Some(task.id))
                    && (self.children.contains_key(&id) || self.writer_leases.contains_key(&id))
            })
            || matches!(
                task.condition,
                TaskCondition::Queued | TaskCondition::Running | TaskCondition::AwaitingApproval
            )
    }
    fn publish_tasks(&mut self, changes: Vec<(Task, TaskAudit)>) {
        for (task, audit) in changes {
            let previous = self.tasks.insert(task.id, task.clone());
            edition::task_committed(self, &task, previous.as_ref(), &audit);
            self.broadcast(ServerEvent::TaskChanged(task));
        }
    }
    fn sync_agent_task(&mut self, agent_id: AgentId) {
        if self.acceptance_owners.contains(&agent_id) {
            return;
        }
        let Some(record) = self.agents.get(&agent_id) else {
            return;
        };
        let Some(task_id) = record.run.task_id else {
            return;
        };
        let Some(task) = self.tasks.get(&task_id).cloned() else {
            return;
        };
        // SSH task authority belongs to the host daemon; client projection follows its events.
        if self
            .projects
            .values()
            .any(|p| p.id == task.project_id && p.is_remote())
        {
            return;
        }
        if task.assigned_agent_id != Some(agent_id)
            || task.archived
            || task.column() != TaskColumn::InProgress
        {
            return;
        }
        let live = self.children.contains_key(&agent_id)
            || record.run.can_stop
            || self.orphan_writer_groups.contains_key(&agent_id);
        // Linking a completed conversation is not a new execution. Likewise an
        // old completion event must not undo Request Changes or resubmit a
        // blocked, summary-less result.
        if !live
            && record.run.state == AgentState::Completed
            && !matches!(
                task.condition,
                TaskCondition::Running | TaskCondition::Queued | TaskCondition::AwaitingApproval
            )
        {
            return;
        }
        let condition = match record.run.state {
            AgentState::AwaitingApproval => TaskCondition::AwaitingApproval,
            AgentState::Blocked => TaskCondition::Blocked,
            _ if live => TaskCondition::Running,
            AgentState::Failed | AgentState::Interrupted | AgentState::Stale => {
                TaskCondition::Failed
            }
            _ => TaskCondition::Idle,
        };
        let summary = record
            .messages
            .iter()
            .rev()
            .take_while(|m| m.role != AgentChatRole::User)
            .find(|m| m.role == AgentChatRole::Assistant)
            .map(|m| m.text.clone());
        let completed = !live && record.run.state == AgentState::Completed;
        let change = if completed && summary.as_ref().is_some_and(|s| !s.trim().is_empty()) {
            task.transition(
                &TaskAction::Submit {
                    summary: summary.unwrap().chars().take(16000).collect(),
                },
                TaskActor::Agent,
                task.revision,
                false,
            )
            .ok()
        } else if condition != task.condition || (completed && task.last_reason.is_none()) {
            let mut next = task.clone();
            next.condition = if completed {
                TaskCondition::Blocked
            } else {
                condition
            };
            if completed {
                next.last_reason = Some("The agent exited without a final summary. Review its chat and submit a summary manually.".into());
            } else if matches!(condition, TaskCondition::Failed | TaskCondition::Blocked) {
                next.last_reason = record
                    .terminal_failure
                    .clone()
                    .or_else(|| record.run.last_visible_action.clone());
            }
            next.touch();
            let audit = next.audit(
                TaskActor::Daemon,
                "agent_condition",
                Some(task.column()),
                next.last_reason.clone(),
            );
            Some((next, audit))
        } else {
            None
        };
        if let Some((next, audit)) = change {
            let changes = vec![(next.clone(), audit)];
            if let Err(error) = self.store.save_task_changes(&changes, None, None) {
                eprintln!("{RUNTIME_IDENTITY} task persistence failed: {error}");
                return;
            }
            self.publish_tasks(changes);
            if next.column() == TaskColumn::InReview
                || matches!(
                    next.condition,
                    TaskCondition::Failed | TaskCondition::Blocked
                )
            {
                self.task_attention(&next);
            }
        }
    }
    fn task_attention(&mut self, task: &Task) {
        let title = if task.column() == TaskColumn::InReview {
            "Task ready for review"
        } else {
            match task
                .last_reason
                .as_deref()
                .unwrap_or("")
                .split(':')
                .next()
                .unwrap_or("")
            {
                "budget_exhausted" => "Attempt budget exhausted",
                "workspace_changed" => "Workspace changed externally",
                "validator_infrastructure" => "Validator infrastructure error",
                "cancelled" => "Task loop cancelled",
                _ => "Task loop blocked",
            }
        };
        let body = format!(
            "{}: {}",
            task.title,
            task.last_reason
                .as_deref()
                .unwrap_or("Inspect the summary, then Accept or Request Changes.")
        );
        if self.attention.iter().any(|a| {
            a.agent_id == task.assigned_agent_id
                && a.project_id == Some(task.project_id)
                && a.title == title
                && a.body == body
        }) {
            return;
        }
        let attention = RuntimeAttention {
            id: Uuid::new_v4(),
            kind: if task.column() == TaskColumn::InReview {
                AttentionKind::Completed
            } else {
                AttentionKind::Blocked
            },
            agent_id: task.assigned_agent_id,
            project_id: Some(task.project_id),
            project_name: self
                .projects
                .values()
                .find(|p| p.id == task.project_id)
                .map(|p| p.name.clone()),
            agent_name: None,
            title: title.into(),
            body,
            created_at: Utc::now(),
            read_at: None,
        };
        if self.store.upsert_attention(&attention).is_ok() {
            self.attention.push(attention.clone());
            self.broadcast(ServerEvent::AttentionRaised(attention));
        }
    }
}

fn handle_task_request(state: Arc<Mutex<RuntimeState>>, mut request: TaskRequest) -> ServerResponse {
    // Older controls must not bypass a board attachment or replace a locked owner.
    if let TaskOperation::Link { task_id, .. } | TaskOperation::Start { task_id, .. } = &request.operation {
        let s = state.lock().unwrap();
        if s.tasks.get(task_id).is_some_and(|t| t.coordinator_group.is_none() &&
            (matches!(request.operation, TaskOperation::Link { .. }) || t.execution_queue.is_some() || t.continue_agent_id.is_some())) {
            return task_error(TaskErrorCode::IllegalTransition, "Select the agent in Todo, then use the task queue to start or retry it.");
        }
    }
    if let TaskOperation::Start { task_id, .. } = &request.operation {
        let s = state.lock().unwrap();
        if s.tasks.get(task_id).is_some_and(|task| {
            task.github_source.is_some()
                && task.acceptance_criteria.is_empty()
                && task.acceptance.config.criteria.is_empty()
        }) {
            return task_error(
                TaskErrorCode::InvalidInput,
                "Add acceptance criteria to this imported issue before starting work.",
            );
        }
    }
    if matches!(request.operation, TaskOperation::BoardProjects { .. }) {
        return match prepare_task_request(&state, &request) {
            Ok((response, _)) => ServerResponse::TaskResponse(response),
            Err(error) => ServerResponse::TaskResponse(TaskResponse::Error(error)),
        };
    }
    // Drafts remain on the Mac until planning or execution needs the SSH checkout.
    let local_pending = {
        let s = state.lock().unwrap();
        match &request.operation {
            TaskOperation::CreateBacklog { .. } => true,
            TaskOperation::Get { task_id } | TaskOperation::Update { task_id, .. }
            | TaskOperation::Move { task_id, .. } | TaskOperation::Delete { task_id, .. }
            | TaskOperation::Transition { task_id, .. }
            | TaskOperation::UpdateDescription { task_id, .. }
            | TaskOperation::AttachGitHub { task_id, .. } =>
                s.tasks.get(task_id).is_some_and(|t| t.remote_pending)
                    && remote_board_admission(&request.operation).is_none(),
            _ => false,
        }
    };
    // Route by stable project identity, never by a remote path interpreted locally.
    if let Some(project) = request
        .project_id
        .and_then(|id| project_by_id(&state, id))
        .filter(|p| p.is_remote() && !local_pending)
    {
        // Preserve the exact forwarded action after a handoff changed its revision.
        let original_request = request.clone();
        match restore_remote_board_action(&state, &request) {
            Ok(Some(forwarded)) => request = forwarded,
            Ok(None) => {},
            Err(error) => return task_error(TaskErrorCode::IdempotencyConflict, error),
        }
        let alias = ssh_remote::remote_alias(&project).unwrap().to_owned();
        let connections = state
            .lock()
            .expect("runtime state lock poisoned")
            .remote_connections
            .clone();
        // Additive capability probe preserves v3 SSH interoperability and avoids sending
        // unknown enum variants to an older remote runtime.
        let managed = match &request.operation {
            TaskOperation::CreateIdentified { coordinator_group, .. } => coordinator_group.is_some(),
            TaskOperation::Start { task_id, .. } | TaskOperation::Revalidate { task_id, .. }
            | TaskOperation::Transition { task_id, .. } =>
                state.lock().unwrap().tasks.get(task_id).is_some_and(|t| t.coordinator_group.is_some()),
            _ => false,
        };
        let pending_admission = remote_board_admission(&request.operation).filter(|(id, _)|
            state.lock().unwrap().tasks.get(id).is_some_and(|t| t.remote_pending));
        match connections.request(&alias, ClientRequest::RuntimeStatus) {
            Ok(ServerResponse::RuntimeStatus(status)) => {
                let missing: Vec<_> = remote_board_capabilities(&request.operation, pending_admission.is_some(), managed)
                    .into_iter().filter(|capability| !status.capabilities.iter().any(|c| c == capability)).collect();
                if !missing.is_empty() {
                    return task_error(TaskErrorCode::Unsupported, format!(
                        "SSH runtime is missing {}. Update it from SSH setup, then retry this board action.",
                        missing.join(", ")));
                }
            }
            Err(_) => return task_error(TaskErrorCode::Unsupported,
                "Waiting for SSH. Connect this project's host and retry; no new work was authorized by this attempt."),
            _ => return task_error(TaskErrorCode::Unsupported,
                "Could not verify the SSH runtime's board capabilities. Reconnect and retry."),
        }
        if let Some((task_id, expected_revision)) = pending_admission {
            match prepare_remote_board_task(&state, &project, task_id, expected_revision) {
                Ok(revision) => set_remote_board_revision(&mut request.operation, revision),
                Err(error) => return task_error(TaskErrorCode::InvalidInput, error),
            }
        }
        if request != original_request {
            let key = format!("board_handoff_action:{}", request.request_id);
            if let Err(error) = state.lock().unwrap().store.set_setting(&key,
                &serde_json::to_string(&(&original_request, &request)).unwrap()) {
                return task_error(TaskErrorCode::Storage, error.to_string());
            }
        }
        ensure_remote_event_subscription(&state, &alias);
        let response = if matches!(
            request.operation,
            TaskOperation::Start { .. }
                | TaskOperation::Revalidate { .. }
                | TaskOperation::Transition {
                    action: TaskAction::RequestChanges { .. } | TaskAction::Submit { .. },
                    ..
                }
        ) {
            remote_writer_request(&state, &project, ClientRequest::TaskRequest(request))
        } else {
            match connections.request(&alias, ClientRequest::TaskRequest(request)) {
                Ok(response) => response,
                Err(e) => task_error(
                    TaskErrorCode::Unsupported,
                    format!("SSH task request failed; retry with the same request ID: {e}"),
                ),
            }
        };
        // Responses and events must update the same projection. Do not rely on event timing.
        if let ServerResponse::TaskResponse(TaskResponse::Changed(task)) = &response {
            let mut s = state.lock().unwrap();
            if task.project_id == project.id && s.tasks.get(&task.id).is_none_or(|old| !old.remote_pending && old.revision <= task.revision) {
                s.update_remote_task(task.clone());
                s.broadcast(ServerEvent::TaskChanged(task.clone()));
            }
        }
        if let ServerResponse::TaskResponse(body) = &response {
            let mut s = state.lock().unwrap();
            let releases = match body {
                TaskResponse::Releases(releases) | TaskResponse::ReleaseBatch { releases, .. } => releases.as_slice(),
                _ => &[],
            };
            for release in releases.iter().filter(|r| r.project_id == project.id) {
                s.releases.insert(release.id, release.clone());
                s.broadcast(ServerEvent::ReleaseCreated(release.clone()));
            }
            if let TaskResponse::ReleaseBatch { tasks, .. } = body {
                for task in tasks.iter().filter(|t| t.project_id == project.id) {
                    if s.tasks.get(&task.id).is_none_or(|old| !old.remote_pending && old.revision <= task.revision) {
                        s.update_remote_task(task.clone());
                        s.broadcast(ServerEvent::TaskChanged(task.clone()));
                    }
                }
            }
        }
        return response;
    }
    if let TaskOperation::MaterializeBoardTask { task, .. } = &request.operation
        && !task.skills.is_empty()
    {
        let Some(project) = request.project_id.and_then(|id| project_by_id(&state, id)) else {
            return task_error(TaskErrorCode::NotFound, "Select a project");
        };
        if let Err(error) = validate_selected_skills(&state, &project, &task.skills) {
            return task_error(TaskErrorCode::InvalidInput, error);
        }
    }
    if let Some(response) = materialize_board_task(&state, &request) {
        return response;
    }
    if let Some(response) = board_execution_request(&state, &request) {
        return response;
    }
    if let Some(response) = board_queue_request(&state, &request) {
        return response;
    }
    if let Some(response) = task_planning_request(&state, &request) {
        return response;
    }
    if let Some(response) = release_request(&state, &request) {
        return response;
    }
    if let Some(response) = acceptance_request(&state, &request) {
        return response;
    }
    if let TaskOperation::CreateBacklog { draft } | TaskOperation::Create { draft } | TaskOperation::CreateIdentified { draft, .. } | TaskOperation::Update { draft, .. } =
        &request.operation
        && !draft.skills.is_empty()
    {
        let Some(project) = request.project_id.and_then(|id| project_by_id(&state, id)) else {
            return task_error(TaskErrorCode::NotFound, "Select a project");
        };
        if let Err(error) = validate_selected_skills(&state, &project, &draft.skills) {
            return task_error(TaskErrorCode::InvalidInput, error);
        }
    }
    if matches!(request.operation, TaskOperation::RepositoryDiscovery) {
        return match request.project_id.and_then(|id| project_by_id(&state, id)) {
            Some(project) => match github::discovery::discover(&project.root) {
                Ok(value) => ServerResponse::TaskResponse(TaskResponse::RepositoryDiscovery(value)),
                Err(error) => task_error(TaskErrorCode::InvalidInput, error),
            },
            None => task_error(TaskErrorCode::NotFound, "Select a project"),
        };
    }
    if let TaskOperation::AttachGitHub { task_id, source, issue } = &request.operation {
        return github::publishing::attach_source(&state, &request, *task_id, source.clone(), issue.clone());
    }
    let result = prepare_task_request(&state, &request);
    match result {
        Err(error) => ServerResponse::TaskResponse(TaskResponse::Error(error)),
        Ok((response, None)) => ServerResponse::TaskResponse(response),
        Ok((_, Some((task, project, profile)))) => {
            begin_acceptance(state, task, project, profile, false)
        }
    }
}

type PreparedTask = (TaskResponse, Option<(Task, Project, AgentExecutionProfile)>);
fn prepare_task_request(
    state: &Arc<Mutex<RuntimeState>>,
    request: &TaskRequest,
) -> Result<PreparedTask, TaskError> {
    let runtime = state;
    let mut state = state.lock().expect("runtime state lock poisoned");
    state.reap_orphan_writers();
    let storage =
        |e: ditch_store::StoreError| TaskError::new(TaskErrorCode::Storage, e.to_string());
    if let TaskOperation::BoardProjects { members } = &request.operation {
        let parent = request.project_id.ok_or_else(|| TaskError::new(TaskErrorCode::InvalidInput, "Select the parent board"))?;
        if !state.projects.values().any(|p| p.id == parent && p.archived_at.is_none()) {
            return Err(TaskError::new(TaskErrorCode::NotFound, "Board project is unavailable"));
        }
        let key = format!("board_projects:{}", parent.0);
        if let Some(members) = members {
            if members.len() > 64 || members.iter().any(|id| *id == parent || !state.projects.values().any(|p| p.id == *id && p.archived_at.is_none())) {
                return Err(TaskError::new(TaskErrorCode::InvalidInput, "Choose up to 64 available subprojects"));
            }
            let mut seen = std::collections::HashSet::new();
            let members: Vec<_> = members.iter().copied().filter(|id| seen.insert(*id)).collect();
            state.store.set_setting(&key, &serde_json::to_string(&members).map_err(|e| TaskError::new(TaskErrorCode::InvalidInput, e.to_string()))?).map_err(storage)?;
            return Ok((TaskResponse::BoardProjects(members), None));
        }
        let members = state.store.setting(&key).map_err(storage)?.map(|v| serde_json::from_str(&v)).transpose()
            .map_err(|e| TaskError::new(TaskErrorCode::Storage, format!("Invalid board membership: {e}")))?.unwrap_or_default();
        return Ok((TaskResponse::BoardProjects(members), None));
    }
    if !matches!(
        request.operation,
        TaskOperation::List { .. } | TaskOperation::Get { .. }
    ) && let Some(replay) = state.store.task_replay(request).map_err(storage)?
    {
        return Ok((replay, None));
    }
    if let TaskOperation::List {
        column,
        include_archived,
    } = &request.operation
    {
        let mut tasks: Vec<_> = state
            .tasks
            .values()
            .filter(|t| {
                request.project_id.is_none_or(|p| p == t.project_id)
                    && column.is_none_or(|c| c == t.column())
                    && (*include_archived || !t.archived)
            })
            .cloned()
            .collect();
        tasks.sort_by_key(|t| (t.order_key, t.id.0));
        return Ok((TaskResponse::Tasks(tasks), None));
    }
    let project_id = request.project_id.ok_or_else(|| {
        TaskError::new(
            TaskErrorCode::InvalidInput,
            "A task action must name its project.",
        )
    })?;
    let project = state
        .projects
        .values()
        .find(|p| p.id == project_id && p.archived_at.is_none())
        .cloned()
        .ok_or_else(|| TaskError::new(TaskErrorCode::NotFound, "Project not found."))?;
    if let TaskOperation::CreateBacklog { draft } | TaskOperation::Create { draft } | TaskOperation::CreateIdentified { draft, .. } = &request.operation {
        let order = state
            .tasks
            .values()
            .map(|t| t.order_key)
            .max()
            .unwrap_or(0)
            .saturating_add(1024);
        let mut task = if matches!(request.operation, TaskOperation::CreateBacklog { .. }) {
            new_backlog_task(
                project_id, draft.clone(), order, project.is_remote() && !state.remote_runtime,
            )?
        } else {
            Task::new(project_id, draft.clone(), order)?
        };
        if let TaskOperation::CreateIdentified { task_id, coordinator_group, continue_agent_id, .. } = &request.operation {
            if state.tasks.contains_key(task_id) { return Err(TaskError::new(TaskErrorCode::IdempotencyConflict, "Task identity already exists")); }
            task.id = *task_id;
            task.coordinator_group = *coordinator_group;
            task.continue_agent_id = *continue_agent_id;
            if coordinator_group.is_some() { task.creator = TaskActor::Ditchmaster; }
        }
        if let TaskOperation::CreateIdentified { board_task: Some(incoming), .. } = &request.operation {
            incoming.acceptance.config.validate().map_err(|e| TaskError::new(TaskErrorCode::InvalidInput, e))?;
            if incoming.id != task.id || incoming.project_id != project_id
                || incoming.title != draft.title || incoming.description != draft.description
                || incoming.acceptance_criteria != draft.acceptance_criteria || incoming.skills != draft.skills
                || incoming.priority != draft.priority || incoming.coordinator_group != task.coordinator_group
                || incoming.continue_agent_id != task.continue_agent_id
                || !incoming.remote_pending
                || incoming.column() != TaskColumn::Todo || incoming.condition != TaskCondition::Idle
                || incoming.archived || incoming.assigned_agent_id.is_some()
                || !incoming.acceptance.attempts.is_empty() || !incoming.acceptance.submissions.is_empty()
                || incoming.acceptance.current_submission.is_some() || incoming.revision == 0
                || incoming.acceptance.config.criteria.iter().any(|c| !matches!(c.kind, ditch_core::CriterionKind::Human))
            {
                return Err(TaskError::new(TaskErrorCode::InvalidInput, "Only a fresh, approved board task with human criteria can be materialized"));
            }
            task = *incoming.clone();
            task.remote_pending = false;
        }
        for binding in task.skills.iter_mut().filter(|_| !matches!(request.operation, TaskOperation::CreateIdentified { board_task: Some(_), .. })) {
            binding.origin = TaskActor::User;
            binding.reason = None;
            binding.created_at = Utc::now();
        }
        let audit = task.audit(TaskActor::User, "create", None, None);
        let response = TaskResponse::Changed(task.clone());
        let changes = vec![(task, audit)];
        state
            .store
            .save_task_changes(&changes, Some((request, &response)), None)
            .map_err(storage)?;
        state.publish_tasks(changes);
        return Ok((response, None));
    }
    let (task_id, expected) = match &request.operation {
        TaskOperation::Get { task_id } => (*task_id, None),
        TaskOperation::Update {
            task_id,
            expected_revision,
            ..
        }
        | TaskOperation::Transition {
            task_id,
            expected_revision,
            ..
        }
        | TaskOperation::Move {
            task_id,
            expected_revision,
            ..
        }
        | TaskOperation::Start {
            task_id,
            expected_revision,
            ..
        }
        | TaskOperation::Link {
            task_id,
            expected_revision,
            ..
        }
        | TaskOperation::Delete {
            task_id,
            expected_revision,
        } => (*task_id, Some(*expected_revision)),
        _ => unreachable!(),
    };
    let task = state
        .tasks
        .get(&task_id)
        .filter(|t| t.project_id == project_id)
        .cloned()
        .ok_or_else(|| {
            TaskError::new(TaskErrorCode::NotFound, "Task not found in this project.")
        })?;
    if let Some(expected) = expected {
        task.check_revision(expected)?;
    }
    if matches!(request.operation, TaskOperation::Get { .. }) {
        return Ok((
            TaskResponse::Detail(state.store.task_detail(&task).map_err(storage)?),
            None,
        ));
    }
    let live = state.task_live(&task);
    if live {
        return Err(TaskError::new(
            TaskErrorCode::AgentBusy,
            "Stop the active task agent before changing this task.",
        ));
    }
    let mut next = task.clone();
    let mut changes = Vec::new();
    let mut linked = None;
    let mut start = None;
    if matches!(&request.operation, TaskOperation::Start { .. } | TaskOperation::Link { .. }
        | TaskOperation::Transition { action: TaskAction::Start, .. }) {
        edition::board_admit(&mut state, &task)
            .map_err(|e| TaskError::new(TaskErrorCode::InvalidInput, e))?;
    }
    let audit = match &request.operation {
        TaskOperation::Update { draft, .. } => {
            draft.validate()?;
            if task.archived || task.column() == TaskColumn::Done {
                return Err(TaskError::new(
                    TaskErrorCode::IllegalTransition,
                    "Reopen the task before editing it.",
                ));
            }
            // Editing review requirements invalidates its current review eligibility.
            if task.column() == TaskColumn::InReview {
                return Err(TaskError::new(
                    TaskErrorCode::IllegalTransition,
                    "Request Changes before editing a review submission.",
                ));
            }
            next.skills = draft.skills.clone();
            for binding in &mut next.skills {
                binding.origin = TaskActor::User;
                binding.reason = None;
                binding.created_at = Utc::now();
            }
            next.title = draft.title.trim().into();
            next.description = draft.description.clone();
            next.issue_kind = draft.issue_kind;
            next.acceptance_criteria = draft.acceptance_criteria.clone();
            next.priority = draft.priority;
            next.touch();
            next.audit(TaskActor::User, "update", Some(task.column()), None)
        }
        TaskOperation::Transition { action, .. } => {
            let (value, audit) = task.transition(action, TaskActor::User, task.revision, false)?;
            next = value;
            audit
        }
        TaskOperation::Move {
            column, before_id, ..
        } => {
            if task.archived {
                return Err(TaskError::new(
                    TaskErrorCode::IllegalTransition,
                    "Reopen this task before moving it.",
                ));
            }
            let audit = if *column == task.column() {
                next.touch();
                next.audit(TaskActor::User, "reorder", Some(task.column()), None)
            } else {
                // Review and acceptance always use their explicit, evidence-bearing actions.
                let action = match (task.column(), column) {
                    (TaskColumn::Backlog, TaskColumn::Todo) => TaskAction::Prioritize,
                    (TaskColumn::Todo, TaskColumn::Backlog) => TaskAction::ReturnToBacklog,
                    (TaskColumn::Todo, TaskColumn::InProgress) => return Err(TaskError::new(
                        TaskErrorCode::IllegalTransition, "Use Run selected or Start Task Agent to begin execution.")) ,
                    (TaskColumn::InProgress, TaskColumn::Todo) => TaskAction::ReturnToTodo {
                        reason: "Moved back to Todo by user".into(),
                    },
                    _ => {
                        return Err(TaskError::new(
                            TaskErrorCode::IllegalTransition,
                            "Use Submit for Review, Request Changes, Accept, or Reopen for this move.",
                        ));
                    }
                };
                let (value, audit) =
                    task.transition(&action, TaskActor::User, task.revision, false)?;
                next = value;
                audit
            };
            let mut siblings: Vec<_> = state
                .tasks
                .values()
                .filter(|t| {
                    t.id != task.id
                        && t.project_id == project_id
                        && t.column() == *column
                        && !t.archived
                })
                .cloned()
                .collect();
            siblings.sort_by_key(|t| (t.order_key, t.id.0));
            let index = if let Some(before) = before_id {
                siblings
                    .iter()
                    .position(|t| t.id == *before)
                    .ok_or_else(|| {
                        TaskError::new(
                            TaskErrorCode::RevisionConflict,
                            "The destination card moved. Refresh the board.",
                        )
                    })?
            } else {
                siblings.len()
            };
            // Fixed-point fractional keys; rebalance only when there is no insertion gap.
            let low = if index == 0 {
                0
            } else {
                siblings[index - 1].order_key
            };
            let high = siblings
                .get(index)
                .map(|t| t.order_key)
                .unwrap_or(low.saturating_add(2048));
            if high > low.saturating_add(1) {
                next.order_key = low + (high - low) / 2;
            } else {
                siblings.insert(index, next.clone());
                for (i, mut sibling) in siblings.into_iter().enumerate() {
                    sibling.order_key = (i as i64 + 1) * 1024;
                    if sibling.id == next.id {
                        next.order_key = sibling.order_key;
                    } else {
                        sibling.touch();
                        let audit = sibling.audit(
                            TaskActor::Daemon,
                            "rebalance",
                            Some(sibling.column()),
                            None,
                        );
                        changes.push((sibling, audit));
                    }
                }
            }
            audit
        }
        TaskOperation::Start {
            execution_profile, ..
        } => {
            let (value, mut audit) =
                task.transition(&TaskAction::Start, TaskActor::User, task.revision, false)?;
            next = value;
            state.continuation_thread(&task, execution_profile)
                .map_err(|e| TaskError::new(TaskErrorCode::InvalidInput, e))?;
            next.assigned_agent_id = Some(task.continue_agent_id.unwrap_or_default());
            audit.agent_id = next.assigned_agent_id;
            next.condition = TaskCondition::Queued;
            start = Some((next.clone(), project.clone(), execution_profile.clone()));
            audit
        }
        TaskOperation::Link { agent_id, .. } => {
            let record = state
                .agents
                .get(agent_id)
                .ok_or_else(|| TaskError::new(TaskErrorCode::NotFound, "Agent not found."))?;
            if record.run.project_id != project_id
                || record.run.task_id.is_some()
                || record.run.can_stop
                || matches!(
                    record.run.state,
                    AgentState::Starting
                        | AgentState::Working
                        | AgentState::AwaitingApproval
                        | AgentState::Stopping
                )
                || state.children.contains_key(agent_id)
                || state.writer_leases.contains_key(agent_id)
            {
                return Err(TaskError::new(
                    TaskErrorCode::AgentBusy,
                    "Choose an unlinked idle agent in this project.",
                ));
            }
            let (value, _) =
                task.transition(&TaskAction::Start, TaskActor::User, task.revision, false)?;
            next = value;
            if task.coordinator_group != record.run.coordinator_group {
                return Err(TaskError::new(TaskErrorCode::InvalidInput, "Task and agent ownership must match"));
            }
            next.assigned_agent_id = Some(*agent_id);
            let mut run = record.run.clone();
            run.task_id = Some(task.id);
            linked = Some(run);
            next.audit(TaskActor::User, "link", Some(task.column()), None)
        }
        TaskOperation::Delete { .. } => {
            state
                .store
                .delete_draft_task(&task, request)
                .map_err(|e| TaskError::new(TaskErrorCode::HasHistory, e.to_string()))?;
            state.tasks.remove(&task.id);
            state.broadcast(ServerEvent::TaskDeleted {
                task_id: task.id,
                project_id,
            });
            return Ok((TaskResponse::Deleted(task.id), None));
        }
        _ => unreachable!(),
    };
    if task.execution_queue.is_some() && next.column() == TaskColumn::Todo {
        // Returning to Todo unlocks selection but keeps the last real conversation.
        let selected = task.execution_queue.as_ref().and_then(|q| q.agent_id)
            .or(task.continue_agent_id).or(task.assigned_agent_id)
            .filter(|id| state.agents.contains_key(id));
        next.continue_agent_id = selected;
        next.assigned_agent_id = selected;
        next.execution_queue = None;
        next.condition = TaskCondition::Idle;
        next.last_reason = None;
    } else if task.waiting_in_queue() && next.column() != TaskColumn::InProgress {
        next.execution_queue = None;
        next.condition = TaskCondition::Idle;
        next.last_reason = None;
    }
    let planning = if task.column() == TaskColumn::Backlog && next.column() == TaskColumn::Todo {
        prepare_automatic_task_plan(&state, &project, &mut next)
    } else {
        None
    };
    let response = TaskResponse::Changed(next.clone());
    changes.push((next.clone(), audit));
    state
        .store
        .save_task_changes(&changes, Some((request, &response)), linked.as_ref())
        .map_err(storage)?;
    if let Some(run) = linked {
        if let Some(record) = state.agents.get_mut(&run.id) {
            record.run = run.clone();
        }
        state.broadcast(ServerEvent::AgentChanged(run));
    }
    state.publish_tasks(changes);
    if next.column() == TaskColumn::InReview {
        state.task_attention(&next);
    }
    drop(state);
    if let Some(launch) = planning {
        launch_task_plan(runtime, project_id, task_id, launch);
    }
    Ok((response, start))
}

/// Transport failure after a remote launch is ambiguous. Keep the reservation
/// until a subsequent authoritative host snapshot confirms no writer is active.
fn remote_writer_request(
    state: &Arc<Mutex<RuntimeState>>,
    project: &Project,
    request: ClientRequest,
) -> ServerResponse {
    let owner = match &request {
        ClientRequest::PromptRemoteCodexAppServerAgent { agent_id, .. } => *agent_id,
        _ => AgentId::new(),
    };
    let group = {
        let locked = state.lock().unwrap();
        match &request {
            ClientRequest::TaskRequest(r) => {
                let id = match &r.operation {
                    TaskOperation::Start { task_id, .. } | TaskOperation::Revalidate { task_id, .. }
                    | TaskOperation::Transition { task_id, .. } => Some(task_id), _ => None,
                };
                id.and_then(|id| locked.tasks.get(id)).and_then(|t| t.coordinator_group)
            }
            ClientRequest::PromptRemoteCodexAppServerAgent { agent_id, .. } => {
                if locked.agents.get(agent_id).is_some_and(|a| a.run.can_stop) || locked.writer_leases.contains_key(agent_id) {
                    return protocol_error("workspace_busy", "This agent is still active");
                }
                locked.agent_coordinator_group(*agent_id)
            }
            _ => None,
        }
    };
    let intent = if matches!(&request, ClientRequest::PromptRemoteCodexAppServerAgent { .. }) {
        WriterAdmission::DirectPrompt
    } else {
        WriterAdmission::TaskLaunch
    };
    let guard = match WriterGuard::acquire_with_intent(state, owner, project, &AgentExecutionProfile::default(), group, intent)
    {
        Ok(guard) => guard,
        Err(e) => return protocol_error("workspace_busy", e),
    };
    let alias = ssh_remote::remote_alias(project).expect("remote project");
    let connections = state
        .lock()
        .expect("runtime lock poisoned")
        .remote_connections
        .clone();
    match connections.request(alias, request) {
        Ok(response) => {
            match &response {
                ServerResponse::AgentStarted(run) if run.can_stop => guard.retain_as(run.id),
                ServerResponse::TaskResponse(TaskResponse::Changed(task))
                    if matches!(
                        task.condition,
                        TaskCondition::Queued
                            | TaskCondition::Running
                            | TaskCondition::AwaitingApproval
                    ) =>
                {
                    if let Some(id) = task.assigned_agent_id {
                        guard.retain_as(id);
                    }
                }
                ServerResponse::Error(error) if matches!(error.code.as_str(), "operation_outcome_unknown" | "remote_unavailable") => {
                    state.lock().unwrap().remote_write_uncertain.insert(owner, alias.into());
                    guard.retain();
                }
                ServerResponse::Accepted => {
                    state
                        .lock()
                        .expect("runtime lock poisoned")
                        .remote_write_uncertain
                        .insert(owner, alias.into());
                    guard.retain();
                }
                _ => {}
            }
            response
        }
        Err(error) => {
            state
                .lock()
                .expect("runtime lock poisoned")
                .remote_write_uncertain
                .insert(owner, alias.into());
            guard.retain();
            protocol_error(
                "remote_unavailable",
                format!(
                    "Remote writer ownership is being reconciled; refresh before retrying: {error}"
                ),
            )
        }
    }
}
