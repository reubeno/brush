//! Environment variable retrieval for Unix platforms.

/// Retrieves environment variables from the host process.
///
/// On Unix, this is a direct passthrough to [`std::env::vars()`].
pub(crate) fn get_host_env_vars() -> impl Iterator<Item = (String, String)> {
    std::env::vars()
}

/// Converts an OS string to the bytes a shell value stores.
///
/// On Unix the bytes are kept exactly as the OS has them.
pub(crate) fn os_string_into_bytes(value: std::ffi::OsString) -> Vec<u8> {
    use std::os::unix::ffi::OsStringExt as _;

    value.into_vec()
}
