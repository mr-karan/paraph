pub(crate) mod agent;
pub(crate) mod decisions;
mod history;
mod restore;

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use loro::awareness::EphemeralStore;
use loro::{ExportMode, LoroDoc, LoroValue, VersionVector};
use paraph_core::{
    configure_loro_styles, init_empty_doc, project_markdown_and_summary, validate_doc_schema,
    validate_suggest_update_with_size_hint, MarkdownExportMode, Role, SuggestViolation,
    VerifiedActor,
};
use time::OffsetDateTime;
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::config::CrdtConfig;
use crate::error::ServerError;
use crate::rooms::protocol::{
    decode_inbound_frame, encode_auth_status, encode_doc_event, encode_ephemeral,
    encode_full_reset, encode_sync_step1_with_flags, encode_sync_step2, encode_sync_update,
    AuthStatusPayload, DocEvent, InboundWireFrame, InitialSync, SYNC_INITIAL_OFFER_ACCEPTED,
};
use crate::store::versions::{
    BlockAuthors, CompactionVersion, NewVersion, VersionAuthor, VersionContent, VersionKind,
};
use crate::store::{
    role_to_db_str, CompactionInput, DbStore, NewAuditLog, PendingWalUpdate, ReviewStatus,
};
use history::{crdt_storage, HistoryCommand};

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_ROOM_GEN: AtomicU64 = AtomicU64::new(1);

const ROOM_ACTOR_QUEUE_CAPACITY: usize = 512;
const PEER_OUTBOUND_QUEUE_CAPACITY: usize = 128;
const EPHEMERAL_TIMEOUT: Duration = Duration::from_secs(30);
const PRESENCE_KEEPALIVE: Duration = Duration::from_secs(10);
const IMMEDIATE_PRESENCE_PEERS: usize = 8;
const PRESENCE_TICK: Duration = Duration::from_millis(100);
const MAX_CURSOR_BYTES: usize = 256;
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct PeerIdentity {
    pub user_id: Option<Uuid>,
    pub link_id: Option<Uuid>,
    pub grant_token_hash: Option<Vec<u8>>,
    pub api_token_hash: Option<Vec<u8>>,
    pub session_token_hash: Option<Vec<u8>>,
    pub anon_id: Option<String>,
    pub link_expires_at: Option<OffsetDateTime>,
    pub session_expires_at: Option<OffsetDateTime>,
    pub actor_key: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub color_index: u8,
    pub role: Role,
    pub ip_addr: Option<String>,
    pub user_agent: Option<String>,
    pub dev_open_access: bool,
}

impl PeerIdentity {
    fn access_expires_at(&self) -> Option<OffsetDateTime> {
        crate::store::min_opt_time(self.session_expires_at, self.link_expires_at)
    }
}

pub struct RegisteredPeer {
    pub conn_id: u64,
    pub ephemeral_key: String,
    pub outbound_rx: mpsc::Receiver<Bytes>,
    pub(crate) presence_rx: watch::Receiver<Bytes>,
    pub close_rx: oneshot::Receiver<(u16, &'static str)>,
}

enum RoomCommand {
    Join {
        identity: Box<PeerIdentity>,
        initial_sync: Option<InitialSync>,
        reply: oneshot::Sender<Result<RegisteredPeer, ServerError>>,
    },
    Inbound {
        conn_id: u64,
        data: Vec<u8>,
    },
    Leave {
        conn_id: u64,
    },
    FlushEphemeralTombstone {
        ephemeral_key: String,
    },
    BroadcastDocEvent {
        frame: Vec<u8>,
    },
    History(Box<HistoryCommand>),
    RefreshAcl,
    RevokeUser(Uuid),
    RevokeSession {
        token_hash: Vec<u8>,
    },
    Import {
        conn_id: u64,
        restore_epoch: u64,
        snapshot_epoch: u64,
        delta: Option<(u64, VersionVector, Vec<u8>)>,
        reply: oneshot::Sender<Result<(), ServerError>>,
    },
    NotifyTrashed(oneshot::Sender<bool>),
    Untrash,
    Shutdown {
        reply: oneshot::Sender<bool>,
    },
}

#[derive(Clone)]
pub struct DocRoomHandle {
    room_gen: u64,
    tx: mpsc::Sender<RoomCommand>,
}

impl DocRoomHandle {
    pub async fn join(
        &self,
        identity: PeerIdentity,
    ) -> Option<Result<RegisteredPeer, ServerError>> {
        self.join_with_sync(identity, None).await
    }

    async fn join_with_sync(
        &self,
        identity: PeerIdentity,
        initial_sync: Option<InitialSync>,
    ) -> Option<Result<RegisteredPeer, ServerError>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(RoomCommand::Join {
                identity: Box::new(identity),
                initial_sync,
                reply: reply_tx,
            })
            .await
            .ok()?;
        reply_rx.await.ok()
    }

    pub async fn handle_inbound(&self, conn_id: u64, data: Vec<u8>) {
        let _ = self.tx.send(RoomCommand::Inbound { conn_id, data }).await;
    }

    pub(crate) async fn import_delta(
        &self,
        conn_id: u64,
        snapshot_epoch: u64,
        restore_epoch: u64,
        delta: Option<(u64, VersionVector, Vec<u8>)>,
    ) -> Result<(), ServerError> {
        let (reply, received) = oneshot::channel();
        self.tx
            .send(RoomCommand::Import {
                conn_id,
                snapshot_epoch,
                restore_epoch,
                delta,
                reply,
            })
            .await
            .map_err(|_| ServerError::Protocol("room closed during import".into()))?;
        received
            .await
            .map_err(|_| ServerError::Protocol("room closed during import".into()))?
    }

    pub async fn leave(&self, conn_id: u64) {
        let _ = self.tx.send(RoomCommand::Leave { conn_id }).await;
    }
}

#[derive(Clone)]
pub struct RoomHub {
    pub(crate) ws_lifetime: tokio::sync::watch::Sender<bool>,
    pub(crate) metrics: Arc<crate::metrics::Metrics>,
    store: DbStore,
    rooms: Arc<RwLock<HashMap<Uuid, DocRoomHandle>>>,
    max_doc_bytes: usize,
    idle_timeout: Duration,
    presence: PresenceTiming,
    crdt: CrdtConfig,
}

/// How long a presence record lives without a refresh, and how often the room refreshes
/// the record of every connected peer so idle peers stay visible.
#[derive(Debug, Clone, Copy)]
struct PresenceTiming {
    timeout: Duration,
    keepalive: Duration,
}

impl PresenceTiming {
    fn timeout_ms(self) -> i64 {
        self.timeout.as_millis() as i64
    }
}

impl RoomHub {
    pub(crate) fn enable_demo_history_limits(&mut self) {
        match &mut self.store {
            DbStore::Sqlite(db) => db.demo_history_limits = true,
            DbStore::Postgres(db) => db.demo_history_limits = true,
        }
    }

    pub(crate) fn store(&self) -> &DbStore {
        &self.store
    }

    pub fn new(store: DbStore, max_doc_bytes: usize, crdt: CrdtConfig) -> Self {
        Self::with_idle_timeout(store, max_doc_bytes, DEFAULT_IDLE_TIMEOUT, crdt)
    }

    pub fn with_idle_timeout(
        store: DbStore,
        max_doc_bytes: usize,
        idle_timeout: Duration,
        crdt: CrdtConfig,
    ) -> Self {
        Self {
            store,
            ws_lifetime: tokio::sync::watch::channel(false).0,
            metrics: Arc::default(),
            rooms: Arc::new(RwLock::new(HashMap::new())),
            max_doc_bytes,
            idle_timeout,
            presence: PresenceTiming {
                timeout: EPHEMERAL_TIMEOUT,
                keepalive: PRESENCE_KEEPALIVE,
            },
            crdt,
        }
    }

    /// Shortens presence expiry for tests. `keepalive` must be well under `timeout`.
    #[doc(hidden)]
    pub fn with_presence_timing(mut self, timeout: Duration, keepalive: Duration) -> Self {
        assert!(
            keepalive < timeout,
            "presence keepalive must beat the timeout"
        );
        self.presence = PresenceTiming { timeout, keepalive };
        self
    }

    pub fn active_room_count(&self) -> usize {
        self.rooms.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub(crate) fn has_active_room(&self, doc_id: Uuid) -> bool {
        self.rooms
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&doc_id)
            .is_some_and(|room| !room.tx.is_closed())
    }

    pub fn get_or_create_room(&self, doc_id: Uuid) -> Result<DocRoomHandle, ServerError> {
        {
            let guard = self.rooms.read().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = guard.get(&doc_id) {
                if !existing.tx.is_closed() {
                    return Ok(existing.clone());
                }
            }
        }

        let mut guard = self.rooms.write().unwrap_or_else(|e| e.into_inner());
        if *self.ws_lifetime.borrow() {
            return Err(ServerError::Protocol("server shutting down".into()));
        }
        if let Some(existing) = guard.get(&doc_id) {
            if !existing.tx.is_closed() {
                return Ok(existing.clone());
            }
        }

        let handle = spawn_doc_room_actor(
            doc_id,
            self.store.clone(),
            self.max_doc_bytes,
            self.idle_timeout,
            self.presence,
            self.crdt.clone(),
            Arc::clone(&self.rooms),
            self.metrics.clone(),
        );
        guard.insert(doc_id, handle.clone());
        Ok(handle)
    }

    /// Joins `doc_id`, retrying briefly if the room actor raced with idle eviction.
    pub async fn join_room(
        &self,
        doc_id: Uuid,
        identity: PeerIdentity,
    ) -> Result<(DocRoomHandle, RegisteredPeer), ServerError> {
        self.join_room_with_sync(doc_id, identity, None).await
    }

