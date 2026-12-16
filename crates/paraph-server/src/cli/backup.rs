mod postgres;
mod schema;
mod sqlite;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use argon2::password_hash::Encoding;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::{ArchiveResult, StagingDir, TarWriter};
use crate::auth::tokens::hex_encode;
use crate::config::MAX_ATTACHMENT_BYTES;
use crate::files::{parent_dir, valid_sha256};
use crate::store::attachments::{blob_path, read_blob, sniff_image, write_blob};
use crate::store::links::LinkIndex as _;
use crate::DbStore;
use schema::{Table, TABLES};

/// Build the showcase independently, then replace all user data in one transaction.
pub(super) async fn install_demo(target: &DbStore, reset: bool) -> ArchiveResult<()> {
    let source = DbStore::connect("sqlite::memory:").await?;
    source.seed_demo_workspace().await?;
    let DbStore::Sqlite(source) = source else {
        unreachable!()
    };
    let staging = StagingDir::new(&std::env::temp_dir())?;
    let mut source_tx = source.write_pool.begin().await?;
    let epoch = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
    for statement in [
        "UPDATE docs SET restore_epoch = ?",
        "UPDATE doc_snapshots SET snapshot_epoch = ?",
        "UPDATE doc_versions SET snapshot_epoch = ?",
    ] {
        sqlx::query(statement)
            .bind(epoch)
            .execute(&mut *source_tx)
            .await?;
    }
    for table in TABLES {
        let mut out = BufWriter::new(staging.create(&table.staging_name())?);
        sqlite::dump(&mut source_tx, table, &mut out).await?;
        out.flush()?;
    }
    source_tx.commit().await?;

    macro_rules! install {
        ($tx:ident, $backend:ident) => {{
            sqlx::query("CREATE TABLE IF NOT EXISTS demo_workspace (marker INTEGER PRIMARY KEY CHECK (marker = 1))")
                .execute(&mut *$tx).await?;
            let marked: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM demo_workspace WHERE marker = 1)")
                .fetch_one(&mut *$tx).await?;
            if marked && !reset {
                return Err(invalid("demo workspace already exists. Pass --reset to replace it"));
            }
            if marked {
                $backend::clear_demo(&mut $tx).await?;
            } else {
                $backend::ensure_empty(&mut $tx, "demo mode refuses to reset an unmarked, populated database").await?;
                sqlx::query("INSERT INTO demo_workspace(marker) VALUES (1)").execute(&mut *$tx).await?;
            }
            for table in TABLES {
                $backend::restore(&mut $tx, table, restore_rows(&staging, table.name)?).await?;
            }
        }};
    }
    match target {
        DbStore::Sqlite(db) => {
            let mut tx = db.write_pool.begin_with("BEGIN IMMEDIATE").await?;
            install!(tx, sqlite);
            tx.commit().await?;
            if reset {
                sqlx::query("VACUUM").execute(&db.write_pool).await?;
            }
        }
        DbStore::Postgres(db) => {
            let mut tx = db.pool.begin().await?;
            install!(tx, postgres);
            postgres::restart_sequences(&mut tx).await?;
            tx.commit().await?;
        }
    }
    Ok(())
}

const FORMAT_VERSION: u32 = 7;
const MAX_ROW_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ATTACHMENT_FILES: usize = 100_000;
const MAX_TRAILING_PADDING: u64 = 10_240;
const MAX_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;

type RowData = Map<String, Value>;
struct RestoreRows {
    /// Columns that older archives lack, restored as NULL.
    added_columns: &'static [&'static str],
    reader: BufReader<File>,
    line: Vec<u8>,
}

impl Iterator for RestoreRows {
    type Item = ArchiveResult<RowData>;

    fn next(&mut self) -> Option<Self::Item> {
        self.line.clear();
        match read_row_line(&mut self.reader, &mut self.line, MAX_ROW_BYTES) {
            Ok(0) => None,
            Ok(_) => Some(
                serde_json::from_slice(&self.line)
                    .map(|mut row: RowData| {
                        for &column in self.added_columns {
                            row.entry(column).or_insert(Value::Null);
                        }
                        row
                    })
                    .map_err(Into::into),
            ),
            Err(err) => Some(Err(err)),
        }
    }
}

