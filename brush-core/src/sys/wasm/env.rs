//! Environment variable retrieval for wasm platforms.

/// Retrieves environment variables from the host process.
///
/// A direct passthrough to [`std::env::vars()`]: WASI hosts supply the
/// environment, while targets without one (e.g., `wasm32-unknown-unknown`)
/// yield no variables.
pub(crate) fn get_host_env_vars() -> impl Iterator<Item = (String, String)> {
    std::env::vars()
}

/// Converts an OS string to the bytes a shell value stores.
///
/// This platform has no raw byte view of an OS string, so the lossy UTF-8
/// representation is used.
pub(crate) fn os_string_into_bytes(value: std::ffi::OsString) -> Vec<u8> {
    match value.into_string() {
        Ok(value) => value.into_bytes(),
        Err(value) => value.to_string_lossy().into_owned().into_bytes(),
    }
}
