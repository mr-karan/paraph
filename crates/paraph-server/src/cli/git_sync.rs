//! `paraph git-sync`: two-way sync between documents and Markdown files in a Git work tree.
//!
//! The sync scope is one team (`--team`) or the workspace owner's personal documents. Each
//! document maps to `<folder>/<subfolder>/<slug>.md` with deterministic frontmatter. The
//! `.paraph-sync.json` manifest records, per document, the rendered file hash both sides agreed
//! on at the last sync, so a run can tell which side changed since then.
//!
//! The CLI writes to the database directly, so a writing run takes an exclusive lock that a
//! running `paraph serve` holds shared, plus a lock on the repository. Each snapshot replacement
//! also checks that the document's snapshot and WAL did not change since it was read.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use clap::{Args, ValueEnum};
use loro::ExportMode;
use paraph_core::{
    apply_raw_markdown_edit_with_anchors, extract_open_suggestions, project_markdown_and_summary,
    CoreError, MarkdownExportMode, Role, VerifiedActor, WriteMode,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::export::from_snapshot;
use crate::files::sha256_hex;
use crate::store::folders::{FolderListFilter, FolderRecord};
use crate::store::sync::SnapshotMarker;
use crate::store::{
    build_initial_doc_snapshot, normalize_tags, validate_slug, validate_title, CompactionInput,
    CreateDocInput, DocMetaChanges, DocRecord, DEFAULT_OWNER_ID,
};
use crate::{Config, DbStore, ServerError};
use frontmatter::{parse_file, Parsed, Rendered};
use git::{
    checked, checkout, git, git_command, has_head, head_file, lock_repo, nul_list, open_repo, spawn,
};
use manifest::{Entry, MANIFEST};
use worktree::Removal;

mod frontmatter;
mod git;
mod manifest;
mod worktree;

const ACTOR_KEY: &str = "git-sync";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Direction {
    Push,
    Pull,
    Both,
}

#[derive(Debug, Args)]
pub struct GitSyncArgs {
    /// Existing Git work tree to sync with
    #[arg(long)]
    pub repo: PathBuf,
    /// Path to TOML configuration file
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = Direction::Both)]
    pub direction: Direction,
    /// Sync this team's documents instead of the workspace owner's personal documents
    #[arg(long)]
    pub team: Option<String>,
    /// Check out (or create) this branch before syncing
    #[arg(long)]
    pub branch: Option<String>,
    #[arg(long, default_value = "origin")]
    pub remote: String,
    /// Push the sync commit to --remote
    #[arg(long)]
    pub push: bool,
    #[arg(long, default_value = "Paraph Sync")]
    pub author_name: String,
    #[arg(long, default_value = "paraph-sync@localhost")]
    pub author_email: String,
    /// Report planned changes without writing files, the database, or Git
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub dry_run: bool,
    /// Files imported as new documents.
    pub created: Vec<String>,
    /// Files whose edits were applied to existing documents.
    pub updated: Vec<String>,
    /// Files edited on both sides, proposed as suggestions instead.
    pub conflicts: Vec<SyncConflict>,
    pub created_folders: Vec<String>,
    pub written: Vec<String>,
    pub deleted: Vec<String>,
    pub skipped: Vec<String>,
    pub warnings: Vec<String>,
    pub commit: Option<String>,
    pub pushed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncConflict {
    pub path: String,
    pub doc_id: Uuid,
    pub suggestion_id: Option<String>,
}

pub async fn run(
    store: &DbStore,
    config: &Config,
    args: &GitSyncArgs,
) -> Result<SyncReport, ServerError> {
    run_observed(store, config, args, &mut |_| {}).await
}

/// [`run`], calling `between_phases` with the work tree after a push has planned every change
/// and before it deletes or writes any file. Tests use it to change files at that moment.
#[doc(hidden)]
pub async fn run_observed(
    store: &DbStore,
    config: &Config,
    args: &GitSyncArgs,
    between_phases: &mut (dyn FnMut(&Path) + Send),
) -> Result<SyncReport, ServerError> {
    run_with_hooks(store, config, args, between_phases, &mut |_| {}).await
}

async fn run_with_hooks(
    store: &DbStore,
    config: &Config,
    args: &GitSyncArgs,
    between_phases: &mut (dyn FnMut(&Path) + Send),
    before_publication: &mut (dyn FnMut(&Path) + Send),
) -> Result<SyncReport, ServerError> {
    let repo = open_repo(&args.repo)?;
    // A writing run excludes other syncs of this repository, then servers and other syncs of this
    // database, before it reads anything. A dry run writes nothing, so it takes no locks.
    let locks = if args.dry_run {
        None
    } else {
        let repo_lock = lock_repo(&repo)?;
        Some((repo_lock, store.sync_lock().await?))
    };
    let result = async {
        let git_dir = PathBuf::from(git(&repo, &["rev-parse", "--absolute-git-dir"], None)?.trim());
        let mut report = SyncReport {
            dry_run: args.dry_run,
            ..Default::default()
        };
        Recovery::resume(&repo, &git_dir, &mut report)?;
        let scope = Scope::resolve(store, args.team.as_deref()).await?;
        if let Some(branch) = &args.branch {
            checkout(&repo, branch, args.dry_run)?;
        }
        let initial_manifest = worktree::read_text(&repo, MANIFEST)?;
        let entries = manifest::load(&repo, &scope.label)?;
        let mut sync = Sync {
            store,
            git_dir,
            initial_manifest,
            repo,
            args,
            max_doc_bytes: config.server.max_doc_bytes,
            actor: VerifiedActor {
                actor_key: ACTOR_KEY.into(),
                display_name: args.author_name.clone(),
                role: Role::Edit,
            },
            tree: FolderTree::load(store, &scope).await?,
            scope,
            entries,
            imports: None,
            held: HashSet::new(),
            report,
        };
        sync.resume_imports().await?;
        if args.direction != Direction::Push {
            sync.pull().await?;
        }
        if args.direction != Direction::Pull {
            sync.push_with_hooks(between_phases, before_publication)
                .await?;
        } else if !args.dry_run {
            let text = manifest::render(&sync.scope.label, &mut sync.entries)?;
            sync.save_manifest(&text)?;
            sync.finish_imports()?;
        }
        Ok(sync.report)
    }
    .await;
    if let Some((_repo_lock, sync_lock)) = locks {
        sync_lock.release().await;
    }
    result
}

struct Scope {
    team: Option<Uuid>,
    owner: Uuid,
    label: String,
}

impl Scope {
    async fn resolve(store: &DbStore, team: Option<&str>) -> Result<Self, ServerError> {
        let Some(slug) = team else {
            return Ok(Self {
                team: None,
                owner: DEFAULT_OWNER_ID,
                label: "personal".into(),
            });
        };
        let found = store
            .teams(DEFAULT_OWNER_ID, slug, false, None)
            .await?
            .into_iter()
            .find(|t| t.slug == slug)
            .ok_or_else(|| {
                fail(format!(
                    "team '{slug}' was not found. Pass an existing team slug to --team"
                ))
            })?;
        Ok(Self {
            team: Some(Uuid::parse_str(&found.id).map_err(|err| fail(format!("team id: {err}")))?),
            owner: DEFAULT_OWNER_ID,
            label: format!("team:{slug}"),
        })
    }
}

/// Folder paths in the repository, derived from folder names. Sibling names that collide after
/// sanitizing get a short id suffix so every folder maps to exactly one directory.
struct FolderTree {
    paths: HashMap<Uuid, String>,
    by_path: HashMap<String, Uuid>,
}

impl FolderTree {
    async fn load(store: &DbStore, scope: &Scope) -> Result<Self, ServerError> {
        let filter = match scope.team {
            Some(team) => FolderListFilter::Team(team),
            None => FolderListFilter::Personal(scope.owner),
        };
        Ok(Self::build(&store.list_folders(filter).await?))
    }

    fn build(folders: &[FolderRecord]) -> Self {
        let mut children: BTreeMap<Option<Uuid>, Vec<&FolderRecord>> = BTreeMap::new();
        for folder in folders {
            children.entry(folder.parent_id).or_default().push(folder);
        }
        let mut tree = Self {
            paths: HashMap::new(),
            by_path: HashMap::new(),
        };
        let mut pending = vec![(None, String::new())];
        while let Some((parent, prefix)) = pending.pop() {
            let mut siblings = children.get(&parent).cloned().unwrap_or_default();
            siblings.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
            let mut used = HashSet::new();
            for folder in siblings {
                let mut name = sanitize_component(&folder.name);
                if !used.insert(name.to_lowercase()) {
                    name = format!("{name}~{}", &folder.id.simple().to_string()[24..]);
                    used.insert(name.to_lowercase());
                }
                let path = join(&prefix, &name);
                tree.paths.insert(folder.id, path.clone());
                tree.by_path.insert(path.clone(), folder.id);
                pending.push((Some(folder.id), path));
            }
        }
        tree
    }

    fn path(&self, folder: Option<Uuid>) -> &str {
        folder
            .and_then(|id| self.paths.get(&id))
            .map_or("", String::as_str)
    }
}

struct Sync<'a> {
    git_dir: PathBuf,
    initial_manifest: Option<String>,
    store: &'a DbStore,
    repo: PathBuf,
    args: &'a GitSyncArgs,
    max_doc_bytes: usize,
    actor: VerifiedActor,
    scope: Scope,
    tree: FolderTree,
    entries: Vec<Entry>,
    imports: Option<Imports>,
    /// Paths left untouched because of unpulled edits or invalid content; never staged.
    held: HashSet<String>,
    report: SyncReport,
}

const WAITS_ON_HELD_MOVE: &str =
    "another document still uses this path because its move was kept, so this write waits";

/// A planned push write: the document, its manifest entry before this run, its destination,
/// and the destination's bytes as Phase 1 read them.
struct Planned {
    current: Current,
    previous: Option<Entry>,
    rel: String,
    before: Option<Vec<u8>>,
}

impl Planned {
    fn changed(&self) -> bool {
        self.before.as_deref() != Some(self.current.file.as_bytes())
    }
}

/// Phase 1 results that Phase 2's writes are checked against.
struct Publish {
    observed: Observed,
    /// Manifest paths at the start of the push.
    tracked: HashMap<String, Vec<String>>,
    /// Lowercased paths of removed documents whose edited files were kept.
    preserved: HashSet<String>,
}

impl Publish {
    fn destination_conflict(
        &self,
        rel: &str,
        observed: Option<&[u8]>,
        aliases: impl Fn(&str, &str) -> Result<bool, ServerError>,
    ) -> Result<Option<&'static str>, ServerError> {
        if observed.is_some() {
            for old in self.tracked.get(&rel.to_lowercase()).into_iter().flatten() {
                if old == rel || aliases(old, rel)? {
                    return Ok((self.observed.get(old) != observed)
                        .then_some("changed while git-sync was running, so it was kept"));
                }
            }
            return Ok(Some("an untracked file already uses this path"));
        }
        Ok(None)
    }
}

