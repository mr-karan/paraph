use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine;
use paraph_core::Role;
use serde::{Deserialize, Serialize};

use crate::error::ServerError;
use crate::store::{comments::CommentData, DocRecord};
use uuid::Uuid;

pub const MSG_SYNC: u8 = 0x00;
pub const MSG_EPHEMERAL: u8 = 0x01;
pub const MSG_AUTH_STATUS: u8 = 0x02;
pub const MSG_DOC_EVENT: u8 = 0x03;

pub const SYNC_STEP_1: u8 = 0x00;
pub const SYNC_STEP_2: u8 = 0x01;
pub const SYNC_UPDATE: u8 = 0x02;
pub const SYNC_FULL_RESET: u8 = 0x03;
pub const SYNC_EPOCH_UPDATE: u8 = 0x04;
pub const SYNC_COMMITTED: u8 = 0x05;
pub const SYNC_DURABLE: u8 = 0x04;
pub const SYNC_INITIAL_OFFER_ACCEPTED: u8 = 0x02;

const MAX_UPGRADE_STEP1_BYTES: usize = 768;

#[derive(Clone)]
pub(crate) enum InitialSync {
    Fresh,
    Resume {
        snapshot_epoch: u64,
        restore_epoch: u64,
        has_unpushed_local_ops: bool,
        vv_bytes: Vec<u8>,
    },
}

