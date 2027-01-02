use crate::{error, trace_categories};
use std::path::PathBuf;

// TODO: replace nix with <https://github.com/rust-lang/rust/issues/166252>
use nix::unistd::{self, Gid, Group, Uid, User};

pub(crate) fn is_root() -> bool {
    unistd::getuid().is_root()
}

pub(crate) fn get_user_home_dir(username: &str) -> Option<PathBuf> {
    User::from_name(username).ok().flatten().map(|u| u.dir)
}

fn get_current_user() -> Option<User> {
    User::from_uid(unistd::getuid()).ok().flatten()
}

pub(crate) fn get_current_user_home_dir() -> Option<PathBuf> {
    get_current_user().map(|u| u.dir)
}

pub(crate) fn get_current_user_default_shell() -> Option<PathBuf> {
    get_current_user().map(|u| u.shell)
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_current_uid() -> Result<u32, error::Error> {
    Ok(unistd::getuid().as_raw())
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_current_gid() -> Result<u32, error::Error> {
    Ok(unistd::getgid().as_raw())
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_effective_uid() -> Result<u32, error::Error> {
    Ok(unistd::geteuid().as_raw())
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_effective_gid() -> Result<u32, error::Error> {
    Ok(unistd::getegid().as_raw())
}

pub(crate) fn get_current_username() -> Result<String, error::Error> {
    let user = get_current_user().ok_or_else(|| error::ErrorKind::NoCurrentUser)?;
    Ok(user.name)
}

pub(crate) fn get_user_group_ids() -> Result<Vec<u32>, error::Error> {
    let groups = get_current_user_groups()?;
    #[cfg(not(target_vendor = "apple"))]
    let ids = groups.into_iter().map(|g| g.gid.as_raw()).collect();
    #[cfg(target_vendor = "apple")]
    let ids = groups.into_iter().map(|g| g.gid()).collect();
    Ok(ids)
}

pub(crate) fn get_all_users() -> Result<Vec<String>, error::Error> {
    // TODO(#475): uzers::all_users() is available but unsafe; for now we just return the current
    // user. That's better than nothing.
    let user = get_current_username()?;
    Ok(vec![user])
}

pub(crate) fn get_all_groups() -> Result<Vec<String>, error::Error> {
    // TODO(#475): uzers::all_groups() is available but unsafe; for now we just return the current
    // user's groups. That's better than nothing.
    let groups = get_current_user_groups()?;
    #[cfg(not(target_vendor = "apple"))]
    let group_names = groups.into_iter().map(|g| g.name);
    #[cfg(target_vendor = "apple")]
    let group_names = groups.into_iter().map(|g| g.name());
    Ok(group_names.collect())
}

#[cfg(not(target_vendor = "apple"))]
fn get_current_user_groups() -> Result<Vec<nix::unistd::Group>, error::Error> {
    let uid = Uid::current();
    let user = User::from_uid(uid)
        .ok()
        .flatten()
        .ok_or(error::ErrorKind::NoCurrentUser)?;
    let user_cstr =
        std::ffi::CString::new(user.name).map_err(|_| error::ErrorKind::NoCurrentUser)?;
    let gids =
        unistd::getgrouplist(&user_cstr, user.gid).map_err(|_| error::ErrorKind::NoCurrentUser)?;
    let groups = gids
        .into_iter()
        .filter_map(|gid| Group::from_gid(gid).ok().flatten())
        .collect();
    Ok(groups)
}

#[cfg(target_vendor = "apple")]
fn get_current_user_groups() -> Result<Vec<uzers::Group>, error::Error> {
    use uzers::os::unix::UserExt;
    let username = uzers::get_current_username().ok_or_else(|| error::ErrorKind::NoCurrentUser)?;
    let gid = uzers::get_current_gid();
    let groups = uzers::get_user_groups(&username, gid).unwrap_or_default();
    Ok(groups)
}
