//! `/both` through the real app server and Core, with a local model server and Claude client.
use super::*;
use codex_protocol::audex_both::BothRecord;
use codex_protocol::audex_both::BothReply;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use pretty_assertions::assert_eq;
use tokio::sync::oneshot;

const WAIT: Duration = Duration::from_secs(20);

fn params(thread: &str, text: &str, message: &str) -> ThreadBothParams {
    ThreadBothParams {
        turn: TurnStartParams {
            thread_id: thread.into(),
            input: input(text),
            ..Default::default()
        },
        claude_message: message.into(),
        claude_model: None,
        claude_audit: None,
    }
}

/// Starts a joint turn and returns its ID.
async fn both(client: &mut TestAppServer, thread: &str, question: &str) -> anyhow::Result<String> {
    let response: ThreadBothResponse = client
        .request(|id| ClientRequest::ThreadBoth {
            request_id: id,
            params: params(thread, &format!("/both {question}"), question),
        })
        .await?;
    Ok(response.turn.id)
}

async fn ask_codex(client: &mut TestAppServer, thread: &str, text: &str) -> anyhow::Result<()> {
    let done = client
        .start_turn_and_wait_for_completion(TurnStartParams {
            thread_id: thread.into(),
            input: input(text),
            ..Default::default()
        })
        .await?;
    assert_eq!(done.turn.status, TurnStatus::Completed);
    Ok(())
}

async fn new_thread(client: &mut TestAppServer) -> anyhow::Result<String> {
    Ok(client
        .start_thread(ThreadStartParams::default())
        .await?
        .thread
        .id)
}

fn records(history: &ThreadReadResponse) -> Vec<BothRecord> {
    history
        .thread
        .turns
        .iter()
        .flat_map(|turn| &turn.items)
        .filter_map(|item| match &item.payload {
            ThreadItemPayload::FunctionCallOutput { name, output, .. } => {
                BothRecord::from_output(name, output)
            }
            _ => None,
        })
        .collect()
}

fn complete(text: impl Into<String>) -> BothReply {
    BothReply::Complete { text: text.into() }
}

fn words(word: &str, count: usize) -> String {
    vec![word; count].join(" ")
}

fn answer(text: &str) -> String {
    responses::sse(vec![
        responses::ev_assistant_message("answer", text),
        responses::ev_completed("answer"),
    ])
}

fn ready(body: String) -> Vec<StreamingSseChunk> {
    vec![StreamingSseChunk { gate: None, body }]
}

fn held(body: String) -> (oneshot::Sender<()>, Vec<StreamingSseChunk>) {
    let (release, gate) = oneshot::channel();
    let gate = Some(gate);
    (release, vec![StreamingSseChunk { gate, body }])
}

