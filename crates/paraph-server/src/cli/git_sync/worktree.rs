//! File access inside the Git work tree. Paths are repository-relative, checked component by
//! component. Publication uses create-only hard links. Replacements retain the displaced
//! directory entry until the expected bytes have been checked and publication succeeds.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use super::{fail, io_fail, join, ServerError};

const MAX_SCAN_DEPTH: usize = 16;
const MAX_FILES: usize = 10_000;

/// Atomically replace the private recovery record under the repository lock.
pub(super) fn save_record(
    dir: &Path,
    name: &str,
    record: &impl serde::Serialize,
) -> Result<(), ServerError> {
    let temp = dir.join(format!("{name}.tmp"));
    // The lock excludes another writer. Drop an interrupted temporary entry without following it.
    match fs::remove_file(&temp) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_fail(e)),
    }
    let mut out = io::BufWriter::new(File::create_new(&temp).map_err(io_fail)?);
    serde_json::to_writer(&mut out, record)
        .map_err(|e| fail(format!("write recovery record: {e}")))?;
    out.flush().map_err(io_fail)?;
    out.get_ref().sync_all().map_err(io_fail)?;
    fs::rename(temp, dir.join(name)).map_err(io_fail)?;
    File::open(dir).and_then(|f| f.sync_all()).map_err(io_fail)
}

pub(super) fn clear_record(dir: &Path, name: &str) -> Result<(), ServerError> {
    match fs::remove_file(dir.join(name)) {
        Ok(()) => fs::File::open(dir)
            .and_then(|f| f.sync_all())
            .map_err(io_fail),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_fail(e)),
    }
}

/// Bytes read from a regular file.
pub(super) struct Regular {
    pub(super) bytes: Vec<u8>,
}

pub(super) fn is_readme(rel: &str) -> bool {
    rel.rsplit('/')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("readme.md"))
}

/// Rejects repository-relative paths that could escape the work tree or touch Git internals,
/// including any symlink along the way.
pub(super) fn guard(repo: &Path, rel: &str) -> Result<PathBuf, ServerError> {
    let unsafe_path = || fail(format!("refusing unsafe repository path '{rel}'"));
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') || rel.starts_with('/') {
        return Err(unsafe_path());
    }
    let components: Vec<&str> = rel.split('/').collect();
    if components
        .iter()
        .any(|c| c.is_empty() || *c == "." || *c == ".." || c.eq_ignore_ascii_case(".git"))
    {
        return Err(unsafe_path());
    }
    let mut path = repo.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(unsafe_path()),
            Ok(meta) if index + 1 < components.len() && !meta.is_dir() => return Err(unsafe_path()),
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(io_fail(err)),
        }
    }
    Ok(repo.join(rel))
}

/// Whether two case variants resolve to one directory entry. Inode identity alone also
/// matches distinct hard links, which must be kept separate during a handoff.
pub(super) fn same_file(repo: &Path, a: &str, b: &str) -> Result<bool, ServerError> {
    for path in [a, b] {
        if !guard(repo, path)?.try_exists().map_err(io_fail)? {
            return Ok(false);
        }
    }
    let mut parent = repo.to_owned();
    for (left, right) in a.split('/').zip(b.split('/')) {
        if left != right {
            let folded = left.to_lowercase();
            if folded != right.to_lowercase() {
                return Ok(false);
            }
            let mut matches = 0;
            let mut exact_left = false;
            let mut exact_right = false;
            for entry in fs::read_dir(&parent).map_err(io_fail)? {
                let name = entry.map_err(io_fail)?.file_name();
                let Some(name) = name.to_str() else { continue };
                if name.to_lowercase() == folded {
                    matches += 1;
                    exact_left |= name == left;
                    exact_right |= name == right;
                }
            }
            if exact_left && exact_right {
                return Ok(false);
            }
            if matches != 1 {
                return Err(fail(format!(
                    "cannot resolve case variants '{a}' and '{b}'"
                )));
            }
        }
        parent.push(left);
    }
    Ok(a.split('/').count() == b.split('/').count())
}

