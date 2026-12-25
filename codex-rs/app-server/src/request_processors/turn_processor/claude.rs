//! Explicit subscription conversation admission. Never enters audit execution.
use super::*;
#[cfg(target_os = "linux")]
use crate::audex::rpc::{AuditDiscussion, SessionTurn};
#[cfg(target_os = "linux")]
use crate::audex::service::claude::conversation;
use codex_app_server_protocol::{
    ThreadBothParams, ThreadBothResponse, ThreadClaudeParams, ThreadClaudeResponse,
    ThreadItemPayload,
};
use codex_protocol::audex_both::{BothRecord, COMMAND_PREFIX};
use codex_protocol::protocol::ExternalConversationExecution;
use codex_protocol::turn_input::TurnInputSubmission;

/// Standing context rather than a note about one message: unchanged context is
/// sent once, and stays in the conversation when an ordinary turn follows.
const BOTH_NOTICE: &str = "\
An operator message that starts with `/both` goes to you and to Claude separately. In that turn, \
answer the question yourself as you would any other message, ignoring the command and its \
options. Claude's reply isn't available to you while you answer: don't wait for it, look for it \
or guess at it. When both of you have finished, it is added to this conversation for later turns, \
and the operator sees both replies or a summary of them.";

impl TurnRequestProcessor {
    pub(crate) async fn thread_claude(
        &self,
        request_id: &ConnectionRequestId,
        params: ThreadClaudeParams,
        history_reader: ThreadRequestProcessor,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (request_id, params, history_reader);
            return Err(invalid_request(
                "Claude subscription conversation requires the existing Linux client route",
            ));
        }
        #[cfg(target_os = "linux")]
        {
            if params.message.trim().is_empty() {
                return Err(invalid_request(
                    "Usage: /claude [--model MODEL] [--audit RUN_ID] <message>",
                ));
            }
            let (thread_id, thread) = self.load_thread(&params.thread_id).await?;
            self.ensure_direct_input_allowed(request_id, thread.as_ref())
                .await?;
            let claude = self
                .prepare_claude(&thread, params.message, params.model, params.audit.clone())
                .await?;
            let (model, message) = (claude.model.clone(), &claude.message);
            let display = match &params.audit {
                Some(audit) => format!("/claude --model {model} --audit {audit} {message}"),
                None => format!("/claude --model {model} {message}"),
            };
            let request =
                TurnInputRequest::user_input(vec![codex_protocol::user_input::UserInput::Text {
                    text: display,
                    text_elements: Vec::new(),
                }])
                .on_start(TurnStartOptions {
                    turn_trigger: Some("claude_conversation".into()),
                    ..Default::default()
                });
            let (execution, core) = claude.execution(/*both_question*/ None);
            let submission = thread
                .start_external_conversation(request, execution)
                .await
                .map_err(|e| internal_error(e.to_string()))?;
            let TurnInputSubmission::Started { turn_id, .. } = submission else {
                return Err(invalid_request(
                    "Claude conversation requires an idle thread; finish or cancel the current turn first",
                ));
            };
            claude.run(core, thread, thread_id, turn_id.clone(), history_reader);
            Ok(Some(ThreadClaudeResponse { turn_id, model }.into()))
        }
    }

    /// Codex takes an ordinary turn while Claude answers the same message on the
    /// `thread/claude` route. Core keeps each reply from the other until both settle.
    pub(crate) async fn thread_both(
        &self,
        request_id: ConnectionRequestId,
        params: ThreadBothParams,
        app_server_client_name: Option<String>,
        app_server_client_version: Option<String>,
        history_reader: ThreadRequestProcessor,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (
                request_id,
                params,
                app_server_client_name,
                app_server_client_version,
                history_reader,
            );
            return Err(invalid_request(
                "Claude subscription conversation requires the existing Linux client route",
            ));
        }
        #[cfg(target_os = "linux")]
        {
            let ThreadBothParams {
                mut turn,
                claude_message: message,
                claude_model: model,
                claude_audit: audit,
            } = params;
            let marked = turn.input.iter().any(|input| {
                matches!(input, V2UserInput::Text { text, .. } if text.starts_with(COMMAND_PREFIX))
            });
            if message.trim().is_empty() || !marked {
                return Err(invalid_request(
                    "Usage: /both [--model MODEL] [--audit RUN_ID] <message>",
                ));
            }
            validate_user_input_image_urls(&turn.input)?;
            let (thread_id, thread) = self.load_thread(&turn.thread_id).await?;
            let claude = self.prepare_claude(&thread, message, model, audit).await?;
            turn.additional_context.get_or_insert_default().insert(
                "audex_both".into(),
                AdditionalContextEntry {
                    value: BOTH_NOTICE.into(),
                    kind: AdditionalContextKind::Application,
                    name: None,
                },
            );
            let (execution, core) = claude.execution(Some(claude.message.clone()));
            let response = self
                .turn_start_inner(
                    request_id,
                    turn,
                    app_server_client_name,
                    app_server_client_version,
                    Some(execution),
                )
                .await?;
            let turn_id = response.turn.id.clone();
            claude.run(core, thread, thread_id, turn_id, history_reader);
            Ok(Some(
                ThreadBothResponse {
                    turn: response.turn,
                }
                .into(),
            ))
        }
    }

    /// Resolves the audit's reviewer before admission, so an unusable selection
    /// is reported without starting a turn.
    #[cfg(target_os = "linux")]
    async fn prepare_claude(
        &self,
        thread: &CodexThread,
        message: String,
        model: Option<String>,
        audit: Option<String>,
    ) -> Result<ClaudeTurn, JSONRPCErrorError> {
        if thread.config_snapshot().await.ephemeral {
            return Err(invalid_request(
                "Claude conversation requires a persistent Codex thread",
            ));
        }
        let root = self.config.codex_home.join("audex").to_path_buf();
        let evidence = audit
            .map(|run| {
                let id = uuid::Uuid::parse_str(&run)?;
                let directory = root.join("runs").join(id.to_string());
                let discussion =
                    crate::audex::rpc::audit_discussion(&root, &directory, model.clone())?;
                Ok::<_, anyhow::Error>((directory, discussion))
            })
            .transpose()
            .map_err(|e| invalid_request(format!("Retained audit: {e}")))?;
        let model = match &evidence {
            Some((_, discussion)) => discussion.selection().model.clone(),
            None => conversation::selected_model(&root, model)
                .map_err(|e| invalid_request(e.to_string()))?,
        };
        let attribution = evidence.as_ref().map_or_else(
            || format!("Claude ({model})"),
            |(_, discussion)| discussion.attribution(),
        );
        let session_turn = match &evidence {
            Some((_, AuditDiscussion::Session { attempt, .. })) => Some(
                SessionTurn::acquire(attempt)
                    .map_err(|e| invalid_request(format!("Retained audit: {e:#}")))?,
            ),
            _ => None,
        };
        Ok(ClaudeTurn {
            root,
            message,
            model,
            attribution,
            evidence,
            session_turn,
        })
    }
}

