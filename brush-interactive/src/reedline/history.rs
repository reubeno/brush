use crate::refs;

/// Remember the historical position and the original prefix across repeated search keys.
#[derive(Default)]
pub(super) struct PrefixSearch {
    previous_match: Option<PrefixMatch>,
}

struct PrefixMatch {
    id: reedline::HistoryItemId,
    line: String,
    insertion_point: usize,
    prefix_len: usize,
}

impl PrefixSearch {
    pub(super) fn step(
        &mut self,
        editor: &mut reedline::Reedline,
        direction: reedline::SearchDirection,
        native_history: bool,
    ) -> reedline::Result<()> {
        let line = editor.current_buffer_contents();
        let insertion_point = editor.current_insertion_point();
        if self
            .previous_match
            .as_ref()
            .is_some_and(|entry| entry.line != line)
        {
            self.previous_match = None;
        }
        let previous = self.previous_match.as_ref();
        let prefix_len = previous
            .filter(|entry| entry.insertion_point == insertion_point)
            .map_or(insertion_point, |entry| entry.prefix_len);
        let Some(prefix) = line.get(..prefix_len) else {
            return Ok(());
        };

        let history = editor.history();
        let mut query = reedline::SearchQuery::last_with_prefix(prefix.to_owned(), None);
        query.direction = direction;
        query.start_id = previous.map(|entry| entry.id);
        if query.start_id.is_none() && native_history {
            // Reedline does not expose its history cursor. When a native history key
            // recalled this line, start from its most recent exact match.
            let recalled =
                reedline::SearchQuery::last_with_search(reedline::SearchFilter::from_text_search(
                    reedline::CommandLineSearch::Exact(line.to_owned()),
                    None,
                ));
            query.start_id = history.search(recalled)?.first().and_then(|item| item.id);
        }
        if query.start_id.is_none() && direction == reedline::SearchDirection::Forward {
            return Ok(());
        }

        if let Some(item) = history.search(query)?.into_iter().next()
            && let Some(id) = item.id
        {
            let line = item.command_line;
            let insertion_point = if prefix_len == 0 {
                line.len()
            } else {
                prefix_len
            };
            editor.run_edit_commands(&[
                reedline::EditCommand::Clear,
                reedline::EditCommand::InsertString(line.clone()),
                reedline::EditCommand::MoveToPosition {
                    position: insertion_point,
                    select: false,
                },
            ]);
            self.previous_match = Some(PrefixMatch {
                id,
                line,
                insertion_point,
                prefix_len,
            });
        }

        Ok(())
    }
}

pub(crate) struct ReedlineHistory<SE: brush_core::ShellExtensions> {
    pub shell: refs::ShellRef<SE>,
}

impl<SE: brush_core::ShellExtensions> ReedlineHistory<SE> {
    fn lock_shell(&self) -> tokio::sync::MutexGuard<'_, brush_core::Shell<SE>> {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(self.shell.lock())
        })
    }
}

impl<SE: brush_core::ShellExtensions> reedline::History for ReedlineHistory<SE> {
    /// Updates or adds a new item to the saved history.
    ///
    /// # Arguments
    ///
    /// * `item` - The history item to save.
    fn save(&mut self, item: reedline::HistoryItem) -> reedline::Result<reedline::HistoryItem> {
        //
        // TODO(history): Evaluate a way to rationalize between this and the shared
        // history saving. For now, we need to do nothing here to avoid
        // duplicate history items since we are auto-updating the history
        // in a non-reedline-specific way.
        //

        Ok(item)
    }

    /// Loads a history item by its ID.
    ///
    /// # Arguments
    ///
    /// * `id` - The ID of the history item to load.
    fn load(&self, id: reedline::HistoryItemId) -> reedline::Result<reedline::HistoryItem> {
        let shell = self.lock_shell();

        // Get the history, retrieve the item, and translate the item it into reedline's format.
        get_shell_history(&shell)?
            .get_by_id(id.0)
            .map_err(brush_error_to_reedline)?
            .ok_or({
                reedline::ReedlineError(reedline::ReedlineErrorVariants::OtherHistoryError(
                    "history item not found",
                ))
            })
            .map(brush_history_item_to_reedline)
    }