    pub(crate) async fn join_room_with_sync(
        &self,
        doc_id: Uuid,
        identity: PeerIdentity,
        initial_sync: Option<InitialSync>,
    ) -> Result<(DocRoomHandle, RegisteredPeer), ServerError> {
        for _ in 0..3 {
            let room = self.get_or_create_room(doc_id)?;
            match room
                .join_with_sync(identity.clone(), initial_sync.clone())
                .await
            {
                Some(Ok(reg)) => return Ok((room, reg)),
                Some(Err(err)) => return Err(err),
                None => continue,
            }
        }
        Err(ServerError::Protocol(format!(
            "room actor for '{doc_id}' is unavailable"
        )))
    }

    /// Broadcasts a `MsgDocEvent` JSON payload to any currently loaded peers for `doc_id`.
    pub async fn broadcast_doc_event(&self, doc_id: Uuid, event: DocEvent<'_>) {
        let handle = {
            let guard = self.rooms.read().unwrap_or_else(|e| e.into_inner());
            guard.get(&doc_id).cloned()
        };
        if let Some(room) = handle {
            match encode_doc_event(&event) {
                Ok(frame) => {
                    let _ = room.tx.send(RoomCommand::BroadcastDocEvent { frame }).await;
                }
                Err(err) => error!(%doc_id, %err, "failed to encode document event"),
            }
        }
    }

    /// Triggers live ACL re-evaluation for every connected peer in `doc_id`.
    pub async fn notify_acl_change(&self, doc_id: Uuid) {
        let handle = {
            let guard = self.rooms.read().unwrap_or_else(|e| e.into_inner());
            guard.get(&doc_id).cloned()
        };
        if let Some(room) = handle {
            let _ = room.tx.send(RoomCommand::RefreshAcl).await;
        }
    }

    pub async fn revoke_user_everywhere(&self, user_id: Uuid) {
        let handles: Vec<_> = self
            .rooms
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for room in handles {
            let _ = room.tx.send(RoomCommand::RevokeUser(user_id)).await;
        }
    }

    /// Notifies all active rooms that a session cookie was revoked (logout) so matching WebSocket
    /// connections immediately close or downgrade.
    pub async fn notify_session_revoked(&self, token_hash: &[u8]) {
        let handles: Vec<DocRoomHandle> = {
            let guard = self.rooms.read().unwrap_or_else(|e| e.into_inner());
            guard.values().cloned().collect()
        };
        for room in handles {
            let _ = room
                .tx
                .send(RoomCommand::RevokeSession {
                    token_hash: token_hash.to_vec(),
                })
                .await;
        }
    }

    pub async fn notify_doc_trashed(&self, doc_id: Uuid) -> Result<(), ServerError> {
        let handle = self
            .rooms
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&doc_id)
            .cloned();
        if let Some(room) = handle {
            let (reply, ack) = oneshot::channel();
            if room
                .tx
                .send(RoomCommand::NotifyTrashed(reply))
                .await
                .is_ok()
                && !ack.await.unwrap_or(false)
            {
                return Err(ServerError::Storage(
                    "Document trashed with unsaved edits. Retrying save.".into(),
                ));
            }
        }
        Ok(())
    }

    pub(crate) async fn notify_doc_restored(&self, doc_id: Uuid) {
        let room = self
            .rooms
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&doc_id)
            .cloned();
        if let Some(room) = room {
            let _ = room.tx.send(RoomCommand::Untrash).await;
        }
    }

    /// Gracefully flushes WAL buffers, compacts dirty snapshots, and shuts down all active rooms.
    pub async fn shutdown_all(&self) -> Result<(), ServerError> {
        let mut pending = tokio::task::JoinSet::new();
        {
            let rooms = self.rooms.read().unwrap_or_else(|e| e.into_inner());
            for (&id, handle) in rooms.iter() {
                let room = handle.clone();
                pending.spawn(async move {
                    let mut attempt = 0;
                    loop {
                        let (reply, ack) = oneshot::channel();
                        if room.tx.send(RoomCommand::Shutdown { reply }).await.is_err() {
                            return (id, room.room_gen, true);
                        }
                        match ack.await {
                            Ok(true) => return (id, room.room_gen, true),
                            Err(_) => return (id, room.room_gen, false),
                            Ok(false) => {
                                tokio::time::sleep(wal_retry_backoff(attempt)).await;
                                attempt += 1;
                            }
                        }
                    }
                });
            }
        }
        let mut unsaved = false;
        let wait = async {
            while let Some(result) = pending.join_next().await {
                let (id, generation, saved) = result.expect("room shutdown waiter panicked");
                if !saved {
                    unsaved = true;
                    continue;
                }
                let mut rooms = self.rooms.write().unwrap_or_else(|e| e.into_inner());
                if rooms
                    .get(&id)
                    .is_some_and(|room| room.room_gen == generation)
                {
                    rooms.remove(&id);
                }
            }
        };
        if tokio::time::timeout(SHUTDOWN_WAIT_TIMEOUT, wait)
            .await
            .is_err()
        {
            return Err(ServerError::Storage(
                "timed out waiting for rooms to shut down".into(),
            ));
        }
        if unsaved {
            return Err(ServerError::Storage(
                "unsaved document updates at shutdown".into(),
            ));
        }
        Ok(())
    }
}