/// Claude's part of one turn, resolved before the turn starts.
#[cfg(target_os = "linux")]
struct ClaudeTurn {
    root: PathBuf,
    message: String,
    model: String,
    attribution: String,
    evidence: Option<(PathBuf, AuditDiscussion)>,
    session_turn: Option<SessionTurn>,
}

/// This end of a turn's [`ExternalConversationExecution`].
#[cfg(target_os = "linux")]
struct CoreTurn {
    started: oneshot::Receiver<()>,
    response: oneshot::Sender<Result<String, String>>,
}

#[cfg(target_os = "linux")]
impl ClaudeTurn {
    fn execution(
        &self,
        both_question: Option<String>,
    ) -> (ExternalConversationExecution, CoreTurn) {
        let (ready, started) = oneshot::channel();
        let (response, result) = oneshot::channel();
        let execution = ExternalConversationExecution {
            attribution: self.attribution.clone(),
            both_question,
            ready,
            response: result,
        };
        (execution, CoreTurn { started, response })
    }

    /// Disconnection does not replay or cancel a daemon-owned turn. Core's
    /// response receiver is the lifetime authority, including explicit interrupt.
    fn run(
        self,
        core: CoreTurn,
        thread: Arc<CodexThread>,
        thread_id: ThreadId,
        turn_id: String,
        history_reader: ThreadRequestProcessor,
    ) {
        let CoreTurn {
            started,
            mut response,
        } = core;
        tokio::spawn(async move {
            let work = async {
                started
                    .await
                    .map_err(|_| anyhow::anyhow!("Claude turn stopped before submission"))?;
                // Preserve M3's post-start hydration: new threads have no durable
                // history until Core starts their first turn.
                let mut turns = if thread.config_snapshot().await.history_mode
                    == codex_protocol::protocol::ThreadHistoryMode::Paginated
                {
                    history_reader
                        .paginated_thread_full_turns(thread_id)
                        .await
                        .map_err(|e| anyhow::anyhow!("{}", e.message))?
                } else {
                    let history = thread.load_history(true).await?;
                    build_legacy_api_turns_from_rollout_items(&history.items)
                };
                turns.retain(|turn| turn.id != turn_id);
                self.answer(turns, thread_id, turn_id).await
            };
            tokio::select! {
                biased;
                _ = response.closed() => {},
                result = work => { let _ = response.send(result.map_err(|e| format!("Claude: {e}"))); }
            }
        });
    }