fn read_row_line(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    limit: u64,
) -> ArchiveResult<usize> {
    let len = reader.take(limit + 1).read_until(b'\n', line)?;
    if len as u64 > limit && line.last() != Some(&b'\n') {
        return Err(invalid(format!("backup NDJSON line exceeds {limit} bytes")));
    }
    Ok(len)
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format_version: u32,
    row_counts: BTreeMap<String, u64>,
    sha256: BTreeMap<String, String>,
}

pub(super) async fn write(store: &DbStore, data_dir: &Path, output: &Path) -> ArchiveResult<u64> {
    let mut tar = TarWriter::new(output)?;
    let staging = StagingDir::new(parent_dir(output))?;
    let mut manifest = Manifest {
        format_version: FORMAT_VERSION,
        ..Manifest::default()
    };
    match store {
        DbStore::Sqlite(store) => {
            let mut tx = store.read_pool.begin().await?;
            for table in TABLES {
                let mut file = BufWriter::new(staging.create(&table.staging_name())?);
                let count = sqlite::dump(&mut tx, table, &mut file).await?;
                file.flush()?;
                manifest.row_counts.insert(table.name.into(), count);
            }
            tx.commit().await?;
        }
        DbStore::Postgres(store) => {
            let mut tx = store.pool.begin().await?;
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .execute(&mut *tx)
                .await?;
            sqlx::query("SET LOCAL TIME ZONE 'UTC'")
                .execute(&mut *tx)
                .await?;
            for table in TABLES {
                let mut file = BufWriter::new(staging.create(&table.staging_name())?);
                let count = postgres::dump(&mut tx, table, &mut file).await?;
                file.flush()?;
                manifest.row_counts.insert(table.name.into(), count);
            }
            tx.commit().await?;
        }
    }
    for table in TABLES {
        let path = staging.path(&table.staging_name());
        let mut reader = BufReader::new(File::open(&path)?);
        // Apply the same row bound as restore while hashing staged tables.
        let mut digest = Sha256::new();
        let mut line = Vec::new();
        while read_row_line(&mut reader, &mut line, MAX_ROW_BYTES)? != 0 {
            digest.update(&line);
            line.clear();
        }
        let checksum = hex_encode(&digest.finalize());
        let member = table.member();
        tar.append(
            &member,
            reader.get_ref().metadata()?.len(),
            File::open(&path)?,
        )?;
        manifest.sha256.insert(member, checksum);
    }
    for (hash, info) in attachment_references(&staging)? {
        let bytes = read_blob(data_dir, &hash)?;
        info.validate(&hash, &bytes)?;
        let member = format!("attachments/{hash}");
        tar.append_bytes(&member, &bytes)?;
        manifest.sha256.insert(member, hash);
    }
    let documents = manifest.row_counts["docs"];
    let manifest = serde_json::to_vec_pretty(&manifest)?;
    if manifest.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(invalid(
            "backup manifest exceeds the maximum supported size",
        ));
    }
    tar.append_bytes("manifest.json", &manifest)?;
    tar.finish()?;
    Ok(documents)
}

pub(super) struct VerifiedBackup {
    staging: StagingDir,
    hashes: BTreeSet<String>,
    format_version: u32,
}

