//! Filesystem utilities for WASM.

pub use crate::sys::stubs::fs::*;

// WASI has no permission bits, so a path need only exist to be executable.
// Whether it's readable or writable is up to the host: see `access`.
impl crate::sys::fs::PathExt for std::path::Path {
    fn readable(&self) -> bool {
        access(self, Access::Read)
    }

    fn writable(&self) -> bool {
        access(self, Access::Write)
    }

    fn executable(&self) -> bool {
        self.exists()
    }

    fn exists_and_is_block_device(&self) -> bool {
        false
    }

    fn exists_and_is_char_device(&self) -> bool {
        false
    }

    fn exists_and_is_fifo(&self) -> bool {
        false
    }

    fn exists_and_is_socket(&self) -> bool {
        false
    }

    fn exists_and_is_setgid(&self) -> bool {
        false
    }

    fn exists_and_is_setuid(&self) -> bool {
        false
    }

    fn exists_and_is_sticky_bit(&self) -> bool {
        false
    }

    fn get_device_and_inode(&self) -> Result<(u64, u64), crate::error::Error> {
        Ok((0, 0))
    }
}

#[derive(Clone, Copy)]
enum Access {
    Read,
    Write,
}

/// Returns whether `path` can be read or written. wasi-libc's `access` answers
/// from the rights of the preopened directory the path is under, so a file on a
/// read-only preopen isn't writable.
#[cfg(target_os = "wasi")]
fn access(path: &std::path::Path, access: Access) -> bool {
    let mode = match access {
        Access::Read => rustix::fs::Access::READ_OK,
        Access::Write => rustix::fs::Access::WRITE_OK,
    };
    rustix::fs::access(path, mode).is_ok()
}

/// Without WASI there's nothing to ask, so a path need only exist.
#[cfg(not(target_os = "wasi"))]
fn access(path: &std::path::Path, _access: Access) -> bool {
    path.exists()
}

/// Splits a PATH-like value into individual paths.
///
/// On WASM, `std::env::split_paths` is not available, so this
/// implementation splits by the `:` separator.
pub fn split_paths<T: AsRef<std::ffi::OsStr> + ?Sized>(
    s: &T,
) -> impl Iterator<Item = std::path::PathBuf> {
    s.as_ref()
        .to_str()
        .unwrap_or_default()
        .split(':')
        .map(std::path::PathBuf::from)
        .collect::<Vec<_>>()
        .into_iter()
}

/// Virtual `/dev/null` stream for wasm: reads return EOF and writes are discarded.
#[derive(Clone, Copy)]
struct NullStream;

impl std::io::Read for NullStream {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Ok(0)
    }
}

impl std::io::Write for NullStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl crate::openfiles::Stream for NullStream {
    fn clone_box(&self) -> Box<dyn crate::openfiles::Stream> {
        Box::new(*self)
    }
}

/// Opens a null `OpenFile` backed by an in-memory sink/EOF stream.
#[allow(
    clippy::unnecessary_wraps,
    reason = "matches the signature of the platforms that open an OS file"
)]
pub(crate) fn open_null() -> Result<crate::openfiles::OpenFile, crate::error::Error> {
    Ok(crate::openfiles::OpenFile::Stream(Box::new(NullStream)))
}

/// Intercepts `/dev/null` on wasm, where the WASI sandbox exposes no device files.
pub(crate) fn try_open_special_open_file(
    path: &std::path::Path,
) -> Option<Result<crate::openfiles::OpenFile, std::io::Error>> {
    if path == std::path::Path::new("/dev/null") {
        Some(Ok(crate::openfiles::OpenFile::Stream(Box::new(NullStream))))
    } else {
        None
    }
}

/// Returns the bytes of an OS string, keeping bytes that are not valid UTF-8.
///
/// This platform has no raw byte view of an OS string, so the lossy UTF-8
/// representation is used.
pub fn os_str_bytes(name: &std::ffi::OsStr) -> std::borrow::Cow<'_, [u8]> {
    match name.to_str() {
        Some(name) => std::borrow::Cow::Borrowed(name.as_bytes()),
        None => std::borrow::Cow::Owned(name.to_string_lossy().into_owned().into_bytes()),
    }
}

/// Builds an OS string from bytes, keeping bytes that are not valid UTF-8.
///
/// This platform has no raw byte view of an OS string, so the lossy UTF-8
/// representation is used.
pub fn os_str_from_bytes(bytes: &[u8]) -> std::borrow::Cow<'_, std::ffi::OsStr> {
    std::borrow::Cow::Owned(std::ffi::OsString::from(
        String::from_utf8_lossy(bytes).into_owned(),
    ))
}

/// Returns the bytes of a path, keeping bytes that are not valid UTF-8.
///
/// This platform has no raw byte view of a path, so the lossy UTF-8
/// representation is used.
pub fn path_into_bytes(path: &std::path::Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}
