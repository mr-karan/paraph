use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use loro::awareness::EphemeralStore;
use loro::{ExportMode, LoroDoc, LoroValue, VersionVector};
use paraph_core::{
    configure_loro_styles, init_empty_doc, validate_doc_schema,
    validate_suggest_update_with_size_hint, Role, SuggestViolation, VerifiedActor,
};
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};
use tokio::sync::{mpsc, oneshot};
use tracing::warn;

use crate::rooms::protocol::{
    decode_inbound_frame, encode_auth_status, encode_ephemeral, encode_full_reset,
    encode_sync_step1, encode_sync_step2, encode_sync_update, AuthStatusPayload, InboundWireFrame,
};

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_ROOM_GEN: AtomicU64 = AtomicU64::new(1);

const ROOM_ACTOR_QUEUE_CAPACITY: usize = 512;
const PEER_OUTBOUND_QUEUE_CAPACITY: usize = 128;
const EPHEMERAL_TIMEOUT_MS: i64 = 30_000;
const MAX_CURSOR_BYTES: usize = 256;
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct PeerIdentity {
    pub actor_key: String,
    pub display_name: String,
    pub color_index: u8,
    pub role: Role,
}

pub struct RegisteredPeer {
    pub conn_id: u64,
    pub ephemeral_key: String,
    pub outbound_rx: mpsc::Receiver<Vec<u8>>,
    pub close_rx: oneshot::Receiver<(u16, &'static str)>,
}

enum RoomCommand {
    Join {
        identity: PeerIdentity,
        reply: oneshot::Sender<RegisteredPeer>,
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
}

#[derive(Clone)]
pub struct DocRoomHandle {
    room_gen: u64,
    tx: mpsc::Sender<RoomCommand>,
}

impl DocRoomHandle {
    pub async fn join(&self, identity: PeerIdentity) -> Option<RegisteredPeer> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(RoomCommand::Join {
                identity,
                reply: reply_tx,
            })
            .await
            .ok()?;
        reply_rx.await.ok()
    }

    pub async fn handle_inbound(&self, conn_id: u64, data: Vec<u8>) {
        let _ = self.tx.send(RoomCommand::Inbound { conn_id, data }).await;
    }

    pub async fn leave(&self, conn_id: u64) {
        let _ = self.tx.send(RoomCommand::Leave { conn_id }).await;
    }
}

#[derive(Clone)]
pub struct RoomHub {
    rooms: Arc<RwLock<HashMap<String, DocRoomHandle>>>,
    max_doc_bytes: usize,
    idle_timeout: Duration,
}

impl RoomHub {
    pub fn new(max_doc_bytes: usize) -> Self {
        Self::with_idle_timeout(max_doc_bytes, DEFAULT_IDLE_TIMEOUT)
    }

    pub fn with_idle_timeout(max_doc_bytes: usize, idle_timeout: Duration) -> Self {
        Self {
            rooms: Arc::new(RwLock::new(HashMap::new())),
            max_doc_bytes,
            idle_timeout,
        }
    }

