#![cfg(test)]

//! Audit control receipts and reports exist only in the TUI. They must survive
//! reconnection, thread switches and parked-turn resumption, and display once.

use super::active_reconnect::drain_history;
use super::view_routing_tests::live_app;
use super::view_routing_tests::widget;
use super::*;
use crate::app::thread_events::ThreadEventStore;
use crate::app::thread_views::ThreadView;
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::net::TcpListener;

const OUTCOME: &str = "Audit receipt marker";
const REPORT: &str = "audit-report-marker";

fn report() -> crate::audit::ReportPresentation {
    crate::audit::ReportPresentation {
        markdown: format!("# Review\n\n{REPORT}\n"),
        cwd: None,
    }
}

fn is_receipt(event: &ThreadBufferedEvent) -> bool {
    matches!(
        event,
        ThreadBufferedEvent::AuditControlOutcome(_) | ThreadBufferedEvent::AuditReport(_)
    )
}

/// How many committed transcript lines show the outcome and the report.
fn shown(view: &ThreadView) -> (usize, usize) {
    let lines = view
        .transcript_cells
        .iter()
        .flat_map(|cell| cell.raw_lines())
        .map(|line| line.to_string())
        .collect::<Vec<_>>();
    let count = |needle| lines.iter().filter(|line| line.contains(needle)).count();
    (count(OUTCOME), count(REPORT))
}

async fn buffered_receipts(app: &App, thread_id: ThreadId) -> usize {
    app.threads.thread_event_channels[&thread_id]
        .store
        .lock()
        .await
        .buffer
        .iter()
        .filter(|event| is_receipt(event))
        .count()
}

async fn enqueue_receipts(app: &mut App, thread_id: ThreadId) {
    app.enqueue_audit_control_outcome(thread_id, Ok(OUTCOME.into()))
        .await;
    app.enqueue_audit_report(thread_id, report()).await;
}

