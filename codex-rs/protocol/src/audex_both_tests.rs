use super::*;
use pretty_assertions::assert_eq;

fn words(count: usize) -> String {
    vec!["word"; count].join(" ")
}

fn complete(codex: usize, claude: usize) -> BothRecord {
    BothRecord {
        codex: BothReply::Complete { text: words(codex) },
        claude: BothReply::Complete {
            text: words(claude),
        },
        claude_name: "Claude (fixture)".into(),
        summary: None,
        summary_problem: None,
    }
}

#[test]
fn only_more_than_three_hundred_combined_words_need_a_summary() {
    for (codex, claude, expected) in [
        (150, 149, false),
        (150, 150, false),
        (150, 151, true),
        (1, 298, false),
        (299, 1, false),
        (1, 300, true),
        (300, 1, true),
    ] {
        assert_eq!(
            complete(codex, claude).needs_summary(),
            expected,
            "{codex} + {claude}"
        );
    }
}

#[test]
fn words_are_separated_by_any_whitespace() {
    assert_eq!(word_count("  one\ttwo\n\nthree-and `four`  "), 4);
}

#[test]
fn an_incomplete_pair_never_needs_a_summary() {
    let mut record = complete(400, 400);
    record.claude = BothReply::Interrupted;
    assert!(!record.needs_summary());
    record.claude = BothReply::Failed { reason: words(400) };
    assert!(!record.needs_summary());
}

#[test]
fn only_a_shorter_summary_is_kept() {
    for (summary, kept) in [
        (Ok(words(300)), true),
        (Ok(words(301)), false),
        (Ok(words(302)), false),
        (Ok(" \n ".into()), false),
        (Err("offline".into()), false),
    ] {
        let mut record = complete(150, 151);
        record.offer_summary(summary.clone());
        assert_eq!(record.summary.is_some(), kept, "{summary:?}");
        assert_eq!(record.summary_problem.is_none(), kept, "{summary:?}");
    }
}

#[test]
fn records_round_trip_through_their_conversation_item() {
    let mut record = complete(2, 3);
    record.codex = BothReply::Failed {
        reason: "offline".into(),
    };
    let item = record.to_item("record".into()).unwrap();
    assert_eq!(
        BothRecord::from_output(&item.name, &item.output),
        Some(record)
    );
    assert_eq!(BothRecord::from_output("other", &item.output), None);
}