    pub fn active_room_count(&self) -> usize {
        self.rooms.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn get_or_create_room(&self, doc_id: &str) -> DocRoomHandle {
        {
            let guard = self.rooms.read().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = guard.get(doc_id) {
                if !existing.tx.is_closed() {
                    return existing.clone();
                }
            }
        }

        let mut guard = self.rooms.write().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.get(doc_id) {
            if !existing.tx.is_closed() {
                return existing.clone();
            }
        }

        let handle = spawn_doc_room_actor(
            doc_id.to_owned(),
            self.max_doc_bytes,
            self.idle_timeout,
            Arc::clone(&self.rooms),
        );
        guard.insert(doc_id.to_owned(), handle.clone());
        handle
    }

    /// Joins `doc_id`, retrying once if the room actor raced with idle eviction.
    pub async fn join_room(
        &self,
        doc_id: &str,
        identity: PeerIdentity,
    ) -> Option<(DocRoomHandle, RegisteredPeer)> {
        for _ in 0..3 {
            let room = self.get_or_create_room(doc_id);
            if let Some(reg) = room.join(identity.clone()).await {
                return Some((room, reg));
            }
        }
        None
    }
}

struct PeerSession {
    ephemeral_key: String,
    identity: PeerIdentity,
    tx: mpsc::Sender<Vec<u8>>,
    close_tx: Option<oneshot::Sender<(u16, &'static str)>>,
    last_ephemeral_ms: i64,
}

struct DocRoomActor {
    doc_id: String,
    doc: LoroDoc,
    validation_shadow: Option<LoroDoc>,
    approx_snapshot_bytes: usize,
    ephemeral: EphemeralStore,
    snapshot_epoch: u64,
    restore_epoch: u64,
    max_doc_bytes: usize,
    peers: HashMap<u64, PeerSession>,
    self_tx: mpsc::WeakSender<RoomCommand>,
}

fn spawn_doc_room_actor(
    doc_id: String,
    max_doc_bytes: usize,
    idle_timeout: Duration,
    rooms: Arc<RwLock<HashMap<String, DocRoomHandle>>>,
) -> DocRoomHandle {
    let (tx, mut rx) = mpsc::channel(ROOM_ACTOR_QUEUE_CAPACITY);
    let room_gen = NEXT_ROOM_GEN.fetch_add(1, Ordering::Relaxed);
    let self_tx = tx.downgrade();

    let doc = LoroDoc::new();
    init_empty_doc(&doc).expect("canonical empty LoroDoc initialization must succeed");
    let approx_snapshot_bytes = doc
        .export(ExportMode::Snapshot)
        .map(|bytes| bytes.len())
        .unwrap_or(0);

    let mut actor = DocRoomActor {
        doc_id,
        doc,
        validation_shadow: None,
        approx_snapshot_bytes,
        ephemeral: EphemeralStore::new(EPHEMERAL_TIMEOUT_MS),
        snapshot_epoch: 0,
        restore_epoch: 0,
        max_doc_bytes,
        peers: HashMap::new(),
        self_tx,
    };

    tokio::spawn(async move {
        let mut idle_deadline: Option<Pin<Box<tokio::time::Sleep>>> =
            Some(Box::pin(tokio::time::sleep(idle_timeout)));

        loop {
            let idle_fut = async {
                match &mut idle_deadline {
                    Some(sleep) => sleep.as_mut().await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                cmd = rx.recv() => {
                    let Some(cmd) = cmd else {
                        break;
                    };
                    actor.dispatch_command(cmd, &mut idle_deadline, idle_timeout);
                }
                () = idle_fut => {
                    if !actor.peers.is_empty() {
                        idle_deadline = None;
                        continue;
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
                        actor.dispatch_command(cmd, &mut idle_deadline, idle_timeout);
                    }
                }
            }
        }
    });

    DocRoomHandle { room_gen, tx }
}

impl DocRoomActor {
    fn dispatch_command(
        &mut self,
        cmd: RoomCommand,
        idle_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
        idle_timeout: Duration,
    ) {
        let is_join = matches!(cmd, RoomCommand::Join { .. });
        match cmd {
            RoomCommand::Join { identity, reply } => {
                *idle_deadline = None;
                let reg = self.on_join(identity);
                let _ = reply.send(reg);
            }
            RoomCommand::Inbound { conn_id, data } => {
                self.on_inbound(conn_id, &data);
            }
            RoomCommand::Leave { conn_id } => {
                self.on_leave(conn_id);
            }
            RoomCommand::FlushEphemeralTombstone { ephemeral_key } => {
                self.delete_and_broadcast_ephemeral(&ephemeral_key);
            }
        }
        if !is_join && self.peers.is_empty() && idle_deadline.is_none() {
            *idle_deadline = Some(Box::pin(tokio::time::sleep(idle_timeout)));
        }
    }

    fn on_join(&mut self, identity: PeerIdentity) -> RegisteredPeer {
        debug_assert!(!self.doc.is_detached());

        let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
        let ephemeral_key = format!("conn_{conn_id}");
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
        };

        if let Ok(auth_frame) = encode_auth_status(&auth_payload) {
            let _ = outbound_tx.try_send(auth_frame);
        }

        let server_vv_bytes = self.doc.oplog_vv().encode();
        let step1 = encode_sync_step1(
            self.snapshot_epoch,
            self.restore_epoch,
            false,
            &server_vv_bytes,
        );
        let _ = outbound_tx.try_send(step1);

        self.ephemeral.remove_outdated();
        let existing_ephemeral = self.ephemeral.encode_all();
        if !existing_ephemeral.is_empty() {
            let _ = outbound_tx.try_send(encode_ephemeral(&existing_ephemeral));
        }

        self.peers.insert(
            conn_id,
            PeerSession {
                ephemeral_key: ephemeral_key.clone(),
                identity,
                tx: outbound_tx,
                close_tx: Some(close_tx),
                last_ephemeral_ms: 0,
            },
        );

        RegisteredPeer {
            conn_id,
            ephemeral_key,
            outbound_rx,
            close_rx,
        }
    }

    fn on_inbound(&mut self, conn_id: u64, data: &[u8]) {
        debug_assert!(
            !self.doc.is_detached(),
            "live DocRoom LoroDoc must never enter detached mode"
        );

        if !self.peers.contains_key(&conn_id) {
            return;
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
                snapshot_epoch,
                loro_bytes,
            } => {
                self.handle_sync_mutation(conn_id, snapshot_epoch, loro_bytes);
            }
            InboundWireFrame::Ephemeral { payload } => {
                self.handle_ephemeral(conn_id, payload);
            }
        }
    }

