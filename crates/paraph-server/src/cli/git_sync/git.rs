//! Git subprocesses. Every call passes explicit arguments, never a shell, and treats pathspecs
//! literally.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use super::{fail, io_fail};
use crate::ServerError;

pub(super) fn open_repo(path: &Path) -> Result<PathBuf, ServerError> {
    let repo = path.canonicalize().map_err(|err| {
        fail(format!(
            "--repo {}: {err}. Pass an existing Git work tree",
            path.display()
        ))
    })?;
    let top = git(&repo, &["rev-parse", "--show-toplevel"], None).map_err(|_| {
        fail(format!(
            "--repo {} is not a Git work tree. Run `git init` there first",
            repo.display()
        ))
    })?;
    let top = PathBuf::from(top.trim()).canonicalize().map_err(io_fail)?;
    if top != repo {
        return Err(fail(format!(
            "--repo must be the work tree root ({})",
            top.display()
        )));
    }
    Ok(repo)
}

/// Exclusive lock on `<git-dir>/.paraph-sync.lock`, held while a sync writes this repository.
/// It lives in the Git directory so it never shows up as an untracked work-tree file.
pub(super) fn lock_repo(repo: &Path) -> Result<File, ServerError> {
    let dir = git(repo, &["rev-parse", "--absolute-git-dir"], None)?;
    let path = PathBuf::from(dir.trim()).join(".paraph-sync.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(io_fail)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(fail(
            "another paraph git-sync is running in this repository. Wait for it to finish".into(),
        )),
        Err(TryLockError::Error(err)) => Err(io_fail(err)),
    }
}

pub(super) fn has_head(repo: &Path) -> Result<bool, ServerError> {
    git_status(repo, &["rev-parse", "--verify", "--quiet", "HEAD"], None)
}

/// A file's content at HEAD, or `None` when HEAD or the file does not exist.
pub(super) fn head_file(repo: &Path, rel: &str) -> Result<Option<String>, ServerError> {
    if !has_head(repo)?
        || git(repo, &["ls-tree", "--name-only", "HEAD", "--", rel], None)?
            .trim()
            .is_empty()
    {
        return Ok(None);
    }
    git(repo, &["show", &format!("HEAD:{rel}")], None).map(Some)
}

pub(super) fn checkout(repo: &Path, branch: &str, dry_run: bool) -> Result<(), ServerError> {
    if branch.starts_with('-')
        || git(repo, &["check-ref-format", "--branch", branch], None).is_err()
    {
        return Err(fail(format!(
            "--branch '{branch}' is not a valid branch name"
        )));
    }
    if dry_run {
        return Ok(());
    }
    let local = format!("refs/heads/{branch}");
    if git_status(repo, &["show-ref", "--verify", "--quiet", &local], None)? {
        git(repo, &["checkout", "--quiet", branch, "--"], None)?;
    } else {
        git(repo, &["checkout", "--quiet", "-b", branch], None)?;
    }
    Ok(())
}

pub(super) fn nul_list(paths: &[&String]) -> Vec<u8> {
    let mut out = Vec::new();
    for path in paths {
        out.extend_from_slice(path.as_bytes());
        out.push(0);
    }
    out
}

pub(super) fn git_command(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .arg("--literal-pathspecs")
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}

pub(super) fn spawn(mut command: Command, stdin: Option<&[u8]>) -> Result<Output, ServerError> {
    command
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|err| fail(format!("run git: {err}. Install git and put it on PATH")))?;
    if let Some(input) = stdin {
        let mut pipe = child.stdin.take().expect("stdin is piped");
        pipe.write_all(input).map_err(io_fail)?;
    }
    child.wait_with_output().map_err(io_fail)
}

pub(super) fn checked(label: &str, output: Output) -> Result<Output, ServerError> {
    if output.status.success() {
        return Ok(output);
    }
    Err(fail(format!(
        "git {label} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

pub(super) fn git(repo: &Path, args: &[&str], stdin: Option<&[u8]>) -> Result<String, ServerError> {
    let mut command = git_command(repo);
    command.args(args);
    let output = checked(&args.join(" "), spawn(command, stdin)?)?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Runs a git query whose exit status is the answer: true for 0, false for 1.
fn git_status(repo: &Path, args: &[&str], stdin: Option<&[u8]>) -> Result<bool, ServerError> {
    let mut command = git_command(repo);
    command.args(args);
    let output = spawn(command, stdin)?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => checked(&args.join(" "), output).map(|_| false),
    }
}
