//! Tests of the `autocd` shell option.

#![cfg(test)]
#![allow(clippy::panic_in_result_fn)]

use std::path::{Path, PathBuf};

use anyhow::Result;
use brush_builtins::{BuiltinSet, ShellBuilderExt as _};

/// A scratch directory, removed on drop.
struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(name: &str) -> Result<Self> {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("autocd-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn create_dir(&self, name: &str) -> Result<PathBuf> {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path)?;
        Ok(path)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Returns a shell with `autocd` enabled, working in the given directory.
async fn new_shell(interactive: bool, working_dir: &Path) -> Result<brush_core::Shell> {
    let mut shell = brush_core::Shell::builder()
        .default_builtins(BuiltinSet::BashMode)
        .interactive(interactive)
        .profile(brush_core::ProfileLoadBehavior::Skip)
        .rc(brush_core::RcLoadBehavior::Skip)
        .build()
        .await?;
    shell.set_working_dir(working_dir)?;
    assert_eq!(run(&mut shell, "shopt -s autocd").await?, 0);
    Ok(shell)
}

async fn run(shell: &mut brush_core::Shell, script: &str) -> Result<u8> {
    let params = shell.default_exec_params();
    let source_info = brush_core::SourceInfo::from(PathBuf::from("test.sh"));
    let result = shell.run_string(script, &source_info, &params).await?;
    Ok(u8::from(result.exit_code))
}

#[tokio::test]
async fn a_directory_name_changes_to_that_directory() -> Result<()> {
    let scratch = ScratchDir::new("names")?;
    let start = scratch.create_dir("start")?;

    for (command, dir) in [
        ("test-dir", "test-dir"),
        ("./test-dir", "test-dir"),
        ("'dir with space'", "dir with space"),
        ("-dash", "-dash"),
    ] {
        let target = start.join(dir);
        std::fs::create_dir_all(&target)?;
        let mut shell = new_shell(true, &start).await?;

        assert_eq!(run(&mut shell, command).await?, 0, "{command}");
        assert_eq!(shell.working_dir(), target, "{command}");
        assert_eq!(shell.env_str("PWD").as_deref(), target.to_str());
        assert_eq!(shell.env_str("OLDPWD").as_deref(), start.to_str());
    }

    Ok(())
}

#[tokio::test]
async fn absolute_and_parent_paths_change_directory() -> Result<()> {
    let scratch = ScratchDir::new("paths")?;
    let start = scratch.create_dir("start")?;
    let target = scratch.create_dir("target")?;
    let mut shell = new_shell(true, &start).await?;

    let command = format!("'{}'", target.display());
    assert_eq!(run(&mut shell, &command).await?, 0);
    assert_eq!(shell.working_dir(), target);

    assert_eq!(run(&mut shell, "..").await?, 0);
    assert_eq!(shell.working_dir(), scratch.0);

    Ok(())
}

#[tokio::test]
async fn a_lone_dash_is_the_previous_directory() -> Result<()> {
    let scratch = ScratchDir::new("dash")?;
    let start = scratch.create_dir("start")?;
    scratch.create_dir("start/-")?;
    let mut shell = new_shell(true, &scratch.0).await?;
    assert_eq!(run(&mut shell, "cd start").await?, 0);

    assert_eq!(run(&mut shell, "-").await?, 0);
    assert_eq!(shell.working_dir(), scratch.0);
    assert_eq!(shell.env_str("OLDPWD").as_deref(), start.to_str());

    Ok(())
}

#[tokio::test]
async fn nothing_changes_unless_interactive_with_autocd() -> Result<()> {
    let scratch = ScratchDir::new("disabled")?;
    scratch.create_dir("test-dir")?;

    for (interactive, setup) in [(true, "shopt -u autocd"), (false, "shopt -s autocd")] {
        let mut shell = new_shell(interactive, &scratch.0).await?;
        assert_eq!(run(&mut shell, setup).await?, 0);

        assert_eq!(run(&mut shell, "test-dir").await?, 127);
        assert_eq!(shell.working_dir(), scratch.0);

        // Running a directory by path is "cannot execute" on Unix.
        let status = run(&mut shell, "./test-dir").await?;
        if cfg!(unix) {
            assert_eq!(status, 126);
        } else {
            assert_ne!(status, 0);
        }
        assert_eq!(shell.working_dir(), scratch.0);
    }

    Ok(())
}

#[tokio::test]
async fn functions_and_builtins_take_priority_over_directories() -> Result<()> {
    let scratch = ScratchDir::new("priority")?;
    scratch.create_dir("myfunc")?;
    scratch.create_dir("echo")?;
    let mut shell = new_shell(true, &scratch.0).await?;

    assert_eq!(run(&mut shell, "myfunc() { return 5; }; myfunc").await?, 5);
    assert_eq!(run(&mut shell, "echo").await?, 0);
    assert_eq!(shell.working_dir(), scratch.0);

    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn external_commands_take_priority_over_directories() -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let scratch = ScratchDir::new("external")?;
    scratch.create_dir("mytool")?;
    let bin = scratch.create_dir("bin")?;
    let tool = bin.join("mytool");
    std::fs::write(&tool, "#!/bin/sh\nexit 7\n")?;
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))?;

    let mut shell = new_shell(true, &scratch.0).await?;
    let setup = format!("PATH='{}'", bin.display());
    assert_eq!(run(&mut shell, &setup).await?, 0);

    assert_eq!(run(&mut shell, "mytool").await?, 7);
    assert_eq!(shell.working_dir(), scratch.0);

    Ok(())
}

#[tokio::test]
async fn all_words_are_passed_to_cd() -> Result<()> {
    let scratch = ScratchDir::new("words")?;
    scratch.create_dir("test-dir")?;
    let mut shell = new_shell(true, &scratch.0).await?;

    let script = "cd() { seen=\"$#:$*\"; }; test-dir";
    assert_eq!(run(&mut shell, script).await?, 0);
    assert_eq!(shell.env_str("seen").as_deref(), Some("2:-- test-dir"));

    assert_eq!(run(&mut shell, "test-dir 'a b'").await?, 0);
    assert_eq!(shell.env_str("seen").as_deref(), Some("3:-- test-dir a b"));

    // The function is used even through `command`.
    assert_eq!(run(&mut shell, "seen=; command test-dir").await?, 0);
    assert_eq!(shell.env_str("seen").as_deref(), Some("2:-- test-dir"));
    assert_eq!(shell.working_dir(), scratch.0);

    Ok(())
}

#[tokio::test]
async fn a_directory_named_cd_does_not_recurse_when_cd_is_disabled() -> Result<()> {
    let scratch = ScratchDir::new("disabled-cd")?;
    scratch.create_dir("cd")?;
    scratch.create_dir("test-dir")?;
    let mut shell = new_shell(true, &scratch.0).await?;

    assert_eq!(run(&mut shell, "enable -n cd").await?, 0);
    for command in ["cd", "test-dir"] {
        assert_eq!(run(&mut shell, command).await?, 127, "{command}");
        assert_eq!(shell.working_dir(), scratch.0, "{command}");
    }

    Ok(())
}
