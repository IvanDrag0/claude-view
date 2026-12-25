//! Consumer for sessions directory lifecycle events.
//!
//! Receives Born/Exited/Crashed events from the sessions_watcher and
//! enriches LiveSession with kind/entrypoint data, or marks sessions dead.

use std::sync::Arc;

use tokio::sync::mpsc;
use tracing::info;

use claude_view_core::session_files::ActiveSession;

use crate::live::mutation::apply_session_file::state_from_session_file;
use crate::live::sessions_watcher::SessionLifecycleEvent;

use super::helpers::unix_now_ms;
use super::LiveSessionManager;

impl LiveSessionManager {
    /// Spawn the sessions lifecycle event consumer.
    ///
    /// Processes Born/Exited/Crashed events from the sessions directory watcher.
    /// - Born: creates the session (if new) and annotates tmux ownership by
    ///   matching the PID to tmux panes, or enriches an existing one and corrects
    ///   its agent state.
    /// - Exited: triggers session reaping (same path as kqueue death).
    /// - Crashed: same as Exited but for sessions whose PID died without cleanup.
    pub(super) fn spawn_sessions_lifecycle_consumer(
        self: &Arc<Self>,
        mut rx: mpsc::Receiver<SessionLifecycleEvent>,
    ) {
        let manager = self.clone();

        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                match event {
                    SessionLifecycleEvent::Born { pid, session } => {
                        // Resolve Born waiter if create_session() is waiting for this PID.
                        {
                            let mut waiters = manager.born_waiters.lock().unwrap();
                            if let Some(tx) = waiters.remove(&pid) {
                                let _ = tx.send(session.session_id.clone());
                            }
                        }

                        let session_id = session.session_id.clone();

                        // Check if UUID already exists as a primary key.
                        let exists = {
                            let sessions = manager.sessions.read().await;
                            sessions.contains_key(&session_id)
                        };

                        if exists {
                            // Enrich existing — kind/entrypoint are display-only
                            // metadata. No SSE broadcast needed: the session was
                            // already broadcast when created, and these fields
                            // will be included in the next SessionUpdated event.
                            {
                                let mut sessions = manager.sessions.write().await;
                                if let Some(live) = sessions.get_mut(&session_id) {
                                    live.session_kind = Some(session.kind.clone());
                                    live.entrypoint = Some(session.entrypoint.clone());
                                    if live.hook.pid.is_none() {
                                        live.hook.pid = Some(pid);
                                    }
                                }
                            }
                            manager.correct_from_session_file(session).await;
                        } else {
                            // Also check secondary index — UUID might already
                            // be linked to an existing entry (e.g. from a prior
                            // Born that was processed as a Modify event).
                            let already_linked = {
                                let idx = manager.claude_session_id_index.read().await;
                                idx.contains_key(&session_id)
                            };

                            if !already_linked {
                                info!(
                                    pid = pid,
                                    session_id = %session.session_id,
                                    kind = %session.kind,
                                    entrypoint = %session.entrypoint,
                                    "sessions_watcher: new session born"
                                );

                                // Route through coordinator — single creation path.
                                manager.handle_session_birth(session, pid).await;

                                // Annotate tmux ownership: check if this PID
                                // matches any tmux pane and set ownership.tmux.
                                manager.annotate_tmux_ownership(&session_id, pid).await;
                            }
                        }

                        // Register PID with death watcher.
                        manager._death_watcher.watch(pid, session_id).await;
                    }

                    SessionLifecycleEvent::Exited { pid } => {
                        info!(pid = pid, "sessions_watcher: session process exited");

                        // Find the session with this PID and reap it
                        let session_id = {
                            let sessions = manager.sessions.read().await;
                            sessions
                                .iter()
                                .find(|(_, s)| {
                                    s.hook.pid == Some(pid)
                                        && s.status != crate::live::state::SessionStatus::Done
                                })
                                .map(|(id, _)| id.clone())
                        };

                        if let Some(id) = session_id {
                            manager.reap_session(&id).await;
                        }
                    }

                    SessionLifecycleEvent::Crashed { pid, session_id } => {
                        info!(
                            pid = pid,
                            session_id = %session_id,
                            "sessions_watcher: crashed session detected"
                        );

                        // Same treatment as Exited — reap by session ID
                        let has_session = {
                            let sessions = manager.sessions.read().await;
                            sessions.contains_key(&session_id)
                        };

                        if has_session {
                            manager.reap_session(&session_id).await;
                        }
                    }
                }
            }
        });
    }

    /// Correct a known session's agent state from its session file.
    ///
    /// Sends nothing when the current state stands. The coordinator applies the
    /// rule again under the write lock, so a hook that arrives in between wins.
    pub(super) async fn correct_from_session_file(self: &Arc<Self>, file: ActiveSession) {
        let changes = {
            let sessions = self.sessions.read().await;
            sessions.get(&file.session_id).is_some_and(|live| {
                state_from_session_file(&live.hook, &file, unix_now_ms()).is_some()
            })
        };
        if changes {
            let pid = file.pid;
            self.handle_session_birth(file, pid).await;
        }
    }

    /// Set tmux ownership on a session by matching PID → tmux pane.
    ///
    /// Called after handle_session_birth() creates a UUID-keyed session.
    /// Checks all registered tmux sessions to see if this PID belongs
    /// to one of their panes, and if so, sets ownership.tmux + broadcasts.
    async fn annotate_tmux_ownership(self: &Arc<Self>, session_id: &str, pid: u32) {
        let tmux_names = self.tmux_index.list().await;
        let mut matched_name = None;

        for name in &tmux_names {
            if self.tmux.pane_pid(name) == Some(pid) {
                matched_name = Some(name.clone());
                break;
            }
        }

        let Some(tmux_name) = matched_name else {
            return;
        };

        // Set tmux ownership on the session and broadcast.
        let mut sessions = self.sessions.write().await;
        if let Some(live) = sessions.get_mut(session_id) {
            let ownership = live.ownership.get_or_insert_with(Default::default);
            ownership.tmux = Some(claude_view_types::TmuxBinding {
                cli_session_id: tmux_name.clone(),
            });

            let _ = self
                .tx
                .send(crate::live::state::SessionEvent::SessionUpsert {
                    session: live.clone(),
                });

            info!(
                session_id = %session_id,
                tmux_name = %tmux_name,
                pid = pid,
                "Annotated tmux ownership on Born session"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::mpsc;

    use super::super::reaper::tests::{make_dead_session, make_test_manager};
    use crate::live::mutation::types::{LifecycleEvent, SessionMutation};
    use crate::live::sessions_watcher::SessionLifecycleEvent;
    use crate::live::state::{
        AgentState, AgentStateGroup, LiveSession, SessionEvent, SessionStatus,
    };

    /// Put a session in `state` through a hook, then report a newer session file
    /// with `file_status`. Returns the session the clients are sent.
    async fn session_after_file(
        group: AgentStateGroup,
        state: &str,
        file_status: &str,
    ) -> LiveSession {
        let (manager, mut rx, _snap_rx) = make_test_manager().await;
        let pid = std::process::id();
        manager
            .sessions
            .write()
            .await
            .insert("s1".into(), make_dead_session("s1", pid, ""));
        manager
            .coordinator
            .handle(
                &manager.mutation_context(&manager),
                "s1",
                SessionMutation::Lifecycle(LifecycleEvent::StateChange {
                    agent_state: AgentState {
                        group,
                        state: state.into(),
                        label: "From the hook".into(),
                        context: None,
                    },
                    event_name: "PreToolUse".into(),
                    pid: Some(pid),
                }),
                Some(pid),
                100,
                None,
                None,
                None,
                None,
            )
            .await;
        rx.recv().await.unwrap();

        let (file_tx, file_rx) = mpsc::channel(1);
        manager.spawn_sessions_lifecycle_consumer(file_rx);
        let newer_ms = jiff::Timestamp::now().as_millisecond() + 1_000;
        let session = serde_json::from_value(serde_json::json!({
            "pid": pid,
            "sessionId": "s1",
            "cwd": "/tmp",
            "status": file_status,
            "statusUpdatedAt": newer_ms,
        }))
        .unwrap();
        file_tx
            .send(SessionLifecycleEvent::Born { pid, session })
            .await
            .unwrap();

        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Ok(SessionEvent::SessionUpsert { session })) => session,
            other => panic!("expected a session update, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn status_file_ends_working_state() {
        for file_status in ["idle", "shell"] {
            let session =
                session_after_file(AgentStateGroup::Autonomous, "acting", file_status).await;

            assert_eq!(session.status, SessionStatus::Paused);
            assert_eq!(session.hook.agent_state.group, AgentStateGroup::NeedsYou);
            assert_eq!(session.hook.agent_state.state, "idle");
            assert_eq!(
                session.hook.agent_state.label,
                "Waiting for your next prompt"
            );
        }
    }

    #[tokio::test]
    async fn status_file_clears_permission_prompt() {
        let session =
            session_after_file(AgentStateGroup::NeedsYou, "needs_permission", "busy").await;

        assert_eq!(session.status, SessionStatus::Working);
        assert_eq!(session.hook.agent_state.group, AgentStateGroup::Autonomous);
    }
}