    fn send_auth_error(&mut self, conn_id: u64, error_code: &str, reason: &str) {
        let Some(peer) = self.peers.get(&conn_id) else {
            return;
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
            error_code: Some(error_code.to_owned()),
            reason: Some(reason.to_owned()),
        };
        if let Ok(frame) = encode_auth_status(&payload) {
            self.send_to_peer(conn_id, frame);
        }
    }

    fn handle_sync_step1(
        &mut self,
        conn_id: u64,
        client_snapshot_epoch: u64,
        client_restore_epoch: u64,
        has_unpushed_local_ops: bool,
        vv_bytes: &[u8],
    ) {
        if client_restore_epoch < self.restore_epoch {
            if has_unpushed_local_ops {
                self.send_auth_error(
                    conn_id,
                    "ERR_RESTORE_EPOCH",
                    "document was restored to a different version while offline",
                );
            } else if let Ok(snap) = self.doc.export(ExportMode::Snapshot) {
                let reset = encode_full_reset(self.snapshot_epoch, self.restore_epoch, &snap);
                self.send_to_peer(conn_id, reset);
            }
            return;
        }

        if client_snapshot_epoch < self.snapshot_epoch {
            if has_unpushed_local_ops {
                self.send_auth_error(
                    conn_id,
                    "ERR_EPOCH_COMPACTED",
                    "document history was compacted while offline",
                );
            } else if let Ok(snap) = self.doc.export(ExportMode::Snapshot) {
                let reset = encode_full_reset(self.snapshot_epoch, self.restore_epoch, &snap);
                self.send_to_peer(conn_id, reset);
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

        let exported = if peer_vv.is_empty() {
            self.doc.export(ExportMode::Snapshot)
        } else {
            self.doc.export(ExportMode::updates(&peer_vv))
        };

        if let Ok(loro_bytes) = exported {
            let reply = encode_sync_step2(self.snapshot_epoch, &loro_bytes);
            self.send_to_peer(conn_id, reply);
        }
    }

    fn handle_sync_mutation(
        &mut self,
        conn_id: u64,
        client_snapshot_epoch: u64,
        loro_bytes: &[u8],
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
                "ERR_EPOCH_COMPACTED",
                "client snapshot_epoch does not match current server epoch",
            );
            return;
        }

        if loro_bytes.len() > self.max_doc_bytes {
            self.disconnect_peer_with_close(conn_id, 1009, "update exceeds max_doc_bytes");
            return;
        }

        let next_approx = if peer_identity.role == Role::Suggest {
            let verified_actor = VerifiedActor {
                actor_key: peer_identity.actor_key,
                display_name: peer_identity.display_name,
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
                    warn!(
                        action = "sync.auth_violation",
                        doc_id = %self.doc_id,
                        conn_id,
                        actor_key = %verified_actor.actor_key,
                        role = "suggest",
                        violation = %violation,
                        "rejecting unauthorized or forged Suggest update"
                    );
                    self.disconnect_peer_with_close(conn_id, 4403, "suggest violation");
                    return;
                }
            }
        } else {
            // Validate incoming CRDT bytes on a hot pre-synced shadow doc (O(|Delta|) on happy path).
            let shadow = self.validation_shadow.get_or_insert_with(|| {
                let forked = self.doc.fork();
                configure_loro_styles(&forked);
                forked
            });
            if let Err(err) = shadow.import(loro_bytes) {
                warn!(
                    doc_id = %self.doc_id,
                    conn_id,
                    error = %err,
                    "rejecting malformed Loro update payload"
                );
                self.validation_shadow = None;
                self.disconnect_peer_with_close(conn_id, 4403, "invalid CRDT payload");
                return;
            }
            if let Err(schema_err) = validate_doc_schema(shadow) {
                warn!(
                    doc_id = %self.doc_id,
                    conn_id,
                    error = %schema_err,
                    "rejecting Loro update violating GFM schema"
                );
                self.validation_shadow = None;
                self.disconnect_peer_with_close(conn_id, 4403, "schema violation");
                return;
            }

            // ExportMode::Snapshot encodes both state and oplog (~2x updates); use a 3x + 4 KiB
            // headroom estimate so exact snapshot sizing always runs before crossing max_doc_bytes.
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

        if let Err(err) = self.doc.import(loro_bytes) {
            warn!(
                doc_id = %self.doc_id,
                conn_id,
                error = %err,
                "unexpected Loro import error after shadow validation"
            );
            self.validation_shadow = None;
            return;
        }
        self.approx_snapshot_bytes = next_approx;
        debug_assert!(!self.doc.is_detached());

        let broadcast = encode_sync_update(self.snapshot_epoch, loro_bytes);
        self.broadcast_except(conn_id, &broadcast);
    }

