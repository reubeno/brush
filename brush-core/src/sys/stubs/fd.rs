//! File descriptor utilities.

use crate::{ShellFd, error, openfiles};

/// Stub implementation for platforms that do not support enumerating file descriptors.
pub fn try_iter_open_fds() -> impl Iterator<Item = (ShellFd, openfiles::OpenFile)> {
    std::iter::empty()
}

/// Stub implementation for platforms that do not support opening file descriptors.
pub fn try_get_file_for_open_fd(_fd: ShellFd) -> Option<openfiles::OpenFile> {
    None
}

/// Stub implementation for platforms without native shell file descriptors.
pub(crate) fn read_regular_file_from_start(
    _file: &openfiles::OpenFile,
) -> std::io::Result<(std::io::Empty, u64)> {
    Err(std::io::ErrorKind::Unsupported.into())
}