/// Strongly connected components in dependency-first order (Kosaraju's algorithm).
/// Explicit traversal stacks also handle long chains of moved documents.
fn publish_groups(dependencies: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let mut dependents = vec![Vec::new(); dependencies.len()];
    for (writer, owners) in dependencies.iter().enumerate() {
        for &owner in owners {
            dependents[owner].push(writer);
        }
    }
    let mut seen = vec![false; dependencies.len()];
    let mut order = Vec::new();
    for root in (0..dependencies.len()).rev() {
        let mut stack = vec![(root, false)];
        while let Some((node, finished)) = stack.pop() {
            if finished {
                order.push(node);
            } else if !std::mem::replace(&mut seen[node], true) {
                stack.push((node, true));
                stack.extend(dependents[node].iter().map(|&next| (next, false)));
            }
        }
    }
    seen.fill(false);
    let mut groups = Vec::new();
    for root in order.into_iter().rev() {
        if seen[root] {
            continue;
        }
        let mut stack = vec![root];
        let mut group = Vec::new();
        while let Some(node) = stack.pop() {
            if !std::mem::replace(&mut seen[node], true) {
                group.push(node);
                stack.extend(&dependencies[node]);
            }
        }
        group.sort_unstable();
        groups.push(group);
    }
    groups
}

#[derive(Serialize, Deserialize)]
struct Backup {
    path: String,
    owner: Uuid,
    before: Option<Vec<u8>>,
    after_hash: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Checkout {
    branch: String,
    commit: Option<String>,
}

impl Checkout {
    fn current(repo: &Path) -> Result<Self, ServerError> {
        let (branch, commit) = if has_head(repo)? {
            (
                git(repo, &["rev-parse", "--abbrev-ref", "HEAD"], None)?,
                Some(git(repo, &["rev-parse", "HEAD"], None)?.trim().to_owned()),
            )
        } else {
            (git(repo, &["symbolic-ref", "--short", "HEAD"], None)?, None)
        };
        Ok(Self {
            branch: branch.trim().to_owned(),
            commit,
        })
    }
}

const IMPORTS: &str = "paraph-sync-imports.json";

#[derive(Serialize, Deserialize)]
struct Imports {
    checkout: Checkout,
    scope: String,
    files: Vec<Import>,
}

#[derive(Serialize, Deserialize)]
struct Import {
    id: Uuid,
    path: String,
    canonical: String,
    raw: String,
}

impl Import {
    fn entry(&self, doc: &DocRecord) -> Entry {
        Entry::observed(doc, &self.path, &self.canonical, &self.raw, None)
    }
}

#[derive(Serialize, Deserialize)]
struct Recovery {
    checkout: Checkout,
    // Cleanup alone remains once the new manifest is on disk.
    publication: Option<Publication>,
    cleanup_manifest_hash: Option<String>,
    obsolete: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
struct Publication {
    original_manifest: Option<String>,
    target_manifest: Option<String>,
    writes: Vec<Backup>,
}

impl Recovery {
    const NAME: &'static str = "paraph-sync-recovery.json";

    fn persist(&self, dir: &Path) -> Result<(), ServerError> {
        worktree::save_record(dir, Self::NAME, self)
    }

    fn clear(dir: &Path) -> Result<(), ServerError> {
        worktree::clear_record(dir, Self::NAME)
    }

    fn resume(repo: &Path, dir: &Path, report: &mut SyncReport) -> Result<(), ServerError> {
        let Some(text) = worktree::read_text(dir, Self::NAME)? else {
            return Ok(());
        };
        if report.dry_run {
            return Err(fail(
                "an interrupted git-sync needs recovery; rerun without --dry-run".into(),
            ));
        }
        let mut pending: Self = serde_json::from_str(&text)
            .map_err(|e| fail(format!("invalid git-sync recovery record: {e}. Inspect the work tree and remove {} to discard the record", dir.join(Self::NAME).display())))?;
        if pending.checkout != Checkout::current(repo)? {
            return Err(fail(format!(
                "interrupted git-sync: check out {} at {} and restore any stashed sync changes to finish recovery, or remove {} to discard the record",
                pending.checkout.branch,
                pending.checkout.commit.as_deref().unwrap_or("its unborn HEAD"),
                dir.join(Self::NAME).display(),
            )));
        }
        if let Some(publication) = &pending.publication {
            let manifest = worktree::read_text(repo, MANIFEST)?;
            if publication.target_manifest.is_none() || manifest != publication.target_manifest {
                publication.undo(repo, manifest.as_deref())?;
                return Self::clear(dir);
            }
        }
        pending.cleanup(repo, dir, report)?;
        Self::clear(dir)
    }

    fn cleanup(
        &mut self,
        repo: &Path,
        dir: &Path,
        report: &mut SyncReport,
    ) -> Result<(), ServerError> {
        if !report.dry_run && !self.obsolete.is_empty() {
            if let Some(publication) = self.publication.take() {
                self.cleanup_manifest_hash = publication
                    .target_manifest
                    .map(|s| sha256_hex(s.as_bytes()));
                self.persist(dir)?;
            }
            let actual = worktree::read(repo, MANIFEST)?.map(|file| sha256_hex(&file.bytes));
            if actual.is_none() || actual != self.cleanup_manifest_hash {
                return Err(fail(format!(
                    "cannot verify {MANIFEST} for interrupted cleanup. Restore the published manifest and any stashed sync changes and rerun, or inspect the work tree and remove {} to discard the record",
                    dir.join(Self::NAME).display()
                )));
            }
        }
        #[cfg(test)]
        if !self.obsolete.is_empty() && tests::INTERRUPT_CLEANUP.replace(false) {
            return Err(fail("simulated cleanup interruption".into()));
        }
        while let Some((path, expected)) = self.obsolete.pop_first() {
            match worktree::remove(repo, &path, &expected, report.dry_run)? {
                Removal::Missing => {}
                Removal::Edited => report.skipped.push(format!(
                    "{path}: has edits made after the last sync, so it was kept"
                )),
                Removal::Removed => report.deleted.push(path),
            }
            if !report.dry_run {
                self.persist(dir)?;
            }
        }
        Ok(())
    }
}

impl Publication {
    fn undo(&self, repo: &Path, manifest: Option<&str>) -> Result<(), ServerError> {
        for backup in self.writes.iter().rev() {
            let current = worktree::read(repo, &backup.path)?;
            let restored = match (current, backup.before.as_deref()) {
                (Some(file), before) if sha256_hex(&file.bytes) == backup.after_hash => {
                    worktree::replace_existing(repo, &backup.path, &file.bytes, before)?
                }
                (None, Some(before)) => worktree::write_if_absent(repo, &backup.path, before)?,
                _ => true, // Original bytes or an independent edit.
            };
            if !restored {
                return Err(fail(format!(
                    "{} changed during recovery; rerun git-sync",
                    backup.path
                )));
            }
        }
        if manifest.is_none() && self.target_manifest.is_some() {
            if let Some(original) = &self.original_manifest {
                if !worktree::write_manifest(repo, None, original.as_bytes())? {
                    return Err(fail(format!("{MANIFEST} changed during recovery")));
                }
            }
        }
        Ok(())
    }
}

/// A document's current state, with its rendered file and hash.
struct Current {
    /// Snapshot state observed before the body was read; edits based on it must match it.
    marker: SnapshotMarker,
    doc: DocRecord,
    folder: String,
    body: String,
    file: String,
    hash: String,
}

impl Entry {
    fn observed(
        doc: &DocRecord,
        path: &str,
        canonical: &str,
        raw: &str,
        previous: Option<&Self>,
    ) -> Self {
        Self {
            doc_id: doc.id,
            slug: doc.slug.clone(),
            path: path.to_owned(),
            last_synced_hash: canonical.to_owned(),
            last_pulled_hash: (raw != canonical).then(|| raw.to_owned()),
            canonical_observed: raw != canonical
                && previous.is_some_and(|entry| entry.knows(canonical)),
            updated_at: doc.updated_at.clone(),
        }
    }

    fn knows(&self, hash: &str) -> bool {
        self.last_pulled_hash.as_deref() == Some(hash)
            || (hash == self.last_synced_hash
                && (self.last_pulled_hash.is_none() || self.canonical_observed))
    }
}

impl Sync<'_> {
    fn entry(&self, doc: Uuid) -> Option<&Entry> {
        self.entries.iter().find(|e| e.doc_id == doc)
    }

    fn hold(&mut self, path: &str, reason: &str) {
        self.report.skipped.push(format!("{path}: {reason}"));
        self.held.insert(path.to_owned());
    }

    fn upsert_entry(&mut self, entry: Entry) {
        self.entries.retain(|e| e.doc_id != entry.doc_id);
        self.entries.push(entry);
    }

    async fn current(&self, doc: DocRecord) -> Result<Current, ServerError> {
        let marker = self.store.snapshot_marker(doc.id).await?;
        let body = crate::export::persisted_doc(self.store, doc.id).await?;
        let body =
            paraph_core::project_markdown(&body, MarkdownExportMode::AcceptedBaseline)?.markdown;
        let folder = self.tree.path(doc.folder_id).to_owned();
        let file = render(&doc, &doc.title, &doc.tags, &folder, &body);
        Ok(Current {
            hash: sha256_hex(file.as_bytes()),
            marker,
            doc,
            folder,
            body,
            file,
        })
    }

    async fn scoped_docs(&self) -> Result<Vec<DocRecord>, ServerError> {
        let mut docs = Vec::new();
        for id in self
            .store
            .scoped_doc_ids(self.scope.team, self.scope.owner)
            .await?
        {
            if let Some(doc) = self.store.get_doc_by_id(id).await? {
                docs.push(doc);
            }
        }
        Ok(docs)
    }

    // ---- Git -> Paraph ----

    async fn pull(&mut self) -> Result<(), ServerError> {
        let docs: HashMap<Uuid, DocRecord> = self
            .scoped_docs()
            .await?
            .into_iter()
            .map(|doc| (doc.id, doc))
            .collect();
        let mut claimed = HashSet::new();
        let mut touched = Vec::new();
        for path in worktree::scan(&self.repo)? {
            let Some(text) = worktree::read_text(&self.repo, &path)? else {
                continue;
            };
            let pulled_hash = sha256_hex(text.as_bytes());
            let parsed = parse_file(&text);
            if parsed.unknown_metadata {
                self.report.warnings.push(format!(
                    "{path}: unknown front matter is not imported into Paraph"
                ));
            }
            let tracked = self
                .entries
                .iter()
                .find(|e| e.path == path)
                .map(|e| e.doc_id);
            let known = parsed.id.filter(|id| docs.contains_key(id)).or(tracked);
            let result = match known {
                Some(id) if docs.contains_key(&id) && claimed.insert(id) => {
                    if let Some(entry) = self.entries.iter().find(|e| {
                        e.doc_id == id && e.path == path && e.last_synced_hash == pulled_hash
                    }) {
                        if entry.last_pulled_hash.is_some() {
                            self.upsert_entry(Entry::observed(
                                &docs[&id],
                                &path,
                                &pulled_hash,
                                &pulled_hash,
                                Some(entry),
                            ));
                        }
                        continue;
                    }
                    self.pull_existing(&path, parsed, docs[&id].clone(), &pulled_hash)
                        .await
                }
                // Push removes a trashed document's tracked file; a second copy is left alone.
                Some(_) => {
                    self.report
                        .skipped
                        .push(format!("{path}: document is trashed or listed twice"));
                    continue;
                }
                None => match parsed.id {
                    Some(id) if self.store.get_doc_by_id(id).await?.is_some() => {
                        self.hold(
                            &path,
                            "paraph_id belongs to a document outside this sync scope",
                        );
                        continue;
                    }
                    _ => self.pull_new(&path, parsed, &pulled_hash).await,
                },
            };
            match result {
                Ok(Some(id)) => {
                    touched.push(id);
                }
                Ok(None) => {}
                Err(ServerError::InvalidInput { message, .. }) => self.hold(&path, &message),
                Err(err) => return Err(err),
            }
        }
        // Links among documents created in this run resolve only once all of them exist.
        if !self.args.dry_run {
            for id in touched {
                self.store.refresh_doc_links(id).await?;
            }
        }
        Ok(())
    }