    fn handle_ephemeral(&mut self, conn_id: u64, payload: &[u8]) {
        if payload.is_empty() {
            return;
        }

        let Some(peer) = self.peers.get_mut(&conn_id) else {
            return;
        };

        let scratch = EphemeralStore::new(EPHEMERAL_TIMEOUT_MS);
        if scratch.apply(payload).is_err() {
            return;
        }

        // Enforce per-connection key ownership: ignore any key other than the sender's assigned key.
        let Some(raw_entry) = scratch.get(&peer.ephemeral_key) else {
            return;
        };

        let sanitized = sanitize_presence_entry(&raw_entry, &peer.identity);
        self.ephemeral.set(&peer.ephemeral_key, sanitized);
        peer.last_ephemeral_ms = current_unix_ms();

        let encoded = self.ephemeral.encode(&peer.ephemeral_key);
        if !encoded.is_empty() {
            let frame = encode_ephemeral(&encoded);
            self.broadcast_except(conn_id, &frame);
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
        let tombstone = self.ephemeral.encode(ephemeral_key);
        if !tombstone.is_empty() {
            let frame = encode_ephemeral(&tombstone);
            self.broadcast_all(&frame);
        }
    }

    fn send_to_peer(&mut self, conn_id: u64, frame: Vec<u8>) {
        let mut stalled = false;
        if let Some(peer) = self.peers.get(&conn_id) {
            if let Err(TrySendError::Full(_)) = peer.tx.try_send(frame) {
                stalled = true;
            }
        }
        if stalled {
            self.disconnect_peer_with_close(conn_id, 1008, "outbound queue full");
        }
    }

    fn broadcast_except(&mut self, sender_conn_id: u64, frame: &[u8]) {
        let mut stalled_ids = Vec::new();
        for (&id, peer) in &self.peers {
            if id == sender_conn_id {
                continue;
            }
            if let Err(TrySendError::Full(_)) = peer.tx.try_send(frame.to_vec()) {
                stalled_ids.push(id);
            }
        }
        for id in stalled_ids {
            self.disconnect_peer_with_close(id, 1008, "outbound queue full");
        }
    }

    fn broadcast_all(&mut self, frame: &[u8]) {
        let mut stalled_ids = Vec::new();
        for (&id, peer) in &self.peers {
            if let Err(TrySendError::Full(_)) = peer.tx.try_send(frame.to_vec()) {
                stalled_ids.push(id);
            }
        }
        for id in stalled_ids {
            self.disconnect_peer_with_close(id, 1008, "outbound queue full");
        }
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
    user_map.insert("avatarUrl".to_owned(), LoroValue::Null);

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

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