struct PeerSession {
    ephemeral_key: String,
    identity: PeerIdentity,
    tx: mpsc::Sender<Bytes>,
    presence: watch::Sender<Bytes>,
    presence_dirty: bool,
    last_relay: Option<Instant>,
    close_tx: Option<oneshot::Sender<(u16, &'static str)>>,
    last_ephemeral_ms: i64,
}

struct DocRoomActor {
    metrics: Arc<crate::metrics::Metrics>,
    doc_id: Uuid,
    store: DbStore,
    doc: LoroDoc,
    validation_shadow: Option<LoroDoc>,
    decisions: decisions::Decisions,
    authors: BlockAuthors,
    shallow_on_idle: bool,
    approx_snapshot_bytes: usize,
    ephemeral: EphemeralStore,
    presence: PresenceTiming,
    departed: Vec<String>,
    snapshot_epoch: u64,
    restore_epoch: u64,
    review_status: ReviewStatus,
    last_seq: i64,
    max_doc_bytes: usize,
    crdt: CrdtConfig,
    pending_wal: Vec<PendingWalUpdate>,
    pending_wal_bytes: usize,
    wal_retry_attempt: u32,
    compact_retry_attempt: u32,
    ops_since_compaction: usize,
    dirty_since_compaction: bool,
    trashed: bool,
    peers: HashMap<u64, PeerSession>,
    self_tx: mpsc::WeakSender<RoomCommand>,
}

#[allow(clippy::too_many_arguments)]
fn spawn_doc_room_actor(
    doc_id: Uuid,
    store: DbStore,
    max_doc_bytes: usize,
    idle_timeout: Duration,
    presence: PresenceTiming,
    crdt: CrdtConfig,
    rooms: Arc<RwLock<HashMap<Uuid, DocRoomHandle>>>,
    metrics: Arc<crate::metrics::Metrics>,
) -> DocRoomHandle {
    let (tx, mut rx) = mpsc::channel(ROOM_ACTOR_QUEUE_CAPACITY);
    let room_gen = NEXT_ROOM_GEN.fetch_add(1, Ordering::Relaxed);
    let self_tx = tx.downgrade();

    tokio::spawn(async move {
        let _active = crate::metrics::Active::new(&metrics.rooms);
        // Cold room load runs asynchronously inside the actor task, never under RoomHub.rooms lock.
        let load_start = Instant::now();
        let loaded = match store.load_room_state(doc_id).await {
            Ok(state) => state,
            Err(err) => {
                let is_trashed = matches!(err, ServerError::DocTrashed(_));
                if !is_trashed {
                    error!(doc_id = %doc_id, error = %err, "failed to load document room state");
                }
                {
                    let mut guard = rooms.write().unwrap_or_else(|e| e.into_inner());
                    if guard
                        .get(&doc_id)
                        .is_some_and(|handle| handle.room_gen == room_gen)
                    {
                        guard.remove(&doc_id);
                    }
                    rx.close();
                }
                if is_trashed {
                    while let Some(cmd) = rx.recv().await {
                        match cmd {
                            RoomCommand::Join { reply, .. } => {
                                let _ =
                                    reply.send(Err(ServerError::DocTrashed(doc_id.to_string())));
                            }
                            RoomCommand::NotifyTrashed(reply) | RoomCommand::Shutdown { reply } => {
                                let _ = reply.send(true);
                            }
                            RoomCommand::History(command) => {
                                command.fail(ServerError::DocTrashed(doc_id.to_string()))
                            }
                            _ => {}
                        }
                    }
                }
                return;
            }
        };

        let doc = LoroDoc::new();
        configure_loro_styles(&doc);
        if loaded.snapshot_blob.is_empty() {
            if let Err(err) = init_empty_doc(&doc) {
                error!(doc_id = %doc_id, error = %err, "failed to initialize empty document");
                let mut guard = rooms.write().unwrap_or_else(|e| e.into_inner());
                if guard
                    .get(&doc_id)
                    .is_some_and(|handle| handle.room_gen == room_gen)
                {
                    guard.remove(&doc_id);
                }
                rx.close();
                return;
            }
        } else if let Err(err) = doc.import(&loaded.snapshot_blob) {
            error!(doc_id = %doc_id, error = %err, "failed to import persisted document snapshot");
            let mut guard = rooms.write().unwrap_or_else(|e| e.into_inner());
            if guard
                .get(&doc_id)
                .is_some_and(|handle| handle.room_gen == room_gen)
            {
                guard.remove(&doc_id);
            }
            rx.close();
            return;
        }

        let mut last_seq = loaded.last_seq;
        let mut authors = BlockAuthors::from_summary(loaded.authors);
        for tail in &loaded.tail_updates {
            match doc.import(&tail.update_blob) {
                Ok(status) => authors.record(&doc, &status, &tail.author),
                Err(err) => {
                    error!(
                        doc_id = %doc_id,
                        seq = tail.seq,
                        error = %err,
                        "failed to replay persisted WAL update"
                    );
                    let mut guard = rooms.write().unwrap_or_else(|e| e.into_inner());
                    if guard
                        .get(&doc_id)
                        .is_some_and(|handle| handle.room_gen == room_gen)
                    {
                        guard.remove(&doc_id);
                    }
                    rx.close();
                    return;
                }
            }
            last_seq = last_seq.max(tail.seq);
        }

        assert!(
            !doc.is_detached(),
            "loaded DocRoom LoroDoc must never enter detached mode"
        );

        let tail_updates = loaded.tail_updates.len();
        let cold_load_us = load_start.elapsed().as_micros() as u64;
        info!(
            doc_id = %doc_id,
            cold_load_us,
            tail_updates,
            compacted = (tail_updates == 0),
            "loaded document room"
        );

        let approx_snapshot_bytes = if tail_updates == 0 && !loaded.snapshot_blob.is_empty() {
            loaded.snapshot_blob.len()
        } else {
            doc.export(ExportMode::Snapshot)
                .map(|bytes| bytes.len())
                .unwrap_or(0)
        };

        authors.retain_current(&doc);
        let shallow_on_idle = approx_snapshot_bytes >= crdt.shallow_threshold_bytes
            && (tail_updates > 0 || !doc.is_shallow());
        let mut actor = DocRoomActor {
            metrics: metrics.clone(),
            doc_id,
            store,
            doc,
            validation_shadow: None,
            decisions: Default::default(),
            authors,
            shallow_on_idle,
            approx_snapshot_bytes,
            ephemeral: EphemeralStore::new(presence.timeout_ms()),
            presence,
            departed: Vec::new(),
            snapshot_epoch: loaded.snapshot_epoch,
            restore_epoch: loaded.restore_epoch,
            review_status: loaded.review_status,
            last_seq,
            max_doc_bytes,
            crdt,
            pending_wal: Vec::new(),
            pending_wal_bytes: 0,
            wal_retry_attempt: 0,
            compact_retry_attempt: 0,
            ops_since_compaction: tail_updates,
            dirty_since_compaction: tail_updates > 0,
            trashed: false,
            peers: HashMap::new(),
            self_tx,
        };

        let mut idle_deadline: Option<Pin<Box<tokio::time::Sleep>>> =
            Some(Box::pin(tokio::time::sleep(idle_timeout)));
        let mut wal_flush_deadline: Option<Pin<Box<tokio::time::Sleep>>> = None;
        let mut compact_deadline: Option<Pin<Box<tokio::time::Sleep>>> =
            if actor.dirty_since_compaction {
                Some(Box::pin(tokio::time::sleep(Duration::from_secs(
                    actor.crdt.compact_interval_secs,
                ))))
            } else {
                None
            };
        let mut presence_tick = tokio::time::interval(PRESENCE_TICK);
        presence_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut access_expiry_deadline: Option<Pin<Box<tokio::time::Sleep>>> = None;

        loop {
            let idle_fut = async {
                match &mut idle_deadline {
                    Some(sleep) => sleep.as_mut().await,
                    None => std::future::pending::<()>().await,
                }
            };
            let wal_fut = async {
                match &mut wal_flush_deadline {
                    Some(sleep) => sleep.as_mut().await,
                    None => std::future::pending::<()>().await,
                }
            };
            let compact_fut = async {
                match &mut compact_deadline {
                    Some(sleep) => sleep.as_mut().await,
                    None => std::future::pending::<()>().await,
                }
            };
            let access_expiry_fut = async {
                match &mut access_expiry_deadline {
                    Some(sleep) => sleep.as_mut().await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                _ = presence_tick.tick(), if !actor.peers.is_empty() => {
                    actor.refresh_idle_presence();
                    actor.flush_presence();
                }
                cmd = rx.recv() => {
                    let Some(cmd) = cmd else {
                        break;
                    };
                    if actor
                        .dispatch_command(
                            cmd,
                            &mut idle_deadline,
                            idle_timeout,
                            &mut wal_flush_deadline,
                            &mut compact_deadline,
                        )
                        .await
                    {
                        break;
                    }
                    access_expiry_deadline = actor.next_access_expiry_sleep();
                }
                () = access_expiry_fut => {
                    actor.sweep_expired_peers().await;
                    access_expiry_deadline = actor.next_access_expiry_sleep();
                    if actor.peers.is_empty() && idle_deadline.is_none() {
                        idle_deadline = Some(Box::pin(tokio::time::sleep(idle_timeout)));
                    }
                }
                () = wal_fut => {
                    wal_flush_deadline = None;
                    actor
                        .flush_wal(&mut wal_flush_deadline, &mut compact_deadline)
                        .await;
                }
                () = compact_fut => {
                    compact_deadline = None;
                    actor
                        .compact_snapshot(&mut wal_flush_deadline, &mut compact_deadline)
                        .await;
                }
                () = idle_fut => {
                    if !actor.peers.is_empty() {
                        idle_deadline = None;
                        continue;
                    }

                    // Flush/compact any pending edits BEFORE attempting to remove the room from RoomHub.
                    if actor.needs_persistence() {
                        actor
                            .compact_snapshot(&mut wal_flush_deadline, &mut compact_deadline)
                            .await;
                        if actor.needs_persistence() {
                            idle_deadline = Some(Box::pin(tokio::time::sleep(idle_timeout)));
                            continue;
                        }
                    }

                    let mut raced_cmd: Option<RoomCommand> = None;
                    let mut should_exit = false;
                    {
                        let mut guard = rooms.write().unwrap_or_else(|e| e.into_inner());
                        match rx.try_recv() {
                            Ok(cmd) => {
                                raced_cmd = Some(cmd);
                            }
                            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => {
                                if guard
                                    .get(&actor.doc_id)
                                    .is_some_and(|handle| handle.room_gen == room_gen)
                                {
                                    guard.remove(&actor.doc_id);
                                }
                                rx.close();
                                should_exit = true;
                            }
                        }
                    }

                    if should_exit {
                        break;
                    }
                    if let Some(cmd) = raced_cmd {
                        if actor
                            .dispatch_command(
                                cmd,
                                &mut idle_deadline,
                                idle_timeout,
                                &mut wal_flush_deadline,
                                &mut compact_deadline,
                            )
                            .await
                        {
                            break;
                        }
                        access_expiry_deadline = actor.next_access_expiry_sleep();
                    }
                }
            }
        }
    });

    DocRoomHandle { room_gen, tx }
}

impl DocRoomActor {
    fn needs_persistence(&self) -> bool {
        !self.pending_wal.is_empty()
            || self.dirty_since_compaction
            || self.ops_since_compaction > 0
            || (self.peers.is_empty() && self.shallow_on_idle)
    }

    async fn dispatch_command(
        &mut self,
        cmd: RoomCommand,
        idle_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
        idle_timeout: Duration,
        wal_flush_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
        compact_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
    ) -> bool {
        let mut joined_peer = false;
        match cmd {
            RoomCommand::Join {
                identity,
                initial_sync,
                reply,
            } => match self.authorize_join(*identity).await {
                Ok(identity) => {
                    let reg = self.on_join(identity, initial_sync);
                    let conn_id = reg.conn_id;
                    if reply.send(Ok(reg)).is_ok() {
                        *idle_deadline = None;
                        joined_peer = true;
                    } else {
                        self.on_leave(conn_id);
                    }
                }
                Err(err) => {
                    let _ = reply.send(Err(err));
                }
            },
            RoomCommand::Inbound { conn_id, data } => {
                self.on_inbound(conn_id, &data, wal_flush_deadline, compact_deadline)
                    .await;
            }
            RoomCommand::Import {
                conn_id,
                snapshot_epoch,
                restore_epoch,
                delta,
                reply,
            } => {
                self.sweep_expired_peers().await;
                let result = if self.trashed
                    || !self.peers.contains_key(&conn_id)
                    || snapshot_epoch != self.snapshot_epoch
                    || restore_epoch != self.restore_epoch
                {
                    Err(ServerError::Conflict {
                        code: "MARKDOWN_IMPORT_CONFLICT",
                        message: "Document changed during import".into(),
                    })
                } else {
                    let accepted = if let Some((peer, after, update)) = delta {
                        self.handle_sync_mutation(
                            conn_id,
                            snapshot_epoch,
                            &update,
                            wal_flush_deadline,
                            compact_deadline,
                        )
                        .await;
                        self.doc.oplog_vv().get(&peer) >= after.get(&peer)
                    } else {
                        true
                    };
                    if !accepted {
                        Err(ServerError::Conflict {
                            code: "MARKDOWN_IMPORT_CONFLICT",
                            message: "Revision was rejected".into(),
                        })
                    } else {
                        *wal_flush_deadline = None;
                        self.flush_wal(wal_flush_deadline, compact_deadline).await;
                        if self.pending_wal.is_empty() {
                            Ok(())
                        } else {
                            Err(ServerError::Storage("could not save the revision".into()))
                        }
                    }
                };
                let _ = reply.send(result);
            }
            RoomCommand::Leave { conn_id } => {
                self.on_leave(conn_id);
            }
            RoomCommand::FlushEphemeralTombstone { ephemeral_key } => {
                self.sweep_expired_peers().await;
                self.delete_and_broadcast_ephemeral(&ephemeral_key);
            }
            RoomCommand::BroadcastDocEvent { frame } => {
                self.sweep_expired_peers().await;
                self.broadcast_all(&frame);
            }
            RoomCommand::History(command) => {
                if command.needs_durable_content() && !self.pending_wal.is_empty() {
                    *wal_flush_deadline = None;
                    self.flush_wal(wal_flush_deadline, compact_deadline).await;
                }
                if command.needs_durable_content() && !self.pending_wal.is_empty() {
                    command.fail(ServerError::Storage(
                        "could not persist the current document".into(),
                    ));
                } else {
                    self.handle_history(*command).await;
                    if self.dirty_since_compaction && compact_deadline.is_none() {
                        *compact_deadline = Some(Box::pin(tokio::time::sleep(
                            Duration::from_secs(self.crdt.compact_interval_secs),
                        )));
                    }
                }
            }
            RoomCommand::RefreshAcl => {
                self.handle_refresh_acl().await;
            }
            RoomCommand::RevokeUser(id) => {
                let matching: Vec<_> = self
                    .peers
                    .iter()
                    .filter(|(_, p)| p.identity.user_id == Some(id))
                    .map(|(&id, _)| id)
                    .collect();
                for id in matching {
                    self.send_auth_error(id, "ERR_ACCESS_REVOKED", "sessions revoked");
                    self.disconnect_peer_with_close(id, 4401, "sessions revoked");
                }
            }
            RoomCommand::RevokeSession { token_hash } => {
                self.handle_revoke_session(&token_hash);
            }
            RoomCommand::Untrash => self.trashed = false,
            RoomCommand::NotifyTrashed(reply) => {
                self.trashed = true;
                if let Ok(frame) = encode_doc_event(&DocEvent::Trashed { id: self.doc_id }) {
                    self.broadcast_all(&frame);
                }
                let conn_ids: Vec<u64> = self.peers.keys().copied().collect();
                for cid in conn_ids {
                    self.disconnect_peer_with_close(cid, 4410, "document trashed");
                }
                if self.needs_persistence() {
                    self.compact_snapshot(wal_flush_deadline, compact_deadline)
                        .await;
                }
                let _ = reply.send(self.pending_wal.is_empty());
            }
            RoomCommand::Shutdown { reply } => {
                let conn_ids: Vec<u64> = self.peers.keys().copied().collect();
                for cid in conn_ids {
                    self.disconnect_peer_with_close(cid, 1001, "server shutting down");
                }
                self.flush_wal(wal_flush_deadline, compact_deadline).await;
                if self.needs_persistence() {
                    self.compact_snapshot(wal_flush_deadline, compact_deadline)
                        .await;
                }
                let saved = self.pending_wal.is_empty();
                let _ = reply.send(saved);
                if saved {
                    return true;
                }
            }
        }
        if !joined_peer && self.peers.is_empty() && idle_deadline.is_none() {
            *idle_deadline = Some(Box::pin(tokio::time::sleep(idle_timeout)));
        }
        false
    }

    async fn authorize_join(
        &self,
        mut identity: PeerIdentity,
    ) -> Result<PeerIdentity, ServerError> {
        if self.trashed {
            return Err(ServerError::DocTrashed(self.doc_id.to_string()));
        }
        if identity.dev_open_access {
            return Ok(identity);
        }

        let eval =
            self.evaluate_peer_role(&identity)
                .await?
                .ok_or_else(|| ServerError::Unauthorized {
                    code: "UNAUTHORIZED",
                    message: "document access has been revoked or expired".to_owned(),
                })?;
        identity.role = eval.role;
        identity.link_expires_at = eval.link_expires_at;
        identity.session_expires_at = eval.session_expires_at;
        Ok(identity)
    }

    async fn evaluate_peer_role(
        &self,
        identity: &PeerIdentity,
    ) -> Result<Option<crate::store::PeerRoleEvaluation>, ServerError> {
        if let Some(hash) = &identity.api_token_hash {
            let Some((user, token)) = self.store.authenticate_token(hash).await? else {
                return Ok(None);
            };
            let Some(doc) = self.store.get_doc_by_id(self.doc_id).await? else {
                return Ok(None);
            };
            if doc.trashed_at.is_some() || token.check_scope(&doc, &self.store).await.is_err() {
                return Ok(None);
            }
            let role = if doc.owner_id == user {
                Some(Role::Owner)
            } else {
                self.store.get_doc_member_role(doc.id, user).await?
            };
            return Ok(role.map(|r| crate::store::PeerRoleEvaluation {
                role: r.min(token.role_ceiling),
                session_expires_at: token.expires_at,
                link_expires_at: None,
            }));
        }
        let evaluation = self
            .store
            .evaluate_peer_role(
                self.doc_id,
                identity.user_id,
                identity.session_token_hash.as_deref(),
                identity.grant_token_hash.as_deref(),
            )
            .await?;
        let now = OffsetDateTime::now_utc();
        Ok(evaluation.filter(|eval| {
            eval.session_expires_at.is_none_or(|exp| now < exp)
                && eval.link_expires_at.is_none_or(|exp| now < exp)
        }))
    }

    fn on_join(
        &mut self,
        identity: PeerIdentity,
        initial_sync: Option<InitialSync>,
    ) -> RegisteredPeer {
        debug_assert!(!self.doc.is_detached());

        let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
        let ephemeral_key = format!("conn_{conn_id}");
        let (presence, presence_rx) = watch::channel(Bytes::new());
        let (outbound_tx, outbound_rx) = mpsc::channel(PEER_OUTBOUND_QUEUE_CAPACITY);
        let (close_tx, close_rx) = oneshot::channel();

        let auth_payload = AuthStatusPayload {
            ephemeral_key: ephemeral_key.clone(),
            actor_key: identity.actor_key.clone(),
            display_name: identity.display_name.clone(),
            color_index: identity.color_index,
            role: identity.role,
            can_edit: identity.role.can_edit(),
            can_suggest: identity.role.can_suggest(),
            can_comment: identity.role.can_comment(),
            snapshot_epoch: self.snapshot_epoch,
            restore_epoch: self.restore_epoch,
            error_code: None,
            reason: None,
            baseline_markdown: None,
        };

        if let Ok(auth_frame) = encode_auth_status(&auth_payload) {
            let _ = outbound_tx.try_send(auth_frame.into());
        }

        let server_vv_bytes = self.doc.oplog_vv().encode();
        let mut flags = if initial_sync.is_some() {
            SYNC_INITIAL_OFFER_ACCEPTED
        } else {
            0
        };
        if self.pending_wal.is_empty() {
            flags |= super::protocol::SYNC_DURABLE;
        }
        let step1 = encode_sync_step1_with_flags(
            self.snapshot_epoch,
            self.restore_epoch,
            flags,
            &server_vv_bytes,
        );
        let _ = outbound_tx.try_send(step1.into());

        self.peers.insert(
            conn_id,
            PeerSession {
                ephemeral_key: ephemeral_key.clone(),
                identity,
                tx: outbound_tx,
                presence,
                presence_dirty: false,
                last_relay: None,
                close_tx: Some(close_tx),
                last_ephemeral_ms: 0,
            },
        );

        match initial_sync {
            Some(InitialSync::Fresh) => self.send_sync_state(conn_id, &VersionVector::default()),
            Some(InitialSync::Resume {
                snapshot_epoch,
                restore_epoch,
                has_unpushed_local_ops,
                vv_bytes,
            }) => self.handle_sync_step1(
                conn_id,
                snapshot_epoch,
                restore_epoch,
                has_unpushed_local_ops,
                &vv_bytes,
            ),
            None => {}
        }

        self.ephemeral.remove_outdated();
        let existing_ephemeral = self.ephemeral.encode_all();
        if !existing_ephemeral.is_empty() {
            self.send_to_peer(conn_id, encode_ephemeral(&existing_ephemeral));
        }

        RegisteredPeer {
            conn_id,
            ephemeral_key,
            outbound_rx,
            presence_rx,
            close_rx,
        }
    }

    async fn on_inbound(
        &mut self,
        conn_id: u64,
        data: &[u8],
        wal_flush_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
        compact_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
    ) {
        debug_assert!(
            !self.doc.is_detached(),
            "live DocRoom LoroDoc must never enter detached mode"
        );

        let expired_identity = match self.peers.get(&conn_id) {
            None => return,
            Some(peer) => {
                if peer
                    .identity
                    .access_expires_at()
                    .is_some_and(|exp| OffsetDateTime::now_utc() >= exp)
                {
                    Some(peer.identity.clone())
                } else {
                    None
                }
            }
        };

        if let Some(identity) = expired_identity {
            self.handle_expired_peer(conn_id, &identity).await;
            if !self.peers.contains_key(&conn_id) {
                return;
            }
        }

        let frame = match decode_inbound_frame(data) {
            Ok(parsed) => parsed,
            Err(err) => {
                warn!(
                    doc_id = %self.doc_id,
                    conn_id,
                    error = %err,
                    "closing socket due to malformed wire frame"
                );
                self.disconnect_peer_with_close(conn_id, 1002, "malformed wire frame");
                return;
            }
        };

        let restore_epoch = match &frame {
            InboundWireFrame::SyncUpdate { restore_epoch, .. } => Some(*restore_epoch),
            InboundWireFrame::SyncStep2 { .. } => Some(0),
            _ => None,
        };
        if restore_epoch.is_some_and(|epoch| epoch != self.restore_epoch) {
            self.send_auth_error(conn_id, "ERR_RESTORE_EPOCH", "The document was restored.");
            return;
        }
        match frame {
            InboundWireFrame::SyncStep1 {
                snapshot_epoch,
                restore_epoch,
                has_unpushed_local_ops,
                vv_bytes,
            } => {
                self.handle_sync_step1(
                    conn_id,
                    snapshot_epoch,
                    restore_epoch,
                    has_unpushed_local_ops,
                    vv_bytes,
                );
            }
            InboundWireFrame::SyncStep2 {
                snapshot_epoch,
                loro_bytes,
            }
            | InboundWireFrame::SyncUpdate {
                restore_epoch: _,
                snapshot_epoch,
                loro_bytes,
            } => {
                self.handle_sync_mutation(
                    conn_id,
                    snapshot_epoch,
                    loro_bytes,
                    wal_flush_deadline,
                    compact_deadline,
                )
                .await;
            }
            InboundWireFrame::Ephemeral { payload } => {
                self.handle_ephemeral(conn_id, payload);
            }
        }
    }

    fn next_access_expiry_sleep(&self) -> Option<Pin<Box<tokio::time::Sleep>>> {
        let earliest = self
            .peers
            .values()
            .filter_map(|peer| peer.identity.access_expires_at())
            .min()?;
        let delta = earliest - OffsetDateTime::now_utc();
        let wait = if delta <= time::Duration::ZERO {
            Duration::ZERO
        } else {
            Duration::from_nanos(delta.whole_nanoseconds().min(u64::MAX as i128) as u64)
        };
        Some(Box::pin(tokio::time::sleep(wait)))
    }

    async fn sweep_expired_peers(&mut self) {
        let now = OffsetDateTime::now_utc();
        let expired: Vec<(u64, PeerIdentity)> = self
            .peers
            .iter()
            .filter(|(_, peer)| {
                peer.identity
                    .access_expires_at()
                    .is_some_and(|exp| now >= exp)
            })
            .map(|(&cid, peer)| (cid, peer.identity.clone()))
            .collect();
        for (conn_id, identity) in expired {
            self.handle_expired_peer(conn_id, &identity).await;
        }
    }

    async fn handle_expired_peer(&mut self, conn_id: u64, identity: &PeerIdentity) {
        let session_expired = identity
            .session_expires_at
            .is_some_and(|exp| OffsetDateTime::now_utc() >= exp);
        match self.evaluate_peer_role(identity).await {
            Ok(Some(eval)) => self.apply_peer_role_update(conn_id, eval),
            Ok(None) => {
                let (reason, message) = if session_expired {
                    ("session_expired", "session has expired")
                } else {
                    ("share_link_expired", "share link has expired")
                };
                self.record_sync_auth_violation(identity, reason, Some(4401))
                    .await;
                self.send_auth_error(conn_id, "ERR_ACCESS_REVOKED", message);
                self.disconnect_peer_with_close(conn_id, 4401, "access revoked");
            }
            Err(err) => {
                error!(
                    doc_id = %self.doc_id,
                    conn_id,
                    error = %err,
                    "failed to re-evaluate expired access"
                );
                self.send_auth_error(
                    conn_id,
                    "ERR_ACCESS_REVOKED",
                    "unable to verify document access",
                );
                self.disconnect_peer_with_close(conn_id, 4401, "access revoked");
            }
        }
    }

    async fn handle_refresh_acl(&mut self) {
        let snapshot: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, peer)| !peer.identity.dev_open_access)
            .map(|(&conn_id, peer)| (conn_id, peer.identity.clone()))
            .collect();

        for (conn_id, identity) in snapshot {
            match self.evaluate_peer_role(&identity).await {
                Ok(None) => {
                    self.send_auth_error(
                        conn_id,
                        "ERR_ACCESS_REVOKED",
                        "document access has been revoked or expired",
                    );
                    self.disconnect_peer_with_close(conn_id, 4401, "access revoked");
                }
                Ok(Some(eval)) => {
                    self.apply_peer_role_update(conn_id, eval);
                }
                Err(err) => {
                    error!(
                        doc_id = %self.doc_id,
                        conn_id,
                        error = %err,
                        "failed to re-evaluate peer ACL during RefreshAcl; closing fail-closed"
                    );
                    self.send_auth_error(
                        conn_id,
                        "ERR_ACCESS_REVOKED",
                        "unable to verify document access",
                    );
                    self.disconnect_peer_with_close(conn_id, 4401, "access revoked");
                }
            }
        }
    }