#[tokio::test]
async fn audit_receipts_reach_resident_views_once_and_remain_after_switching_back() -> Result<()> {
    let (mut app, mut tui, mut server, mut events) = Box::pin(live_app()).await?;
    let displayed = ThreadId::new();
    let resident = ThreadId::new();
    app.ensure_thread_channel(displayed);
    app.bind_thread_view(Some(displayed));
    let displayed_key = app.thread_view_key(displayed);
    app.ensure_thread_channel(resident);
    let resident_key = app.thread_view_key(resident);
    let resident_widget = widget(&app, &mut tui);
    app.insert_attached_widget(resident_key, resident_widget, app.task_root);

    // A resident view is reselected without replay, so it receives receipts live.
    enqueue_receipts(&mut app, resident).await;
    assert!(!app.has_queued_thread_events());
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(shown(app.thread_views.get(resident_key).unwrap()), (1, 1));
    assert_eq!(shown(app.thread_views.current()), (0, 0));
    assert_eq!(buffered_receipts(&app, resident).await, 2);

    // The displayed thread receives its receipts through the active event queue.
    enqueue_receipts(&mut app, displayed).await;
    assert!(app.has_queued_thread_events());
    app.drain_active_thread_events(&mut tui).await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(shown(app.thread_views.current()), (1, 1));
    assert_eq!(buffered_receipts(&app, displayed).await, 2);

    // Switching away and back shows each receipt exactly once in each view.
    assert!(app.thread_views.switch(resident_key).is_some());
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(shown(app.thread_views.current()), (1, 1));
    assert!(app.thread_views.switch(displayed_key).is_some());
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(shown(app.thread_views.current()), (1, 1));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn audit_receipts_for_a_non_resident_thread_replay_once_when_selected() -> Result<()> {
    let (mut app, mut tui, mut server, mut events) = Box::pin(live_app()).await?;
    let displayed = ThreadId::new();
    let cold = ThreadId::new();
    app.ensure_thread_channel(displayed);
    app.bind_thread_view(Some(displayed));
    let session = test_thread_session(cold, app.config.cwd.to_path_buf());
    app.ensure_thread_channel(cold)
        .store
        .lock()
        .await
        .set_session(session, Vec::new());

    // Without a view, receipts are buffered and leak into no other thread.
    enqueue_receipts(&mut app, cold).await;
    assert!(!app.has_queued_thread_events());
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(shown(app.thread_views.current()), (0, 0));
    assert_eq!(buffered_receipts(&app, cold).await, 2);

    // A cold selection replays the buffer into a fresh widget.
    let cold_key = app.thread_view_key(cold);
    let cold_widget = widget(&app, &mut tui);
    app.insert_attached_widget(cold_key, cold_widget, app.task_root);
    app.select_loaded_view(cold_key);
    let snapshot = app.snapshot_for_replay(cold).await.unwrap();
    app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ false);
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(shown(app.thread_views.current()), (1, 1));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn audit_receipts_survive_reconnect_and_display_once() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let mut session = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let id = ThreadId::new();
    app.config.model = Some("gpt-test".into());
    app.bind_thread_view(Some(id));
    app.bind_task_root(id);
    app.configure_test_thread(id);
    let thread_session = test_thread_session(id, app.config.cwd.to_path_buf());
    app.ensure_thread_channel(id)
        .store
        .lock()
        .await
        .set_session(thread_session, Vec::new());
    enqueue_receipts(&mut app, id).await;
    app.drain_active_thread_events(&mut tui).await?;
    let history = drain_history(&mut app, &mut tui, &mut session, &mut events).await?;
    assert_eq!(history.matches(OUTCOME).count(), 1, "{history}");
    assert_eq!(history.matches(REPORT).count(), 1, "{history}");

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    app.app_server_target = AppServerTarget::Remote {
        endpoint: crate::resolve_remote_addr(&format!("ws://{}", listener.local_addr()?))?,
    };
    assert!(app.begin_reconnect());
    let cwd = app.config.cwd.clone();
    let provider = app.chat_widget.quota_provider_id().to_owned();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let thread = json!({
            "id": id, "sessionId": id, "preview": "saved", "ephemeral": false,
            "modelProvider": provider, "createdAt": 1, "updatedAt": 2,
            "status": {"type": "idle"}, "cwd": cwd, "cliVersion": "0.0.0", "source": "cli", "turns": []
        });
        super::disconnect::serve_reconnect_requests(
            tokio_tungstenite::accept_async(stream).await?,
            |request| {
                std::future::ready(Some(match request.method.as_str() {
                    "thread/resume" => json!({"result": {
                        "thread": thread, "model": "gpt-test", "modelProvider": provider, "cwd": cwd,
                        "approvalPolicy": "never", "approvalsReviewer": "user",
                        "sandbox": {"type": "readOnly"}, "reasoningEffort": null
                    }}),
                    "thread/read" => json!({"result": {"thread": thread}}),
                    "thread/list" | "thread/loaded/list" => {
                        json!({"result": {"data": [], "nextCursor": null}})
                    }
                    "thread/goal/get" => json!({"result": {"goal": null}}),
                    method => panic!("unexpected reconnect request: {method}"),
                }))
            },
        )
        .await
    });
    let connected = app.prepare_reconnect(&session).await?;
    crate::boxed_future!(app.finish_reconnect(
        &mut tui,
        &mut session,
        &mut events,
        connected,
        CODEX_CLI_VERSION,
    ))
    .await?;

    // Fresh server history replaces notifications; the local receipts carry over once.
    assert_eq!(buffered_receipts(&app, id).await, 2);
    app.drain_active_thread_events(&mut tui).await?;
    let history = drain_history(&mut app, &mut tui, &mut session, &mut events).await?;
    assert_eq!(history.matches(OUTCOME).count(), 1, "{history}");
    assert_eq!(history.matches(REPORT).count(), 1, "{history}");
    session.shutdown().await?;
    server.await??;
    Ok(())
}

#[test]
fn resuming_a_parked_turn_keeps_audit_receipts_once() {
    let id = ThreadId::new();
    let session = test_thread_session(id, PathBuf::from("/workspace"));
    let mut store = ThreadEventStore::new(/*capacity*/ 8);
    store.set_session(session.clone(), Vec::new());
    store.set_active_turn_id("parked".into());
    store.push_buffered_event(ThreadBufferedEvent::AuditControlOutcome(Ok(OUTCOME.into())));
    store.push_buffered_event(ThreadBufferedEvent::AuditReport(report()));

    let snapshot = store.resume_parked_turn(&session).unwrap();
    let outcomes = snapshot
        .events
        .iter()
        .filter(|event| matches!(event, ThreadBufferedEvent::AuditControlOutcome(_)))
        .count();
    let reports = snapshot
        .events
        .iter()
        .filter(|event| matches!(event, ThreadBufferedEvent::AuditReport(_)))
        .count();
    assert_eq!((outcomes, reports), (1, 1));
    assert_eq!(
        store
            .buffer
            .iter()
            .filter(|event| is_receipt(event))
            .count(),
        2
    );
}
