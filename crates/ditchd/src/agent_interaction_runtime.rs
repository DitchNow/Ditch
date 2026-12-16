// Shared local/SSH interaction lifecycle. Included in the single runtime authority.

fn respond_permission_for_target(
    state: Arc<Mutex<RuntimeState>>,
    request_id: uuid::Uuid,
    decision: codex_app_server::PermissionDecision,
) -> ServerResponse {
    let remote = {
        let state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        // Check before remote forwarding as well as local dispatch: a question
        // must never grant scope, including on an older execution host.
        if state
            .pending_permissions
            .get(&request_id)
            .is_some_and(|request| {
                request.action == ditch_core::PermissionActionKind::AnswerQuestion
                    || !request.questions.is_empty()
            })
        {
            return protocol_error(
                "invalid_answers",
                "This request needs answers, not an approval",
            );
        }
        state
            .remote_permission_hosts
            .get(&request_id)
            .cloned()
            .map(|alias| (alias, state.remote_connections.clone()))
    };
    if let Some((alias, connections)) = remote {
        let request = match decision {
            codex_app_server::PermissionDecision::ApproveOnce => {
                ClientRequest::ApprovePermission { request_id }
            }
            codex_app_server::PermissionDecision::ApproveForSession => {
                ClientRequest::ApprovePermissionForSession { request_id }
            }
            codex_app_server::PermissionDecision::Deny => ClientRequest::DenyPermission {
                request_id,
                reason: "Denied by user".to_owned(),
            },
        };
        return match connections.request(&alias, request) {
            Ok(response) => response,
            Err(error) => protocol_error("remote_unavailable", error.to_string()),
        };
    }

    let (agent_id, control, run_id) = {
        let state = state
            .lock()
            .expect("runtime state lock should not be poisoned");
        let Some(agent_id) = state.app_server_permission_agents.get(&request_id).copied() else {
            return protocol_error("permission_not_found", "approval request expired");
        };
        let Some(control) = state.app_server_turns.get(&agent_id).cloned() else {
            return protocol_error("permission_not_found", "Codex turn is no longer active");
        };
        let run_id = state.children.get(&agent_id).map(|child| child.run_id);
        (agent_id, control, run_id)
    };
    if decision != codex_app_server::PermissionDecision::Deny {
        let mut locked = state.lock().unwrap();
        let Some(mut lease) = locked.writer_leases.get(&agent_id).cloned() else {
            return protocol_error("workspace_busy", "Writer reservation is missing");
        };
        // Record the expanded scope without excluding independent agents.
        if !lease.unconfined {
            lease.unconfined = true;
            if let Err(error) = locked.store.update_writer_lease(agent_id, &lease) {
                return protocol_error("writer_store_failed", error.to_string());
            }
            locked.writer_leases.insert(agent_id, lease);
        }
    }
    {
        let mut locked = state.lock().unwrap();
        let task_id = locked.agents.get(&agent_id).and_then(|r| r.run.task_id);
        if let Some(task_id) = task_id {
            if decision == codex_app_server::PermissionDecision::Deny
                && let Some(control) = locked.acceptance_controls.get(&task_id)
            {
                control.cancel.store(true, Ordering::Release);
                let _ = control.wake.send(());
            }
            if let Some(mut task) = locked.tasks.get(&task_id).cloned()
                && let Some(attempt) = task
                    .acceptance
                    .attempts
                    .last_mut()
                    .filter(|a| a.result.active())
            {
                attempt
                    .approvals
                    .push(format!("{:?}: {}", decision, request_id));
                let _ = acceptance_save(&mut locked, task, "attempt_approval");
            }
        }
    }
    let response = control.respond(request_id, decision);
    if control.response_pending(request_id) {
        mark_interaction_response(&state, agent_id, run_id, request_id, response.is_err());
    }
    if let Err(error) = response {
        return protocol_error("permission_response_failed", error.to_string());
    }
    if decision == codex_app_server::PermissionDecision::Deny {
        let _ = control.interrupt();
    }
    ServerResponse::Accepted
}

fn mark_interaction_response(
    state: &Arc<Mutex<RuntimeState>>,
    agent_id: AgentId,
    run_id: Option<Uuid>,
    request_id: Uuid,
    uncertain: bool,
) {
    let mut state = state.lock().unwrap();
    if state.children.get(&agent_id).map(|child| child.run_id) != run_id
        || !state.pending_permissions.contains_key(&request_id)
    {
        return;
    }
    if let Some(request) = state.pending_permissions.get_mut(&request_id) {
        request.response_pending = true;
        let request = request.clone();
        state.broadcast(ServerEvent::PermissionRequested(request));
    }
    if let Some(record) = state.agents.get_mut(&agent_id) {
        record.run.last_visible_action = Some(
            if uncertain {
                "Response delivery uncertain; waiting for Codex confirmation"
            } else {
                "Response recorded; waiting for Codex confirmation"
            }
            .into(),
        );
        record.run.updated_at = Utc::now();
        let run = record.run.clone();
        state.persist_agent(agent_id);
        state.broadcast(ServerEvent::AgentChanged(run));
    }
}

fn resolve_permission_attention(state: &mut RuntimeState, id: uuid::Uuid) {
    state.attention.retain(|item| item.id != id);
    let _ = state.store.dismiss_attention(id);
    state.broadcast(ServerEvent::PermissionResolved { request_id: id });
    state.broadcast(ServerEvent::AttentionDismissed { attention_id: id });
}

fn clear_agent_permissions(state: &mut RuntimeState, agent_id: AgentId) {
    let ids = state
        .pending_permissions
        .values()
        .filter(|request| request.agent_id == Some(agent_id))
        .map(|request| request.id)
        .collect::<Vec<_>>();
    for id in ids {
        state.app_server_permission_agents.remove(&id);
        state.pending_permissions.remove(&id);
        resolve_permission_attention(state, id);
    }
}

fn answer_agent_questions(
    state: Arc<Mutex<RuntimeState>>,
    request_id: Uuid,
    answers: std::collections::BTreeMap<String, Vec<String>>,
) -> ServerResponse {
    let remote = {
        let guard = state.lock().unwrap();
        guard
            .remote_permission_hosts
            .get(&request_id)
            .cloned()
            .map(|alias| (alias, guard.remote_connections.clone()))
    };
    if let Some((alias, connections)) = remote {
        return connections
            .request(
                &alias,
                ClientRequest::AnswerAgentQuestions {
                    request_id,
                    answers,
                },
            )
            .unwrap_or_else(|error| protocol_error("remote_unavailable", error.to_string()));
    }
    let (agent_id, control, run_id) = {
        let guard = state.lock().unwrap();
        let Some(agent_id) = guard.app_server_permission_agents.get(&request_id).copied() else {
            return protocol_error("permission_not_found", "Question expired");
        };
        let Some(control) = guard.app_server_turns.get(&agent_id).cloned() else {
            return protocol_error("permission_not_found", "Turn ended");
        };
        (
            agent_id,
            control,
            guard.children.get(&agent_id).map(|child| child.run_id),
        )
    };
    let response = control.answer(request_id, answers);
    if control.response_pending(request_id) {
        mark_interaction_response(&state, agent_id, run_id, request_id, response.is_err());
    }
    if let Err(error) = response {
        let code = match error.kind() {
            io::ErrorKind::InvalidInput => "invalid_answers",
            io::ErrorKind::NotFound => "permission_not_found",
            _ => "permission_response_failed",
        };
        return protocol_error(code, error.to_string());
    }

    ServerResponse::Accepted
}