    async fn answer(
        self,
        turns: Vec<codex_app_server_protocol::Turn>,
        thread_id: ThreadId,
        turn_id: String,
    ) -> anyhow::Result<String> {
        let Self {
            root,
            message,
            model,
            evidence,
            session_turn,
            ..
        } = self;
        match evidence {
            Some((
                directory,
                AuditDiscussion::Session {
                    selection, session, ..
                },
            )) => {
                let Some(mut delivery) = session_turn else {
                    anyhow::bail!("Claude reviewer session was not reserved");
                };
                let thread = thread_id.to_string();
                let (turns, scope) = unseen(turns, delivery.position(&thread));
                let assignment = serde_json::json!({
                    "discussion": visible_discussion(turns, &turn_id),
                    "discussion_scope": scope,
                    "operator_message": message,
                });
                let reply = crate::audex::rpc::claude_resume(
                    &root,
                    &directory,
                    &selection,
                    &session,
                    assignment,
                    delivery.first(),
                )
                .await?;
                // The reply stands either way; a lost position only
                // means the next turn may repeat some dialogue.
                if let Err(error) = delivery.delivered(thread, turn_id) {
                    tracing::warn!("Claude discussion position was not saved: {error:#}");
                }
                Ok(reply)
            }
            Some((directory, AuditDiscussion::Reports { selection, .. })) => {
                let discussion = visible_discussion(turns, &turn_id);
                crate::audex::rpc::claude_conversation(
                    &root, &directory, &selection, discussion, &message,
                )
                .await
            }
            None => {
                conversation::run(&root, &model, visible_discussion(turns, &turn_id), &message)
                    .await
            }
        }
    }
}