#[test_case::test_case(true; "codex_finishes_first")]
#[test_case::test_case(false; "claude_finishes_first")]
#[tokio::test]
async fn both_reviewers_answer_together_without_seeing_each_other(
    codex_first: bool,
) -> anyhow::Result<()> {
    const QUESTION: &str = "Is QUESTION_SENTINEL a defect?";
    // Codex samples twice, so its second request could leak a reply Claude has finished.
    let (release_codex, codex_step) = held(responses::sse(vec![
        responses::ev_function_call("call", "no_such_tool", "{}"),
        responses::ev_completed("step"),
    ]));
    let (model, _completions) = start_streaming_sse_server(vec![
        ready(answer("Earlier Codex answer")),
        codex_step,
        ready(answer("Codex says yes")),
    ])
    .await;
    let f = Fixture::new(model.uri())?;
    std::fs::write(f.client.join("mode"), "held")?;
    let mut client = f.server().await?;
    let thread = new_thread(&mut client).await?;
    ask_codex(&mut client, &thread, "Earlier question").await?;

    let turn = both(&mut client, &thread, QUESTION).await?;
    // Both requests have arrived and neither has been allowed to finish.
    tokio::time::timeout(WAIT, model.wait_for_request_count(2)).await?;
    f.wait_prompt(1).await?;
    if codex_first {
        release_codex.send(()).unwrap();
        client
            .read_stream_until_matching_notification("Codex's answer", |n| {
                n.method == "item/completed"
                    && n.params.as_ref().is_some_and(|p| {
                        p["turnId"] == turn && p["item"]["text"] == "Codex says yes"
                    })
            })
            .await?;
        assert_eq!(records(&read(&mut client, &thread).await?), []);
        std::fs::write(f.client.join("release"), "")?;
    } else {
        std::fs::write(f.client.join("release"), "")?;
        // The client is stopped once its reply has been captured.
        f.wait_cleanup().await?;
        let history = serde_json::to_string(&read(&mut client, &thread).await?)?;
        assert!(!history.contains("Claude fixture answer"), "{history}");
        release_codex.send(()).unwrap();
    }
    assert_eq!(
        completed(&mut client, &turn).await?.turn.status,
        TurnStatus::Completed
    );

    let history = read(&mut client, &thread).await?;
    assert_eq!(
        records(&history),
        [BothRecord {
            codex: complete("Codex says yes"),
            claude: complete(format!("Claude fixture answer: {QUESTION}")),
            claude_name: "Claude (claude-haiku-5-5)".into(),
            summary: None,
            summary_problem: None,
        }]
    );
    let questions = history.thread.turns[1]
        .items
        .iter()
        .filter(|item| matches!(item.payload, ThreadItemPayload::UserMessage { .. }))
        .count();
    assert_eq!((history.thread.turns.len(), questions), (2, 1));

    let requests = model.requests().await;
    assert_eq!(requests.len(), 3);
    for request in &requests[1..] {
        let request = std::str::from_utf8(request)?;
        assert_eq!(request.matches("QUESTION_SENTINEL").count(), 1);
        assert!(request.contains("Earlier Codex answer"));
        assert!(!request.contains("Claude fixture answer"));
    }
    let prompts = f.prompts();
    assert_eq!(prompts.len(), 1);
    let prompt = &prompts[0]["prompt"];
    assert_eq!(prompt["operator_message"], QUESTION);
    let sent = prompt.to_string();
    assert_eq!(sent.matches("QUESTION_SENTINEL").count(), 1);
    assert!(sent.contains("Earlier Codex answer") && !sent.contains("Codex says yes"));
    client.shutdown_gracefully().await?;
    Ok(())
}

