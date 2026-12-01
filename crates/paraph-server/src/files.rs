use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::tokens::hex_encode;

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

pub(crate) fn valid_sha256(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Keep staging on the destination filesystem and clean it up on failure.
pub(crate) struct AtomicFile {
    path: PathBuf,
    destination: PathBuf,
}

impl AtomicFile {
    pub(crate) fn new(destination: &Path) -> io::Result<(Self, File)> {
        let path = destination.with_file_name(format!(".paraph-{}.tmp", Uuid::now_v7()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        Ok((
            Self {
                path,
                destination: destination.to_owned(),
            },
            file,
        ))
    }

    pub(crate) fn publish(self, file: File) -> io::Result<bool> {
        file.sync_all()?;
        drop(file);
        match fs::hard_link(&self.path, &self.destination) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
            Err(err) => return Err(err),
        }
        fs::remove_file(&self.path)?;
        #[cfg(unix)]
        File::open(parent_dir(&self.destination))?.sync_all()?;
        Ok(true)
    }
}

impl Drop for AtomicFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(crate) fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}