    /// Counts all history items matching the given query.
    ///
    /// # Arguments
    ///
    /// * `query` - The search query to match against history items.
    fn count(&self, query: reedline::SearchQuery) -> reedline::Result<i64> {
        let query = reedline_history_query_into_brush(query)?;

        let shell = self.lock_shell();
        let count = get_shell_history(&shell)?
            .search(query)
            .map_err(brush_error_to_reedline)?
            .count();
        drop(shell);

        #[expect(clippy::cast_possible_wrap)]
        Ok(count as i64)
    }

    /// Searches through history, returning all items matching the given query.
    ///
    /// # Arguments
    ///
    /// * `query` - The search query to match against history items.
    #[expect(clippy::significant_drop_tightening)]
    fn search(&self, query: reedline::SearchQuery) -> reedline::Result<Vec<reedline::HistoryItem>> {
        let query = reedline_history_query_into_brush(query)?;
        let shell = self.lock_shell();
        let items = get_shell_history(&shell)?
            .search(query)
            .map_err(brush_error_to_reedline)?
            .map(|item| {
                // Translate the item into reedline's format.
                brush_history_item_to_reedline(item)
            })
            .collect::<Vec<_>>();

        Ok(items)
    }

    /// Update a history item.
    ///
    /// # Arguments
    ///
    /// * `id` - The ID of the history item to update.
    /// * `updater` - A function that takes a history item and returns an updated history item.
    fn update(
        &mut self,
        id: reedline::HistoryItemId,
        updater: &dyn Fn(reedline::HistoryItem) -> reedline::HistoryItem,
    ) -> reedline::Result<()> {
        // TODO(history): Understand atomicity expectations of reedline.
        let item = self.load(id)?;
        let updated_item = updater(item);
        self.save(updated_item)?;

        Ok(())
    }

    /// Delete all history items.
    fn clear(&mut self) -> reedline::Result<()> {
        let mut shell = self.lock_shell();

        // Get the history, retrieve the item, and translate the item it into reedline's format.
        get_shell_history_mut(&mut shell)?
            .clear()
            .map_err(brush_error_to_reedline)
    }

    /// Delete the history item with the given ID.
    ///
    /// # Arguments
    ///
    /// * `id` - The ID of the history item to delete.
    fn delete(&mut self, id: reedline::HistoryItemId) -> reedline::Result<()> {
        let mut shell = self.lock_shell();

        get_shell_history_mut(&mut shell)?
            .delete_item_by_id(id.0)
            .map_err(brush_error_to_reedline)
    }

    /// Sync all history items to backing storage.
    fn sync(&mut self) -> std::io::Result<()> {
        let mut shell = self.lock_shell();
        shell.save_history().map_err(std::io::Error::other)
    }

    /// Retrieves a unique ID for the current session.
    fn session(&self) -> Option<reedline::HistorySessionId> {
        // Not implemented for now.
        None
    }
}

fn brush_history_item_to_reedline(item: &brush_core::history::Item) -> reedline::HistoryItem {
    let mut rl_item = reedline::HistoryItem::from_command_line(item.command_line.as_str());
    rl_item.id = Some(reedline::HistoryItemId(item.id));
    // `start_timestamp` is left unset: nothing reads it with this history (only reedline's
    // sqlite backend does), and the item's timestamp stays available through brush's history.

    rl_item
}

fn brush_error_to_reedline(error: brush_core::Error) -> reedline::ReedlineError {
    reedline::ReedlineError::from(std::io::Error::other(error))
}