#[tokio::test]
async fn combined_length_decides_on_one_summary_which_must_be_shorter() -> anyhow::Result<()> {
    let mock = responses::start_mock_server().await;
    let f = Fixture::new(&mock.uri())?;
    let mut client = f.server().await?;
    let thread = new_thread(&mut client).await?;
    let failed =
        || responses::sse_failed("summary", "insufficient_quota", "REJECTED quota sentinel");
    let empty = || responses::sse(vec![responses::ev_completed("summary")]);
    // Codex words, Claude words, the summary response, the kept summary, the stated problem.
    let cases = [
        (298, 1, None, None, None),
        (1, 299, None, None, None),
        (299, 1, None, None, None),
        (
            299,
            2,
            Some(answer("Both agree.")),
            Some("Both agree."),
            None,
        ),
        (
            2,
            299,
            Some(answer(&words("kept", 300))),
            Some("kept"),
            None,
        ),
        (
            200,
            101,
            Some(answer(&words("REJECTED", 301))),
            None,
            Some("no shorter"),
        ),
        (
            101,
            200,
            Some(answer(&words("REJECTED", 302))),
            None,
            Some("no shorter"),
        ),
        (301, 1, Some(empty()), None, Some("empty")),
        (1, 301, Some(failed()), None, Some("could not summarise")),
    ];
    let mut bodies = Vec::new();
    for (index, (codex, _, summary, _, _)) in cases.iter().enumerate() {
        bodies.push(answer(&words(&format!("codex{index}"), *codex)));
        bodies.extend(summary.clone());
    }
    bodies.push(answer("later"));
    let expected_total = bodies.len();
    let model = responses::mount_sse_sequence(&mock, bodies).await;
    let mut expected_requests = 0;
    for (index, (codex_words, claude_words, summary, kept, problem)) in cases.iter().enumerate() {
        let codex = words(&format!("codex{index}"), *codex_words);
        let claude = words(&format!("claude{index}"), *claude_words);
        std::fs::write(f.client.join("reply"), &claude)?;
        let question = format!("question{index}?");
        let turn = both(&mut client, &thread, &question).await?;
        assert_eq!(
            completed(&mut client, &turn).await?.turn.status,
            TurnStatus::Completed,
            "case {index}"
        );
        expected_requests += 1 + usize::from(summary.is_some());
        let requests = model.requests();
        assert_eq!(requests.len(), expected_requests, "case {index}");
        let record = records(&read(&mut client, &thread).await?).pop().unwrap();
        assert_eq!(record.codex, complete(&codex), "case {index}");
        assert_eq!(record.claude, complete(&claude), "case {index}");
        match kept {
            Some(kept) => assert!(
                record.summary.as_ref().unwrap().starts_with(kept),
                "case {index}"
            ),
            None => assert_eq!(record.summary, None, "case {index}"),
        }
        match problem {
            Some(problem) => assert!(
                record.summary_problem.as_ref().unwrap().contains(problem),
                "case {index}: {record:?}"
            ),
            None => assert_eq!(record.summary_problem, None, "case {index}"),
        }
        if summary.is_some() {
            // The summary works from this question and its replies, with nothing to act on.
            let request = requests.last().unwrap().body_json();
            let tools = request["tools"].as_array().map_or(0, Vec::len);
            assert_eq!(tools, 0, "case {index}");
            let request = request["input"].to_string();
            for expected in [&question, &codex, &claude] {
                assert!(request.contains(expected), "case {index}: {expected}");
            }
            assert!(!request.contains("question0?"), "case {index}");
        }
    }
    let history = serde_json::to_value(read(&mut client, &thread).await?.thread.turns)?;
    assert!(!history.to_string().contains("REJECTED REJECTED"));

    ask_codex(&mut client, &thread, "Continue").await?;
    let requests = model.requests();
    assert_eq!(requests.len(), expected_total);
    let later = requests.last().unwrap().body_json().to_string();
    assert!(later.contains("Both agree."));
    assert!(!later.contains("REJECTED"));
    client.shutdown_gracefully().await?;
    f.wait_cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn one_failed_reviewer_leaves_the_other_reply_whole_and_unsummarised() -> anyhow::Result<()> {
    let mock = responses::start_mock_server().await;
    let f = Fixture::new(&mock.uri())?;
    let mut client = f.server().await?;
    let thread = new_thread(&mut client).await?;
    let long = words("surviving", 400);
    let failure = || responses::sse_failed("codex", "insufficient_quota", "no quota");
    let model = responses::mount_sse_sequence(
        &mock,
        vec![failure(), answer(&long), failure(), answer("later")],
    )
    .await;
    std::fs::write(f.client.join("reply"), &long)?;
    for (index, (codex_works, mode)) in [(false, "normal"), (true, "error"), (false, "error")]
        .into_iter()
        .enumerate()
    {
        std::fs::write(f.client.join("mode"), mode)?;
        let turn = both(&mut client, &thread, "What survives?").await?;
        let done = completed(&mut client, &turn).await?;
        let expected = if codex_works {
            TurnStatus::Completed
        } else {
            TurnStatus::Failed
        };
        assert_eq!(done.turn.status, expected, "case {index}");
        let record = records(&read(&mut client, &thread).await?).pop().unwrap();
        for (reply, works) in [
            (&record.codex, codex_works),
            (&record.claude, mode == "normal"),
        ] {
            match reply {
                BothReply::Complete { text } => assert!(works && *text == long, "case {index}"),
                BothReply::Failed { reason } => {
                    assert!(!works && !reason.is_empty(), "case {index}")
                }
                BothReply::Interrupted => panic!("case {index}: {record:?}"),
            }
        }
        assert_eq!((record.summary, record.summary_problem), (None, None));
        assert_eq!(model.requests().len(), index + 1, "case {index}");
        assert_eq!(f.prompts().len(), index + 1, "case {index}");
        f.wait_cleanup().await?;
    }
    ask_codex(&mut client, &thread, "Continue").await?;
    let later = model.requests().last().unwrap().body_json().to_string();
    assert_eq!(later.matches(&long).count(), 2);
    client.shutdown_gracefully().await?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum CancelDuring {
    ClaudeAnswering,
    CodexAnswering,
    Summary,
}

#[test_case::test_case(CancelDuring::ClaudeAnswering; "claude_answering")]
#[test_case::test_case(CancelDuring::CodexAnswering; "codex_answering")]
#[test_case::test_case(CancelDuring::Summary; "summary")]
#[tokio::test]
async fn cancelling_keeps_finished_replies_and_starts_nothing_else(
    during: CancelDuring,
) -> anyhow::Result<()> {
    let codex = words("codexword", 200);
    let claude = words("claudeword", 200);
    let (_hold_codex, held_codex) = held(answer(&codex));
    let (_hold_summary, held_summary) = held(answer("LATE_SUMMARY"));
    let mut bodies = match during {
        CancelDuring::ClaudeAnswering => vec![ready(answer(&codex))],
        CancelDuring::CodexAnswering => vec![held_codex],
        CancelDuring::Summary => vec![ready(answer(&codex)), held_summary],
    };
    let started = bodies.len();
    bodies.push(ready(answer("later")));
    let (model, _completions) = start_streaming_sse_server(bodies).await;
    let f = Fixture::new(model.uri())?;
    std::fs::write(f.client.join("reply"), &claude)?;
    if during == CancelDuring::ClaudeAnswering {
        std::fs::write(f.client.join("mode"), "held")?;
    }
    let mut client = f.server().await?;
    let thread = new_thread(&mut client).await?;
    let turn = both(&mut client, &thread, "Stop me").await?;
    tokio::time::timeout(WAIT, model.wait_for_request_count(started)).await?;
    f.wait_prompt(1).await?;
    if during == CancelDuring::ClaudeAnswering {
        client
            .read_stream_until_matching_notification("Codex's answer", |n| {
                n.method == "item/completed"
                    && n.params
                        .as_ref()
                        .is_some_and(|p| p["item"]["text"] == codex)
            })
            .await?;
    } else {
        f.wait_cleanup().await?;
    }
    client
        .interrupt_turn_and_wait_for_aborted(thread.clone(), turn, WAIT)
        .await?;
    f.wait_cleanup().await?;

    let history = read(&mut client, &thread).await?;
    assert_eq!(history.thread.turns[0].status, TurnStatus::Interrupted);
    let expected = |answering, text: &str| {
        if during == answering {
            BothReply::Interrupted
        } else {
            complete(text)
        }
    };
    assert_eq!(
        records(&history),
        [BothRecord {
            codex: expected(CancelDuring::CodexAnswering, &codex),
            claude: expected(CancelDuring::ClaudeAnswering, &claude),
            claude_name: "Claude (claude-haiku-5-5)".into(),
            summary: None,
            summary_problem: None,
        }]
    );
    assert_eq!(model.requests().await.len(), started);
    assert_eq!(f.prompts().len(), 1);

    ask_codex(&mut client, &thread, "Continue").await?;
    let requests = model.requests().await;
    assert_eq!(requests.len(), started + 1);
    let later = std::str::from_utf8(requests.last().unwrap())?;
    assert_eq!(
        later.contains(&codex),
        during != CancelDuring::CodexAnswering
    );
    assert_eq!(
        later.contains(&claude),
        during != CancelDuring::ClaudeAnswering
    );
    assert!(!later.contains("LATE_SUMMARY"));
    client.shutdown_gracefully().await?;
    Ok(())
}

#[test_case::test_case(ThreadHistoryMode::Legacy; "legacy")]
#[test_case::test_case(ThreadHistoryMode::Paginated; "paginated")]
#[tokio::test]
async fn originals_survive_reopening_and_reach_both_reviewers_later(
    history_mode: ThreadHistoryMode,
) -> anyhow::Result<()> {
    let mock = responses::start_mock_server().await;
    let codex = format!("{} CODEX_DETAIL", words("codex", 200));
    let claude = format!("{} CLAUDE_DETAIL", words("claude", 200));
    let model = responses::mount_sse_sequence(
        &mock,
        vec![
            answer(&codex),
            answer("SUMMARY_SENTINEL: both agree."),
            answer("Second Codex answer"),
            answer("later"),
        ],
    )
    .await;
    let f = Fixture::new(&mock.uri())?;
    let mut client = f.server().await?;
    let thread = client
        .start_thread(ThreadStartParams {
            history_mode: Some(history_mode),
            ..Default::default()
        })
        .await?
        .thread
        .id;
    // The conversation's first turn is a joint one, so nothing was saved before it.
    std::fs::write(f.client.join("reply"), &claude)?;
    let turn = both(&mut client, &thread, "First question?").await?;
    completed(&mut client, &turn).await?;
    std::fs::write(f.client.join("reply"), "Second Claude answer")?;
    let turn = both(&mut client, &thread, "Second question?").await?;
    completed(&mut client, &turn).await?;
    let before = records(&read(&mut client, &thread).await?);
    client.shutdown_gracefully().await?;

    let mut client = f.server().await?;
    let _: ThreadResumeResponse = client
        .request(|id| ClientRequest::ThreadResume {
            request_id: id,
            params: ThreadResumeParams {
                thread_id: thread.clone(),
                ..Default::default()
            },
        })
        .await?;
    let retained = records(&read(&mut client, &thread).await?);
    assert_eq!(retained, before);
    assert_eq!(retained.len(), 2);
    assert_eq!(retained[0].complete(), Some((&*codex, &*claude)));
    assert_eq!(
        retained[0].summary.as_deref(),
        Some("SUMMARY_SENTINEL: both agree.")
    );
    assert_eq!(
        retained[1].complete(),
        Some(("Second Codex answer", "Second Claude answer"))
    );

    // Reopening replayed nothing. The second joint turn saw the first one's originals.
    assert_eq!((model.requests().len(), f.prompts().len()), (3, 2));
    let details = ["CODEX_DETAIL", "CLAUDE_DETAIL", "SUMMARY_SENTINEL"];
    let second = model.requests()[2].body_json().to_string();
    let second_claude = f.prompts()[1]["prompt"].to_string();
    ask_codex(&mut client, &thread, "What did Claude add?").await?;
    let later = model.requests()[3].body_json().to_string();
    let c = claude_turn(&mut client, &thread, "What did Codex add?").await?;
    completed(&mut client, &c).await?;
    let later_claude = f.prompts()[2]["prompt"].to_string();
    for detail in details {
        for sent in [&second, &second_claude, &later, &later_claude] {
            assert_eq!(sent.matches(detail).count(), 1, "{detail}: {sent}");
        }
    }
    let audits: AuditListPage = client
        .request(|id| ClientRequest::AuditList {
            request_id: id,
            params: serde_json::from_value(json!({})).unwrap(),
        })
        .await?;
    assert_eq!(serde_json::to_value(audits)?["runs"], json!([]));
    client.shutdown_gracefully().await?;
    f.wait_cleanup().await?;
    Ok(())
}

async fn claude_turn(
    client: &mut TestAppServer,
    thread: &str,
    message: &str,
) -> anyhow::Result<String> {
    Ok(claude(client, thread, None, message).await?.turn_id)
}

#[tokio::test]
async fn empty_unmarked_or_overlapping_requests_start_no_inference() -> anyhow::Result<()> {
    let mock = responses::start_mock_server().await;
    let model = responses::mount_sse_once(&mock, answer("Codex answer")).await;
    let f = Fixture::new(&mock.uri())?;
    std::fs::write(f.client.join("mode"), "held")?;
    let mut client = f.server().await?;
    let thread = new_thread(&mut client).await?;
    let rejected = async |client: &mut TestAppServer, params: ThreadBothParams| {
        let id = client
            .send_request("thread/both", Some(serde_json::to_value(params)?))
            .await?;
        let error = client
            .read_stream_until_error_message(RequestId::Integer(id))
            .await?;
        anyhow::Ok(error.error.message)
    };
    for request in [
        params(&thread, "/both ", " \n"),
        params(&thread, "a question", "a question"),
    ] {
        let message = rejected(&mut client, request).await?;
        assert!(message.contains("Usage: /both"), "{message}");
    }
    assert!(f.prompts().is_empty() && model.requests().is_empty());

    let turn = both(&mut client, &thread, "first").await?;
    f.wait_prompt(1).await?;
    let message = rejected(&mut client, params(&thread, "/both second", "second")).await?;
    assert!(message.contains("idle thread"), "{message}");
    std::fs::write(f.client.join("release"), "")?;
    completed(&mut client, &turn).await?;
    assert_eq!((f.prompts().len(), model.requests().len()), (1, 1));
    client.shutdown_gracefully().await?;
    f.wait_cleanup().await?;
    Ok(())
}
