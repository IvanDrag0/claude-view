//! Agent state from Claude Code's own session file, `{config_dir}/sessions/{pid}.json`.
//!
//! Hooks say which tool runs and which question is open, but some changes send
//! no hook (Esc, an answered permission prompt) and a hook can be lost. The file
//! corrects the state then. Pure functions, no IO.

use claude_view_core::session_files::ActiveSession;

use crate::live::state::{
    status_from_agent_state, AgentState, AgentStateGroup, HookFields, SessionStatus,
};

/// How long a hook's state stands against an older line in the session file.
const HOOK_GRACE_MS: i64 = 10_000;

/// The state the session file calls for, or `None` when the current one stands.
///
/// The newer of hook and file wins. A file older than the hook can only end a
/// state (`idle`, `waiting`), and only after [`HOOK_GRACE_MS`].
pub fn state_from_session_file(
    hook: &HookFields,
    file: &ActiveSession,
    now_ms: i64,
) -> Option<AgentState> {
    let current = &hook.agent_state;
    if current.state == "session_ended" || hook.pid.is_some_and(|pid| pid != file.pid) {
        return None;
    }
    let from_file = mapped_state(file)?;
    if current.state == "unknown" {
        return Some(from_file);
    }

    let is_prompt = matches!(
        current.state.as_str(),
        "needs_permission" | "awaiting_input" | "awaiting_approval" | "waiting_mcp_input"
    );
    let is_busy = from_file.group == AgentStateGroup::Autonomous;
    let agrees = if is_busy {
        current.group == AgentStateGroup::Autonomous
    } else {
        current.group == AgentStateGroup::NeedsYou && is_prompt == (from_file.state != "idle")
    };
    if agrees {
        return None;
    }

    let file_is_newer = file
        .status_updated_at
        .is_some_and(|at| at > hook.agent_state_set_at);
    let ends_old_state = !is_busy && now_ms - hook.agent_state_set_at >= HOOK_GRACE_MS;
    (file_is_newer || ends_old_state).then_some(from_file)
}

/// Apply the session file to the hook fields. Returns the new status on a change.
pub fn apply_session_file(
    hook: &mut HookFields,
    file: &ActiveSession,
    now_ms: i64,
) -> Option<SessionStatus> {
    let state = state_from_session_file(hook, file, now_ms)?;
    if state.state == "idle" {
        hook.current_turn_started_at = None;
    }
    hook.current_activity = state.label.clone();
    hook.agent_state_set_at = file.status_updated_at.unwrap_or(now_ms);
    hook.agent_state = state;
    Some(status_from_agent_state(&hook.agent_state))
}

fn mapped_state(file: &ActiveSession) -> Option<AgentState> {
    let (group, state, label) = match (file.status.as_deref()?, file.waiting_for.as_deref()) {
        ("busy", _) => (
            AgentStateGroup::Autonomous,
            "thinking",
            "Working...".to_string(),
        ),
        // "shell": the turn is over and a background command still runs.
        ("idle" | "shell", _) => (
            AgentStateGroup::NeedsYou,
            "idle",
            "Waiting for your next prompt".to_string(),
        ),
        ("waiting", Some("permission prompt")) => (
            AgentStateGroup::NeedsYou,
            "needs_permission",
            "Needs permission".to_string(),
        ),
        ("waiting", waiting_for) => (
            AgentStateGroup::NeedsYou,
            "awaiting_input",
            waiting_for.map_or_else(
                || "Waiting for your input".to_string(),
                |what| format!("Waiting: {what}"),
            ),
        ),
        _ => return None,
    };
    Some(AgentState {
        group,
        state: state.into(),
        label,
        context: None,
    })
}
