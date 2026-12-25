//! `/both` from the composer to the settled presentation.
use super::*;
use codex_protocol::audex_both::BothRecord;
use codex_protocol::audex_both::BothReply;
use pretty_assertions::assert_eq;
use tokio::sync::mpsc::UnboundedReceiver;

const QUESTION: &str = "/both Is it safe?";

fn complete(text: &str) -> BothReply {
    BothReply::Complete { text: text.into() }
}

fn record(codex: BothReply, claude: BothReply) -> BothRecord {
    BothRecord {
        codex,
        claude,
        claude_name: "Claude (m)".into(),
        summary: None,
        summary_problem: None,
    }
}

fn record_item(record: Option<&BothRecord>) -> AppServerThreadItemPayload {
    let mut item = serde_json::json!({
        "type":"functionCallOutput", "id":"record", "name":"audex_both", "output":""
    });
    if let Some(record) = record {
        item["output"] = serde_json::to_string(record).unwrap().into();
    }
    serde_json::from_value(item).unwrap()
}

fn start_record(chat: &mut ChatWidget) {
    chat.handle_server_notification(
        ServerNotification::ItemStarted(ItemStartedNotification::new(
            String::new(),
            "turn-1".into(),
            record_item(None),
            /*started_at_ms*/ 0,
        )),
        /*replay_kind*/ None,
    );
}

fn complete_record(chat: &mut ChatWidget, record: &BothRecord) {
    chat.handle_server_notification(
        ServerNotification::ItemCompleted(ItemCompletedNotification::new(
            String::new(),
            "turn-1".into(),
            record_item(Some(record)),
            /*started_at_ms*/ None,
            /*completed_at_ms*/ 0,
        )),
        /*replay_kind*/ None,
    );
}

fn shown(rx: &mut UnboundedReceiver<AppEvent>) -> String {
    drain_insert_history(rx)
        .iter()
        .map(|lines| lines_to_single_string(lines))
        .collect()
}

fn submitted(rx: &mut UnboundedReceiver<AppEvent>) -> Vec<AppCommand> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::CodexOp(op) => Some(op),
            _ => None,
        })
        .collect()
}

/// A running joint turn whose operator message is already on screen.
async fn joint_turn() -> (ChatWidget, UnboundedReceiver<AppEvent>) {
    let (mut chat, mut rx, _) = make_chatwidget_manual(None).await;
    handle_turn_started(&mut chat, "turn-1");
    complete_user_message(&mut chat, "user", QUESTION);
    assert_eq!(shown(&mut rx).matches("Is it safe?").count(), 1);
    (chat, rx)
}

#[tokio::test]
async fn both_sends_one_question_to_both_reviewers_and_shows_it_once() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(None).await;
    chat.codex_op_target = CodexOpTarget::AppEvent;
    chat.thread_id = Some(ThreadId::new());
    let typed = "--model m --audit run Isn't `x` wrong?\n  Check again.";
    chat.dispatch_command_with_args(SlashCommand::Both, typed.into(), vec![]);
    let mut displayed = String::new();
    let mut ops = Vec::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            AppEvent::CodexOp(op) => ops.push(op),
            AppEvent::InsertHistoryCell(cell) => {
                displayed.push_str(&lines_to_single_string(&cell.display_lines(/*width*/ 80)));
            }
            _ => {}
        }
    }
    assert_eq!(displayed.matches("Isn't").count(), 1, "{displayed}");
    let [AppCommand::UserTurn { items, both, .. }] = ops.as_slice() else {
        panic!("expected one submission: {ops:?}");
    };
    assert_eq!(
        items,
        &[UserInput::Text {
            text: format!("/both {typed}"),
            text_elements: vec![],
        }]
    );
    assert_eq!(
        both.as_ref(),
        Some(&crate::claude::Request {
            model: Some("m".into()),
            audit: Some("run".into()),
            no_audit: false,
            message: "Isn't `x` wrong?\n  Check again.".into(),
        })
    );
    assert!(op_rx.try_recv().is_err());

    // The server's echo of the same message adds nothing.
    handle_turn_started(&mut chat, "turn-1");
    complete_user_message(&mut chat, "user", &format!("/both {typed}"));
    assert_eq!(shown(&mut rx), "");
}

#[tokio::test]
async fn an_ordinary_prompt_that_looks_like_the_command_is_not_joint() {
    let (mut chat, mut rx, _) = make_chatwidget_manual(None).await;
    chat.codex_op_target = CodexOpTarget::AppEvent;
    chat.thread_id = Some(ThreadId::new());
    chat.submit_user_message_with_shell_escape_policy(
        UserMessage::from(QUESTION),
        ShellEscapePolicy::Disallow,
    );
    let ops = submitted(&mut rx);
    assert!(matches!(
        ops.as_slice(),
        [AppCommand::UserTurn { both: None, .. }]
    ));

    // With no record to present, Codex's answer appears when the turn ends.
    handle_turn_started(&mut chat, "turn-1");
    complete_user_message(&mut chat, "user", QUESTION);
    complete_assistant_message(&mut chat, "answer", "An ordinary answer", None);
    shown(&mut rx);
    handle_turn_completed(&mut chat, "turn-1", /*duration_ms*/ None);
    assert_eq!(shown(&mut rx).matches("An ordinary answer").count(), 1);
}