    async fn pull_existing(
        &mut self,
        path: &str,
        parsed: Parsed,
        doc: DocRecord,
        raw: &str,
    ) -> Result<Option<Uuid>, ServerError> {
        let last = self.entry(doc.id).map(|e| e.last_synced_hash.clone());
        let current = self.current(doc).await?;
        let doc = &current.doc;
        let folder = parent_of(path);
        let title = match parsed.title {
            Some(title) => validate_title(&title)?,
            None => doc.title.clone(),
        };
        let tags = match &parsed.tags {
            Some(tags) => normalize_tags(tags)?,
            None => doc.tags.clone(),
        };
        let snapshot = build_initial_doc_snapshot(
            Some((&parsed.body, self.actor.clone())),
            self.max_doc_bytes,
        )?;
        self.record_warnings(path, &snapshot.warnings);
        let body = snapshot.content_md;
        let git_hash = sha256_hex(render(doc, &title, &tags, folder, &body).as_bytes());
        if last.as_deref() == Some(git_hash.as_str()) {
            // Renamed within its folder: track the new path; push restores the canonical name.
            let id = doc.id;
            self.upsert_entry(Entry::observed(doc, path, &git_hash, raw, self.entry(id)));
            return Ok(Some(id));
        }
        let paraph_changed = last.as_deref() != Some(current.hash.as_str());
        let id = doc.id;
        if paraph_changed {
            let suggestion_id = if body == current.body || self.args.dry_run {
                None
            } else {
                // Derived from the Git revision, so a retried run finds its earlier proposal.
                let digest = sha256_hex(format!("{id}:{git_hash}").as_bytes());
                let sug_id = format!("git-sync-{}", &digest[..16]);
                let now_ms =
                    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
                self.apply(
                    id,
                    &current.marker,
                    &body,
                    WriteMode::AsSuggestion {
                        sug_id: sug_id.clone(),
                        now_ms,
                    },
                )
                .await?;
                Some(sug_id)
            };
            self.report.conflicts.push(SyncConflict {
                path: path.to_owned(),
                doc_id: id,
                suggestion_id,
            });
        } else {
            self.report.updated.push(path.to_owned());
            if self.args.dry_run {
                self.upsert_entry(Entry::observed(doc, path, &git_hash, raw, self.entry(id)));
                return Ok(Some(id));
            }
            if body != current.body {
                self.apply(id, &current.marker, &body, WriteMode::DirectEdit)
                    .await?;
            }
            let folder_id = if folder == current.folder {
                None
            } else {
                Some(self.ensure_folder(folder).await?)
            };
            if title != doc.title || tags != doc.tags || folder_id.is_some() {
                self.store
                    .update_doc_metadata(
                        id,
                        DocMetaChanges {
                            title: (title != doc.title).then_some(title),
                            tags: (tags != doc.tags).then_some(tags),
                            folder: folder_id,
                            ..DocMetaChanges::default()
                        },
                    )
                    .await?;
            }
        }
        self.upsert_entry(Entry::observed(doc, path, &git_hash, raw, self.entry(id)));
        Ok(Some(id))
    }

    async fn resume_imports(&mut self) -> Result<(), ServerError> {
        let Some(text) = worktree::read_text(&self.git_dir, IMPORTS)? else {
            return Ok(());
        };
        let imports: Imports =
            serde_json::from_str(&text).map_err(|err| fail(format!("invalid {IMPORTS}: {err}")))?;
        if imports.checkout != Checkout::current(&self.repo)? || imports.scope != self.scope.label {
            return Err(fail(format!("restore checkout {} at {} and scope {} to resume imports, or inspect and remove {}",
                imports.checkout.branch, imports.checkout.commit.as_deref().unwrap_or("unborn HEAD"), imports.scope, self.git_dir.join(IMPORTS).display())));
        }
        for import in &imports.files {
            if self.entry(import.id).is_some() {
                continue;
            }
            if let Some(doc) = self.store.get_doc_by_id(import.id).await? {
                if doc.team_id != self.scope.team
                    || (doc.team_id.is_none() && doc.owner_id != self.scope.owner)
                    || self.entries.iter().any(|entry| entry.path == import.path)
                {
                    return Err(fail(format!(
                        "cannot recover import {}: ownership changed. Inspect the work tree and {}",
                        import.path,
                        self.git_dir.join(IMPORTS).display()
                    )));
                }
                self.upsert_entry(import.entry(&doc));
            }
        }
        self.imports = Some(imports);
        Ok(())
    }

    async fn pull_new(
        &mut self,
        path: &str,
        parsed: Parsed,
        raw: &str,
    ) -> Result<Option<Uuid>, ServerError> {
        let stem = path
            .rsplit('/')
            .next()
            .and_then(|name| name.strip_suffix(".md"))
            .unwrap_or_default();
        let title = validate_title(parsed.title.as_deref().unwrap_or(stem))
            .unwrap_or_else(|_| "Untitled".into());
        let tags = normalize_tags(&parsed.tags.unwrap_or_default())?;
        let mut slug = None;
        for candidate in [Some(stem), parsed.slug.as_deref()].into_iter().flatten() {
            if let Ok(valid) = validate_slug(candidate) {
                if self.store.get_doc_by_slug(&valid).await?.is_none() {
                    slug = Some(valid);
                    break;
                }
            }
        }
        let snapshot = build_initial_doc_snapshot(
            Some((&parsed.body, self.actor.clone())),
            self.max_doc_bytes,
        )?;
        self.record_warnings(path, &snapshot.warnings);
        self.report.created.push(path.to_owned());
        if self.args.dry_run {
            return Ok(None);
        }
        let folder = parent_of(path);
        let folder_id = self.ensure_folder(folder).await?;
        let id = Uuid::now_v7();
        let slug = slug.unwrap_or_else(|| crate::store::generate_slug(&title, id));
        let file = Rendered {
            id,
            slug: &slug,
            title: &title,
            tags: &tags,
            folder,
        }
        .file(&snapshot.content_md);
        if self.imports.is_none() {
            self.imports = Some(Imports {
                checkout: Checkout::current(&self.repo)?,
                scope: self.scope.label.clone(),
                files: Vec::new(),
            });
        }
        let imports = self.imports.as_mut().expect("initialized imports");
        imports.files.push(Import {
            id,
            path: path.to_owned(),
            canonical: sha256_hex(file.as_bytes()),
            raw: raw.to_owned(),
        });
        worktree::save_record(&self.git_dir, IMPORTS, imports)?;
        let doc = self
            .store
            .create_doc_with_id(
                id,
                CreateDocInput {
                    team_id: self.scope.team,
                    folder_id,
                    title: Some(title),
                    tags,
                    slug: Some(slug),
                    owner_id: Some(self.scope.owner),
                },
                snapshot,
            )
            .await?;
        let entry = imports.files.last().expect("recorded import").entry(&doc);
        self.upsert_entry(entry);
        Ok(Some(id))
    }

    /// Finds or creates the folder chain for a repository directory.
    async fn ensure_folder(&mut self, dir: &str) -> Result<Option<Uuid>, ServerError> {
        let mut parent = None;
        let mut prefix = String::new();
        for name in dir.split('/').filter(|c| !c.is_empty()) {
            prefix = join(&prefix, name);
            if let Some(&id) = self.tree.by_path.get(&prefix) {
                parent = Some(id);
                continue;
            }
            let folder = self
                .store
                .insert_folder(name, parent, self.scope.owner, self.scope.team)
                .await?;
            self.report.created_folders.push(prefix.clone());
            self.tree.paths.insert(folder.id, prefix.clone());
            self.tree.by_path.insert(prefix.clone(), folder.id);
            parent = Some(folder.id);
        }
        Ok(parent)
    }

    fn record_warnings(&mut self, path: &str, warnings: &[String]) {
        self.report
            .warnings
            .extend(warnings.iter().map(|warning| format!("{path}: {warning}")));
    }

    async fn apply(
        &self,
        id: Uuid,
        expected: &SnapshotMarker,
        markdown: &str,
        mode: WriteMode,
    ) -> Result<(), ServerError> {
        apply_markdown(
            self.store,
            id,
            expected,
            markdown,
            mode,
            &self.actor,
            self.max_doc_bytes,
        )
        .await
    }

    // ---- Paraph -> Git ----

    /// Whether a tracked file, as read in `bytes`, holds Git edits this run has not pulled.
    fn unpulled(entry: &Entry, bytes: Option<&[u8]>) -> Result<bool, ServerError> {
        let Some(bytes) = bytes else {
            return Ok(false);
        };
        let text = worktree::text(&entry.path, bytes)?;
        let disk_hash = sha256_hex(text.as_bytes());
        Ok(!entry.knows(&disk_hash))
    }

