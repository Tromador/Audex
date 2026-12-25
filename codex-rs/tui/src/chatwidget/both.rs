//! Presents `/both` turns: neither answer appears until the turn's record settles how to show them.
use super::*;

/// A joint turn, from its operator message onwards.
pub(super) enum BothTurn {
    /// Codex's latest answer is held back until the record arrives.
    Waiting(Option<Box<ThreadItemPayload>>),
    Presented,
}

impl ChatWidget {
    /// Explains why a `/both` question can't be sent, before its draft is consumed.
    pub(super) fn accepts_both(&mut self, args: &str, has_images: bool) -> bool {
        let problem = if has_images {
            "/both currently accepts text only. Remove the image attachment before sending."
        } else if crate::claude::parse(args).is_err() {
            crate::both::USAGE
        } else {
            return true;
        };
        self.add_error_message(problem.into());
        false
    }

    /// Returns true when the item belongs to a joint turn's presentation and must not be
    /// rendered in the ordinary way.
    pub(super) fn both_item(
        &mut self,
        turn_id: &str,
        item: &ThreadItemPayload,
        source: ThreadItemRenderSource,
    ) -> bool {
        match item {
            ThreadItemPayload::UserMessage { content, .. } if crate::both::is_question(content) => {
                self.transcript
                    .both_turns
                    .entry(turn_id.to_owned())
                    .or_insert(BothTurn::Waiting(None));
                false
            }
            item if crate::both::may_be_answer(item) => {
                let earlier = match self.transcript.both_turns.get_mut(turn_id) {
                    None => return false,
                    Some(BothTurn::Presented) => return true,
                    Some(BothTurn::Waiting(held)) => held.replace(Box::new(item.clone())),
                };
                // Codex carried on, so what looked like its answer was progress.
                if let Some(earlier) = earlier.filter(|earlier| earlier.id() != item.id()) {
                    self.render_held_answer(turn_id, *earlier, source);
                }
                if !source.is_replay() {
                    self.set_status_header("Waiting for both replies".to_owned());
                }
                true
            }
            item if crate::both::is_record(item) => {
                if let Some(record) = crate::both::record(item) {
                    self.present_both(turn_id, &record, source);
                } else if !source.is_replay() {
                    self.set_status_header("Preparing both replies".to_owned());
                }
                true
            }
            _ => false,
        }
    }

    pub(super) fn is_both_turn(&self, turn_id: &str) -> bool {
        self.transcript.both_turns.contains_key(turn_id)
    }

    /// Codex can fail while Claude is still answering. The error is reported when the turn ends.
    pub(super) fn defers_both_error(&self, notification: &ErrorNotification) -> bool {
        matches!(
            self.transcript.both_turns.get(&notification.turn_id),
            Some(BothTurn::Waiting(_))
        ) && !matches!(
            notification.error.codex_error_info,
            Some(AppServerCodexErrorInfo::ActiveTurnNotSteerable { .. })
        )
    }

    /// A turn that ended without a visible record still shows Codex's answer. That covers a
    /// missed event, a crash and an ordinary prompt that merely starts with the command.
    pub(super) fn finish_both_turn(&mut self, turn: &Turn, source: ThreadItemRenderSource) {
        if turn.status == TurnStatus::InProgress
            || !matches!(
                self.transcript.both_turns.get(&turn.id),
                Some(BothTurn::Waiting(_))
            )
        {
            return;
        }
        if let Some(record) = turn.item_payloads().find_map(crate::both::record) {
            self.present_both(&turn.id, &record, source);
        } else if let Some(BothTurn::Waiting(Some(held))) =
            self.transcript.both_turns.remove(&turn.id)
        {
            self.handle_thread_item(*held, turn.id.clone(), source);
        }
    }

    fn present_both(
        &mut self,
        turn_id: &str,
        record: &codex_protocol::audex_both::BothRecord,
        source: ThreadItemRenderSource,
    ) {
        match self
            .transcript
            .both_turns
            .insert(turn_id.to_owned(), BothTurn::Presented)
        {
            Some(BothTurn::Presented) => return,
            Some(BothTurn::Waiting(Some(held))) if record.codex.text().is_none() => {
                self.render_held_answer(turn_id, *held, source);
            }
            Some(BothTurn::Waiting(_)) | None => {}
        }
        self.prepare_assistant_message();
        let cwd = self.config.cwd.clone();
        for cell in crate::both::cells(record, cwd.as_path()) {
            self.add_boxed_history(cell);
        }
        let messages = crate::both::messages(record, cwd.as_path());
        if !messages.is_empty() {
            let shown = messages.join("\n\n");
            self.transcript.record_agent_markdown(shown.clone(), shown);
        }
        self.request_redraw();
    }

    fn render_held_answer(
        &mut self,
        turn_id: &str,
        item: ThreadItemPayload,
        source: ThreadItemRenderSource,
    ) {
        let state = self.transcript.both_turns.remove(turn_id);
        self.handle_thread_item(item, turn_id.to_owned(), source);
        if let Some(state) = state {
            self.transcript.both_turns.insert(turn_id.to_owned(), state);
        }
    }

    pub(crate) fn show_both_originals(&mut self, originals: Vec<crate::both::Original>) {
        let Some(thread_id) = self.thread_id() else {
            return;
        };
        if originals.is_empty() {
            self.add_info_message(crate::both::USAGE.into(), /*hint*/ None);
            return;
        }
        let items = originals
            .into_iter()
            .map(|original| {
                let question = original.question.split_whitespace().collect::<Vec<_>>();
                let question = question.join(" ");
                SelectionItem {
                    name: format!("{} — {}", original.name, truncate_text(&question, 80)),
                    search_value: Some(format!("{} {question}", original.name)),
                    actions: vec![Box::new(move |tx| {
                        tx.send(AppEvent::AuditReport {
                            thread_id,
                            report: crate::audit::ReportPresentation {
                                markdown: original.markdown(),
                                cwd: None,
                            },
                        });
                    })],
                    dismiss_on_select: true,
                    ..Default::default()
                }
            })
            .collect();
        self.bottom_pane.show_selection_view(SelectionViewParams {
            view_id: Some("both-originals"),
            title: Some("Original replies".into()),
            subtitle: Some("Newest first · /both <question> asks Codex and Claude again".into()),
            items,
            is_searchable: true,
            row_display: crate::bottom_pane::SelectionRowDisplay::SingleLine,
            ..SelectionViewParams::picker()
        });
        self.request_redraw();
    }
}