#[tokio::test]
async fn unusable_or_early_questions_keep_the_draft_and_submit_nothing() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(None).await;
    chat.codex_op_target = CodexOpTarget::AppEvent;
    chat.thread_id = Some(ThreadId::new());
    let draft = |chat: &mut ChatWidget, text: &str| {
        chat.bottom_pane
            .set_composer_text(text.into(), vec![], vec![]);
    };
    draft(&mut chat, "/both --model");
    chat.dispatch_command_with_args(SlashCommand::Both, "--model".into(), vec![]);
    assert_eq!(chat.bottom_pane.composer_text(), "/both --model");

    draft(&mut chat, "/both explain this");
    chat.bottom_pane
        .attach_images([std::path::PathBuf::from("/not-read.png")]);
    let with_image = chat.bottom_pane.composer_text();
    chat.dispatch_command_with_args(SlashCommand::Both, "explain this".into(), vec![]);
    assert_eq!(chat.bottom_pane.composer_text(), with_image);
    assert_eq!(chat.bottom_pane.composer_local_images().len(), 1);

    handle_turn_started(&mut chat, "turn-1");
    draft(&mut chat, "/both ask while busy");
    chat.dispatch_command_with_args(SlashCommand::Both, "ask while busy".into(), vec![]);
    assert_eq!(chat.bottom_pane.composer_text(), "/both ask while busy");
    assert!(submitted(&mut rx).is_empty() && op_rx.try_recv().is_err());
}

#[tokio::test]
async fn the_bare_command_opens_originals_instead_of_asking() {
    let (mut chat, mut rx, _) = make_chatwidget_manual(None).await;
    chat.codex_op_target = CodexOpTarget::AppEvent;
    let thread = ThreadId::new();
    chat.thread_id = Some(thread);
    for args in [None, Some("  ")] {
        match args {
            None => chat.dispatch_command(SlashCommand::Both),
            Some(args) => chat.dispatch_command_with_args(SlashCommand::Both, args.into(), vec![]),
        }
        let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(events.iter().any(|event| {
            matches!(event, AppEvent::OpenBothOriginals { thread_id } if *thread_id == thread)
        }));
        assert!(!events.iter().any(|e| matches!(e, AppEvent::CodexOp(_))));
    }
    chat.show_both_originals(Vec::new());
    assert!(shown(&mut rx).contains("Usage: /both"));

    let turns: Vec<Turn> = serde_json::from_value(serde_json::json!([{
        "id":"turn-1", "status":"completed", "items":[
            {"type":"userMessage","id":"user","content":[
                {"type":"text","text":QUESTION,"text_elements":[]}
            ]},
            record_item(Some(&BothRecord {
                summary: Some("Both agree".into()),
                ..record(complete("Codex detail"), complete("Claude detail"))
            })),
        ]
    }]))
    .unwrap();
    chat.show_both_originals(crate::both::originals(&turns));
    let popup = render_bottom_popup(&chat, /*width*/ 80);
    assert!(popup.contains("Codex — Is it safe?"), "{popup}");
    assert!(popup.contains("Claude (m) — Is it safe?"), "{popup}");
    chat.handle_key_event(KeyEvent::from(KeyCode::Down));
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let report = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|event| match event {
            AppEvent::AuditReport { thread_id, report } if thread_id == thread => Some(report),
            _ => None,
        })
        .unwrap();
    chat.show_audit_report(report);
    let original = shown(&mut rx);
    assert!(original.contains("Claude detail") && !original.contains("Codex detail"));
}

#[tokio::test]
async fn neither_answer_appears_until_both_are_presented_once() {
    let (mut chat, mut rx) = joint_turn().await;
    handle_agent_message_delta(&mut chat, "Codex par");
    chat.on_commit_tick();
    complete_assistant_message(
        &mut chat,
        "progress",
        "Reading the file",
        Some(MessagePhase::Commentary),
    );
    complete_assistant_message(
        &mut chat,
        "answer",
        "Codex says yes",
        Some(MessagePhase::FinalAnswer),
    );
    start_record(&mut chat);
    let progress = shown(&mut rx);
    assert!(progress.contains("Reading the file"), "{progress}");
    assert!(!progress.contains("Codex par") && !progress.contains("Codex says yes"));
    assert!(chat.bottom_pane.is_task_running());

    complete_record(
        &mut chat,
        &record(complete("Codex says yes"), complete("Claude says no")),
    );
    handle_turn_completed(&mut chat, "turn-1", /*duration_ms*/ None);
    let answers = shown(&mut rx);
    for text in ["Codex says yes", "Claude (m)", "Claude says no"] {
        assert_eq!(answers.matches(text).count(), 1, "{text}: {answers}");
    }
    assert!(answers.find("Codex says yes") < answers.find("Claude says no"));
    assert!(!chat.bottom_pane.is_task_running());
    let copied = chat.transcript.last_agent_markdown.clone().unwrap();
    assert!(copied.contains("Codex says yes") && copied.contains("Claude says no"));
}

