//! `/both`: how one joint Codex and Claude turn is requested, recognised and presented.
//!
//! The live conversation, replay and transcripts all present a turn from the record it
//! ends with, so a reopened conversation looks the same as the original.

use crate::git_action_directives::parse_assistant_markdown;
use crate::history_cell::AgentMarkdownCell;
use crate::history_cell::HistoryCell;
use crate::history_cell::new_error_event;
use crate::history_cell::new_info_event;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::UserInput;
use codex_protocol::audex_both::BothRecord;
use codex_protocol::audex_both::BothReply;
use codex_protocol::audex_both::COMMAND_PREFIX;
use codex_protocol::audex_both::RECORD_NAME;
use codex_protocol::models::MessagePhase;
use std::path::Path;

pub(crate) const USAGE: &str = "Usage: /both [--model MODEL] [--audit RUN_ID | --no-audit] <question> (asks Codex and Claude the same question separately; the options apply to Claude, as in /claude). /both on its own opens earlier original replies.";

/// Claude's part of a joint turn, sent beside the ordinary Codex turn.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClaudeRoute {
    pub(crate) message: String,
    pub(crate) model: Option<String>,
    pub(crate) audit: Option<String>,
}

/// Reads the command back from the text of a joint turn's operator message.
pub(crate) fn request(text: &str) -> Option<crate::claude::Request> {
    crate::claude::parse(text.strip_prefix(COMMAND_PREFIX)?).ok()
}

fn question(content: &[UserInput]) -> Option<String> {
    content.iter().find_map(|input| match input {
        UserInput::Text { text, .. } => request(text).map(|request| request.message),
        _ => None,
    })
}

pub(crate) fn is_question(content: &[UserInput]) -> bool {
    question(content).is_some()
}

pub(crate) fn is_record(item: &ThreadItemPayload) -> bool {
    matches!(item, ThreadItemPayload::FunctionCallOutput { name, .. } if name == RECORD_NAME)
}

/// The settled record. An item that has only started carries none.
pub(crate) fn record(item: &ThreadItemPayload) -> Option<BothRecord> {
    match item {
        ThreadItemPayload::FunctionCallOutput { name, output, .. } => {
            BothRecord::from_output(name, output)
        }
        _ => None,
    }
}

/// Codex's answer, or text that could turn out to be it, rather than progress narration.
pub(crate) fn may_be_answer(item: &ThreadItemPayload) -> bool {
    matches!(item, ThreadItemPayload::AgentMessage { phase, .. }
        if *phase != Some(MessagePhase::Commentary))
}

/// Removes the ordinary message holding a Codex reply that the turn's record also carries.
pub(crate) fn without_repeats(
    items: impl IntoIterator<Item = ThreadItemPayload>,
) -> Vec<ThreadItemPayload> {
    let mut visible: Vec<ThreadItemPayload> = Vec::new();
    for item in items {
        if record(&item).is_some_and(|record| record.codex.text().is_some()) {
            let turn = visible
                .iter()
                .rposition(|item| matches!(item, ThreadItemPayload::UserMessage { .. }))
                .unwrap_or_default();
            if let Some(answer) = visible[turn..].iter().rposition(may_be_answer) {
                visible.remove(turn + answer);
            }
        }
        visible.push(item);
    }
    visible
}

fn attributed(name: &str, text: &str) -> String {
    format!("**{name}**\n\n{text}")
}

/// The Markdown shown for a settled turn: the summary alone, or each complete reply.
pub(crate) fn messages(record: &BothRecord, cwd: &Path) -> Vec<String> {
    let visible = |name: &str, text: &str| {
        attributed(name, &parse_assistant_markdown(text, cwd).visible_markdown)
    };
    if let Some(summary) = &record.summary {
        return vec![visible("Codex's summary of both replies", summary)];
    }
    replies(record)
        .into_iter()
        .filter_map(|(name, reply)| Some(visible(name, reply.text()?)))
        .collect()
}

/// Each message is its own cell, so unfinished Markdown in one can't affect the other.
pub(crate) fn cells(record: &BothRecord, cwd: &Path) -> Vec<Box<dyn HistoryCell>> {
    let mut cells: Vec<Box<dyn HistoryCell>> = Vec::new();
    for message in messages(record, cwd) {
        cells.push(Box::new(AgentMarkdownCell::new_with_inline_visualizations(
            message, cwd, /*inline_visualization_context*/ None,
        )));
    }
    for (name, reply) in replies(record) {
        match reply {
            BothReply::Complete { .. } => {}
            BothReply::Failed { reason } => cells.push(Box::new(new_error_event(format!(
                "{name} did not complete a reply: {reason}"
            )))),
            BothReply::Interrupted => cells.push(Box::new(new_info_event(
                format!("{name} was interrupted before completing a reply."),
                /*hint*/ None,
            ))),
        }
    }
    if record.summary.is_some() {
        cells.push(Box::new(new_info_event(
            format!("Codex and {} each replied in full.", record.claude_name),
            Some("Type /both to open either original.".into()),
        )));
    } else if let Some(problem) = &record.summary_problem {
        cells.push(Box::new(new_info_event(
            format!("Both replies are shown in full. {problem}."),
            /*hint*/ None,
        )));
    }
    cells
}

fn replies(record: &BothRecord) -> [(&str, &BothReply); 2] {
    [
        ("Codex", &record.codex),
        (record.claude_name.as_str(), &record.claude),
    ]
}

/// One complete reply from an earlier joint turn, as its author wrote it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Original {
    pub(crate) name: String,
    pub(crate) question: String,
    text: String,
}

impl Original {
    pub(crate) fn markdown(&self) -> String {
        // The question may contain any Markdown. Keep it on one plain line.
        let question = self.question.split_whitespace().collect::<Vec<_>>();
        attributed(
            &format!("{}'s original reply", self.name),
            &format!("Question: {}\n\n{}", question.join(" "), self.text),
        )
    }
}

/// Every retained original in the conversation, newest turn first.
pub(crate) fn originals(turns: &[Turn]) -> Vec<Original> {
    let mut originals = Vec::new();
    for turn in turns.iter().rev() {
        let Some(record) = turn.item_payloads().find_map(record) else {
            continue;
        };
        let question = turn
            .item_payloads()
            .find_map(|item| match item {
                ThreadItemPayload::UserMessage { content, .. } => question(content),
                _ => None,
            })
            .unwrap_or_default();
        for (name, reply) in replies(&record) {
            if let Some(text) = reply.text() {
                originals.push(Original {
                    name: name.to_owned(),
                    question: question.clone(),
                    text: text.to_owned(),
                });
            }
        }
    }
    originals
}

#[cfg(test)]
#[path = "both_tests.rs"]
mod tests;