    fn handle_revoke_session(&mut self, token_hash: &[u8]) {
        let matching: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, peer)| {
                peer.identity.session_token_hash.as_deref() == Some(token_hash)
                    || peer.identity.api_token_hash.as_deref() == Some(token_hash)
            })
            .map(|(&conn_id, _)| conn_id)
            .collect();

        for conn_id in matching {
            self.send_auth_error(conn_id, "ERR_ACCESS_REVOKED", "credential has been revoked");
            self.disconnect_peer_with_close(conn_id, 4401, "access revoked");
        }
    }

    fn apply_peer_role_update(&mut self, conn_id: u64, eval: crate::store::PeerRoleEvaluation) {
        let updated = {
            let Some(peer) = self.peers.get_mut(&conn_id) else {
                return;
            };
            peer.identity.link_expires_at = eval.link_expires_at;
            peer.identity.session_expires_at = eval.session_expires_at;
            if peer.identity.role == eval.role {
                None
            } else {
                peer.identity.role = eval.role;
                Some((peer.ephemeral_key.clone(), peer.identity.clone()))
            }
        };

        if let Some((eph_key, identity)) = updated {
            self.send_auth_status(conn_id, None, None);
            if let Some(existing) = self.ephemeral.get(&eph_key) {
                let sanitized = sanitize_presence_entry(&existing, &identity);
                self.ephemeral.set(&eph_key, sanitized);
                self.queue_presence(conn_id);
            }
        }
    }

    async fn record_sync_auth_violation(
        &self,
        identity: &PeerIdentity,
        reason: &str,
        close_code: Option<u16>,
    ) {
        self.metrics.violations.fetch_add(1, Ordering::Relaxed);
        let entry = NewAuditLog {
            actor_token_id: crate::auth::actor_token_id(&identity.actor_key),
            actor_user_id: identity.user_id,
            actor_link_id: identity.link_id,
            actor_anon_id: identity.anon_id.clone(),
            ip_addr: identity.ip_addr.clone(),
            user_agent: identity.user_agent.clone(),
            doc_id: Some(self.doc_id),
            action: "sync.auth_violation".to_owned(),
            metadata: serde_json::json!({
                "reason": reason,
                "role": role_to_db_str(identity.role),
                "actorKey": identity.actor_key,
                "closeCode": close_code,
            }),
        };
        if let Err(err) = self.store.insert_audit_log(entry).await {
            error!(
                doc_id = %self.doc_id,
                error = %err,
                "failed to persist sync.auth_violation audit log"
            );
        }
    }

    fn send_auth_status(&mut self, conn_id: u64, error_code: Option<&str>, reason: Option<&str>) {
        let Some(peer) = self.peers.get(&conn_id) else {
            return;
        };
        let baseline_markdown = match error_code {
            Some("ERR_EPOCH_STALE" | "ERR_RESTORE_EPOCH") => self.project_search_metadata().0,
            _ => None,
        };
        let payload = AuthStatusPayload {
            ephemeral_key: peer.ephemeral_key.clone(),
            actor_key: peer.identity.actor_key.clone(),
            display_name: peer.identity.display_name.clone(),
            color_index: peer.identity.color_index,
            role: peer.identity.role,
            can_edit: peer.identity.role.can_edit(),
            can_suggest: peer.identity.role.can_suggest(),
            can_comment: peer.identity.role.can_comment(),
            snapshot_epoch: self.snapshot_epoch,
            restore_epoch: self.restore_epoch,
            error_code: error_code.map(ToOwned::to_owned),
            reason: reason.map(ToOwned::to_owned),
            baseline_markdown,
        };
        if let Ok(frame) = encode_auth_status(&payload) {
            self.send_to_peer(conn_id, frame);
        }
    }

    fn send_auth_error(&mut self, conn_id: u64, error_code: &str, reason: &str) {
        self.send_auth_status(conn_id, Some(error_code), Some(reason));
    }

    fn handle_sync_step1(
        &mut self,
        conn_id: u64,
        client_snapshot_epoch: u64,
        client_restore_epoch: u64,
        has_unpushed_local_ops: bool,
        vv_bytes: &[u8],
    ) {
        let stale_epoch = if client_snapshot_epoch < self.snapshot_epoch {
            Some(("ERR_EPOCH_STALE", "document history was compacted while offline; preserve local edits before reloading"))
        } else if client_restore_epoch < self.restore_epoch {
            Some((
                "ERR_RESTORE_EPOCH",
                "document was restored to a different version while offline",
            ))
        } else {
            None
        };
        if let Some((code, reason)) = stale_epoch {
            if has_unpushed_local_ops {
                self.send_auth_error(conn_id, code, reason);
            } else {
                match self.doc.export(ExportMode::Snapshot) {
                    Ok(snapshot) => self.send_to_peer(
                        conn_id,
                        encode_full_reset(self.snapshot_epoch, self.restore_epoch, &snapshot),
                    ),
                    Err(err) => {
                        error!(doc_id = %self.doc_id, error = %err, "could not export full reset")
                    }
                }
            }
            return;
        }

        let Ok(peer_vv) = VersionVector::decode(vv_bytes) else {
            warn!(
                doc_id = %self.doc_id,
                conn_id,
                "closing socket due to invalid VersionVector in SyncStep1"
            );
            self.disconnect_peer_with_close(conn_id, 1002, "invalid version vector");
            return;
        };

        self.send_sync_state(conn_id, &peer_vv);
    }

    fn send_sync_state(&mut self, conn_id: u64, peer_vv: &VersionVector) {
        let exported = if peer_vv.is_empty() {
            self.doc.export(ExportMode::Snapshot)
        } else {
            self.doc.export(ExportMode::updates(peer_vv))
        };

        if let Ok(loro_bytes) = exported {
            let reply = encode_sync_step2(self.snapshot_epoch, &loro_bytes);
            self.send_to_peer(conn_id, reply);
        }
    }

    async fn handle_sync_mutation(
        &mut self,
        conn_id: u64,
        client_snapshot_epoch: u64,
        loro_bytes: &[u8],
        wal_flush_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
        compact_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
    ) {
        if loro_bytes.is_empty() {
            return;
        }

        let Some(peer_identity) = self.peers.get(&conn_id).map(|p| p.identity.clone()) else {
            return;
        };

        if !peer_identity.role.can_suggest() {
            warn!(
                action = "sync.auth_violation",
                doc_id = %self.doc_id,
                conn_id,
                actor_key = %peer_identity.actor_key,
                role = ?peer_identity.role,
                "rejecting CRDT mutation from read-only role"
            );
            self.record_sync_auth_violation(&peer_identity, "read_only_mutation_attempt", None)
                .await;
            self.send_auth_error(
                conn_id,
                "ERR_READ_ONLY",
                "role is not permitted to mutate CRDT document",
            );
            return;
        }

        if client_snapshot_epoch != self.snapshot_epoch {
            self.send_auth_error(
                conn_id,
                "ERR_EPOCH_STALE",
                "client snapshot_epoch does not match current server epoch",
            );
            return;
        }

        if loro_bytes.len() > self.max_doc_bytes {
            self.disconnect_peer_with_close(conn_id, 1009, "update exceeds max_doc_bytes");
            return;
        }

        let actor_key_for_wal = peer_identity.actor_key.clone();
        let next_approx = if peer_identity.role == Role::Suggest {
            let verified_actor = VerifiedActor {
                actor_key: peer_identity.actor_key.clone(),
                display_name: peer_identity.display_name.clone(),
                role: Role::Suggest,
            };
            match validate_suggest_update_with_size_hint(
                &self.doc,
                &mut self.validation_shadow,
                loro_bytes,
                &verified_actor,
                self.max_doc_bytes,
                Some(self.approx_snapshot_bytes),
            ) {
                Ok(validated) => validated.exact_snapshot_bytes.unwrap_or_else(|| {
                    self.approx_snapshot_bytes
                        .saturating_add(loro_bytes.len().saturating_mul(3).saturating_add(4096))
                }),
                Err(SuggestViolation::DocTooLarge { size, max }) => {
                    self.metrics.violations.fetch_add(1, Ordering::Relaxed);
                    warn!(
                        action = "sync.auth_violation",
                        doc_id = %self.doc_id,
                        conn_id,
                        actor_key = %verified_actor.actor_key,
                        role = "suggest",
                        snapshot_bytes = size,
                        max_doc_bytes = max,
                        "rejecting Suggest update exceeding max_doc_bytes"
                    );
                    self.disconnect_peer_with_close(
                        conn_id,
                        1009,
                        "document exceeds max_doc_bytes",
                    );
                    return;
                }
                Err(violation) => {
                    let reason = violation.to_string();
                    warn!(
                        action = "sync.auth_violation",
                        doc_id = %self.doc_id,
                        conn_id,
                        actor_key = %verified_actor.actor_key,
                        role = "suggest",
                        violation = %reason,
                        "rejecting unauthorized or forged Suggest update"
                    );
                    self.record_sync_auth_violation(&peer_identity, &reason, Some(4403))
                        .await;
                    self.disconnect_peer_with_close(conn_id, 4403, "suggest violation");
                    return;
                }
            }
        } else {
            let shadow = self.validation_shadow.get_or_insert_with(|| {
                let forked = self.doc.fork();
                configure_loro_styles(&forked);
                forked
            });
            if let Err(err) = shadow.import(loro_bytes) {
                let reason = format!("invalid CRDT payload: {err}");
                warn!(
                    doc_id = %self.doc_id,
                    conn_id,
                    error = %err,
                    "rejecting malformed Loro update payload"
                );
                self.validation_shadow = None;
                self.record_sync_auth_violation(&peer_identity, &reason, Some(4403))
                    .await;
                self.disconnect_peer_with_close(conn_id, 4403, "invalid CRDT payload");
                return;
            }
            if let Err(schema_err) = validate_doc_schema(shadow) {
                let reason = format!("schema violation: {schema_err}");
                warn!(
                    doc_id = %self.doc_id,
                    conn_id,
                    error = %schema_err,
                    "rejecting Loro update violating GFM schema"
                );
                self.validation_shadow = None;
                self.record_sync_auth_violation(&peer_identity, &reason, Some(4403))
                    .await;
                self.disconnect_peer_with_close(conn_id, 4403, "schema violation");
                return;
            }

            let projected_approx = self
                .approx_snapshot_bytes
                .saturating_add(loro_bytes.len().saturating_mul(3).saturating_add(4096));
            if projected_approx > self.max_doc_bytes {
                match shadow.export(ExportMode::Snapshot) {
                    Ok(snap) if snap.len() <= self.max_doc_bytes => snap.len(),
                    Ok(snap) => {
                        warn!(
                            doc_id = %self.doc_id,
                            conn_id,
                            snapshot_bytes = snap.len(),
                            max_doc_bytes = self.max_doc_bytes,
                            "rejecting Loro update exceeding cumulative max_doc_bytes"
                        );
                        self.validation_shadow = None;
                        self.disconnect_peer_with_close(
                            conn_id,
                            1009,
                            "document exceeds max_doc_bytes",
                        );
                        return;
                    }
                    Err(err) => {
                        warn!(
                            doc_id = %self.doc_id,
                            conn_id,
                            error = %err,
                            "failed to compute exact shadow snapshot size"
                        );
                        self.validation_shadow = None;
                        self.disconnect_peer_with_close(
                            conn_id,
                            4403,
                            "failed to validate doc size",
                        );
                        return;
                    }
                }
            } else {
                projected_approx
            }
        };

        let imported = match self.doc.import(loro_bytes) {
            Ok(imported) => imported,
            Err(err) => {
                warn!(
                    doc_id = %self.doc_id,
                    conn_id,
                    error = %err,
                    "unexpected Loro import error after shadow validation"
                );
                self.validation_shadow = None;
                return;
            }
        };
        self.authors.record(
            &self.doc,
            &imported,
            &VersionAuthor {
                actor_key: actor_key_for_wal.clone(),
                name: peer_identity.display_name.clone(),
                color_index: peer_identity.color_index,
            },
        );
        self.approx_snapshot_bytes = next_approx;
        debug_assert!(!self.doc.is_detached());

        // Recheck expired access before fanning out the CRDT update.
        self.sweep_expired_peers().await;

        // Hot path: fan out to peers immediately (<1ms) before queuing write-behind WAL persistence.
        let broadcast = encode_sync_update(self.snapshot_epoch, loro_bytes);
        self.broadcast_except(conn_id, &broadcast);

        self.pending_wal_bytes = self.pending_wal_bytes.saturating_add(loro_bytes.len());
        self.pending_wal.push(PendingWalUpdate {
            actor_name: peer_identity
                .api_token_hash
                .as_ref()
                .map(|_| peer_identity.display_name.clone()),
            actor_user_id: peer_identity.user_id,
            actor_link_id: peer_identity.link_id,
            actor_key: actor_key_for_wal,
            update_blob: loro_bytes.to_vec(),
        });
        self.dirty_since_compaction = true;

        if compact_deadline.is_none() {
            *compact_deadline = Some(Box::pin(tokio::time::sleep(Duration::from_secs(
                self.crdt.compact_interval_secs,
            ))));
        }

        if self.pending_wal_bytes >= self.crdt.wal_flush_bytes
            || self
                .ops_since_compaction
                .saturating_add(self.pending_wal.len())
                >= self.crdt.compact_op_threshold
        {
            *wal_flush_deadline = None;
            self.flush_wal(wal_flush_deadline, compact_deadline).await;
        } else if wal_flush_deadline.is_none() {
            *wal_flush_deadline = Some(Box::pin(tokio::time::sleep(Duration::from_millis(
                self.crdt.wal_flush_ms,
            ))));
        }
    }

    fn acknowledge_commit(&mut self) {
        let mut frame = vec![super::protocol::MSG_SYNC, super::protocol::SYNC_COMMITTED];
        frame.extend(self.doc.oplog_vv().encode());
        self.broadcast_all(&frame);
    }

    async fn flush_wal(
        &mut self,
        wal_flush_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
        compact_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
    ) {
        if self.pending_wal.is_empty() {
            return;
        }

        let batch = std::mem::take(&mut self.pending_wal);
        let batch_len = batch.len();
        let batch_bytes = self.pending_wal_bytes;
        self.pending_wal_bytes = 0;

        let (content_md, open_suggestions_count) = self.project_search_metadata();

        let start = Instant::now();
        let result = self
            .store
            .append_updates(
                self.doc_id,
                self.snapshot_epoch,
                &batch,
                content_md.as_deref(),
                open_suggestions_count,
            )
            .await;
        self.metrics.record_flush(start.elapsed(), result.is_err());
        match result {
            Ok(new_last_seq) => {
                self.acknowledge_commit();
                self.wal_retry_attempt = 0;
                self.last_seq = self.last_seq.max(new_last_seq);
                self.ops_since_compaction = self.ops_since_compaction.saturating_add(batch_len);
                self.dirty_since_compaction = true;
                if matches!(
                    self.review_status,
                    ReviewStatus::Approved | ReviewStatus::InReview
                ) {
                    self.reconcile_approval(open_suggestions_count).await;
                }
                if self.ops_since_compaction >= self.crdt.compact_op_threshold {
                    *compact_deadline = None;
                    self.compact_snapshot(wal_flush_deadline, compact_deadline)
                        .await;
                }
            }
            Err(err) => {
                let retry_delay = wal_retry_backoff(self.wal_retry_attempt);
                self.wal_retry_attempt = self.wal_retry_attempt.saturating_add(1);
                let newer = std::mem::replace(&mut self.pending_wal, batch);
                self.pending_wal.extend(newer);
                self.pending_wal_bytes = self.pending_wal_bytes.saturating_add(batch_bytes);
                self.dirty_since_compaction = true;
                *wal_flush_deadline = Some(Box::pin(tokio::time::sleep(retry_delay)));
                error!(
                    doc_id = %self.doc_id,
                    batch_len,
                    retry_ms = retry_delay.as_millis() as u64,
                    error = %err,
                    "failed to flush WAL batch; retaining batch and scheduling retry"
                );
            }
        }
    }

    async fn compact_snapshot(
        &mut self,
        wal_flush_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
        compact_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
    ) {
        if !self.needs_persistence() {
            return;
        }

        match self.persist_compaction().await {
            Ok(()) => {
                *wal_flush_deadline = None;
                *compact_deadline = None;
            }
            Err(err) => {
                let retry_delay = compact_retry_backoff(self.compact_retry_attempt);
                self.compact_retry_attempt = self.compact_retry_attempt.saturating_add(1);
                *compact_deadline = Some(Box::pin(tokio::time::sleep(retry_delay)));
                error!(
                    doc_id = %self.doc_id,
                    retry_secs = retry_delay.as_secs(),
                    error = %err,
                    "failed to compact document snapshot; scheduling retry"
                );
            }
        }
    }

    async fn persist_compaction(&mut self) -> Result<(), ServerError> {
        let frontiers = self.doc.oplog_frontiers();
        let mut snapshot_blob = self
            .doc
            .export(ExportMode::Snapshot)
            .map_err(crdt_storage)?;
        let over_threshold = snapshot_blob.len() >= self.crdt.shallow_threshold_bytes;
        let mut shallow_doc = None;
        // Wait until connected peers have left so truncation cannot strand in-flight edits.
        if self.peers.is_empty() && !self.trashed && over_threshold && !frontiers.is_empty() {
            let shallow = self
                .doc
                .export(ExportMode::shallow_snapshot(&frontiers))
                .map_err(crdt_storage)?;
            if !self.doc.is_shallow() || shallow.len() < snapshot_blob.len() {
                let doc = LoroDoc::from_snapshot(&shallow).map_err(crdt_storage)?;
                configure_loro_styles(&doc);
                if !doc.is_shallow() || doc.is_detached() || self.doc.oplog_vv() != doc.oplog_vv() {
                    return Err(ServerError::Storage(
                        "shallow snapshot changed the replica version".into(),
                    ));
                }
                shallow_doc = Some(doc);
                snapshot_blob = shallow;
            }
        }

        let snapshot_epoch = self.snapshot_epoch + u64::from(shallow_doc.is_some());
        let (content_md, open_suggestions_count, version) = match VersionContent::capture(
            &self.doc,
            &self.authors,
        )
        .and_then(|content| {
            let version = NewVersion::capture(
                &self.doc,
                self.snapshot_epoch,
                VersionKind::Auto,
                None,
                None,
                None,
                &content,
            )?;
            Ok((content.markdown, content.open_suggestions, version))
        }) {
            Ok((markdown, suggestions, version)) => (
                Some(markdown),
                Some(suggestions),
                Some(CompactionVersion::Auto(version)),
            ),
            Err(err) => {
                warn!(doc_id = %self.doc_id, error = %err, "compacting snapshot without search or version projection");
                (None, None, None)
            }
        };
        let snapshot_bytes = snapshot_blob.len();
        let persisted_doc = shallow_doc.as_ref().unwrap_or(&self.doc);
        let input = CompactionInput {
            doc_id: self.doc_id,
            snapshot_epoch,
            last_seq: self.last_seq,
            version_vector: self.doc.oplog_vv().encode(),
            frontiers: frontiers.encode(),
            shallow_since_frontiers: persisted_doc
                .is_shallow()
                .then(|| persisted_doc.shallow_since_frontiers().encode()),
            snapshot_blob,
            content_md,
            open_suggestions_count,
        };
        let version = self
            .store
            .compact_with_version(input, version, shallow_doc.as_ref().map(|_| &self.doc))
            .await?;

        self.metrics.compactions[usize::from(shallow_doc.is_some())]
            .fetch_add(1, Ordering::Relaxed);
        if let Some(doc) = shallow_doc {
            self.doc = doc;
            self.validation_shadow = None;
        }
        self.authors.retain_current(&self.doc);
        self.snapshot_epoch = snapshot_epoch;
        self.shallow_on_idle = !self.peers.is_empty() && over_threshold;
        if !self.pending_wal.is_empty() {
            self.acknowledge_commit();
        }
        self.reset_persistence(snapshot_bytes);
        if let Some(version) = version {
            self.sweep_expired_peers().await;
            self.emit_version(&version);
        }
        self.reconcile_approval(open_suggestions_count).await;
        info!(doc_id = %self.doc_id, last_seq = self.last_seq, snapshot_bytes, snapshot_epoch, "compacted document snapshot");
        Ok(())
    }

    fn project_search_metadata(&self) -> (Option<String>, Option<i32>) {
        match project_markdown_and_summary(&self.doc, MarkdownExportMode::AcceptedBaseline) {
            Ok((projected, summary)) => (
                Some(projected.markdown),
                Some(summary.open_suggestion_count as i32),
            ),
            Err(err) => {
                warn!(
                    doc_id = %self.doc_id,
                    error = %err,
                    "failed to project baseline Markdown and summary; preserving existing docs.content_md"
                );
                (None, None)
            }
        }
    }

    fn handle_ephemeral(&mut self, conn_id: u64, payload: &[u8]) {
        let Some(peer) = self.peers.get(&conn_id) else {
            return;
        };
        let scratch = EphemeralStore::new(self.presence.timeout_ms());
        if scratch.apply(payload).is_err() {
            return;
        }
        let Some(raw_entry) = scratch.get(&peer.ephemeral_key) else {
            return;
        };
        self.ephemeral.set(
            &peer.ephemeral_key,
            sanitize_presence_entry(&raw_entry, &peer.identity),
        );
        self.queue_presence(conn_id);
    }

    fn queue_presence(&mut self, conn_id: u64) {
        let peer = self.peers.get_mut(&conn_id).expect("connected peer");
        peer.last_ephemeral_ms = current_unix_ms();
        peer.presence_dirty = true;
        if self.peers.len() <= IMMEDIATE_PRESENCE_PEERS {
            self.flush_presence();
        }
    }

    /// Re-stamps the record of each connected peer that has not refreshed it within the
    /// keepalive interval, so an idle peer never expires here or on other clients.
    fn refresh_idle_presence(&mut self) {
        let now_ms = current_unix_ms();
        let keepalive_ms = self.presence.keepalive.as_millis() as i64;
        for peer in self.peers.values_mut() {
            if now_ms - peer.last_ephemeral_ms < keepalive_ms {
                continue;
            }
            let Some(record) = self.ephemeral.get(&peer.ephemeral_key) else {
                continue;
            };
            self.ephemeral.set(&peer.ephemeral_key, record);
            peer.last_ephemeral_ms = now_ms;
            peer.presence_dirty = true;
        }
    }

    fn flush_presence(&mut self) {
        // Aim for about 25 cursor records/s per recipient in a busy room.
        // Relay each record well inside the 30s expiry, even when the keepalive refreshes it.
        let small = self.peers.len() <= IMMEDIATE_PRESENCE_PEERS;
        let interval = if small {
            Duration::ZERO
        } else {
            Duration::from_millis((self.peers.len().min(300) * 40) as u64)
        };
        let now = Instant::now();
        let wall = OffsetDateTime::now_utc();
        let mut changes = Vec::new();
        for (&id, peer) in &mut self.peers {
            if !peer.presence_dirty
                || peer
                    .last_relay
                    .is_some_and(|last| now.duration_since(last) < interval)
            {
                continue;
            }
            peer.presence_dirty = false;
            peer.last_relay = Some(now);
            changes.push((id, self.ephemeral.encode(&peer.ephemeral_key)));
            // Bound the cost of excluding senders during a simultaneous arrival burst.
            if changes.len() == 16 {
                break;
            }
        }
        if changes.is_empty() && self.departed.is_empty() {
            return;
        }
        for key in self.departed.drain(..) {
            changes.push((0, self.ephemeral.encode(&key)));
        }
        let encode = |except| {
            let batch = EphemeralStore::new(self.presence.timeout_ms());
            for (sender, bytes) in &changes {
                if Some(*sender) != except {
                    let _ = batch.apply(bytes);
                }
            }
            Bytes::from(encode_ephemeral(&batch.encode_all()))
        };
        let shared = encode(None);
        for (&id, peer) in &self.peers {
            if peer
                .identity
                .access_expires_at()
                .is_some_and(|exp| wall >= exp)
            {
                continue;
            }
            // Never echo a server-timestamped cursor over its owner's local selection.
            let frame = if changes.iter().any(|(sender, _)| *sender == id) {
                if changes.len() == 1 {
                    continue;
                }
                encode(Some(id))
            } else {
                shared.clone()
            };
            // A small room delivers every cursor. In a busy room, one replaceable
            // frame per socket keeps cursors out of the reliable edit queue.
            if !small || peer.tx.try_send(frame.clone()).is_err() {
                peer.presence.send_replace(frame);
            }
        }
    }

    fn on_leave(&mut self, conn_id: u64) {
        let Some(removed) = self.peers.remove(&conn_id) else {
            return;
        };
        self.schedule_ephemeral_cleanup(removed.ephemeral_key, removed.last_ephemeral_ms);
    }

    fn schedule_ephemeral_cleanup(&mut self, ephemeral_key: String, last_ephemeral_ms: i64) {
        if current_unix_ms() <= last_ephemeral_ms {
            let weak_tx = self.self_tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(3)).await;
                if let Some(tx) = weak_tx.upgrade() {
                    let _ = tx
                        .send(RoomCommand::FlushEphemeralTombstone { ephemeral_key })
                        .await;
                }
            });
            return;
        }
        self.delete_and_broadcast_ephemeral(&ephemeral_key);
    }

    fn delete_and_broadcast_ephemeral(&mut self, ephemeral_key: &str) {
        self.ephemeral.delete(ephemeral_key);
        self.departed.push(ephemeral_key.to_owned());
        if self.peers.len() <= IMMEDIATE_PRESENCE_PEERS {
            self.flush_presence();
        }
    }

    fn send_to_peer(&mut self, conn_id: u64, frame: Vec<u8>) {
        let mut stalled = false;
        if let Some(peer) = self.peers.get(&conn_id) {
            if let Err(TrySendError::Full(_)) = peer.tx.try_send(frame.into()) {
                stalled = true;
            }
        }
        if stalled {
            self.disconnect_peer_with_close(conn_id, 1008, "outbound queue full");
        }
    }

    fn broadcast_except(&mut self, sender_conn_id: u64, frame: &[u8]) {
        let now = OffsetDateTime::now_utc();
        let frame = Bytes::copy_from_slice(frame);
        let mut stalled_ids = Vec::new();
        for (&id, peer) in &self.peers {
            if id == sender_conn_id {
                continue;
            }
            if peer
                .identity
                .access_expires_at()
                .is_some_and(|exp| now >= exp)
            {
                continue;
            }
            if let Err(TrySendError::Full(_)) = peer.tx.try_send(frame.clone()) {
                stalled_ids.push(id);
            }
        }
        for id in stalled_ids {
            self.disconnect_peer_with_close(id, 1008, "outbound queue full");
        }
    }

    fn broadcast_all(&mut self, frame: &[u8]) {
        self.broadcast_except(0, frame);
    }

    fn disconnect_peer_with_close(&mut self, conn_id: u64, code: u16, reason: &'static str) {
        if let Some(mut removed) = self.peers.remove(&conn_id) {
            if let Some(close_tx) = removed.close_tx.take() {
                let _ = close_tx.send((code, reason));
            }
            self.schedule_ephemeral_cleanup(removed.ephemeral_key, removed.last_ephemeral_ms);
        }
    }
}