#[tokio::test]
async fn a_summary_replaces_both_answers_live_and_when_reopened() {
    let settled = BothRecord {
        summary: Some("Both agree".into()),
        ..record(complete("Codex original"), complete("Claude original"))
    };
    let (mut chat, mut rx) = joint_turn().await;
    complete_assistant_message(&mut chat, "answer", "Codex original", None);
    complete_record(&mut chat, &settled);
    handle_turn_completed(&mut chat, "turn-1", /*duration_ms*/ None);
    let live = shown(&mut rx);

    let turn: Turn = serde_json::from_value(serde_json::json!({
        "id":"turn-1", "status":"completed", "items":[
            {"type":"userMessage","id":"user","content":[
                {"type":"text","text":QUESTION,"text_elements":[]}
            ]},
            {"type":"agentMessage","id":"answer","text":"Codex original"},
            record_item(Some(&settled)),
        ]
    }))
    .unwrap();
    let (mut reopened, mut reopened_rx, _) = make_chatwidget_manual(None).await;
    reopened.replay_thread_turns(vec![turn.clone()], ReplayKind::ResumeInitialMessages);
    let replayed = shown(&mut reopened_rx);
    let transcript: String = crate::thread_transcript::thread_items_to_transcript_cells(
        /*thread_id*/ None,
        &chat.config.cwd,
        turn.items.into_iter().map(|item| item.payload),
        crate::thread_transcript::RawReasoningVisibility::Hidden,
        /*config*/ None,
    )
    .iter()
    .map(|cell| lines_to_single_string(&cell.display_lines(/*width*/ 80)))
    .collect();
    for view in [live, replayed, transcript] {
        assert_eq!(view.matches("Both agree").count(), 1, "{view}");
        assert!(
            view.contains("Type /both to open either original."),
            "{view}"
        );
        assert!(!view.contains("Codex original") && !view.contains("Claude original"));
    }
}

#[tokio::test]
async fn a_codex_failure_waits_for_claude_and_then_names_the_failed_reviewer() {
    let (mut chat, mut rx) = joint_turn().await;
    handle_error(&mut chat, "no quota", /*codex_error_info*/ None);
    assert_eq!(shown(&mut rx), "");
    assert!(chat.bottom_pane.is_task_running());

    let failed = BothReply::Failed {
        reason: "no quota".into(),
    };
    complete_record(&mut chat, &record(failed, complete("Claude survives")));
    let error = AppServerTurnError {
        misalignment: None,
        message: "no quota".into(),
        codex_error_info: None,
        additional_details: None,
    };
    chat.handle_server_notification(
        ServerNotification::TurnCompleted(TurnCompletedNotification {
            thread_id: String::new(),
            turn: app_server_turn(
                "turn-1",
                AppServerTurnStatus::Failed,
                /*duration_ms*/ None,
                Some(error),
            ),
        }),
        /*replay_kind*/ None,
    );
    let answers = shown(&mut rx);
    assert!(answers.contains("Claude survives"), "{answers}");
    assert!(answers.contains("Codex did not complete a reply: no quota"));
    assert!(!chat.bottom_pane.is_task_running());
}

#[tokio::test]
async fn cancelling_keeps_the_finished_answer_and_marks_the_other() {
    let (mut chat, mut rx) = joint_turn().await;
    complete_assistant_message(&mut chat, "answer", "Codex finished", None);
    complete_record(
        &mut chat,
        &record(complete("Codex finished"), BothReply::Interrupted),
    );
    handle_turn_interrupted(&mut chat, "turn-1");
    let answers = shown(&mut rx);
    assert_eq!(answers.matches("Codex finished").count(), 1, "{answers}");
    assert!(answers.contains("Claude (m) was interrupted before completing a reply."));
    assert!(!chat.bottom_pane.is_task_running());
}

#[tokio::test]
async fn a_missed_record_event_is_recovered_from_the_completed_turn() {
    let (mut chat, mut rx) = joint_turn().await;
    complete_assistant_message(&mut chat, "answer", "Codex says yes", None);
    let mut turn = app_server_turn(
        "turn-1",
        AppServerTurnStatus::Completed,
        /*duration_ms*/ None,
        /*error*/ None,
    );
    let item = record_item(Some(&record(
        complete("Codex says yes"),
        complete("Claude says no"),
    )));
    turn.items = vec![serde_json::from_value(serde_json::to_value(item).unwrap()).unwrap()];
    chat.handle_server_notification(
        ServerNotification::TurnCompleted(TurnCompletedNotification {
            thread_id: String::new(),
            turn,
        }),
        /*replay_kind*/ None,
    );
    let answers = shown(&mut rx);
    assert_eq!(answers.matches("Codex says yes").count(), 1, "{answers}");
    assert_eq!(answers.matches("Claude says no").count(), 1, "{answers}");
}