    async fn push_with_hooks(
        &mut self,
        between_phases: &mut (dyn FnMut(&Path) + Send),
        before_publication: &mut (dyn FnMut(&Path) + Send),
    ) -> Result<(), ServerError> {
        self.tree = FolderTree::load(self.store, &self.scope).await?;
        let mut docs = self.scoped_docs().await?;
        docs.sort_by_key(|d| d.id);
        let active: HashSet<Uuid> = docs.iter().map(|d| d.id).collect();
        let mut tracked: HashMap<String, Vec<String>> = HashMap::new();
        for entry in &self.entries {
            tracked
                .entry(entry.path.to_lowercase())
                .or_default()
                .push(entry.path.clone());
        }
        let mut claimed = HashSet::new();

        // Phase 1 validates every inactive entry, active document, destination, and file read
        // before Phase 2 unlinks or writes anything on disk. Each path is read once; every
        // later Phase 1 check and Phase 2's comparison use those bytes.
        let mut observed = Observed::default();
        let mut inactive_to_remove = Vec::new();
        let mut inactive_edited = Vec::new();
        for entry in self.entries.clone() {
            if !active.contains(&entry.doc_id) {
                let bytes = observed.read(&self.repo, &entry.path)?;
                if Self::unpulled(&entry, bytes.as_deref())? {
                    claimed.insert(entry.path.to_lowercase());
                    inactive_edited.push(entry);
                } else {
                    inactive_to_remove.push(entry);
                }
            }
        }

        let mut unpulled_holds = Vec::new();
        let mut ready = Vec::new();
        for doc in docs {
            let current = self.current(doc).await?;
            let previous = self.entry(current.doc.id).cloned();
            if let Some(previous) = &previous {
                let bytes = observed.read(&self.repo, &previous.path)?;
                if Self::unpulled(previous, bytes.as_deref())? {
                    unpulled_holds.push(previous.path.clone());
                    claimed.insert(previous.path.to_lowercase());
                    continue;
                }
            }
            ready.push((current, previous));
        }

        let mut assigned: Vec<Option<String>> = vec![None; ready.len()];
        for (idx, (current, previous)) in ready.iter().enumerate() {
            let preferred = join(&current.folder, &file_name(&current.doc));
            if previous.as_ref().is_some_and(|p| p.path == preferred)
                && claimed.insert(preferred.to_lowercase())
            {
                assigned[idx] = Some(preferred);
            }
        }
        for (idx, (current, _)) in ready.iter().enumerate() {
            if assigned[idx].is_none() {
                assigned[idx] = Some(unique_destination(
                    &mut claimed,
                    &current.folder,
                    &current.doc,
                ));
            }
        }

        let mut planned = Vec::with_capacity(ready.len());
        for ((current, previous), rel) in ready.into_iter().zip(assigned.into_iter().flatten()) {
            let on_disk = observed.read(&self.repo, &rel)?;
            planned.push(Planned {
                current,
                previous,
                rel,
                before: on_disk,
            });
        }

        between_phases(&self.repo);

        // Phase 2 executes deletions and writes after all planning checks have succeeded.
        for path in unpulled_holds {
            self.hold(
                &path,
                "Git edits are not pulled yet. Run with --direction pull or both",
            );
        }
        for entry in inactive_edited {
            self.hold(
                &entry.path,
                "has edits made after the last sync, so it was kept",
            );
        }
        let writers: HashMap<_, _> = planned
            .iter()
            .enumerate()
            .map(|(idx, plan)| (plan.rel.to_lowercase(), idx))
            .collect();
        let mut cleanup = Vec::new();
        let mut handoffs: HashMap<String, Vec<Entry>> = HashMap::new();
        let mut preserved = HashSet::new();
        for entry in inactive_to_remove {
            let now = worktree::read(&self.repo, &entry.path)?;
            if now.as_ref().map(|f| f.bytes.as_slice()) != observed.get(&entry.path) {
                self.hold(
                    &entry.path,
                    "has edits made after the last sync, so it was kept",
                );
                preserved.insert(entry.path.to_lowercase());
            } else if writers.contains_key(&entry.path.to_lowercase()) {
                handoffs
                    .entry(entry.path.to_lowercase())
                    .or_default()
                    .push(entry);
            } else {
                self.entries.retain(|e| e.doc_id != entry.doc_id);
                cleanup.push(entry);
            }
        }
        before_publication(&self.repo);

        let ctx = Publish {
            tracked,
            preserved,
            observed,
        };
        let mut dependencies = vec![Vec::new(); planned.len()];
        for (owner, plan) in planned.iter().enumerate() {
            let Some(old) = &plan.previous else { continue };
            let Some(&writer) = writers.get(&old.path.to_lowercase()) else {
                continue;
            };
            if writer != owner {
                dependencies[writer].push(owner);
                // An exact handoff must publish both entries together. Otherwise a held
                // writer could leave its predecessor's file untracked on the next run.
                let dest = &planned[writer].rel;
                if old.path == *dest || worktree::same_file(&self.repo, &old.path, dest)? {
                    dependencies[owner].push(writer);
                }
            }
        }

        let publication = Publication {
            original_manifest: self.initial_manifest.clone(),
            target_manifest: None,
            writes: planned
                .iter()
                .filter(|p| {
                    p.changed()
                        && (p.before.is_none() || ctx.tracked.contains_key(&p.rel.to_lowercase()))
                })
                .map(|p| Backup {
                    path: p.rel.clone(),
                    owner: p.current.doc.id,
                    before: p.before.clone(),
                    after_hash: p.current.hash.clone(),
                })
                .collect(),
        };
        let has_writes = !publication.writes.is_empty();
        let mut recovery = Recovery {
            checkout: Checkout::current(&self.repo)?,
            publication: Some(publication),
            cleanup_manifest_hash: None,
            obsolete: BTreeMap::new(),
        };
        if !self.args.dry_run && has_writes {
            recovery.persist(&self.git_dir)?;
        }
        let mut written = Vec::new();
        let publish = (|| {
            self.publish_groups(&planned, &dependencies, &ctx, &mut written)?;
            let published: HashMap<_, _> = written
                .iter()
                .map(|w| (w.rel.to_lowercase(), w.rel.as_str()))
                .collect();
            for done in &written {
                let doc = &done.current.doc;
                for old in handoffs
                    .remove(&done.rel.to_lowercase())
                    .into_iter()
                    .flatten()
                {
                    self.entries.retain(|e| e.doc_id != old.doc_id);
                    if old.path == done.rel
                        || worktree::same_file(&self.repo, &old.path, &done.rel)?
                    {
                        if done.before.is_some() {
                            self.report.deleted.push(old.path);
                        }
                    } else {
                        cleanup.push(old);
                    }
                }
                if let Some(old) = &done.previous {
                    let taken = match published.get(&old.path.to_lowercase()) {
                        Some(&dest) => {
                            old.path == dest || worktree::same_file(&self.repo, &old.path, dest)?
                        }
                        None => false,
                    };
                    if !taken {
                        if worktree::read(&self.repo, &old.path)?
                            .as_ref()
                            .map(|f| f.bytes.as_slice())
                            != ctx.observed.get(&old.path)
                        {
                            return Err(fail(format!(
                                "{} changed during its move. Pull its edits and retry",
                                old.path
                            )));
                        }
                        cleanup.push(old.clone());
                    }
                }
                self.upsert_entry(Entry::observed(
                    doc,
                    &done.rel,
                    &done.current.hash,
                    &done.current.hash,
                    None,
                ));
            }
            for old in cleanup {
                if let Some(bytes) = ctx.observed.get(&old.path) {
                    recovery.obsolete.insert(old.path, sha256_hex(bytes));
                }
            }
            if !self.args.dry_run {
                let target = manifest::render(&self.scope.label, &mut self.entries)?;
                if has_writes || !recovery.obsolete.is_empty() {
                    recovery
                        .publication
                        .as_mut()
                        .expect("publication in progress")
                        .target_manifest = Some(target.clone());
                    recovery.persist(&self.git_dir)?;
                }
                self.save_manifest(&target)?;
            }
            Ok::<_, ServerError>(())
        })();
        if let Err(error) = publish {
            return match self.rollback(&written) {
                Ok(()) => Err(error),
                Err(rollback) => Err(fail(format!("{error}; {rollback}"))),
            };
        }
        // Ownership is durable before the old names can disappear.
        recovery.cleanup(&self.repo, &self.git_dir, &mut self.report)?;
        if self.args.dry_run {
            return Ok(());
        }
        Recovery::clear(&self.git_dir)?;
        self.finish_imports()?;
        self.commit()?;
        if self.args.push && has_head(&self.repo)? {
            // Pushing every run lets a retry deliver a commit an earlier push failed to send.
            let mut refspec = "HEAD".to_owned();
            if let Some(branch) = &self.args.branch {
                refspec = format!("HEAD:refs/heads/{branch}");
            }
            git(
                &self.repo,
                &["push", "--quiet", "--", &self.args.remote, &refspec],
                None,
            )?;
            self.report.pushed = true;
        }
        Ok(())
    }

    fn publish_groups<'p>(
        &mut self,
        planned: &'p [Planned],
        dependencies: &[Vec<usize>],
        ctx: &Publish,
        written: &mut Vec<&'p Planned>,
    ) -> Result<(), ServerError> {
        let mut held = vec![false; planned.len()];
        for group in publish_groups(dependencies) {
            let start = written.len();
            let mut blocked = false;
            for &idx in &group {
                let plan = &planned[idx];
                if let Some(old) = &plan.previous {
                    if old.path != plan.rel
                        && worktree::read(&self.repo, &old.path)?
                            .as_ref()
                            .map(|f| f.bytes.as_slice())
                            != ctx.observed.get(&old.path)
                    {
                        self.hold(
                            &old.path,
                            "changed while git-sync was running, so its move waits",
                        );
                        blocked = true;
                    }
                }
                if let Some(reason) = self.blocked(&plan.rel, plan.before.as_deref(), ctx)? {
                    self.hold(&plan.rel, reason);
                    blocked = true;
                }
                blocked |= dependencies[idx].iter().any(|&owner| held[owner]);
            }
            if !blocked {
                for &idx in &group {
                    let plan = &planned[idx];
                    if !self.write_plan(plan, ctx)? {
                        blocked = true;
                        break;
                    }
                    written.push(plan);
                }
            }
            if blocked {
                // Keep failed restores out of the outer rollback: a second attempt
                // could overwrite a file its editor has since changed again.
                let partial = written.split_off(start);
                self.rollback(&partial)?;
                for idx in group {
                    held[idx] = true;
                    let rel = &planned[idx].rel;
                    if !self.held.contains(rel) {
                        self.hold(rel, WAITS_ON_HELD_MOVE);
                    }
                }
            }
        }
        Ok(())
    }