pub(super) fn verify(
    input: &Path,
    data_dir: &Path,
    mut remaining: u64,
) -> ArchiveResult<VerifiedBackup> {
    let mut decoder = zstd::Decoder::new(File::open(input)?)?;
    decoder.window_log_max(27)?;
    let staging = StagingDir::new(data_dir)?;
    let mut tar = tar::Archive::new(decoder);
    let mut manifest = None;
    let mut checksums = BTreeMap::new();
    let mut hashes = BTreeSet::new();
    let table_members: BTreeMap<_, _> = TABLES
        .iter()
        .map(|table| (table.member(), table.staging_name()))
        .collect();

    // Backup names fit in ordinary headers. Raw mode keeps tar from reading
    // GNU and PAX extension bodies before we can enforce their limits.
    for entry in tar.entries()?.raw(true) {
        let mut entry = entry?;
        let path = entry
            .path()?
            .to_str()
            .ok_or_else(|| invalid("backup member is not UTF-8"))?
            .to_owned();
        if !entry.header().entry_type().is_file() {
            return Err(invalid(format!(
                "backup member {path} is not a regular file"
            )));
        }

        let (staging_name, member_limit) = if path == "manifest.json" {
            if manifest.is_some() {
                return Err(invalid("duplicate backup manifest"));
            }
            (None, MAX_MANIFEST_BYTES)
        } else if let Some(name) = table_members.get(&path) {
            (Some(name.as_str()), remaining)
        } else if let Some(hash) = path
            .strip_prefix("attachments/")
            .filter(|hash| valid_sha256(hash))
        {
            if hashes.len() >= MAX_ATTACHMENT_FILES {
                return Err(invalid("backup exceeds the attachment file count limit"));
            }
            if !hashes.insert(hash.into()) {
                return Err(invalid(format!("duplicate attachment {hash}")));
            }
            (Some(hash), MAX_ATTACHMENT_BYTES as u64)
        } else {
            return Err(invalid(format!("unexpected backup member {path}")));
        };
        if checksums.contains_key(&path) {
            return Err(invalid(format!("duplicate backup member {path}")));
        }

        let size = entry.size();
        if size > remaining {
            return Err(invalid("backup exceeds --max-expanded-bytes. Raise --max-expanded-bytes to restore this archive"));
        }
        if size > member_limit {
            return Err(invalid(format!(
                "backup member {path} exceeds {member_limit} bytes"
            )));
        }
        let mut reader = (&mut entry).take(
            size.checked_add(1)
                .ok_or_else(|| invalid("invalid backup member size"))?,
        );
        if let Some(name) = staging_name {
            let mut staged = BufWriter::new(staging.create(name)?);
            let checksum = hash_copy(&mut reader, &mut staged)?;
            check_member_size(&path, size, reader.limit())?;
            staged.flush()?;
            if path.starts_with("attachments/") && checksum != name {
                return Err(invalid(format!(
                    "attachment {path} does not match its content address"
                )));
            }
            checksums.insert(path, checksum);
        } else {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes)?;
            check_member_size(&path, size, reader.limit())?;
            manifest = Some(serde_json::from_slice::<Manifest>(&bytes)?);
        }
        remaining -= size;
    }

    // Finish decoding to validate the zstd frame and bound trailing tar padding.
    let mut decoder = tar.into_inner().take(MAX_TRAILING_PADDING + 1);
    let mut padding = [0; 4096];
    loop {
        let len = decoder.read(&mut padding)?;
        if len == 0 {
            break;
        }
        if decoder.limit() == 0 || padding[..len].iter().any(|&byte| byte != 0) {
            return Err(invalid("unexpected data after the end of the backup"));
        }
    }

    let mut manifest = manifest.ok_or_else(|| invalid("missing backup manifest"))?;
    let format_version = manifest.format_version;
    let legacy = format_version == 1;
    if !(1..=FORMAT_VERSION).contains(&manifest.format_version) {
        return Err(invalid(format!(
            "unsupported backup format version {}",
            manifest.format_version
        )));
    }
    if checksums != manifest.sha256 {
        return Err(invalid(
            "backup members or SHA-256 checksums differ from manifest.json",
        ));
    }
    if manifest.format_version < 6 {
        for name in ["folders", "doc_links"] {
            if manifest.row_counts.contains_key(name)
                || checksums.contains_key(&format!("tables/{name}.ndjson"))
            {
                return Err(invalid(
                    "unexpected folder or document link table in legacy archive",
                ));
            }
            staging.create(&format!("{name}.ndjson"))?;
            manifest.row_counts.insert(name.into(), 0);
        }
    }
    if manifest.format_version < 5 {
        if manifest.row_counts.contains_key("templates")
            || checksums.contains_key("tables/templates.ndjson")
        {
            return Err(invalid("unexpected templates table in legacy archive"));
        }
        staging.create("templates.ndjson")?;
        manifest.row_counts.insert("templates".into(), 0);
    }
    if manifest.format_version < 4 {
        for name in ["notifications", "webhooks"] {
            if manifest.row_counts.contains_key(name)
                || checksums.contains_key(&format!("tables/{name}.ndjson"))
            {
                return Err(invalid(
                    "unexpected notification or webhook table in legacy archive",
                ));
            }
            staging.create(&format!("{name}.ndjson"))?;
            manifest.row_counts.insert(name.into(), 0);
        }
    }
    if manifest.format_version < 3 {
        if manifest.row_counts.contains_key("api_tokens")
            || checksums.contains_key("tables/api_tokens.ndjson")
        {
            return Err(invalid("unexpected api_tokens table in legacy archive"));
        }
        staging.create("api_tokens.ndjson")?;
        manifest.row_counts.insert("api_tokens".into(), 0);
    }
    if legacy {
        let team_tables = ["teams", "team_members", "doc_team_grants"];
        if team_tables.iter().any(|&name| {
            manifest.row_counts.contains_key(name)
                || checksums.contains_key(&format!("tables/{name}.ndjson"))
        }) {
            return Err(invalid("unexpected team table in version 1 archive"));
        }
        for name in team_tables {
            staging.create(&format!("{name}.ndjson"))?;
            manifest.row_counts.insert(name.into(), 0);
        }
    }
    if manifest.row_counts.len() != TABLES.len() {
        return Err(invalid("backup manifest has unexpected table counts"));
    }
    for table in TABLES {
        let count =
            restore_rows(&staging, table.name)?.try_fold(0, |count, row| row.map(|_| count + 1))?;
        if manifest.row_counts.get(table.name) != Some(&count) {
            return Err(invalid(format!("row count mismatch for {}", table.name)));
        }
    }
    let referenced = attachment_references(&staging)?;
    if !referenced.keys().eq(hashes.iter()) {
        return Err(invalid(
            "archived attachments differ from the database references",
        ));
    }
    for (hash, info) in referenced {
        info.validate(&hash, &fs::read(staging.path(&hash))?)?;
    }
    Ok(VerifiedBackup {
        staging,
        hashes,
        format_version,
    })
}