fn reedline_history_query_into_brush(
    query: reedline::SearchQuery,
) -> reedline::Result<brush_core::history::Query> {
    let mut result = brush_core::history::Query {
        direction: match query.direction {
            reedline::SearchDirection::Forward => brush_core::history::Direction::Forward,
            reedline::SearchDirection::Backward => brush_core::history::Direction::Backward,
        },
        max_items: query.limit,
        not_at_or_before_id: if matches!(query.direction, reedline::SearchDirection::Backward) {
            query.end_id.map(|id| id.0)
        } else {
            query.start_id.map(|id| id.0)
        },
        not_at_or_after_id: if matches!(query.direction, reedline::SearchDirection::Backward) {
            query.start_id.map(|id| id.0)
        } else {
            query.end_id.map(|id| id.0)
        },
        ..Default::default()
    };

    if let Some(cmdline_filter) = query.filter.command_line {
        result.command_line_filter = match cmdline_filter {
            reedline::CommandLineSearch::Exact(cmdline) => {
                Some(brush_core::history::CommandLineFilter::Exact(cmdline))
            }
            reedline::CommandLineSearch::Substring(cmdline) => {
                Some(brush_core::history::CommandLineFilter::Contains(cmdline))
            }
            reedline::CommandLineSearch::Prefix(cmdline) => {
                Some(brush_core::history::CommandLineFilter::Prefix(cmdline))
            }
        }
    }

    // Time bounds aren't supported: neither reedline nor brush sets them, and brush's
    // timestamps aren't handed to reedline.
    if query.start_time.is_some()
        || query.end_time.is_some()
        || query.filter.cwd_exact.is_some()
        || query.filter.cwd_prefix.is_some()
        || query.filter.exit_successful.is_some()
        || query.filter.hostname.is_some()
        || query.filter.session.is_some()
    {
        return Err(reedline::ReedlineError(
            reedline::ReedlineErrorVariants::HistoryFeatureUnsupported {
                history: "(default)",
                feature: "search filter",
            },
        ));
    }

    Ok(result)
}

fn get_shell_history<'a, SE: brush_core::ShellExtensions>(
    shell: &'a tokio::sync::MutexGuard<'_, brush_core::Shell<SE>>,
) -> Result<&'a brush_core::history::History, reedline::ReedlineError> {
    shell.history().ok_or({
        reedline::ReedlineError(reedline::ReedlineErrorVariants::HistoryFeatureUnsupported {
            history: "(default)",
            feature: "load",
        })
    })
}

fn get_shell_history_mut<'a, SE: brush_core::ShellExtensions>(
    shell: &'a mut tokio::sync::MutexGuard<'_, brush_core::Shell<SE>>,
) -> Result<&'a mut brush_core::history::History, reedline::ReedlineError> {
    shell.history_mut().ok_or({
        reedline::ReedlineError(reedline::ReedlineErrorVariants::HistoryFeatureUnsupported {
            history: "(default)",
            feature: "load",
        })
    })
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn, reason = "assertions in a fallible test")]
mod tests {
    use super::*;
    use reedline::History as _;

    /// A count is of the items that match the query.
    #[tokio::test(flavor = "multi_thread")]
    async fn count_counts_matching_items() -> Result<(), Box<dyn std::error::Error>> {
        // An interactive shell keeps history; with no HISTFILE, it's not loaded or saved.
        let mut shell = brush_core::Shell::builder()
            .interactive(true)
            .profile(brush_core::ProfileLoadBehavior::Skip)
            .rc(brush_core::RcLoadBehavior::Skip)
            .var("HISTFILE", brush_core::ShellVariable::new(""))
            .build()
            .await?;
        let history = shell.history_mut().ok_or("no history")?;
        for line in ["ls", "echo a", "echo b"] {
            history.add(brush_core::history::Item::new(line))?;
        }
        let history = ReedlineHistory {
            shell: std::sync::Arc::new(tokio::sync::Mutex::new(shell)),
        };

        let everything =
            || reedline::SearchQuery::everything(reedline::SearchDirection::Backward, None);
        assert_eq!(history.count(everything())?, 3);

        let mut echo = everything();
        echo.filter = reedline::SearchFilter::from_text_search(
            reedline::CommandLineSearch::Prefix("echo".to_owned()),
            None,
        );
        assert_eq!(history.count(echo)?, 2);

        Ok(())
    }
}
