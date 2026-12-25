//! Audex: the record one `/both` turn leaves in its conversation.
//!
//! Core writes it once both participants have settled, as a named tool-output item in the
//! turn. Clients present the turn from it, live and on replay. Codex's reply is also an
//! ordinary message in the same turn; the copy here is the exact text the display decision
//! was made on.

use crate::items::FunctionCallOutputItem;
use crate::items::FunctionCallOutputKind;
use crate::models::FunctionCallOutputBody;
use serde::Deserialize;
use serde::Serialize;

/// Two complete replies up to this many words, added together, are shown as written.
/// Longer pairs are summarised once.
pub const COMBINED_WORD_LIMIT: usize = 300;

/// Start of the operator's message in a `/both` turn.
pub const COMMAND_PREFIX: &str = "/both ";

/// Name of the tool-output item that carries the record.
pub const RECORD_NAME: &str = "audex_both";

/// How one participant's part of the turn ended.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum BothReply {
    Complete { text: String },
    Failed { reason: String },
    Interrupted,
}

impl BothReply {
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Complete { text } => Some(text),
            Self::Failed { .. } | Self::Interrupted => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BothRecord {
    pub codex: BothReply,
    pub claude: BothReply,
    /// Claude's attribution, including the model that answered.
    pub claude_name: String,
    /// Codex's accepted summary. A rejected summary is never kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Why two long replies are shown in full instead of summarised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_problem: Option<String>,
}

impl BothRecord {
    /// Both replies when both completed, Codex's first.
    pub fn complete(&self) -> Option<(&str, &str)> {
        self.codex.text().zip(self.claude.text())
    }

    pub fn needs_summary(&self) -> bool {
        self.combined_words()
            .is_some_and(|words| words > COMBINED_WORD_LIMIT)
    }

    /// Keeps `summary` only when it is shorter than the replies it stands for.
    pub fn offer_summary(&mut self, summary: Result<String, String>) {
        let combined = self.combined_words().unwrap_or_default();
        match summary {
            Ok(text) if word_count(&text) == 0 => {
                self.summary_problem = Some("Codex returned an empty summary".into());
            }
            Ok(text) if word_count(&text) >= combined => {
                self.summary_problem =
                    Some("Codex's summary was no shorter than the replies".into());
            }
            Ok(text) => self.summary = Some(text),
            Err(reason) => {
                self.summary_problem = Some(format!("Codex could not summarise them: {reason}"));
            }
        }
    }

    fn combined_words(&self) -> Option<usize> {
        self.complete()
            .map(|(codex, claude)| word_count(codex) + word_count(claude))
    }

    pub fn to_item(&self, id: String) -> serde_json::Result<FunctionCallOutputItem> {
        Ok(FunctionCallOutputItem {
            id,
            name: RECORD_NAME.into(),
            namespace: None,
            kind: Some(FunctionCallOutputKind::ToolResult),
            is_steer: false,
            output: FunctionCallOutputBody::Text(serde_json::to_string(self)?),
        })
    }

    /// Reads a record back from a conversation item, ignoring every other tool output.
    pub fn from_output(name: &str, output: &FunctionCallOutputBody) -> Option<Self> {
        match output {
            FunctionCallOutputBody::Text(text) if name == RECORD_NAME => {
                serde_json::from_str(text).ok()
            }
            _ => None,
        }
    }
}

fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

#[cfg(test)]
#[path = "audex_both_tests.rs"]
mod tests;
