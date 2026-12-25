//! Finds the retained original replies of earlier `/both` turns.
use super::*;
use crate::app_server_session::HistoryHydrationScope;

impl App {
    pub(super) async fn open_both_originals(
        &mut self,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
    ) {
        if self.current_displayed_thread_id() != Some(thread_id) {
            return;
        }
        match both_originals(app_server, thread_id).await {
            Ok(originals) => self.chat_widget.show_both_originals(originals),
            // A conversation has no saved history until its first message.
            Err(error) if format!("{error:#}").contains("is not materialized yet") => {
                self.chat_widget.show_both_originals(Vec::new());
            }
            Err(error) => self
                .chat_widget
                .add_error_message(format!("Could not read earlier replies: {error:#}")),
        }
    }
}

/// Reads the whole saved conversation, because the screen may hold only its recent turns.
async fn both_originals(
    app_server: &mut AppServerSession,
    thread_id: ThreadId,
) -> Result<Vec<crate::both::Original>> {
    let mut thread = app_server
        .thread_read(thread_id, /*include_turns*/ false)
        .await?;
    app_server
        .hydrate_initial_thread_history(
            &mut thread,
            /*turn_cursor*/ None,
            /*item_cursor*/ None,
            /*config*/ None,
            /*local_settings*/ None,
            HistoryHydrationScope::FullTranscript,
        )
        .await?;
    Ok(crate::both::originals(&thread.turns))
}