/// Reads a regular file. Only a missing file is `None`; a symlink, a directory, or any I/O
/// error fails, so callers never mistake an unreadable file for an absent one.
pub(super) fn read(repo: &Path, rel: &str) -> Result<Option<Regular>, ServerError> {
    let path = guard(repo, rel)?;
    let before = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(fail(format!("read {rel}: {err}"))),
    };
    if !before.file_type().is_file() {
        return Err(fail(format!("{rel} is not a regular file")));
    }
    let mut file = File::open(&path).map_err(|err| fail(format!("read {rel}: {err}")))?;
    let opened = file
        .metadata()
        .map_err(|err| fail(format!("read {rel}: {err}")))?;
    if !opened.is_file() {
        return Err(fail(format!("{rel} is not a regular file")));
    }
    #[cfg(unix)]
    if (opened.dev(), opened.ino()) != (before.dev(), before.ino()) {
        return Err(fail(format!("{rel} changed while git-sync was reading it")));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|err| fail(format!("read {rel}: {err}")))?;
    Ok(Some(Regular { bytes }))
}

/// Reads a UTF-8 file, failing on invalid UTF-8 rather than skipping it.
pub(super) fn read_text(repo: &Path, rel: &str) -> Result<Option<String>, ServerError> {
    read(repo, rel)?
        .map(|file| text(rel, &file.bytes).map(str::to_owned))
        .transpose()
}

/// Decodes bytes read from `rel`, failing on invalid UTF-8 rather than skipping the file.
pub(super) fn text<'a>(rel: &str, bytes: &'a [u8]) -> Result<&'a str, ServerError> {
    std::str::from_utf8(bytes).map_err(|_| {
        fail(format!(
            "{rel} is not valid UTF-8. Fix or move the file, then rerun git-sync"
        ))
    })
}

/// Publishes a file only if nothing exists at `rel`. The bytes go to a synced sibling temporary
/// file that is then hard-linked into place; unlike a rename, the link fails instead of
/// replacing a file that appeared after the caller last looked. Returns false, leaving the
/// existing file untouched, when the destination is taken.
pub(super) fn write_if_absent(repo: &Path, rel: &str, bytes: &[u8]) -> Result<bool, ServerError> {
    let path = guard(repo, rel)?;
    let parent = path.parent().unwrap_or(repo);
    fs::create_dir_all(parent).map_err(io_fail)?;
    guard(repo, rel)?;
    let temp = parent.join(format!(".paraph-sync-{}.tmp", Uuid::now_v7().simple()));
    write_if_absent_at(repo, rel, bytes, &temp)
}