fn sanitize_presence_entry(raw: &LoroValue, identity: &PeerIdentity) -> LoroValue {
    let raw_map = match raw {
        LoroValue::Map(m) => Some(m),
        _ => None,
    };

    let mut user_map = HashMap::with_capacity(4);
    user_map.insert(
        "id".to_owned(),
        LoroValue::String(identity.actor_key.clone().into()),
    );
    user_map.insert(
        "name".to_owned(),
        LoroValue::String(identity.display_name.clone().into()),
    );
    user_map.insert(
        "colorIndex".to_owned(),
        LoroValue::I64(i64::from(identity.color_index)),
    );
    user_map.insert(
        "avatarUrl".to_owned(),
        match &identity.avatar_url {
            Some(url) => LoroValue::String(url.clone().into()),
            None => LoroValue::Null,
        },
    );

    let requested_mode = raw_map
        .and_then(|m| m.get("mode"))
        .and_then(|v| match v {
            LoroValue::String(s) => Some(s.as_str()),
            _ => None,
        })
        .unwrap_or("editing");

    let sanitized_mode = match identity.role {
        Role::Owner | Role::Edit => match requested_mode {
            "editing" | "suggesting" | "viewing" => requested_mode,
            _ => "editing",
        },
        Role::Suggest => match requested_mode {
            "suggesting" | "viewing" => requested_mode,
            _ => "suggesting",
        },
        Role::Comment | Role::View => "viewing",
    };

    let role_str = match identity.role {
        Role::View => "view",
        Role::Comment => "comment",
        Role::Suggest => "suggest",
        Role::Edit => "edit",
        Role::Owner => "owner",
    };

    let (anchor_val, focus_val) = match raw_map.and_then(|m| m.get("cursor")) {
        Some(LoroValue::Map(cursor_map)) => (
            sanitize_cursor_bytes(cursor_map.get("anchor")),
            sanitize_cursor_bytes(cursor_map.get("focus")),
        ),
        _ => (LoroValue::Null, LoroValue::Null),
    };

    let mut cursor_out = HashMap::with_capacity(2);
    cursor_out.insert("anchor".to_owned(), anchor_val);
    cursor_out.insert("focus".to_owned(), focus_val);

    let active_thread = raw_map
        .and_then(|m| m.get("activeThreadId"))
        .and_then(|v| match v {
            LoroValue::String(s) if s.len() <= 128 => Some(LoroValue::String(s.clone())),
            _ => None,
        })
        .unwrap_or(LoroValue::Null);

    let mut out = HashMap::with_capacity(5);
    out.insert("user".to_owned(), LoroValue::Map(user_map.into()));
    out.insert("role".to_owned(), LoroValue::String(role_str.into()));
    out.insert("mode".to_owned(), LoroValue::String(sanitized_mode.into()));
    out.insert("cursor".to_owned(), LoroValue::Map(cursor_out.into()));
    out.insert("activeThreadId".to_owned(), active_thread);

    LoroValue::Map(out.into())
}