impl VerifiedBackup {
    fn rows(&self, table: &Table) -> ArchiveResult<RestoreRows> {
        let mut rows = restore_rows(&self.staging, table.name)?;
        if table.name == "docs" {
            rows.added_columns = match self.format_version {
                1 => &["team_id", "folder_id"],
                2..=5 => &["folder_id"],
                _ => &[],
            };
        }
        if self.format_version < 7 {
            rows.added_columns = match table.name {
                "comment_messages" => &["author_token_id"],
                "doc_updates" => &["actor_name"],
                "audit_logs" => &["actor_token_id", "actor_agent_name"],
                "notifications" => &["actor_token_id"],
                "doc_versions" => &["created_by_token_id", "created_by_agent_name"],
                "doc_approvals" => &["decided_by_token_id", "decided_by_agent_name"],
                _ => rows.added_columns,
            };
        }
        Ok(rows)
    }

    /// Archives before version 6 carry no link index, so rebuild it from the restored Markdown.
    fn rebuild_links(&self) -> bool {
        self.format_version < 6
    }

    pub(super) async fn restore(self, store: &DbStore, data_dir: &Path) -> ArchiveResult<()> {
        match store {
            DbStore::Sqlite(store) => {
                let mut tx = store.write_pool.begin_with("BEGIN IMMEDIATE").await?;
                sqlite::ensure_empty(&mut tx, "Set db.url to a fresh database and rerun restore")
                    .await?;
                for table in TABLES {
                    sqlite::restore(&mut tx, table, self.rows(table)?).await?;
                }
                if self.rebuild_links() {
                    tx.rebuild_links().await?;
                }
                self.install_blobs(data_dir)?;
                tx.commit().await?;
            }
            DbStore::Postgres(store) => {
                let mut tx = store.pool.begin().await?;
                postgres::ensure_empty(&mut tx, "Set db.url to a fresh database and rerun restore")
                    .await?;
                for table in TABLES {
                    postgres::restore(&mut tx, table, self.rows(table)?).await?;
                }
                if self.rebuild_links() {
                    tx.rebuild_links().await?;
                }
                postgres::restart_sequences(&mut tx).await?;
                self.install_blobs(data_dir)?;
                tx.commit().await?;
            }
        }
        Ok(())
    }

