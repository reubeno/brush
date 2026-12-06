//! Anonymous pipes backed by the operating system.

use std::io::Write as _;
use std::path::Path;

pub(crate) use std::io::{PipeReader, PipeWriter, pipe};

use crate::openfiles::OpenFile;

/// Documents larger than this skip the pipe and go straight to a temporary file.
///
/// This is only an optimization: a pipe that can't take the whole document is
/// detected regardless of its actual capacity, so this needn't match any
/// platform's pipe size.
const MAX_PIPED_CONTENTS_LEN: usize = 64 * 1024;

/// Returns a readable file that yields `contents` and then end-of-file, e.g. for
/// a here-document or here-string.
///
/// Small contents are written into a pipe, when the pipe can take all of them
/// without blocking. Anything else is written to a temporary file, preferably
/// in `temp_dir` (see [`temp_file_with_contents`]), which is unlinked before
/// this returns; the returned file is opened read-only.
///
/// Never blocks waiting for a reader, regardless of the size of `contents`.
pub(crate) fn reader_with_contents(
    contents: &[u8],
    temp_dir: Option<&Path>,
) -> std::io::Result<OpenFile> {
    if contents.is_empty() {
        // Dropping the writer leaves a pipe that immediately reports end-of-file.
        let (reader, _) = pipe()?;
        return Ok(reader.into());
    }

    if contents.len() <= MAX_PIPED_CONTENTS_LEN
        && let Some(reader) = try_fill_pipe(contents)?
    {
        return Ok(reader.into());
    }

    temp_file_with_contents(contents, temp_dir).map(Into::into)
}

/// Tries to write all of `contents` into a new pipe without blocking. Returns
/// the pipe's read end, its write end closed, if all of `contents` fit; returns
/// `None` if they didn't, in which case the pipe is discarded.
#[cfg(unix)]
fn try_fill_pipe(contents: &[u8]) -> std::io::Result<Option<PipeReader>> {
    use nix::fcntl::{FcntlArg, OFlag, fcntl};

    let (reader, mut writer) = pipe()?;

    // Only the write end is made non-blocking; the reader of the pipe gets a
    // blocking read end, as it would for any other pipe. If the flag can't be
    // set, there's no way to write safely, so leave it to the caller's fallback.
    let set_nonblocking = fcntl(&writer, FcntlArg::F_GETFL).and_then(|flags| {
        let flags = OFlag::from_bits_retain(flags) | OFlag::O_NONBLOCK;
        fcntl(&writer, FcntlArg::F_SETFL(flags))
    });
    if set_nonblocking.is_err() {
        return Ok(None);
    }

    // Write once rather than with `write_all`, which would retry after a
    // partial write. Any shortfall means the pipe holds a prefix of the
    // contents, so it can't be reused.
    match writer.write(contents) {
        Ok(written) if written == contents.len() => Ok(Some(reader)),
        Ok(_) => Ok(None),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// Anonymous pipes can't be written without blocking here, so contents always
/// go to a temporary file.
#[cfg(not(unix))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "matches the signature on other platforms"
)]
const fn try_fill_pipe(_contents: &[u8]) -> std::io::Result<Option<PipeReader>> {
    Ok(None)
}

/// Writes `contents` to a new temporary file and returns that file reopened
/// read-only. The file is removed before this returns; the returned handle
/// keeps its data alive.
///
/// The file goes in `temp_dir`, if given and usable; failing that, in the
/// system's temporary directory; and failing that, on Unix, in `/tmp`.
fn temp_file_with_contents(
    contents: &[u8],
    temp_dir: Option<&Path>,
) -> std::io::Result<std::fs::File> {
    let system_temp_dir = std::env::temp_dir();
    let mut candidates: Vec<&Path> = temp_dir.into_iter().collect();
    candidates.push(&system_temp_dir);
    if cfg!(unix) {
        candidates.push(Path::new("/tmp"));
    }
    candidates.dedup();

    let mut last_err = None;
    for dir in candidates {
        match temp_file_in_with_contents(contents, dir) {
            Ok(file) => return Ok(file),
            Err(err) => last_err = Some(err),
        }
    }

    Err(last_err.unwrap_or_else(|| std::io::Error::other("no temporary directory")))
}

/// Writes `contents` to a new temporary file in `dir`; see
/// [`temp_file_with_contents`].
fn temp_file_in_with_contents(contents: &[u8], dir: &Path) -> std::io::Result<std::fs::File> {
    let mut temp_file = tempfile::Builder::new()
        .prefix("brush-here-")
        .tempfile_in(dir)?;

    temp_file.write_all(contents)?;
    temp_file.flush()?;

    // Reopen the file read-only, so the command reading it can't write to it.
    let reader = std::fs::File::open(temp_file.path())?;

    // Closing the temporary file closes the write handle and deletes the file.
    temp_file.close()?;

    Ok(reader)
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn, reason = "assertions in a fallible test")]
mod tests {
    use std::io::Read as _;

    use super::*;

    fn read_all(file: OpenFile) -> std::io::Result<Vec<u8>> {
        let mut file = file;
        let mut read = Vec::new();
        file.read_to_end(&mut read)?;
        Ok(read)
    }

    #[test]
    fn empty_contents_read_as_empty() -> std::io::Result<()> {
        assert_eq!(read_all(reader_with_contents(b"", None)?)?, b"");
        Ok(())
    }

    #[test]
    fn small_contents_use_a_pipe() -> std::io::Result<()> {
        let file = reader_with_contents(b"hello\n", None)?;
        if cfg!(unix) {
            assert!(matches!(file, OpenFile::PipeReader(_)));
        }
        assert_eq!(read_all(file)?, b"hello\n");
        Ok(())
    }

    #[test]
    fn contents_around_and_beyond_pipe_sizes_are_read_whole() -> std::io::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        for len in [
            16 * 1024,
            MAX_PIPED_CONTENTS_LEN - 1,
            MAX_PIPED_CONTENTS_LEN,
            MAX_PIPED_CONTENTS_LEN + 1,
            1024 * 1024,
        ] {
            #[allow(clippy::cast_possible_truncation, reason = "wraps intentionally")]
            let contents: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let file = reader_with_contents(&contents, Some(temp_dir.path()))?;
            assert_eq!(read_all(file)?, contents, "length {len}");
        }

        // Nothing is left behind in the temporary directory.
        assert_eq!(std::fs::read_dir(temp_dir.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn temp_file_is_read_only() -> std::io::Result<()> {
        let mut file = temp_file_with_contents(b"data", None)?;
        assert!(file.write_all(b"more").is_err());
        Ok(())
    }

    #[test]
    fn unusable_temp_dir_falls_back_to_the_system_one() -> std::io::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let missing = temp_dir.path().join("missing");
        let contents = vec![b'x'; MAX_PIPED_CONTENTS_LEN + 1];
        let file = reader_with_contents(&contents, Some(&missing))?;
        assert_eq!(read_all(file)?, contents);
        Ok(())
    }
}