impl InitialSync {
    pub(crate) fn from_query(value: &str) -> Option<Self> {
        if value.is_empty() {
            return Some(Self::Fresh);
        }
        if value.len() > MAX_UPGRADE_STEP1_BYTES / 3 * 4 {
            return None;
        }
        let frame = STANDARD_NO_PAD.decode(value).ok()?;
        let InboundWireFrame::SyncStep1 {
            snapshot_epoch,
            restore_epoch,
            has_unpushed_local_ops,
            vv_bytes,
        } = decode_inbound_frame(&frame).ok()?
        else {
            return None;
        };
        Some(Self::Resume {
            snapshot_epoch,
            restore_epoch,
            has_unpushed_local_ops,
            vv_bytes: vv_bytes.to_vec(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundWireFrame<'a> {
    SyncStep1 {
        snapshot_epoch: u64,
        restore_epoch: u64,
        has_unpushed_local_ops: bool,
        vv_bytes: &'a [u8],
    },
    SyncStep2 {
        snapshot_epoch: u64,
        loro_bytes: &'a [u8],
    },
    SyncUpdate {
        snapshot_epoch: u64,
        restore_epoch: u64,
        loro_bytes: &'a [u8],
    },
    Ephemeral {
        payload: &'a [u8],
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatusPayload {
    pub ephemeral_key: String,
    pub actor_key: String,
    pub display_name: String,
    pub color_index: u8,
    pub role: Role,
    pub can_edit: bool,
    pub can_suggest: bool,
    pub can_comment: bool,
    pub snapshot_epoch: u64,
    pub restore_epoch: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_markdown: Option<String>,
}

pub fn decode_inbound_frame(bytes: &[u8]) -> Result<InboundWireFrame<'_>, ServerError> {
    if bytes.len() < 2 {
        return Err(ServerError::Protocol(
            "binary frame shorter than 2-byte header".to_owned(),
        ));
    }

    let outer = bytes[0];
    let sub = bytes[1];

    match (outer, sub) {
        (MSG_SYNC, SYNC_STEP_1) => {
            if bytes.len() < 19 {
                return Err(ServerError::Protocol(
                    "SyncStep1 requires at least 19 bytes".to_owned(),
                ));
            }
            let snapshot_epoch = read_u64_be(&bytes[2..10]);
            let restore_epoch = read_u64_be(&bytes[10..18]);
            let flags = bytes[18];
            Ok(InboundWireFrame::SyncStep1 {
                snapshot_epoch,
                restore_epoch,
                has_unpushed_local_ops: (flags & 0x01) != 0,
                vv_bytes: &bytes[19..],
            })
        }
        (MSG_SYNC, SYNC_STEP_2) => {
            if bytes.len() < 10 {
                return Err(ServerError::Protocol(
                    "SyncStep2 requires at least 10 bytes".to_owned(),
                ));
            }
            let snapshot_epoch = read_u64_be(&bytes[2..10]);
            Ok(InboundWireFrame::SyncStep2 {
                snapshot_epoch,
                loro_bytes: &bytes[10..],
            })
        }
        (MSG_SYNC, SYNC_EPOCH_UPDATE) if bytes.len() >= 18 => Ok(InboundWireFrame::SyncUpdate {
            snapshot_epoch: read_u64_be(&bytes[2..10]),
            restore_epoch: read_u64_be(&bytes[10..18]),
            loro_bytes: &bytes[18..],
        }),
        (MSG_SYNC, SYNC_UPDATE) => {
            if bytes.len() < 10 {
                return Err(ServerError::Protocol(
                    "SyncUpdate requires at least 10 bytes".to_owned(),
                ));
            }
            let snapshot_epoch = read_u64_be(&bytes[2..10]);
            Ok(InboundWireFrame::SyncUpdate {
                restore_epoch: 0,
                snapshot_epoch,
                loro_bytes: &bytes[10..],
            })
        }
        (MSG_EPHEMERAL, 0x00) => Ok(InboundWireFrame::Ephemeral {
            payload: &bytes[2..],
        }),
        _ => Err(ServerError::Protocol(format!(
            "unsupported client frame header (outer=0x{outer:02x}, sub=0x{sub:02x})"
        ))),
    }
}

pub fn encode_sync_step1(
    snapshot_epoch: u64,
    restore_epoch: u64,
    has_unpushed_local_ops: bool,
    vv_bytes: &[u8],
) -> Vec<u8> {
    encode_sync_step1_with_flags(
        snapshot_epoch,
        restore_epoch,
        u8::from(has_unpushed_local_ops),
        vv_bytes,
    )
}

pub(super) fn encode_sync_step1_with_flags(
    snapshot_epoch: u64,
    restore_epoch: u64,
    flags: u8,
    vv_bytes: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(19 + vv_bytes.len());
    out.push(MSG_SYNC);
    out.push(SYNC_STEP_1);
    out.extend_from_slice(&snapshot_epoch.to_be_bytes());
    out.extend_from_slice(&restore_epoch.to_be_bytes());
    out.push(flags);
    out.extend_from_slice(vv_bytes);
    out
}

pub fn encode_sync_step2(snapshot_epoch: u64, loro_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + loro_bytes.len());
    out.push(MSG_SYNC);
    out.push(SYNC_STEP_2);
    out.extend_from_slice(&snapshot_epoch.to_be_bytes());
    out.extend_from_slice(loro_bytes);
    out
}

pub fn encode_sync_update(snapshot_epoch: u64, loro_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + loro_bytes.len());
    out.push(MSG_SYNC);
    out.push(SYNC_UPDATE);
    out.extend_from_slice(&snapshot_epoch.to_be_bytes());
    out.extend_from_slice(loro_bytes);
    out
}

pub fn encode_epoch_update(snapshot_epoch: u64, restore_epoch: u64, update: &[u8]) -> Vec<u8> {
    let mut frame = encode_full_reset(snapshot_epoch, restore_epoch, update);
    frame[1] = SYNC_EPOCH_UPDATE;
    frame
}

pub fn encode_full_reset(
    snapshot_epoch: u64,
    restore_epoch: u64,
    snapshot_bytes: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(18 + snapshot_bytes.len());
    out.push(MSG_SYNC);
    out.push(SYNC_FULL_RESET);
    out.extend_from_slice(&snapshot_epoch.to_be_bytes());
    out.extend_from_slice(&restore_epoch.to_be_bytes());
    out.extend_from_slice(snapshot_bytes);
    out
}

pub fn encode_ephemeral(ephemeral_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + ephemeral_bytes.len());
    out.push(MSG_EPHEMERAL);
    out.push(0x00);
    out.extend_from_slice(ephemeral_bytes);
    out
}

pub fn encode_auth_status(payload: &AuthStatusPayload) -> Result<Vec<u8>, serde_json::Error> {
    let json = serde_json::to_vec(payload)?;
    let mut out = Vec::with_capacity(2 + json.len());
    out.push(MSG_AUTH_STATUS);
    out.push(0x00);
    out.extend_from_slice(&json);
    Ok(out)
}

#[derive(Serialize)]
#[serde(tag = "type", content = "data")]
pub enum DocEvent<'a> {
    #[serde(rename = "version.created")]
    VersionCreated {
        id: Uuid,
        #[serde(rename = "versionId")]
        version_id: &'a str,
    },
    #[serde(rename = "approval.updated")]
    ApprovalUpdated {
        id: Uuid,
        #[serde(rename = "reviewStatus")]
        review_status: &'a str,
    },
    #[serde(rename = "doc.updated")]
    Updated(&'a DocRecord),
    #[serde(rename = "doc.trashed")]
    Trashed { id: Uuid },
    #[serde(rename = "comment.upserted")]
    CommentUpserted(&'a CommentData),
    #[serde(rename = "comment.resolved")]
    CommentResolved(&'a CommentData),
    #[serde(rename = "comment.reopened")]
    CommentReopened(&'a CommentData),
}

pub fn encode_doc_event(event: &DocEvent<'_>) -> Result<Vec<u8>, serde_json::Error> {
    let json = serde_json::to_vec(event)?;
    let mut out = Vec::with_capacity(2 + json.len());
    out.push(MSG_DOC_EVENT);
    out.push(0x00);
    out.extend_from_slice(&json);
    Ok(out)
}

fn read_u64_be(slice: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&slice[..8]);
    u64::from_be_bytes(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_offer_accepts_only_unpadded_step1_within_the_cap() {
        assert!(matches!(
            InitialSync::from_query(""),
            Some(InitialSync::Fresh)
        ));

        let step1 = encode_sync_step1(7, 3, true, &[1, 2, 3, 4]);
        let Some(InitialSync::Resume {
            snapshot_epoch,
            restore_epoch,
            has_unpushed_local_ops,
            vv_bytes,
        }) = InitialSync::from_query(&STANDARD_NO_PAD.encode(&step1))
        else {
            panic!("a valid offer resumes");
        };
        assert_eq!(
            (
                snapshot_epoch,
                restore_epoch,
                has_unpushed_local_ops,
                vv_bytes
            ),
            (7, 3, true, vec![1, 2, 3, 4])
        );

        let padded = format!("{}=", STANDARD_NO_PAD.encode(&step1));
        let oversized = encode_sync_step1(0, 0, false, &[0; MAX_UPGRADE_STEP1_BYTES]);
        for value in [
            "!!!".to_owned(),
            padded,
            STANDARD_NO_PAD.encode(encode_sync_update(1, &[2])),
            STANDARD_NO_PAD.encode(&step1[..1]),
            STANDARD_NO_PAD.encode(oversized),
        ] {
            assert!(InitialSync::from_query(&value).is_none(), "{value}");
        }
    }

    #[test]
    fn roundtrip_sync_and_ephemeral_frames() {
        let step1 = encode_sync_step1(7, 3, true, &[1, 2, 3, 4]);
        assert_eq!(
            decode_inbound_frame(&step1).expect("decode SyncStep1"),
            InboundWireFrame::SyncStep1 {
                snapshot_epoch: 7,
                restore_epoch: 3,
                has_unpushed_local_ops: true,
                vv_bytes: &[1, 2, 3, 4],
            }
        );

        let step1_clean = encode_sync_step1(0, 0, false, &[]);
        assert_eq!(
            decode_inbound_frame(&step1_clean).expect("decode clean SyncStep1"),
            InboundWireFrame::SyncStep1 {
                snapshot_epoch: 0,
                restore_epoch: 0,
                has_unpushed_local_ops: false,
                vv_bytes: &[],
            }
        );

        let step2 = encode_sync_step2(42, &[9, 8, 7]);
        assert_eq!(
            decode_inbound_frame(&step2).expect("decode SyncStep2"),
            InboundWireFrame::SyncStep2 {
                snapshot_epoch: 42,
                loro_bytes: &[9, 8, 7],
            }
        );

        let update = encode_sync_update(99, &[0xde, 0xad]);
        assert_eq!(
            decode_inbound_frame(&update).expect("decode SyncUpdate"),
            InboundWireFrame::SyncUpdate {
                restore_epoch: 0,
                snapshot_epoch: 99,
                loro_bytes: &[0xde, 0xad],
            }
        );

        let eph = encode_ephemeral(&[0xaa, 0xbb, 0xcc]);
        assert_eq!(
            decode_inbound_frame(&eph).expect("decode Ephemeral"),
            InboundWireFrame::Ephemeral {
                payload: &[0xaa, 0xbb, 0xcc],
            }
        );

        let reset = encode_full_reset(5, 2, &[0x01, 0x02]);
        assert_eq!(reset[0], MSG_SYNC);
        assert_eq!(reset[1], SYNC_FULL_RESET);
        assert_eq!(read_u64_be(&reset[2..10]), 5);
        assert_eq!(read_u64_be(&reset[10..18]), 2);
        assert_eq!(&reset[18..], &[0x01, 0x02]);

        let auth_payload = AuthStatusPayload {
            ephemeral_key: "conn_1".to_owned(),
            actor_key: "session:alice".to_owned(),
            display_name: "Alice".to_owned(),
            color_index: 2,
            role: Role::Edit,
            can_edit: true,
            can_suggest: true,
            can_comment: true,
            snapshot_epoch: 1,
            restore_epoch: 0,
            error_code: None,
            reason: None,
            baseline_markdown: None,
        };
        let auth_bytes = encode_auth_status(&auth_payload).expect("encode AuthStatus");
        assert_eq!(auth_bytes[0], MSG_AUTH_STATUS);
        assert_eq!(auth_bytes[1], 0x00);
        let decoded_auth: AuthStatusPayload =
            serde_json::from_slice(&auth_bytes[2..]).expect("decode AuthStatus json");
        assert_eq!(decoded_auth, auth_payload);
    }

    #[test]
    fn rejects_truncated_and_invalid_frames() {
        assert!(decode_inbound_frame(&[]).is_err());
        assert!(decode_inbound_frame(&[MSG_SYNC]).is_err());
        // SyncStep1 shorter than 19 bytes.
        assert!(decode_inbound_frame(&[MSG_SYNC, SYNC_STEP_1, 0, 0]).is_err());
        // SyncStep2 / SyncUpdate shorter than 10 bytes.
        assert!(decode_inbound_frame(&[MSG_SYNC, SYNC_STEP_2, 0, 1, 2]).is_err());
        assert!(decode_inbound_frame(&[MSG_SYNC, SYNC_UPDATE, 0, 1, 2]).is_err());
        // Server-only frames rejected from client.
        let full_reset = encode_full_reset(1, 0, &[1, 2]);
        assert!(decode_inbound_frame(&full_reset).is_err());
        assert!(decode_inbound_frame(&[MSG_AUTH_STATUS, 0x00, b'{', b'}']).is_err());
        assert!(decode_inbound_frame(&[MSG_DOC_EVENT, 0x00, b'{', b'}']).is_err());
        // Unknown outer/sub tags.
        assert!(decode_inbound_frame(&[0xff, 0x00]).is_err());
        assert!(decode_inbound_frame(&[MSG_EPHEMERAL, 0x01]).is_err());
    }
}