    fn install_blobs(&self, data_dir: &Path) -> ArchiveResult<()> {
        match fs::read_dir(data_dir.join("attachments")) {
            Ok(entries) => {
                if entries.into_iter().next().transpose()?.is_some() {
                    return Err(invalid(
                        "target attachment directory is populated. Set storage.data_dir to a fresh directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let mut installed = Vec::new();
        for hash in &self.hashes {
            let path = blob_path(data_dir, hash)?;
            let result = fs::read(self.staging.path(hash))
                .map_err(Into::into)
                .and_then(|bytes| write_blob(data_dir, hash, &bytes).map_err(Into::into));
            match result {
                Ok(true) => installed.push(path),
                Ok(false) => {}
                Err(err) => {
                    clean_installed(&installed);
                    return Err(err);
                }
            }
        }
        // The files must exist before committing rows. If the commit's result is ambiguous, keep
        // them so a committed database never points at deleted blobs.
        Ok(())
    }
}

fn clean_installed(installed: &[PathBuf]) {
    for path in installed {
        let _ = fs::remove_file(path);
        if let Some(shard) = path.parent() {
            let _ = fs::remove_dir(shard);
        }
    }
}

#[derive(PartialEq)]
struct AttachmentInfo {
    mime_type: String,
    byte_size: u64,
}

impl AttachmentInfo {
    fn validate(&self, hash: &str, bytes: &[u8]) -> ArchiveResult<()> {
        if sniff_image(bytes) != Some(self.mime_type.as_str())
            || self.byte_size != bytes.len() as u64
        {
            return Err(invalid(format!(
                "attachment {hash} does not match its size or media type"
            )));
        }
        Ok(())
    }
}

fn attachment_references(staging: &StagingDir) -> ArchiveResult<BTreeMap<String, AttachmentInfo>> {
    let mut references = BTreeMap::new();
    for row in restore_rows(staging, "attachments")? {
        let row = row?;
        let hash = row
            .get("sha256_hex")
            .and_then(Value::as_str)
            .filter(|hash| valid_sha256(hash))
            .ok_or_else(|| invalid("invalid attachment SHA-256"))?;
        let mime_type = row
            .get("mime_type")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("missing attachment MIME type"))?
            .to_owned();
        let byte_size = row
            .get("byte_size")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("missing attachment byte size"))?;
        let info = AttachmentInfo {
            mime_type,
            byte_size,
        };
        if references
            .insert(hash.to_owned(), info)
            .is_some_and(|old| old != references[hash])
        {
            return Err(invalid(format!(
                "attachment rows disagree on metadata for {hash}"
            )));
        }
        if references.len() > MAX_ATTACHMENT_FILES {
            return Err(invalid("backup exceeds the attachment file count limit"));
        }
    }
    Ok(references)
}

fn check_member_size(path: &str, size: u64, remaining: u64) -> ArchiveResult<()> {
    if remaining != 1 {
        return Err(invalid(format!(
            "backup member {path} does not match its declared size of {size} bytes"
        )));
    }
    Ok(())
}

fn restore_rows(staging: &StagingDir, table: &str) -> ArchiveResult<RestoreRows> {
    let file = staging.path(&format!("{table}.ndjson"));
    Ok(RestoreRows {
        added_columns: &[],
        reader: BufReader::new(File::open(file)?),
        line: Vec::new(),
    })
}

fn check_columns<'a>(
    row: &RowData,
    columns: impl ExactSizeIterator<Item = &'a str>,
) -> ArchiveResult<()> {
    if row.len() != columns.len() || !columns.into_iter().all(|name| row.contains_key(name)) {
        return Err(invalid("backup row columns do not match the target schema"));
    }
    Ok(())
}

fn decode_blob(data: &str) -> ArchiveResult<Vec<u8>> {
    let mut bytes = vec![0; data.len().div_ceil(4) * 3];
    let len = Encoding::B64
        .decode(data, &mut bytes)
        .map_err(|err| invalid(format!("invalid base64 in backup: {err}")))?
        .len();
    bytes.truncate(len);
    Ok(bytes)
}

fn hash_copy(input: &mut impl Read, output: &mut impl Write) -> io::Result<String> {
    let mut digest = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    loop {
        let size = input.read(&mut buffer)?;
        if size == 0 {
            return Ok(hex_encode(&digest.finalize()));
        }
        digest.update(&buffer[..size]);
        output.write_all(&buffer[..size])?;
    }
}

fn populated_target(table: &str, hint: &str) -> Box<dyn std::error::Error + Send + Sync> {
    invalid(format!("target database contains data in {table}. {hint}"))
}

fn invalid(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::new(io::ErrorKind::InvalidData, message.into()).into()
}