fn sanitize_cursor_bytes(val: Option<&LoroValue>) -> LoroValue {
    match val {
        Some(LoroValue::Binary(bytes)) if !bytes.is_empty() && bytes.len() <= MAX_CURSOR_BYTES => {
            LoroValue::Binary(bytes.clone())
        }
        _ => LoroValue::Null,
    }
}

fn wal_retry_backoff(attempt: u32) -> Duration {
    let ms = match attempt {
        0 => 250,
        1 => 500,
        2 => 1_000,
        3 => 2_000,
        _ => 5_000,
    };
    Duration::from_millis(ms)
}

fn compact_retry_backoff(attempt: u32) -> Duration {
    let shift = attempt.min(5);
    let secs = 1u64.saturating_mul(1u64 << shift).min(30);
    Duration::from_secs(secs)
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn import_prepared_before_restore_is_refused_in_the_room() {
        let store = DbStore::connect("sqlite::memory:").await.unwrap();
        let doc = store.create_doc(Default::default()).await.unwrap();
        let hub = RoomHub::new(store, 1 << 20, CrdtConfig::default());
        let (room, peer) = hub
            .join_room(
                doc.id,
                PeerIdentity {
                    user_id: None,
                    link_id: None,
                    grant_token_hash: None,
                    api_token_hash: None,
                    session_token_hash: None,
                    anon_id: None,
                    link_expires_at: None,
                    session_expires_at: None,
                    actor_key: "session:test".into(),
                    display_name: "Test".into(),
                    avatar_url: None,
                    color_index: 0,
                    role: Role::Edit,
                    ip_addr: None,
                    user_agent: None,
                    dev_open_access: true,
                },
            )
            .await
            .unwrap();
        let saved = hub
            .create_version(doc.id, "Original".into(), None, None, false)
            .await
            .unwrap();
        let state = hub.store().load_room_state(doc.id).await.unwrap();
        let replica = LoroDoc::from_snapshot(&state.snapshot_blob).unwrap();
        configure_loro_styles(&replica);
        let before = replica.oplog_vv();
        paraph_core::apply_raw_markdown_edit(
            &replica,
            "discarded",
            paraph_core::WriteMode::DirectEdit,
            &VerifiedActor {
                actor_key: "session:test".into(),
                display_name: "Test".into(),
                role: Role::Edit,
            },
        )
        .unwrap();
        let delta = (
            replica.peer_id(),
            replica.oplog_vv(),
            replica.export(ExportMode::updates(&before)).unwrap(),
        );
        hub.restore_version(
            doc.id,
            saved.id.parse().unwrap(),
            VersionAuthor {
                actor_key: "session:test".into(),
                name: "Test".into(),
                color_index: 0,
            },
            NewAuditLog {
                actor_token_id: None,
                actor_user_id: None,
                actor_link_id: None,
                actor_anon_id: None,
                ip_addr: None,
                user_agent: None,
                doc_id: Some(doc.id),
                action: "version.restored".into(),
                metadata: serde_json::json!({}),
            },
        )
        .await
        .unwrap();
        let stale = room
            .import_delta(
                peer.conn_id,
                state.snapshot_epoch,
                state.restore_epoch,
                Some(delta),
            )
            .await;
        assert!(matches!(
            stale,
            Err(ServerError::Conflict {
                code: "MARKDOWN_IMPORT_CONFLICT",
                ..
            })
        ));
        assert!(!hub
            .current_version(doc.id)
            .await
            .unwrap()
            .markdown
            .contains("discarded"));
        hub.shutdown_all().await.unwrap();
    }
}
