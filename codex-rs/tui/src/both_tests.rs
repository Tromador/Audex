use super::*;
use pretty_assertions::assert_eq;
use serde_json::json;

fn turn(id: &str, question: &str, record: &BothRecord) -> Turn {
    let mut record = serde_json::to_value(record.to_item(format!("{id}-record")).unwrap()).unwrap();
    record["type"] = json!("functionCallOutput");
    serde_json::from_value(json!({
        "id": id, "status": "completed", "items": [
            {"type":"userMessage","id":format!("{id}-user"),"content":[
                {"type":"text","text":question,"text_elements":[]}
            ]},
            {"type":"agentMessage","id":format!("{id}-progress"),"phase":"commentary","text":"Reading"},
            {"type":"agentMessage","id":format!("{id}-answer"),"phase":"final_answer","text":"Codex's copy"},
            record,
        ]
    }))
    .unwrap()
}

fn complete(text: &str) -> BothReply {
    BothReply::Complete { text: text.into() }
}

fn settled(codex: BothReply, claude: BothReply) -> BothRecord {
    BothRecord {
        codex,
        claude,
        claude_name: "Claude (m)".into(),
        summary: None,
        summary_problem: None,
    }
}

fn shown(record: &BothRecord) -> String {
    cells(record, Path::new("/"))
        .iter()
        .flat_map(|cell| cell.display_lines(/*width*/ 200))
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_question_is_read_back_without_the_command_or_its_options() {
    let request = request("/both --model m --no-audit Is it safe?\n  Check `x`.").unwrap();
    assert_eq!(request.message, "Is it safe?\n  Check `x`.");
    assert_eq!(
        (request.model.as_deref(), request.no_audit),
        (Some("m"), true)
    );
    for text in [
        "/both ",
        "/both --model m",
        "/bother me",
        "both ways",
        " /both x",
    ] {
        assert!(super::request(text).is_none(), "{text}");
    }
}

#[test]
fn each_outcome_is_shown_with_its_author_and_nothing_withheld_silently() {
    let long = settled(complete("codex original"), complete("claude original"));

    let both = shown(&long);
    assert!(both.contains("Codex") && both.contains("codex original"));
    assert!(both.contains("Claude (m)") && both.contains("claude original"));

    let summarised = shown(&BothRecord {
        summary: Some("both agree".into()),
        ..long.clone()
    });
    assert!(summarised.contains("Codex's summary") && summarised.contains("both agree"));
    assert!(summarised.contains("/both"));
    assert!(!summarised.contains("codex original") && !summarised.contains("claude original"));

    let rejected = shown(&BothRecord {
        summary_problem: Some("Codex returned an empty summary".into()),
        ..long
    });
    assert!(rejected.contains("codex original") && rejected.contains("claude original"));
    assert!(rejected.contains("Codex returned an empty summary."));

    let failed = |reason: &str| BothReply::Failed {
        reason: reason.into(),
    };
    let one = shown(&settled(complete("codex original"), failed("no quota")));
    assert!(one.contains("codex original"));
    assert!(one.contains("Claude (m) did not complete a reply: no quota"));
    let neither = shown(&settled(BothReply::Interrupted, failed("no quota")));
    assert!(neither.contains("Codex was interrupted before completing a reply."));
    assert!(neither.contains("Claude (m) did not complete a reply: no quota"));
}

#[test]
fn unfinished_markdown_in_one_reply_leaves_the_other_alone() {
    let record = settled(complete("```\nunclosed"), complete("claude **bold**"));
    let shown = shown(&record);
    assert!(shown.contains("claude bold"), "{shown}");
}

#[test]
fn originals_from_every_turn_stay_available_newest_first() {
    let first = BothRecord {
        summary: Some("both agree".into()),
        ..settled(complete("codex 1"), complete("claude 1"))
    };
    let second = settled(complete("codex 2"), BothReply::Interrupted);
    let turns = [
        turn("a", "/both --model m first?", &first),
        turn("b", "/both second?", &second),
    ];
    let found = originals(&turns);
    assert_eq!(
        found
            .iter()
            .map(|o| (o.name.as_str(), o.question.as_str(), o.text.as_str()))
            .collect::<Vec<_>>(),
        [
            ("Codex", "second?", "codex 2"),
            ("Codex", "first?", "codex 1"),
            ("Claude (m)", "first?", "claude 1"),
        ]
    );
    assert_eq!(
        found[2].markdown(),
        "**Claude (m)'s original reply**\n\nQuestion: first?\n\nclaude 1"
    );
}

#[test]
fn transcripts_drop_only_the_message_the_record_repeats() {
    let ids = |record: &BothRecord| {
        let turn = turn("a", "/both first?", record);
        without_repeats(turn.items.into_iter().map(|item| item.payload))
            .iter()
            .map(|item| item.id().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(&settled(complete("codex"), complete("claude"))),
        ["a-user", "a-progress", "a-record"]
    );
    // Codex's partial text isn't in the record, so it stays.
    assert_eq!(
        ids(&settled(BothReply::Interrupted, complete("claude"))),
        ["a-user", "a-progress", "a-answer", "a-record"]
    );
}
