//! History management for shells.

use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
};

use crate::{
    ExecutionParameters, error,
    history::{History, HistoryControl, HistoryFileRead, MAX_HISTORY_FILE_SIZE},
    openfiles,
};

impl<SE: crate::extensions::ShellExtensions> crate::Shell<SE> {
    pub(super) fn load_history(&self) -> Result<Option<crate::history::History>, error::Error> {
        let Some(history_path) = self.history_file_path() else {
            return Ok(None);
        };

        let mut options = std::fs::File::options();
        options.read(true);

        let mut history_file =
            self.open_file(&options, history_path, &self.default_exec_params())?;

        // Check on the file's size.
        if let openfiles::OpenFile::File(file) = &mut history_file {
            let file_metadata = file.metadata()?;
            let file_size = file_metadata.len();

            // If the file is empty, no reason to try reading it. Note that this will also
            // end up excluding non-regular files that report a 0 file size but appear
            // to have contents when read.
            if file_size == 0 {
                return Ok(None);
            }

            // Bail if the file is unrealistically large. For now we just refuse to import it.
            if file_size > MAX_HISTORY_FILE_SIZE {
                return Err(error::ErrorKind::HistoryFileTooLargeToImport.into());
            }
        }

        let history = History::import_file(history_file, self.history_file_read_options(0))?;
        Ok(Some(history))
    }

    /// Appends history entries from a file resolved in the current shell context.
    /// When `only_new` is set, the import skips lines before the session's read
    /// position. That position carries across file names.
    pub fn append_history_file(
        &mut self,
        path: &Path,
        params: &ExecutionParameters,
        only_new: bool,
    ) -> Result<(), error::Error> {
        let skip_lines = if only_new {
            self.history.as_ref().map_or(0, History::file_lines_read)
        } else {
            0
        };
        let imported = self.read_history_file(path, params, skip_lines);
        self.history_mut_or_init().append_file_lines(imported)
    }

    fn read_history_file(
        &self,
        path: &Path,
        params: &ExecutionParameters,
        skip_lines: usize,
    ) -> Result<History, error::Error> {
        let options = self.history_file_read_options(skip_lines);
        let path = self.absolute_path(path);
        if let Some(fd) = super::fs::shell_fd_path_to_fd(&path) {
            let file = params
                .try_fd(self, fd)
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            let (reader, size) = crate::sys::fd::read_regular_file_from_start(&file)?;
            return import_history_file(reader, size, options);
        }

        let file = std::fs::File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
        }
        import_history_file(file, metadata.len(), options)
    }

    fn history_file_read_options(&self, skip_lines: usize) -> HistoryFileRead {
        HistoryFileRead {
            skip_lines,
            time_format_set: self.env.is_set("HISTTIMEFORMAT"),
            multiline_files: self.history.as_ref().is_some_and(History::multiline_files),
            timestamp_marker: self.env.history_comment(),
        }
    }

    /// Returns the list for an explicit history operation, creating it if necessary.
    /// This does not enable automatic history recording.
    pub fn history_mut_or_init(&mut self) -> &mut History {
        self.history.get_or_insert_with(History::default)
    }

    /// Records a history entry with the session's current timestamp marker.
    pub fn record_history_entry(&mut self, command: impl Into<String>) -> Result<(), error::Error> {
        let marker = self.env.history_comment();
        self.history_mut_or_init()
            .add_recorded(crate::history::Item::new(command), marker)
    }

    /// Returns the path to the history file used by the shell, if one is set.
    pub fn history_file_path(&self) -> Option<PathBuf> {
        self.env_str("HISTFILE")
            .filter(|s| !s.is_empty())
            .map(|s| PathBuf::from(s.into_owned()))
    }

    /// Returns the path to the history file used by the shell, if one is set.
    pub fn history_time_format(&self) -> Option<String> {
        self.env_str("HISTTIMEFORMAT").map(|s| s.into_owned())
    }

    /// Writes the session history using the current history file settings.
    ///
    /// When appending, only entries that the session has not already written are saved.
    pub fn write_history_file(&mut self, path: &Path, append: bool) -> Result<(), error::Error> {
        let path = self.absolute_path(path);
        let marker = self.history_write_marker();
        self.history_mut_or_init()
            .flush_file(path, append, append, marker)
    }

    fn history_write_marker(&self) -> Option<u8> {
        self.env
            .is_set("HISTTIMEFORMAT")
            .then(|| self.env.history_comment())
    }

    /// Saves history back to any backing storage.
    pub fn save_history(&mut self) -> Result<(), error::Error> {
        let marker = self.history_write_marker();
        if let Some(history_file_path) = self.history_file_path()
            && let Some(history) = &mut self.history
        {
            // TODO(history): Observe options.append_to_history_file
            history.flush_file(
                history_file_path,
                true, /* append? */
                true, /* unsaved items only? */
                marker,
            )?;
        }

        Ok(())
    }

    /// Adds a command to history. Like bash, an interactive shell leaves it out or makes room
    /// for it as the colon-separated values of `HISTCONTROL` say:
    ///
    /// - `ignorespace`: leave it out if it starts with a space.
    /// - `ignoredups`: leave it out if it's the same as the last entry.
    /// - `ignoreboth`: both of those.
    /// - `erasedups`: first remove any earlier entries the same as it.
    pub fn add_to_history(&mut self, command: &str) -> Result<(), error::Error> {
        if !self.options.enable_command_history {
            return Ok(());
        }
        let controls = if self.options.interactive {
            self.env_str("HISTCONTROL")
                .map(|value| HistoryControl::parse_list(&value))
                .unwrap_or_default()
        } else {
            BTreeSet::new()
        };

        let history = self.history_mut_or_init();

        if controls.contains(&HistoryControl::IgnoreSpace) && command.starts_with(' ') {
            return Ok(());
        }

        // Like bash, save the command as typed, surrounding whitespace and all, but leave out
        // blank ones.
        if command.trim().is_empty() {
            return Ok(());
        }

        if controls.contains(&HistoryControl::IgnoreDups)
            && history
                .last()
                .is_some_and(|last| last.command_line == command)
        {
            return Ok(());
        }
        if controls.contains(&HistoryControl::EraseDups) {
            history.retain(|item| item.command_line != command);
        }

        self.record_history_entry(command)
    }
}

fn import_history_file(
    reader: impl io::Read,
    size: u64,
    options: HistoryFileRead,
) -> Result<History, error::Error> {
    if size > MAX_HISTORY_FILE_SIZE {
        return Err(error::ErrorKind::HistoryFileTooLargeToImport.into());
    }
    History::import_file(reader, options)
}