    /// Why the planned write to `rel` must be held, judged against the disk now and the bytes
    /// Phase 1 read there. `None` means the write may go ahead.
    fn blocked(
        &self,
        rel: &str,
        observed: Option<&[u8]>,
        ctx: &Publish,
    ) -> Result<Option<&'static str>, ServerError> {
        if ctx.preserved.contains(&rel.to_lowercase()) {
            return Ok(Some(WAITS_ON_HELD_MOVE));
        }
        let now = worktree::read(&self.repo, rel)?;
        if now.as_ref().map(|file| file.bytes.as_slice()) != observed {
            return Ok(Some("changed while git-sync was running, so it was kept"));
        }
        ctx.destination_conflict(rel, observed, |old, dest| {
            worktree::same_file(&self.repo, old, dest)
        })
    }

    /// Returns false when a concurrent change holds this publication.
    fn write_plan(&mut self, plan: &Planned, ctx: &Publish) -> Result<bool, ServerError> {
        #[cfg(test)]
        tests::before_write(&self.repo, &plan.rel);
        if let Some(reason) = self.blocked(&plan.rel, plan.before.as_deref(), ctx)? {
            self.hold(&plan.rel, reason);
            return Ok(false);
        }
        if plan.changed() {
            if !self.args.dry_run
                && !worktree::compare_write(
                    &self.repo,
                    &plan.rel,
                    plan.before.as_deref(),
                    plan.current.file.as_bytes(),
                )?
            {
                self.hold(
                    &plan.rel,
                    "changed while git-sync was running, so it was kept",
                );
                return Ok(false);
            }
            self.report.written.push(plan.rel.clone());
        }
        Ok(true)
    }

    fn rollback(&mut self, written: &[&Planned]) -> Result<(), ServerError> {
        let mut failures = Vec::new();
        for done in written.iter().rev() {
            if let Err(error) = self.restore(done) {
                failures.push(format!("{}: {error}", done.rel));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(fail(format!("could not restore {}", failures.join(", "))))
        }
    }

    /// Undoes [`Self::write_plan`] for a document whose group was held.
    fn restore(&mut self, done: &Planned) -> Result<(), ServerError> {
        if !done.changed() {
            return Ok(());
        }
        self.report.written.retain(|rel| *rel != done.rel);
        if self.args.dry_run {
            return Ok(());
        }
        if worktree::replace_existing(
            &self.repo,
            &done.rel,
            done.current.file.as_bytes(),
            done.before.as_deref(),
        )? {
            Ok(())
        } else {
            Err(fail("file changed after publication".into()))
        }
    }

    fn save_manifest(&self, text: &str) -> Result<(), ServerError> {
        let initial = self.initial_manifest.as_deref();
        if worktree::read_text(&self.repo, MANIFEST)?.as_deref() != initial
            || (initial != Some(text)
                && !worktree::write_manifest(
                    &self.repo,
                    initial.map(str::as_bytes),
                    text.as_bytes(),
                )?)
        {
            return Err(fail(format!("{MANIFEST} changed during git-sync")));
        }
        Ok(())
    }

    fn finish_imports(&self) -> Result<(), ServerError> {
        if self.imports.is_some() {
            worktree::clear_record(&self.git_dir, IMPORTS)?;
        }
        Ok(())
    }

    /// Paths this sync owns: tracked documents, the manifest, files deleted this run, and files
    /// an earlier run deleted from the committed manifest. Held paths stay out.
    fn managed_paths(&self) -> Result<BTreeSet<String>, ServerError> {
        let mut paths: BTreeSet<String> = self.entries.iter().map(|e| e.path.clone()).collect();
        paths.insert(MANIFEST.into());
        paths.extend(self.report.deleted.iter().cloned());
        if let Some(text) = head_file(&self.repo, MANIFEST)? {
            let (_, committed) = manifest::parse(&self.repo, &text)?;
            for entry in committed {
                if worktree::read(&self.repo, &entry.path)?.is_none() {
                    paths.insert(entry.path);
                }
            }
        }
        paths.retain(|path| !self.held.contains(path));
        Ok(paths)
    }

    /// Stages managed paths and commits the ones that changed. Running this every time lets a
    /// retry commit files an earlier run wrote but failed to commit.
    fn commit(&mut self) -> Result<(), ServerError> {
        let managed = self.managed_paths()?;
        let mut present = Vec::new();
        let mut missing = Vec::new();
        for path in &managed {
            if worktree::read(&self.repo, path)?.is_some() {
                present.push(path);
            } else {
                missing.push(path);
            }
        }
        if !missing.is_empty() {
            git(
                &self.repo,
                &[
                    "rm",
                    "--cached",
                    "--quiet",
                    "--ignore-unmatch",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                Some(&nul_list(&missing)),
            )?;
        }
        if !present.is_empty() {
            git(
                &self.repo,
                &["add", "--pathspec-from-file=-", "--pathspec-file-nul"],
                Some(&nul_list(&present)),
            )?;
        }
        // Other staged work stays out of the sync commit, which names only changed managed paths.
        // Without --no-renames a moved file is listed only under its new name.
        let staged = git(
            &self.repo,
            &["diff", "--cached", "--no-renames", "--name-only", "-z"],
            None,
        )?;
        let changed: Vec<String> = staged
            .split('\0')
            .filter(|path| managed.contains(*path))
            .map(str::to_owned)
            .collect();
        if changed.is_empty() {
            return Ok(());
        }
        let mut message = format!("paraph git-sync: {} files changed", changed.len());
        if !self.report.conflicts.is_empty() {
            message.push_str("\n\nConflicts proposed as suggestions:\n");
            for conflict in &self.report.conflicts {
                message.push_str(&format!("- {}\n", conflict.path));
            }
        }
        let changed: Vec<&String> = changed.iter().collect();
        let mut command = git_command(&self.repo);
        command
            .args(["commit", "--quiet", "--no-edit", "-m", &message])
            .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
            .env("GIT_AUTHOR_NAME", &self.args.author_name)
            .env("GIT_AUTHOR_EMAIL", &self.args.author_email)
            .env("GIT_COMMITTER_NAME", &self.args.author_name)
            .env("GIT_COMMITTER_EMAIL", &self.args.author_email);
        checked("commit", spawn(command, Some(&nul_list(&changed)))?)?;
        self.report.commit = Some(
            git(&self.repo, &["rev-parse", "HEAD"], None)?
                .trim()
                .to_owned(),
        );
        Ok(())
    }
}

/// Applies Markdown to a document's persisted replica and replaces its snapshot, keeping
/// comments and suggestions anchored on unchanged blocks. `expected` is the snapshot state the
/// caller based its decision on; if the snapshot or WAL moved past it, the write fails with
/// `DOCUMENT_CHANGED`. A suggestion whose id is already open is not proposed again.
pub async fn apply_markdown(
    store: &DbStore,
    id: Uuid,
    expected: &SnapshotMarker,
    markdown: &str,
    mode: WriteMode,
    actor: &VerifiedActor,
    max_doc_bytes: usize,
) -> Result<(), ServerError> {
    let state = store.load_room_state(id).await?;
    let doc = from_snapshot(&state.snapshot_blob)?;
    for update in &state.tail_updates {
        doc.import(&update.update_blob).map_err(CoreError::Loro)?;
    }
    let last_seq = state
        .tail_updates
        .last()
        .map_or(state.last_seq, |update| update.seq);
    if let WriteMode::AsSuggestion { sug_id, .. } = &mode {
        if extract_open_suggestions(&doc)?
            .iter()
            .any(|s| &s.id == sug_id)
        {
            return Ok(());
        }
    }
    let anchors = store.markdown_comment_anchors(id, &mode).await?;
    apply_raw_markdown_edit_with_anchors(&doc, markdown, mode, actor, &anchors)?;
    doc.commit();
    let (projected, summary) =
        project_markdown_and_summary(&doc, MarkdownExportMode::AcceptedBaseline)?;
    let snapshot_blob = doc
        .export(ExportMode::Snapshot)
        .map_err(CoreError::Encode)?;
    if snapshot_blob.len() > max_doc_bytes {
        return Err(ServerError::InvalidInput {
            code: "DOCUMENT_TOO_LARGE",
            message: "document exceeds configured size limit".into(),
        });
    }
    store
        .replace_snapshot(
            CompactionInput {
                doc_id: id,
                snapshot_epoch: state.snapshot_epoch,
                last_seq,
                version_vector: doc.oplog_vv().encode(),
                frontiers: doc.oplog_frontiers().encode(),
                shallow_since_frontiers: doc
                    .is_shallow()
                    .then(|| doc.shallow_since_frontiers().encode()),
                snapshot_blob,
                content_md: Some(projected.markdown),
                open_suggestions_count: Some(summary.open_suggestion_count as i32),
            },
            expected,
        )
        .await
}

/// Work-tree contents read during push planning, one read per path.
#[derive(Default)]
struct Observed(HashMap<String, Option<Vec<u8>>>);

impl Observed {
    fn read(&mut self, repo: &Path, rel: &str) -> Result<Option<Vec<u8>>, ServerError> {
        if let Some(bytes) = self.0.get(rel) {
            return Ok(bytes.clone());
        }
        let bytes = worktree::read(repo, rel)?.map(|file| file.bytes);
        self.0.insert(rel.to_owned(), bytes.clone());
        Ok(bytes)
    }

    fn get(&self, rel: &str) -> Option<&[u8]> {
        self.0.get(rel)?.as_deref()
    }
}

fn render(doc: &DocRecord, title: &str, tags: &[String], folder: &str, body: &str) -> String {
    Rendered {
        id: doc.id,
        slug: &doc.slug,
        title,
        tags,
        folder,
    }
    .file(body)
}

/// `<slug>.md`, except that a slug spelling "readme" gets an id suffix: README files are never
/// synced, so the plain name would be rejected on the next run.
fn file_name(doc: &DocRecord) -> String {
    let name = format!("{}.md", doc.slug);
    if worktree::is_readme(&name) {
        format!("{}-{}.md", doc.slug, &doc.id.simple().to_string()[24..])
    } else {
        name
    }
}

fn unique_destination(claimed: &mut HashSet<String>, folder: &str, doc: &DocRecord) -> String {
    let preferred = join(folder, &file_name(doc));
    if claimed.insert(preferred.to_lowercase()) {
        return preferred;
    }
    let full = doc.id.simple().to_string();
    let short_id = join(folder, &format!("{}-{}.md", doc.slug, &full[24..]));
    if !worktree::is_readme(&short_id) && claimed.insert(short_id.to_lowercase()) {
        return short_id;
    }
    let full_id = join(folder, &format!("{}-{full}.md", doc.slug));
    if !worktree::is_readme(&full_id) && claimed.insert(full_id.to_lowercase()) {
        return full_id;
    }
    for suffix in 2usize.. {
        let candidate = join(folder, &format!("{}-{full}-{suffix}.md", doc.slug));
        if !worktree::is_readme(&candidate) && claimed.insert(candidate.to_lowercase()) {
            return candidate;
        }
    }
    unreachable!()
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

/// Maps a folder name to one safe directory name.
fn sanitize_component(name: &str) -> String {
    let mapped: String = name
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect();
    let trimmed = mapped.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        "folder".into()
    } else if trimmed.starts_with('.') {
        format!("_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

fn fail(message: String) -> ServerError {
    ServerError::Storage(message)
}

fn io_fail(err: io::Error) -> ServerError {
    fail(format!("git-sync file operation failed: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    type WriteHook = Box<dyn FnMut(&Path, &str)>;

    thread_local! {
        pub(super) static INTERRUPT_CLEANUP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

        /// Runs just before each planned write's checks, so a test can change the disk
        /// between two writes of one push.
        static BEFORE_WRITE: RefCell<Option<WriteHook>> = const { RefCell::new(None) };
    }

    pub(super) fn before_write(repo: &Path, rel: &str) {
        BEFORE_WRITE.with(|hook| {
            if let Some(hook) = hook.borrow_mut().as_mut() {
                hook(repo, rel);
            }
        });
    }

    fn on_write(hook: impl FnMut(&Path, &str) + 'static) {
        BEFORE_WRITE.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    fn clear_write_hook() {
        BEFORE_WRITE.with(|slot| *slot.borrow_mut() = None);
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed: {status}");
    }

    #[test]
    fn sanitizes_folder_names() {
        assert_eq!(sanitize_component(" a/b:c "), "a-b-c");
        assert_eq!(sanitize_component(".git"), "_.git");
        assert_eq!(sanitize_component("..."), "folder");
    }

    #[tokio::test]
    async fn contested_handoff_preserves_vacated_manifest_entry() {
        let dir = std::env::temp_dir().join(format!("gs-contested-{}", Uuid::now_v7().simple()));
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        git_ok(&dir, &["init", "--quiet", "-b", "main", "work"]);
        for (k, v) in [
            ("commit.gpgsign", "false"),
            ("user.name", "Tester"),
            ("user.email", "tester@example.org"),
        ] {
            git_ok(&work, &["config", k, v]);
        }

        let db_path = dir.join("store.sqlite");
        let store = DbStore::connect(&format!("sqlite://{}?mode=rwc", db_path.display()))
            .await
            .unwrap();
        let tee = store
            .create_doc(CreateDocInput {
                title: Some("tee".into()),
                slug: Some("tee".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let args = GitSyncArgs {
            repo: work.clone(),
            config: None,
            team: None,
            direction: Direction::Push,
            remote: "origin".into(),
            branch: None,
            push: false,
            author_name: "Paraph Sync".into(),
            author_email: "paraph-sync@localhost".into(),
            dry_run: false,
        };
        let cfg = Config::default();
        run(&store, &cfg, &args).await.unwrap();

        store.trash_doc(tee.id).await.unwrap();
        std::fs::rename(work.join("tee.md"), work.join("alpha.md")).unwrap();
        let manifest = std::fs::read_to_string(work.join(MANIFEST))
            .unwrap()
            .replace("\"tee.md\"", "\"alpha.md\"");
        std::fs::write(work.join(MANIFEST), manifest).unwrap();

        let alpha = store
            .create_doc(CreateDocInput {
                title: Some("alpha".into()),
                slug: Some("alpha".into()),
                ..Default::default()
            })
            .await
            .unwrap();

        let winner = "concurrent winner\n";
        let report = run_with_hooks(&store, &cfg, &args, &mut |_| {}, &mut |repo: &Path| {
            std::fs::write(repo.join("alpha.md"), winner).unwrap()
        })
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(work.join("alpha.md")).unwrap(),
            winner
        );
        assert!(report.written.is_empty(), "{report:?}");
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.starts_with("alpha.md: changed while git-sync was running")),
            "{report:?}"
        );
        let entries = manifest::load(&work, "personal").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].doc_id, tee.id);
        assert_eq!(entries[0].path, "alpha.md");

        let next = run(&store, &cfg, &args).await.unwrap();
        let alpha_file = format!("alpha-{}.md", &alpha.id.simple().to_string()[24..]);
        assert_eq!(next.written, std::slice::from_ref(&alpha_file));
        assert_eq!(
            std::fs::read_to_string(work.join("alpha.md")).unwrap(),
            winner
        );
        let mut entries: Vec<_> = manifest::load(&work, "personal")
            .unwrap()
            .into_iter()
            .map(|e| (e.doc_id, e.path))
            .collect();
        entries.sort_by_key(|(id, _)| *id);
        let mut expected = vec![(tee.id, "alpha.md".to_owned()), (alpha.id, alpha_file)];
        expected.sort_by_key(|(id, _)| *id);
        assert_eq!(entries, expected);

        store.close().await;
        std::fs::remove_dir_all(&dir).unwrap();
    }

    struct Fixture {
        dir: PathBuf,
        work: PathBuf,
        store: DbStore,
        args: GitSyncArgs,
        cfg: Config,
    }

    impl Fixture {
        async fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::now_v7().simple()));
            let work = dir.join("work");
            std::fs::create_dir_all(&work).unwrap();
            git_ok(&dir, &["init", "--quiet", "-b", "main", "work"]);
            for (k, v) in [
                ("commit.gpgsign", "false"),
                ("user.name", "Tester"),
                ("user.email", "tester@example.org"),
            ] {
                git_ok(&work, &["config", k, v]);
            }
            let db_path = dir.join("store.sqlite");
            let store = DbStore::connect(&format!("sqlite://{}?mode=rwc", db_path.display()))
                .await
                .unwrap();
            let args = GitSyncArgs {
                repo: work.clone(),
                config: None,
                team: None,
                direction: Direction::Push,
                remote: "origin".into(),
                branch: None,
                push: false,
                author_name: "Paraph Sync".into(),
                author_email: "paraph-sync@localhost".into(),
                dry_run: false,
            };
            Self {
                dir,
                work,
                store,
                args,
                cfg: Config::default(),
            }
        }

        async fn doc(&self, name: &str) -> DocRecord {
            self.store
                .create_doc(CreateDocInput {
                    title: Some(name.into()),
                    slug: Some(name.into()),
                    ..Default::default()
                })
                .await
                .unwrap()
        }

        /// Moves tracked files on disk and in the manifest, as if an earlier sync had put them
        /// there. Renames go through temporary names so they may swap paths.
        fn relocate(&self, moves: &[(&str, &str)]) {
            let mut manifest = std::fs::read_to_string(self.work.join(MANIFEST)).unwrap();
            for (idx, (from, _)) in moves.iter().enumerate() {
                let tmp = format!("tmp-{idx}.md");
                std::fs::rename(self.work.join(from), self.work.join(&tmp)).unwrap();
                manifest = manifest.replace(&format!("\"{from}\""), &format!("\"{tmp}\""));
            }
            for (idx, (_, to)) in moves.iter().enumerate() {
                let tmp = format!("tmp-{idx}.md");
                std::fs::rename(self.work.join(&tmp), self.work.join(to)).unwrap();
                manifest = manifest.replace(&format!("\"{tmp}\""), &format!("\"{to}\""));
            }
            std::fs::write(self.work.join(MANIFEST), manifest).unwrap();
        }

        fn entries(&self) -> Vec<(Uuid, String)> {
            let mut entries: Vec<_> = manifest::load(&self.work, "personal")
                .unwrap()
                .into_iter()
                .map(|e| (e.doc_id, e.path))
                .collect();
            entries.sort();
            entries
        }

        fn read(&self, rel: &str) -> String {
            std::fs::read_to_string(self.work.join(rel)).unwrap()
        }

        async fn finish(self) {
            self.store.close().await;
            std::fs::remove_dir_all(&self.dir).unwrap();
        }
    }

    fn sorted(mut entries: Vec<(Uuid, String)>) -> Vec<(Uuid, String)> {
        entries.sort();
        entries
    }

    #[tokio::test]
    async fn write_onto_a_held_move_source_waits() {
        let fx = Fixture::new("gs-held-source").await;
        let tee = fx.doc("tee").await;
        let alpha = fx.doc("alpha").await;
        run(&fx.store, &fx.cfg, &fx.args).await.unwrap();

        // Alpha sits at beta.md and wants alpha.md, which trashed Tee vacates.
        fx.store.trash_doc(tee.id).await.unwrap();
        fx.relocate(&[("alpha.md", "beta.md"), ("tee.md", "alpha.md")]);
        let alpha_file = fx.read("beta.md");
        let beta = fx.doc("beta").await;

        let winner = "concurrent winner\n";
        let report = run_with_hooks(
            &fx.store,
            &fx.cfg,
            &fx.args,
            &mut |_| {},
            &mut |repo: &Path| std::fs::write(repo.join("alpha.md"), winner).unwrap(),
        )
        .await
        .unwrap();
        assert!(report.written.is_empty(), "{report:?}");
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.starts_with("beta.md: another document still uses this path")),
            "{report:?}"
        );
        assert_eq!(fx.read("alpha.md"), winner);
        assert_eq!(fx.read("beta.md"), alpha_file);
        assert_eq!(
            fx.entries(),
            sorted(vec![
                (tee.id, "alpha.md".to_owned()),
                (alpha.id, "beta.md".to_owned()),
            ])
        );

        // Next run Alpha moves aside, which frees beta.md for Beta.
        let next = run(&fx.store, &fx.cfg, &fx.args).await.unwrap();
        let alpha_dest = format!("alpha-{}.md", &alpha.id.simple().to_string()[24..]);
        assert_eq!(fx.read("alpha.md"), winner);
        assert_eq!(fx.read(&alpha_dest), alpha_file);
        assert!(fx.read("beta.md").contains("beta"), "{next:?}");
        assert_eq!(
            fx.entries(),
            sorted(vec![
                (tee.id, "alpha.md".to_owned()),
                (alpha.id, alpha_dest),
                (beta.id, "beta.md".to_owned()),
            ])
        );
        fx.finish().await;
    }

    #[tokio::test]
    async fn swap_ring_moves_together_or_not_at_all() {
        let fx = Fixture::new("gs-swap-ring").await;
        let alpha = fx.doc("alpha").await;
        let beta = fx.doc("beta").await;
        run(&fx.store, &fx.cfg, &fx.args).await.unwrap();
        let alpha_file = fx.read("alpha.md");
        let beta_file = fx.read("beta.md");

        // Each sits at the other's preferred path; a concurrent edit blocks one destination.
        fx.relocate(&[("alpha.md", "beta.md"), ("beta.md", "alpha.md")]);
        let edited = format!("{beta_file}edited during sync\n");
        let report = run_with_hooks(
            &fx.store,
            &fx.cfg,
            &fx.args,
            &mut |repo: &Path| std::fs::write(repo.join("alpha.md"), &edited).unwrap(),
            &mut |_| {},
        )
        .await
        .unwrap();
        assert!(report.written.is_empty(), "{report:?}");
        assert_eq!(fx.read("alpha.md"), edited);
        assert_eq!(fx.read("beta.md"), alpha_file);
        let held = sorted(vec![
            (alpha.id, "beta.md".to_owned()),
            (beta.id, "alpha.md".to_owned()),
        ]);
        assert_eq!(fx.entries(), held);

        // Undo the edit and the ring swaps in one run.
        std::fs::write(fx.work.join("alpha.md"), &beta_file).unwrap();
        let next = run(&fx.store, &fx.cfg, &fx.args).await.unwrap();
        assert_eq!(fx.read("alpha.md"), alpha_file, "{next:?}");
        assert_eq!(fx.read("beta.md"), beta_file);
        assert_eq!(
            fx.entries(),
            sorted(vec![
                (alpha.id, "alpha.md".to_owned()),
                (beta.id, "beta.md".to_owned()),
            ])
        );
        fx.finish().await;
    }

    #[tokio::test]
    async fn swap_ring_undoes_writes_when_a_later_member_is_held() {
        let fx = Fixture::new("gs-swap-undo").await;
        let alpha = fx.doc("alpha").await;
        let beta = fx.doc("beta").await;
        run(&fx.store, &fx.cfg, &fx.args).await.unwrap();
        fx.relocate(&[("alpha.md", "beta.md"), ("beta.md", "alpha.md")]);
        let at_alpha = fx.read("alpha.md");
        let at_beta = fx.read("beta.md");

        // Edit whichever destination the group writes second, after the first is written.
        let edited = "edited between two writes\n";
        let mut first = None::<String>;
        on_write(move |repo, rel| match &first {
            None => first = Some(rel.to_owned()),
            Some(seen) if seen != rel => std::fs::write(repo.join(rel), edited).unwrap(),
            Some(_) => {}
        });
        let report = run(&fx.store, &fx.cfg, &fx.args).await;
        clear_write_hook();
        let report = report.unwrap();
        assert!(report.written.is_empty(), "{report:?}");
        let (second, untouched) = if fx.read("alpha.md") == edited {
            ("alpha.md", ("beta.md", at_beta))
        } else {
            ("beta.md", ("alpha.md", at_alpha))
        };
        assert_eq!(fx.read(second), edited);
        assert_eq!(
            fx.read(untouched.0),
            untouched.1,
            "first write was not undone"
        );
        assert_eq!(
            fx.entries(),
            sorted(vec![
                (alpha.id, "beta.md".to_owned()),
                (beta.id, "alpha.md".to_owned()),
            ])
        );
        fx.finish().await;
    }

    #[tokio::test]
    async fn write_waits_on_every_case_folded_owner() {
        let Some(fx) = Fixture::case_sensitive("gs-case-owners").await else {
            return;
        };
        let alpha = fx.doc("alpha").await;
        let gamma = fx.doc("gamma").await;
        run(&fx.store, &fx.cfg, &fx.args).await.unwrap();

        // Alpha sits at beta.md and Gamma at BETA.md. An untracked alpha.md holds Alpha's
        // move, while Gamma moves home freely.
        fx.relocate(&[("alpha.md", "beta.md"), ("gamma.md", "BETA.md")]);
        let alpha_file = fx.read("beta.md");
        std::fs::write(fx.work.join("alpha.md"), "untracked\n").unwrap();
        let beta = fx.doc("beta").await;

        let report = run(&fx.store, &fx.cfg, &fx.args).await.unwrap();
        assert_eq!(report.written, ["gamma.md"], "{report:?}");
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.starts_with("beta.md: another document still uses this path")),
            "{report:?}"
        );
        assert_eq!(fx.read("beta.md"), alpha_file);
        assert!(!fx.work.join("BETA.md").exists());
        assert_eq!(
            fx.entries(),
            sorted(vec![
                (alpha.id, "beta.md".to_owned()),
                (gamma.id, "gamma.md".to_owned()),
            ])
        );
        assert!(!fx.entries().iter().any(|(id, _)| *id == beta.id));
        fx.finish().await;
    }

    impl Fixture {
        async fn push(&self) -> Result<SyncReport, ServerError> {
            run(&self.store, &self.cfg, &self.args).await
        }

        /// These fixtures need both case variants to exist at the same time.
        async fn case_sensitive(prefix: &str) -> Option<Self> {
            let fx = Self::new(prefix).await;
            if fx.work.join(".GIT").exists() {
                fx.finish().await;
                return None;
            }
            Some(fx)
        }

        async fn ring(names: &[&str]) -> Self {
            let fx = Self::new("gs-ring").await;
            for name in names {
                fx.doc(name).await;
            }
            fx.push().await.unwrap();
            let paths: Vec<_> = names.iter().map(|s| format!("{s}.md")).collect();
            let moves: Vec<_> = paths
                .iter()
                .zip(paths.iter().cycle().skip(1))
                .map(|(a, b)| (a.as_str(), b.as_str()))
                .collect();
            fx.relocate(&moves);
            fx
        }
    }

    #[tokio::test]
    async fn held_handoff_keeps_inactive_owner_file() {
        let Some(fx) = Fixture::case_sensitive("gs-inactive").await else {
            return;
        };
        let old = fx.doc("old").await;
        fx.doc("g").await;
        fx.push().await.unwrap();
        fx.store.trash_doc(old.id).await.unwrap();
        fx.relocate(&[("old.md", "a.md"), ("g.md", "A.md")]);
        fx.doc("a").await;
        std::fs::write(fx.work.join("g.md"), "block").unwrap();
        let entries = fx.entries();
        let before = fx.read("a.md");
        let report = fx.push().await.unwrap();
        assert_eq!(fx.read("a.md"), before);
        assert!(report.deleted.is_empty());
        assert_eq!(fx.entries(), entries);
        fx.finish().await;
    }

    #[tokio::test]
    async fn rollback_preserves_edits_to_published_member() {
        let fx = Fixture::ring(&["a", "b"]).await;
        on_write(|repo, rel| {
            if rel == "b.md" {
                std::fs::write(repo.join("a.md"), "edited first").unwrap();
                std::fs::write(repo.join(rel), "edited second").unwrap();
            }
        });
        let result = fx.push().await;
        clear_write_hook();
        assert_eq!(fx.read("a.md"), "edited first");
        assert!(result.unwrap_err().to_string().contains("a.md"));
        fx.finish().await;
    }

    #[tokio::test]
    async fn changed_manifest_rolls_back_completed_groups() {
        let fx = Fixture::ring(&["a", "b"]).await;
        let a = fx.read("a.md");
        let b = fx.read("b.md");
        fx.doc("extra").await;
        let edited = format!("{}\n", fx.read(MANIFEST));
        let change = edited.clone();
        on_write(move |repo, rel| {
            if rel == "extra.md" {
                std::fs::write(repo.join(MANIFEST), &change).unwrap();
            }
        });
        let result = fx.push().await;
        clear_write_hook();
        assert!(result.unwrap_err().to_string().contains(MANIFEST));
        assert_eq!(fx.read(MANIFEST), edited);
        assert_eq!(fx.read("a.md"), a);
        assert_eq!(fx.read("b.md"), b);
        assert!(!fx.work.join("extra.md").exists());
        fx.finish().await;
    }

    #[tokio::test]
    async fn write_error_restores_previous_members() {
        let fx = Fixture::ring(&["a", "b"]).await;
        let before = fx.read("a.md");
        on_write(|repo, rel| {
            if rel == "b.md" {
                std::fs::remove_file(repo.join(rel)).unwrap();
                std::fs::create_dir(repo.join(rel)).unwrap();
            }
        });
        let result = fx.push().await;
        clear_write_hook();
        assert!(result.is_err());
        assert_eq!(fx.read("a.md"), before);
        fx.finish().await;
    }

    #[tokio::test]
    async fn failed_restore_continues_with_remaining_members() {
        let fx = Fixture::ring(&["a", "b", "c"]).await;
        let before = fx.read("a.md");
        on_write(|repo, rel| {
            if rel == "c.md" {
                std::fs::remove_file(repo.join("b.md")).unwrap();
                std::fs::create_dir(repo.join("b.md")).unwrap();
                std::fs::write(repo.join(rel), "edited").unwrap();
            }
        });
        let result = fx.push().await;
        clear_write_hook();
        assert!(result.unwrap_err().to_string().contains("b.md"));
        assert!(fx.work.join("b.md").is_dir());
        assert_eq!(fx.read("a.md"), before);
        fx.finish().await;
    }

    #[tokio::test]
    async fn disjoint_swaps_publish_independently() {
        let Some(fx) = Fixture::case_sensitive("gs-disjoint").await else {
            return;
        };
        for n in ["a", "b", "c", "d"] {
            fx.doc(n).await;
        }
        fx.push().await.unwrap();
        let before = fx.read("a.md");
        fx.relocate(&[
            ("a.md", "b.md"),
            ("b.md", "a.md"),
            ("c.md", "d.md"),
            ("d.md", "C.md"),
        ]);
        std::fs::write(fx.work.join("c.md"), "untracked").unwrap();
        fx.push().await.unwrap();
        assert_eq!(fx.read("a.md"), before);
        assert_eq!(fx.read("c.md"), "untracked");
        fx.finish().await;
    }

    #[tokio::test]
    async fn held_handoff_converges_after_obstruction_clears() {
        let Some(fx) = Fixture::case_sensitive("gs-retry").await else {
            return;
        };
        let a = fx.doc("a").await;
        fx.doc("g").await;
        fx.push().await.unwrap();
        fx.relocate(&[("a.md", "b.md"), ("g.md", "B.md")]);
        let b = fx.doc("b").await;
        std::fs::write(fx.work.join("g.md"), "untracked").unwrap();
        fx.push().await.unwrap();
        assert!(fx.entries().contains(&(a.id, "b.md".into())));
        assert!(fx.read("b.md").contains(&a.id.to_string()));
        std::fs::remove_file(fx.work.join("g.md")).unwrap();
        fx.push().await.unwrap();
        assert!(fx.read("b.md").contains(&b.id.to_string()));
        fx.finish().await;
    }

    #[tokio::test]
    async fn recovery_pull_restores_interrupted_swap() {
        let mut fx = Fixture::ring(&["a", "b"]).await;
        let before = fx.read("a.md");
        let manifest = fx.read(MANIFEST);
        on_write(|repo, rel| {
            if rel == "b.md" {
                // Keep the partially published file but make its name inaccessible to restore.
                std::fs::rename(repo.join("a.md"), repo.join(".published")).unwrap();
                std::fs::create_dir(repo.join("a.md")).unwrap();
                std::fs::write(repo.join(rel), "editor's change").unwrap();
            }
        });
        let failure = fx.push().await.unwrap_err();
        clear_write_hook();
        assert!(failure.to_string().contains("could not restore a.md"));
        assert_eq!(fx.read(MANIFEST), manifest);
        std::fs::remove_dir(fx.work.join("a.md")).unwrap();
        std::fs::rename(fx.work.join(".published"), fx.work.join("a.md")).unwrap();
        assert_ne!(fx.read("a.md"), before);
        fx.args.direction = Direction::Pull;
        fx.push().await.unwrap();
        assert_eq!(fx.read("a.md"), before);
        assert_eq!(fx.read("b.md"), "editor's change");
        assert!(!fx.work.join(".git").join(Recovery::NAME).exists());
        fx.finish().await;
    }

    #[test]
    fn recovery_case_alias_requires_checked_owner_bytes() {
        let old = "A.md";
        let dest = "a.md";
        let mut observed = Observed::default();
        observed.0.insert(old.into(), Some(b"synced".to_vec()));
        observed.0.insert(dest.into(), Some(b"edited".to_vec()));
        let ctx = Publish {
            tracked: HashMap::from([(dest.into(), vec![old.into()])]),
            preserved: HashSet::new(),
            observed,
        };
        // Model case-insensitive directory lookup on every test filesystem.
        let conflict = ctx
            .destination_conflict(dest, ctx.observed.get(dest), |a, b| {
                Ok(a.eq_ignore_ascii_case(b))
            })
            .unwrap();
        assert!(conflict.is_some());
    }

    #[tokio::test]
    async fn recovery_push_preserves_unknown_frontmatter() {
        let fx = Fixture::new("gs-frontmatter").await;
        fx.doc("a").await;
        fx.push().await.unwrap();
        let edited = fx
            .read("a.md")
            .replacen("---\n", "---\nreviewer: Jane\n", 1);
        std::fs::write(fx.work.join("a.md"), &edited).unwrap();
        let report = fx.push().await.unwrap();
        assert_eq!(fx.read("a.md"), edited);
        assert!(report.written.is_empty());
        assert!(report
            .skipped
            .iter()
            .any(|s| s.starts_with("a.md: Git edits")));
        fx.finish().await;
    }

    #[tokio::test]
    async fn interrupted_cleanup_requires_original_checkout() {
        let mut fx = Fixture::new("gs-checkout").await;
        fx.doc("doc").await;
        fx.push().await.unwrap();
        std::fs::create_dir(fx.work.join("old")).unwrap();
        fx.relocate(&[("doc.md", "old/doc.md")]);
        git_ok(&fx.work, &["add", "-A"]);
        git_ok(&fx.work, &["commit", "-qm", "old location"]);
        let head = git(&fx.work, &["rev-parse", "HEAD"], None).unwrap();
        git_ok(&fx.work, &["branch", "other"]);

        INTERRUPT_CLEANUP.set(true);
        assert!(fx
            .push()
            .await
            .unwrap_err()
            .to_string()
            .contains("simulated cleanup interruption"));
        git_ok(&fx.work, &["stash", "push", "-qu"]);
        git_ok(&fx.work, &["switch", "-q", "other"]);
        let original = fx.read("old/doc.md");
        let manifest = fx.read(MANIFEST);
        let record = fx.work.join(".git").join(Recovery::NAME);
        let pending = std::fs::read(&record).unwrap();
        fx.args.direction = Direction::Pull;
        let error = fx.push().await.unwrap_err().to_string();
        assert!(
            error.contains("main") && error.contains(head.trim()),
            "{error}"
        );
        assert!(error.contains(Recovery::NAME));
        assert_eq!(fx.read("old/doc.md"), original);
        assert_eq!(fx.read(MANIFEST), manifest);
        assert_eq!(std::fs::read(&record).unwrap(), pending);

        git_ok(&fx.work, &["switch", "-q", "main"]);
        git_ok(&fx.work, &["stash", "pop", "-q"]);
        fx.push().await.unwrap();
        assert!(!record.exists() && !fx.work.join("old/doc.md").exists());
        fx.finish().await;
    }

    #[tokio::test]
    async fn interrupted_cleanup_requires_published_manifest_after_stash() {
        let mut fx = Fixture::new("gs-stash").await;
        fx.doc("doc").await;
        fx.push().await.unwrap();
        std::fs::rename(fx.work.join("doc.md"), fx.work.join("alias.md")).unwrap();
        fx.args.direction = Direction::Pull;
        fx.push().await.unwrap();
        git_ok(&fx.work, &["add", "-A"]);
        git_ok(&fx.work, &["commit", "-qm", "rename"]);
        fx.args.direction = Direction::Push;
        INTERRUPT_CLEANUP.set(true);
        assert!(fx
            .push()
            .await
            .unwrap_err()
            .to_string()
            .contains("simulated cleanup interruption"));
        git_ok(&fx.work, &["stash", "push", "-qu"]);
        let manifest = fx.read(MANIFEST);
        let alias = fx.read("alias.md");
        let record = fx.work.join(".git").join(Recovery::NAME);
        let pending = std::fs::read(&record).unwrap();
        fx.args.direction = Direction::Pull;
        let error = fx.push().await.unwrap_err().to_string();
        assert!(error.contains(MANIFEST) && error.contains(Recovery::NAME));
        assert_eq!(fx.read(MANIFEST), manifest);
        assert_eq!(fx.read("alias.md"), alias);
        assert_eq!(std::fs::read(&record).unwrap(), pending);
        git_ok(&fx.work, &["stash", "pop", "-q"]);
        fx.push().await.unwrap();
        assert!(!record.exists() && !fx.work.join("alias.md").exists());
        fx.finish().await;
    }

    #[tokio::test]
    async fn interrupted_plain_import_reuses_database_document() {
        let mut fx = Fixture::new("gs-import-retry").await;
        fx.doc("doc").await;
        fx.push().await.unwrap();
        std::fs::write(fx.work.join("second.md"), "second body").unwrap();
        fx.args.direction = Direction::Pull;
        worktree::INTERRUPT_MANIFEST.set(true);
        assert!(fx
            .push()
            .await
            .unwrap_err()
            .to_string()
            .contains("simulated interruption"));
        let id = fx
            .store
            .get_doc_by_slug("second")
            .await
            .unwrap()
            .unwrap()
            .id;
        fx.args.direction = Direction::Both;
        fx.push().await.unwrap();
        assert_eq!(fx.entries().len(), 2);
        assert!(fx.entries().contains(&(id, "second.md".into())));
        assert_eq!(worktree::scan(&fx.work).unwrap().len(), 2);
        fx.finish().await;
    }

    #[tokio::test]
    async fn plain_import_does_not_claim_unseen_canonical_bytes() {
        let mut fx = Fixture::new("gs-unseen-canonical").await;
        fx.args.direction = Direction::Pull;
        std::fs::write(fx.work.join("doc.md"), "body\n").unwrap();
        fx.push().await.unwrap();
        let doc = fx.store.get_doc_by_slug("doc").await.unwrap().unwrap();
        let canonical = render(&doc, &doc.title, &doc.tags, "", "body\n");
        assert_eq!(
            manifest::load(&fx.work, "personal").unwrap()[0].last_synced_hash,
            sha256_hex(canonical.as_bytes())
        );
        std::fs::write(fx.work.join("doc.md"), &canonical).unwrap();
        fx.args.direction = Direction::Push;
        let report = fx.push().await.unwrap();
        assert!(report
            .skipped
            .iter()
            .any(|s| s.starts_with("doc.md: Git edits")));
        assert_eq!(fx.read("doc.md"), canonical);
        fx.finish().await;
    }

    #[tokio::test]
    async fn canonical_pull_forgets_previous_raw_frontmatter() {
        let mut fx = Fixture::new("gs-forget-raw").await;
        fx.doc("doc").await;
        fx.push().await.unwrap();
        let canonical = fx.read("doc.md");
        let edited = canonical.replacen("---\n", "---\nextra: yes\n", 1);
        fx.args.direction = Direction::Pull;
        for bytes in [&edited, &canonical] {
            std::fs::write(fx.work.join("doc.md"), bytes).unwrap();
            fx.push().await.unwrap();
        }
        std::fs::write(fx.work.join("doc.md"), &edited).unwrap();
        fx.args.direction = Direction::Push;
        fx.push().await.unwrap();
        assert_eq!(fx.read("doc.md"), edited);
        fx.finish().await;
    }

    #[tokio::test]
    async fn canonical_alias_move_removes_accepted_source() {
        let mut fx = Fixture::new("gs-alias-hash").await;
        let doc = fx.doc("doc").await;
        fx.push().await.unwrap();
        let canonical = fx.read("doc.md");
        std::fs::rename(fx.work.join("doc.md"), fx.work.join("alias.md")).unwrap();
        std::fs::write(
            fx.work.join("alias.md"),
            canonical.replacen("---\n", "---\nextra: yes\n", 1),
        )
        .unwrap();
        fx.args.direction = Direction::Pull;
        fx.push().await.unwrap();
        std::fs::write(fx.work.join("alias.md"), &canonical).unwrap();
        fx.args.direction = Direction::Push;
        fx.push().await.unwrap();
        assert!(!fx.work.join("alias.md").exists());
        fx.args.direction = Direction::Both;
        fx.push().await.unwrap();
        assert_eq!(fx.entries(), vec![(doc.id, "doc.md".into())]);
        assert_eq!(fx.read("doc.md"), canonical);
        fx.finish().await;
    }

    #[tokio::test]
    async fn interrupted_manifest_only_push_keeps_manifest() {
        let mut fx = Fixture::new("gs-atomic-manifest").await;
        let doc = fx.doc("doc").await;
        fx.push().await.unwrap();
        let manifest = fx.read(MANIFEST);
        std::fs::write(fx.work.join("doc.md"), fx.read("doc.md") + "new body\n").unwrap();
        fx.args.direction = Direction::Both;
        worktree::INTERRUPT_MANIFEST.set(true);
        let error = fx.push().await.unwrap_err();
        assert!(
            error.to_string().contains("simulated interruption"),
            "{error}"
        );
        assert!(!fx.work.join(".git").join(Recovery::NAME).exists());
        assert_eq!(fx.read(MANIFEST), manifest);
        fx.args.direction = Direction::Push;
        fx.push().await.unwrap();
        assert_eq!(fx.entries(), vec![(doc.id, "doc.md".into())]);
        fx.finish().await;
    }

    #[tokio::test]
    async fn standalone_pull_then_push_tracks_imported_file() {
        let mut fx = Fixture::new("gs-pull-import").await;
        std::fs::write(fx.work.join("doc.md"), "imported body\n").unwrap();
        for _ in 0..2 {
            fx.args.direction = Direction::Pull;
            fx.push().await.unwrap();
            fx.args.direction = Direction::Push;
            let report = fx.push().await.unwrap();
            assert!(report.skipped.is_empty(), "{:?}", report.skipped);
            let file = head_file(&fx.work, "doc.md").unwrap().unwrap();
            assert_eq!(file, fx.read("doc.md"));
            assert!(file.contains("paraph_id:") && file.contains("imported body"));
        }
        fx.finish().await;
    }

    #[tokio::test]
    async fn recovery_push_retries_obsolete_path_before_commit() {
        let fx = Fixture::new("gs-obsolete").await;
        fx.doc("a").await;
        fx.push().await.unwrap();
        std::fs::create_dir(fx.work.join("old")).unwrap();
        fx.relocate(&[("a.md", "old/a.md")]);
        git_ok(&fx.work, &["add", "-A"]);
        git_ok(&fx.work, &["commit", "--quiet", "-m", "old location"]);
        INTERRUPT_CLEANUP.set(true);
        assert!(fx
            .push()
            .await
            .unwrap_err()
            .to_string()
            .contains("simulated cleanup interruption"));
        assert_eq!(fx.entries()[0].1, "a.md");
        assert!(head_file(&fx.work, "old/a.md").unwrap().is_some());
        let retry = fx.push().await.unwrap();
        assert_eq!(retry.deleted, ["old/a.md"]);
        assert!(!fx.work.join("old/a.md").exists());
        assert!(head_file(&fx.work, "old/a.md").unwrap().is_none());
        assert!(head_file(&fx.work, "a.md").unwrap().is_some());
        fx.finish().await;
    }

    #[tokio::test]
    async fn case_only_move_updates_owned_destination() {
        let fx = Fixture::new("gs-case-owner").await;
        let doc = fx.doc("a").await;
        fx.push().await.unwrap();
        fx.relocate(&[("a.md", "A.md")]);
        fx.store
            .update_doc_meta(doc.id, Some("new title".into()), None)
            .await
            .unwrap();
        let report = fx.push().await.unwrap();
        assert_eq!(report.written, ["a.md"]);
        assert!(fx.read("a.md").contains("new title"));
        assert_eq!(fx.entries(), vec![(doc.id, "a.md".into())]);
        fx.finish().await;
    }

    #[tokio::test]
    async fn case_only_move_removes_the_old_name() {
        let fx = Fixture::new("gs-case-move").await;
        let alpha = fx.doc("alpha").await;
        run(&fx.store, &fx.cfg, &fx.args).await.unwrap();
        fx.relocate(&[("alpha.md", "Alpha.md")]);
        let probe = fx.work.join("ALPHA.MD");
        let case_insensitive = probe.exists();

        let report = run(&fx.store, &fx.cfg, &fx.args).await.unwrap();
        assert!(fx.work.join("alpha.md").exists(), "{report:?}");
        let names: Vec<String> = std::fs::read_dir(&fx.work)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.eq_ignore_ascii_case("alpha.md"))
            .collect();
        assert_eq!(names.len(), 1, "{names:?} {report:?}");
        if !case_insensitive {
            assert_eq!(names, ["alpha.md"]);
            assert_eq!(report.deleted, ["Alpha.md"], "{report:?}");
        }
        assert_eq!(fx.entries(), vec![(alpha.id, "alpha.md".to_owned())]);
        fx.finish().await;
    }
}
