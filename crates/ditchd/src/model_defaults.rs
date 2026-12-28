use super::{ProjectId, RuntimeState};
use ditch_core::{ModelChoice, ModelDefaults};

fn key(g: &RuntimeState, project: Option<ProjectId>) -> String {
    format!(
        "model.default.v1:{:?}:{:?}:{project:?}",
        super::edition::model_owner(g),
        g.codex_home
    )
}

pub(super) fn read(g: &RuntimeState, id: Option<ProjectId>) -> Result<ModelDefaults, String> {
    let get = |project| -> Result<Option<ModelChoice>, String> {
        match g
            .store
            .setting(&key(g, project))
            .map_err(|e| e.to_string())?
        {
            None => Ok(None),
            Some(raw) => serde_json::from_str(&raw).map_err(|_| "Review model settings".into()),
        }
    };
    Ok(ModelDefaults {
        global: get(None)?.unwrap_or_default(),
        project: if id.is_some() { get(id)? } else { None },
    })
}

pub(super) fn request(
    g: &mut RuntimeState,
    id: Option<ProjectId>,
    update: Option<ModelChoice>,
    inherit: bool,
) -> Result<ModelDefaults, String> {
    if g.remote_runtime
        || id.is_some_and(|id| !g.projects.values().any(|p| p.id == id && !p.is_remote()))
    {
        return Err("Choose a local project on this Mac".into());
    }
    if inherit && (update.is_some() || id.is_none()) {
        return Err("Only a project can inherit the Ditch default".into());
    }
    if let Some(choice) = &update {
        if choice.model.as_ref().is_some_and(|m| {
            m.is_empty() || m.len() > 128 || m.chars().any(|c| c.is_whitespace() || c.is_control())
        }) {
            return Err("Choose a valid model".into());
        }
        if let Some(endpoint) = choice.endpoint {
            let saved = g
                .store
                .ollama_endpoint(endpoint)
                .map_err(|e| e.to_string())?;
            if !saved.is_some_and(|e| {
                e.enabled && choice.model.as_ref().is_some_and(|m| e.models.contains(m))
            }) {
                return Err("Choose an enabled endpoint and an available model".into());
            }
        }
    }
    if update.is_some() || inherit {
        let key = key(g, id);
        let value = serde_json::to_string(&update).map_err(|e| e.to_string())?;
        g.store
            .set_setting(&key, &value)
            .map_err(|e| e.to_string())?;
    }
    read(g, id)
}