fn visible_discussion(
    turns: Vec<codex_app_server_protocol::Turn>,
    current_turn: &str,
) -> serde_json::Value {
    let mut discussion = Vec::new();
    for turn in turns {
        if turn.id == current_turn {
            continue;
        }
        // A Claude turn's operator input is presented as `/claude ...`; its one
        // answer is Claude's, with its attribution heading retained in the text.
        let mut speaker = "codex";
        for item in turn.items {
            match item.payload {
                ThreadItemPayload::UserMessage { content, .. } => {
                    let text = content
                        .into_iter()
                        .filter_map(|input| match input {
                            V2UserInput::Text { text, .. } => Some(text),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    // The native review assignment is Audex scaffolding, not dialogue.
                    if text.starts_with(codex_protocol::turn_input::AUDEX_REVIEW_MARKER) {
                        continue;
                    }
                    if text.starts_with("/claude ") {
                        speaker = "claude";
                    }
                    if !text.is_empty() {
                        discussion.push(serde_json::json!({"speaker":"operator", "text":text}));
                    }
                }
                ThreadItemPayload::AgentMessage { text, .. } => {
                    discussion.push(serde_json::json!({"speaker":speaker, "text":text}));
                }
                // Codex's own reply to a `/both` message is an agent message above.
                ThreadItemPayload::FunctionCallOutput { name, output, .. } => {
                    let Some(record) = BothRecord::from_output(&name, &output) else {
                        continue;
                    };
                    if let Some(text) = record.claude.text() {
                        let text = format!("**{}**\n\n{text}", record.claude_name);
                        discussion.push(serde_json::json!({"speaker":"claude", "text":text}));
                    }
                    if let Some(text) = record.summary {
                        discussion.push(serde_json::json!({
                            "speaker":"codex, summarising both replies for the operator",
                            "text":text,
                        }));
                    }
                }
                _ => {}
            }
        }
    }
    serde_json::Value::Array(discussion)
}

fn is_both(turn: &codex_app_server_protocol::Turn) -> bool {
    turn.items.iter().any(|item| {
        matches!(&item.payload, ThreadItemPayload::UserMessage { content, .. }
        if content.iter().any(|input| {
            matches!(input, V2UserInput::Text { text, .. } if text.starts_with(COMMAND_PREFIX))
        }))
    })
}

/// Drops the turns a resumed session has already received: those up to and
/// including the last turn delivered from this conversation. A missing position
/// is reported to Claude, never guessed.
fn unseen(
    mut turns: Vec<codex_app_server_protocol::Turn>,
    position: Option<&str>,
) -> (Vec<codex_app_server_protocol::Turn>, &'static str) {
    let Some(position) = position else {
        return (
            turns,
            "The complete visible discussion in this Codex conversation before the operator's current message. You have not received it before.",
        );
    };
    match turns.iter().position(|turn| turn.id == position) {
        // Claude answered this turn without seeing Codex's reply to it.
        Some(index) if is_both(&turns[index]) => (
            turns.split_off(index),
            "Only the visible discussion in this Codex conversation since your last reply in it. It starts with the operator message that you and Codex answered separately: that message and your own reply are repeated, and Codex's reply is new to you. You received the earlier discussion with previous messages.",
        ),
        Some(index) => (
            turns.split_off(index + 1),
            "Only the visible discussion in this Codex conversation since your last reply in it. You received the earlier discussion with previous messages.",
        ),
        None => (
            turns,
            "The complete visible discussion in this Codex conversation. Your last reply in it was not found in its history, so some of this may repeat what you have already received.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn visible_discussion_preserves_long_dialogue_and_excludes_internal_items() {
        let mut turns = Vec::new();
        for i in 0..200 {
            turns.push(serde_json::from_value(json!({
                "id":format!("turn-{i}"), "status":"completed", "items":[
                    {"type":"userMessage","id":format!("user-{i}"),"content":[{"type":"text","text":format!("question-{i}"),"text_elements":[]}]},
                    {"type":"agentMessage","id":format!("answer-{i}"),"text":format!("answer-{i}")},
                    {"type":"reasoning","id":format!("private-{i}"),"summary":["PRIVATE_SENTINEL"],"content":["PRIVATE_SENTINEL"]}
                ]
            })).unwrap());
        }
        let discussion = visible_discussion(turns, "turn-199");
        let entries = discussion.as_array().unwrap();
        assert_eq!(entries.len(), 398);
        assert_eq!(entries[0]["text"], "question-0");
        assert_eq!(entries[397]["text"], "answer-198");
        assert!(!discussion.to_string().contains("PRIVATE_SENTINEL"));
    }

    fn turn(id: &str, operator: &str, answer: &str) -> codex_app_server_protocol::Turn {
        serde_json::from_value(json!({
            "id":id, "status":"completed", "items":[
                {"type":"userMessage","id":format!("{id}-user"),"content":[{"type":"text","text":operator,"text_elements":[]}]},
                {"type":"agentMessage","id":format!("{id}-answer"),"text":answer}
            ]
        })).unwrap()
    }

    #[test]
    fn visible_discussion_attributes_speakers_and_omits_review_assignment() {
        let assignment = format!(
            "{}\n\nHIDDEN_ASSIGNMENT_SENTINEL",
            codex_protocol::turn_input::AUDEX_REVIEW_MARKER
        );
        let turns = vec![
            turn("review", &assignment, "Codex review findings"),
            turn(
                "ask",
                "Is the nullptr important?",
                "Codex: it is unimportant",
            ),
            turn(
                "claude",
                "/claude --model m --audit run Do you agree?",
                "**Claude (m) — claude, continuing its audit session**\n\nNo.",
            ),
        ];
        let discussion = visible_discussion(turns, "current");
        assert!(
            !discussion
                .to_string()
                .contains("HIDDEN_ASSIGNMENT_SENTINEL")
        );
        let speakers: Vec<_> = discussion
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["speaker"].as_str().unwrap())
            .collect();
        let expected = ["codex", "operator", "codex", "operator", "claude"];
        assert_eq!(speakers, expected);
    }

    fn ids(turns: &[codex_app_server_protocol::Turn]) -> Vec<&str> {
        turns.iter().map(|turn| turn.id.as_str()).collect()
    }

    #[test]
    fn unseen_turns_follow_the_last_delivery_or_report_a_missing_position() {
        let turns = || {
            ["a", "b", "c"]
                .into_iter()
                .map(|id| turn(id, id, id))
                .collect::<Vec<_>>()
        };
        let (all, scope) = unseen(turns(), None);
        assert_eq!(ids(&all), ["a", "b", "c"]);
        assert!(scope.contains("not received it before"));
        let (since, scope) = unseen(turns(), Some("b"));
        assert_eq!(ids(&since), ["c"]);
        assert!(scope.contains("since your last reply"));
        let (none, _) = unseen(turns(), Some("c"));
        assert!(none.is_empty());
        let (missing, scope) = unseen(turns(), Some("rolled-back"));
        assert_eq!(ids(&missing), ["a", "b", "c"]);
        assert!(scope.contains("was not found"));
    }
}