fn write_if_absent_at(
    repo: &Path,
    rel: &str,
    bytes: &[u8],
    temp: &Path,
) -> Result<bool, ServerError> {
    let path = guard(repo, rel)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp)
        .map_err(|err| fail(format!("write {rel}: {err}")))?;
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let published = write_res.and_then(|()| {
        guard(repo, rel).map_err(|err| io::Error::other(err.to_string()))?;
        fs::hard_link(temp, &path)
    });
    let removed = fs::remove_file(temp);
    match published {
        Ok(()) => {
            if let Err(error) = removed {
                tracing::warn!(?temp, %error, "published file but could not unlink temporary name");
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            removed.map_err(|rm_err| fail(format!("write {rel}: {rm_err}")))?;
            Ok(false)
        }
        Err(err) => {
            let _ = removed;
            Err(fail(format!("write {rel}: {err}")))
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static INTERRUPT_MANIFEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Keep the existing manifest visible until its replacement has been flushed.
pub(super) fn write_manifest(
    repo: &Path,
    expected: Option<&[u8]>,
    bytes: &[u8],
) -> Result<bool, ServerError> {
    let rel = super::MANIFEST;
    let Some(expected) = expected else {
        return write_if_absent(repo, rel, bytes);
    };
    let temp = repo.join(format!(".paraph-sync-{}.tmp", Uuid::now_v7().simple()));
    let mut file = File::create_new(&temp).map_err(io_fail)?;
    let result = (|| {
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(io_fail)?;
        if read(repo, rel)?.as_ref().map(|f| f.bytes.as_slice()) != Some(expected) {
            return Ok(false);
        }
        #[cfg(test)]
        if INTERRUPT_MANIFEST.replace(false) {
            return Err(fail("simulated interruption".into()));
        }
        let path = guard(repo, rel)?;
        fs::rename(&temp, path).map_err(io_fail)?;
        Ok(true)
    })();
    if !matches!(result, Ok(true)) {
        fs::remove_file(&temp).map_err(io_fail)?;
    }
    result
}

/// Move the actual directory entry aside before comparing its contents. This closes the
/// check/rename race: publication and recovery both claim an empty name with a hard link.
pub(super) fn replace_existing(
    repo: &Path,
    rel: &str,
    expected: &[u8],
    replacement: Option<&[u8]>,
) -> Result<bool, ServerError> {
    if read(repo, rel)?.as_ref().map(|f| f.bytes.as_slice()) != Some(expected) {
        return Ok(false);
    }
    let stash_rel = join(
        super::parent_of(rel),
        &format!(".paraph-sync-{}", Uuid::now_v7().simple()),
    );
    let saved_rel = join(&stash_rel, "original");
    let stash = guard(repo, &stash_rel)?;
    fs::create_dir(&stash).map_err(io_fail)?;
    let saved = stash.join("original");
    let result = (|| {
        if let Err(error) = fs::rename(guard(repo, rel)?, guard(repo, &saved_rel)?) {
            return if error.kind() == io::ErrorKind::NotFound {
                Ok(false)
            } else {
                Err(io_fail(error))
            };
        }
        let publish = (|| {
            let file = read(repo, &saved_rel)?;
            if file.as_ref().map(|f| f.bytes.as_slice()) != Some(expected) {
                return Ok(false);
            }
            match replacement {
                Some(bytes) => write_if_absent(repo, rel, bytes),
                None => Ok(true),
            }
        })();
        if !matches!(publish, Ok(true)) {
            // Another writer may already have claimed rel. Keep both versions in that case.
            fs::hard_link(&saved, guard(repo, rel)?).map_err(|err| {
                fail(format!(
                    "could not put '{rel}' back: {err}; original preserved at '{saved_rel}'"
                ))
            })?;
        }
        // Cleanup errors cannot undo a successful publication. Report any backup left
        // behind without telling the caller to roll back an incomplete write journal.
        if matches!(publish, Ok(true))
            && !matches!(read(repo,&saved_rel),Ok(Some(file)) if file.bytes == expected)
        {
            tracing::warn!(%saved_rel, %rel, "preserved original modified during publication");
        } else if let Err(error) = fs::remove_file(&saved) {
            tracing::warn!(%saved_rel, %error, "could not remove backup");
        }
        publish
    })();
    if let Err(error) = fs::remove_dir(&stash) {
        tracing::warn!(%stash_rel, %error, "backup directory retained");
    }
    result
}

pub(super) fn compare_write(
    repo: &Path,
    rel: &str,
    expected: Option<&[u8]>,
    bytes: &[u8],
) -> Result<bool, ServerError> {
    match expected {
        Some(before) => replace_existing(repo, rel, before, Some(bytes)),
        None => write_if_absent(repo, rel, bytes),
    }
}

pub(super) enum Removal {
    Missing,
    /// The content no longer matches the expected hash, so the file was kept.
    Edited,
    Removed,
}

/// Deletes a tracked file if its content still hashes to `expected`.
/// The displaced file is compared with the hashed bytes before its name is released.
/// With `dry_run` the checks run but nothing is deleted. Directories the deletion emptied are pruned.
pub(super) fn remove(
    repo: &Path,
    rel: &str,
    expected: &str,
    dry_run: bool,
) -> Result<Removal, ServerError> {
    let Some(file) = read(repo, rel)? else {
        return Ok(Removal::Missing);
    };
    match removal(rel, Some(&file.bytes), expected)? {
        Removal::Removed if !dry_run => {}
        outcome => return Ok(outcome),
    }
    let path = guard(repo, rel)?;
    if !replace_existing(repo, rel, &file.bytes, None)? {
        return Ok(Removal::Edited);
    }
    let mut dir = path.parent();
    while let Some(current) = dir.filter(|d| *d != repo) {
        if fs::remove_dir(current).is_err() {
            break;
        }
        dir = current.parent();
    }
    Ok(Removal::Removed)
}

/// What [`remove`] would do to a file holding `bytes` (`None` when absent), without touching it.
pub(super) fn removal(
    rel: &str,
    bytes: Option<&[u8]>,
    expected: &str,
) -> Result<Removal, ServerError> {
    let Some(bytes) = bytes else {
        return Ok(Removal::Missing);
    };
    if crate::files::sha256_hex(text(rel, bytes)?.as_bytes()) != expected {
        return Ok(Removal::Edited);
    }
    Ok(Removal::Removed)
}

/// Markdown files under the work tree, skipping hidden entries, symlinks, and READMEs.
pub(super) fn scan(repo: &Path) -> Result<Vec<String>, ServerError> {
    let mut found = Vec::new();
    let mut pending = vec![(repo.to_path_buf(), String::new(), 0)];
    while let Some((dir, prefix, depth)) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(io_fail)? {
            let entry = entry.map_err(io_fail)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let kind = entry.file_type().map_err(io_fail)?;
            let rel = join(&prefix, &name);
            if kind.is_dir() && depth < MAX_SCAN_DEPTH {
                pending.push((entry.path(), rel, depth + 1));
            } else if kind.is_file() && name.ends_with(".md") && !is_readme(&rel) {
                found.push(rel);
                if found.len() > MAX_FILES {
                    return Err(fail(format!(
                        "repository has more than {MAX_FILES} Markdown files"
                    )));
                }
            }
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_variants_with_distinct_directory_entries_are_separate() {
        let dir = std::env::temp_dir().join(format!("gs-identity-{}", Uuid::now_v7()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("B.md"), "owner").unwrap();
        if !dir.join("b.md").exists() {
            fs::hard_link(dir.join("B.md"), dir.join("b.md")).unwrap();
            assert!(!same_file(&dir, "b.md", "B.md").unwrap());
        } else {
            assert!(same_file(&dir, "b.md", "B.md").unwrap());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn guard_rejects_escapes() {
        let repo = Path::new("/nonexistent-paraph-repo");
        for bad in [
            "../x.md",
            "/etc/x.md",
            "a/../b.md",
            ".git/config",
            "a/.GIT/x",
            "a//b.md",
            "a\0b",
        ] {
            assert!(guard(repo, bad).is_err(), "{bad}");
        }
        assert!(guard(repo, "a/b.md").is_ok());
        assert!(is_readme("docs/ReadMe.md") && !is_readme("readme-notes.md"));
    }

    #[test]
    fn write_if_absent_never_replaces_an_existing_file() {
        let dir = std::env::temp_dir().join(format!("git-sync-wt-{}", Uuid::now_v7().simple()));
        fs::create_dir_all(&dir).unwrap();
        assert!(write_if_absent(&dir, "notes/new.md", b"published").unwrap());
        assert_eq!(fs::read(dir.join("notes/new.md")).unwrap(), b"published");
        // A file that appeared at an expected-empty destination is left as it is.
        fs::write(dir.join("taken.md"), b"someone else's").unwrap();
        assert!(!write_if_absent(&dir, "taken.md", b"ours").unwrap());
        assert_eq!(fs::read(dir.join("taken.md")).unwrap(), b"someone else's");
        // If a temp file name already exists, write_if_absent_at fails without deleting it.
        let existing_temp = dir.join("preexisting.tmp");
        fs::write(&existing_temp, b"keep-temp").unwrap();
        assert!(write_if_absent_at(&dir, "unused.md", b"ours", &existing_temp).is_err());
        assert_eq!(fs::read(&existing_temp).unwrap(), b"keep-temp");
        fs::remove_file(&existing_temp).unwrap();
        let mut leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .chain(fs::read_dir(dir.join("notes")).unwrap())
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        leftovers.sort();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remove_checks_hash_even_for_in_place_inode_edits() {
        let dir = std::env::temp_dir().join(format!("paraph-wt-{}", Uuid::now_v7().simple()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("note.md");
        fs::write(&file, "before").unwrap();
        let expected = crate::files::sha256_hex(b"before");
        // Overwrite in place without unlinking so the inode stays identical.
        let mut handle = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&file)
            .unwrap();
        handle.write_all(b"edited").unwrap();
        drop(handle);

        let res = remove(&dir, "note.md", &expected, false).unwrap();
        assert!(matches!(res, Removal::Edited));
        assert_eq!(fs::read_to_string(&file).unwrap(), "edited");
        assert!(matches!(
            remove(&dir, "note.md", &crate::files::sha256_hex(b"edited"), false).unwrap(),
            Removal::Removed
        ));
        assert!(!file.exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
