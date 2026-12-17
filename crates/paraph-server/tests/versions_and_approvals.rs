#![allow(dead_code)]

mod support;

use std::net::SocketAddr;
use std::time::Duration;

use argon2::password_hash::Encoding;
use loro::cursor::{Cursor, Side};
use loro::{Container, ContainerTrait, ExportMode, LoroDoc, LoroList, LoroText, ValueOrContainer};
use paraph_core::{
    apply_raw_markdown_edit, configure_loro_styles, import_prosemirror_json, project_markdown,
    reject_suggestion, MarkdownExportMode, Role, VerifiedActor, WriteMode,
};
use paraph_server::auth::cookies::CookiePolicy;
use paraph_server::auth::tokens::{generate_session_token, sha256_bytes};
use paraph_server::rooms::protocol::{
    encode_epoch_update, encode_sync_step1, encode_sync_update, AuthStatusPayload, MSG_AUTH_STATUS,
    MSG_DOC_EVENT, MSG_SYNC, SYNC_EPOCH_UPDATE, SYNC_FULL_RESET,
};
use paraph_server::store::{AuditLogQuery, CreateDocInput};
use paraph_server::{build_app, Config, DbStore};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use uuid::Uuid;

use support::{
    handshake_ws_auth, http_req, CookieJar, EphemeralPostgres, EphemeralSqlite, RawWsClient,
};

#[tokio::test]
async fn sqlite_versions_and_approvals() {
    let db = EphemeralSqlite::create();
    exercise(db.url()).await;
}

#[tokio::test]
async fn postgres_versions_and_approvals() {
    let db = EphemeralPostgres::start();
    exercise(db.url()).await;
}

async fn session(store: &DbStore, cookies: CookiePolicy, user: Uuid) -> CookieJar {
    let token = generate_session_token();
    store
        .create_session(
            &sha256_bytes(&token),
            user,
            None,
            None,
            time::OffsetDateTime::now_utc() + time::Duration::days(1),
        )
        .await
        .unwrap();
    let mut jar = CookieJar::default();
    jar.absorb_set_cookies(&[format!("{}={token}", cookies.session_cookie_name())]);
    jar
}

async fn request(
    addr: SocketAddr,
    jar: &CookieJar,
    method: &str,
    path: &str,
    body: Option<Value>,
    expected: u16,
) -> Value {
    let response = http_req(addr, method, path, Some(&mut jar.clone()), body.as_ref()).await;
    assert_eq!(
        response.status,
        expected,
        "{method} {path}: {}",
        response.text()
    );
    response.json()[if expected < 400 { "data" } else { "error" }].clone()
}

async fn frame(peer: &mut RawWsClient, predicate: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = peer.recv_binary().await;
            if predicate(&frame) {
                return frame;
            }
        }
    })
    .await
    .expect("matching WebSocket frame")
}

async fn event(peer: &mut RawWsClient, kind: &str, data: Value) {
    frame(peer, |frame| {
        frame.starts_with(&[MSG_DOC_EVENT, 0])
            && serde_json::from_slice::<Value>(&frame[2..]).unwrap()
                == json!({"type": kind, "data": data})
    })
    .await;
}

async fn expect_auth(
    peer: &mut RawWsClient,
    code: Option<&str>,
    restore_epoch: u64,
) -> AuthStatusPayload {
    let frame = frame(peer, |frame| {
        if !frame.starts_with(&[MSG_AUTH_STATUS, 0]) {
            return false;
        }
        let status: AuthStatusPayload = serde_json::from_slice(&frame[2..]).unwrap();
        status.error_code.as_deref() == code && status.restore_epoch == restore_epoch
    })
    .await;
    serde_json::from_slice(&frame[2..]).unwrap()
}

async fn expect_version(peer: &mut RawWsClient) {
    frame(peer, |frame| {
        frame.starts_with(&[MSG_DOC_EVENT, 0])
            && serde_json::from_slice::<Value>(&frame[2..]).unwrap()["type"] == "version.created"
    })
    .await;
}

fn children(doc: &LoroDoc) -> LoroList {
    let Some(ValueOrContainer::Container(Container::List(children))) =
        doc.get_map("doc").get("children")
    else {
        panic!("document children");
    };
    children
}

fn block_text(doc: &LoroDoc, index: usize) -> LoroText {
    let Some(ValueOrContainer::Container(Container::Map(block))) = children(doc).get(index) else {
        panic!("paragraph block");
    };
    let Some(ValueOrContainer::Container(Container::List(content))) = block.get("children") else {
        panic!("paragraph children");
    };
    let Some(ValueOrContainer::Container(Container::Text(text))) = content.get(0) else {
        panic!("paragraph text");
    };
    text
}

const UNTOUCHED: &str = "Keep this anchor.";

async fn edit(
    peer: &mut RawWsClient,
    doc: &LoroDoc,
    snapshot_epoch: u64,
    restore_epoch: u64,
    text: &str,
) {
    let previous = doc.oplog_vv();
    if children(doc).len() == 2 {
        let paragraph = block_text(doc, 0);
        paragraph.delete(0, paragraph.len_unicode()).unwrap();
        paragraph.insert(0, text).unwrap();
        doc.commit();
    } else {
        import_prosemirror_json(
            doc,
            &serde_json::to_vec(&json!({
                "type":"doc", "content":[
                    {"type":"paragraph","content":[{"type":"text","text":text}]},
                    {"type":"paragraph","content":[{"type":"text","text":UNTOUCHED}]}
                ],
            }))
            .unwrap(),
        )
        .unwrap();
    }
    let update = doc.export(ExportMode::updates(&previous)).unwrap();
    peer.send_binary(&encode_epoch_update(snapshot_epoch, restore_epoch, &update))
        .await;
}

async fn anchor_comment(addr: SocketAddr, jar: &CookieJar, path: &str, doc: &LoroDoc) -> Value {
    let text = block_text(doc, 1);
    let cursor = |offset, side| {
        let bytes = text.get_cursor(offset, side).unwrap().encode();
        let mut buffer = vec![0; Encoding::B64.encoded_len(&bytes)];
        Encoding::B64
            .encode(&bytes, &mut buffer)
            .unwrap()
            .to_owned()
    };
    request(
        addr,
        jar,
        "POST",
        &format!("{path}/comments"),
        Some(json!({
            "bodyMd":"Preserve this anchor",
            "quotedText":UNTOUCHED,
            "startCursor":cursor(0, Side::Right),
            "endCursor":cursor(text.len_unicode(), Side::Left),
            "startContainerId":text.id().to_string(),
            "endContainerId":text.id().to_string(),
        })),
        201,
    )
    .await["comment"]
        .clone()
}

async fn assert_anchor(
    addr: SocketAddr,
    jar: &CookieJar,
    path: &str,
    doc: &LoroDoc,
    expected: &Value,
) {
    let comments = request(addr, jar, "GET", &format!("{path}/comments"), None, 200).await;
    let thread = &comments["comments"][0];
    assert_eq!(thread["id"], expected["id"]);
    assert_eq!(thread["anchorOrphaned"], false);
    let text = block_text(doc, 1);
    for (field, position) in [("startCursor", 0), ("endCursor", text.len_unicode())] {
        let mut buffer = [0; 512];
        let bytes = Encoding::B64
            .decode(
                thread[field].as_str().unwrap().trim_end_matches('='),
                &mut buffer,
            )
            .unwrap();
        let cursor = Cursor::decode(bytes).unwrap();
        assert_eq!(cursor.container, text.id());
        assert_eq!(cursor.container.to_string(), expected["startContainerId"]);
        assert_eq!(doc.get_cursor_pos(&cursor).unwrap().current.pos, position);
    }
}

fn markdown(doc: &LoroDoc) -> String {
    project_markdown(doc, MarkdownExportMode::AcceptedBaseline)
        .unwrap()
        .markdown
}

async fn exercise(db_url: &str) {
    let store = DbStore::connect(db_url).await.unwrap();
    let owner = store
        .upsert_oidc_user("test", "owner", "owner@example.com", "Maya", None, 5)
        .await
        .unwrap();
    let reviewer = store
        .upsert_oidc_user("test", "reviewer", "reviewer@example.com", "Alex", None, 3)
        .await
        .unwrap();
    let outsider = store
        .upsert_oidc_user("test", "outsider", "outsider@example.com", "Casey", None, 4)
        .await
        .unwrap();
    let doc = store
        .create_doc(CreateDocInput {
            owner_id: Some(owner.id),
            ..Default::default()
        })
        .await
        .unwrap();
    store
        .upsert_doc_member(doc.id, reviewer.id, Role::Comment, owner.id)
        .await
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut config = Config::default();
    config.app.public_url = format!("http://{addr}");
    config.auth.dev_open_access = false;
    config.server.idle_unload_secs = 1;
    config.crdt.compact_op_threshold = 1;
    config.crdt.shallow_threshold_bytes = 128;
    let cookies = CookiePolicy::from_public_url(&config.app.public_url);
    let owner_jar = session(&store, cookies, owner.id).await;
    let reviewer_jar = session(&store, cookies, reviewer.id).await;
    let (router, hub) = build_app(config, store.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let path = format!("/api/v1/docs/{}", doc.id);
    let versions = format!("{path}/versions");
    let approvals = format!("{path}/approvals");
    let review_request = format!("{path}/review-request");
    let (mut writer, auth, loro) = handshake_ws_auth(addr, &doc.id.to_string(), &owner_jar).await;
    assert_eq!(auth.snapshot_epoch, 0);
    assert_eq!(auth.restore_epoch, 0);

    let forbidden = request(
        addr,
        &reviewer_jar,
        "POST",
        &versions,
        Some(json!({"label":"No edit access"})),
        403,
    )
    .await;
    assert_eq!(forbidden["code"], "FORBIDDEN");
    let invalid = request(
        addr,
        &owner_jar,
        "POST",
        &review_request,
        Some(json!({"reviewerIds":[reviewer.id, outsider.id]})),
        400,
    )
    .await;
    assert_eq!(invalid["code"], "INVALID_REVIEWER");
    let original_hash = paraph_core::frontiers_hash(&loro);
    let not_nominated = request(
        addr,
        &reviewer_jar,
        "POST",
        &approvals,
        Some(
            json!({"status":"approved","expectedFrontiersHash":paraph_core::frontiers_hash(&loro)}),
        ),
        403,
    )
    .await;
    assert_eq!(not_nominated["code"], "REVIEW_NOT_REQUESTED");
    assert!(request(addr, &owner_jar, "GET", &versions, None, 200)
        .await
        .as_array()
        .unwrap()
        .is_empty());

    edit(&mut writer, &loro, 0, 0, "The release is ready.").await;
    let auto_event = frame(&mut writer, |frame| frame.starts_with(&[MSG_DOC_EVENT, 0])).await;
    let auto_event: Value = serde_json::from_slice(&auto_event[2..]).unwrap();
    assert_eq!(auto_event["type"], "version.created");
    let auto = auto_event["data"]["versionId"].as_str().unwrap();
    let auto_path = format!("{versions}/{auto}");
    let detail = request(addr, &reviewer_jar, "GET", &auto_path, None, 200).await;
    assert_eq!(detail["kind"], "auto");
    assert_eq!(detail["versionNum"], 1);
    assert_eq!(
        detail["pmJson"]["content"][0]["content"][0]["text"],
        "The release is ready."
    );
    assert_eq!(detail["authorsSummary"][0]["name"], owner.display_name);
    assert_eq!(
        detail["markdown"].as_str().unwrap().trim(),
        format!("The release is ready.\n\n{UNTOUCHED}")
    );

    let anchor = anchor_comment(addr, &owner_jar, &path, &loro).await;
    let named = request(
        addr,
        &owner_jar,
        "POST",
        &versions,
        Some(json!({"label":"Review draft"})),
        201,
    )
    .await;
    assert_eq!(named["versionNum"], 2);
    assert_eq!(named["kind"], "manual");
    assert_eq!(named["label"], "Review draft");
    assert_eq!(named["createdBy"], owner.id.to_string());
    event(
        &mut writer,
        "version.created",
        json!({"id": doc.id, "versionId": named["id"]}),
    )
    .await;

    let requested = request(
        addr,
        &owner_jar,
        "POST",
        &review_request,
        Some(json!({"reviewerIds":[reviewer.id]})),
        200,
    )
    .await;
    assert_eq!(requested["reviewStatus"], "in_review");
    assert_eq!(requested["reviewers"][0]["status"], "pending");
    event(
        &mut writer,
        "approval.updated",
        json!({"id": doc.id, "reviewStatus": "in_review"}),
    )
    .await;

    let changes = request(
        addr,
        &reviewer_jar,
        "POST",
        &approvals,
        Some(json!({"status":"changes_requested","note":"Please clarify the date."})),
        200,
    )
    .await;
    assert_eq!(changes["reviewStatus"], "changes_requested");
    assert_eq!(changes["reviewers"][0]["note"], "Please clarify the date.");
    event(
        &mut writer,
        "approval.updated",
        json!({"id": doc.id, "reviewStatus": "changes_requested"}),
    )
    .await;

    for body in [
        json!({"status":"approved"}),
        json!({"status":"approved","expectedFrontiersHash":original_hash}),
    ] {
        assert_eq!(
            request(addr, &reviewer_jar, "POST", &approvals, Some(body), 409).await["code"],
            "FRONTIERS_CONFLICT"
        );
    }
    let approved = request(
        addr,
        &reviewer_jar,
        "POST",
        &approvals,
        Some(
            json!({"status":"approved","expectedFrontiersHash":paraph_core::frontiers_hash(&loro)}),
        ),
        200,
    )
    .await;
    assert_eq!(approved["reviewStatus"], "approved");
    assert_eq!(approved["freshness"], json!({"status":"fresh"}));
    let approval_ver = approved["reviewers"][0]["versionId"].as_str().unwrap();
    let approval = request(
        addr,
        &owner_jar,
        "GET",
        &format!("{versions}/{approval_ver}"),
        None,
        200,
    )
    .await;
    assert_eq!(approval["kind"], "approval");
    assert_eq!(approval["versionNum"], 3);
    event(
        &mut writer,
        "approval.updated",
        json!({"id": doc.id, "reviewStatus": "approved"}),
    )
    .await;

    edit(&mut writer, &loro, 0, 0, "The release is ready for Friday.").await;
    event(
        &mut writer,
        "approval.updated",
        json!({"id":doc.id,"reviewStatus":"approved_outdated"}),
    )
    .await;
    let outdated = request(addr, &reviewer_jar, "GET", &approvals, None, 200).await;
    assert_eq!(outdated["reviewStatus"], "approved_outdated");
    assert_eq!(outdated["freshness"]["status"], "outdated");
    assert!(outdated["freshness"]["editCount"].as_u64().unwrap() >= 1);
    let current_diff = request(
        addr,
        &reviewer_jar,
        "GET",
        &format!("{auto_path}/diff?compareTo=current"),
        None,
        200,
    )
    .await;
    let approval_diff = request(
        addr,
        &reviewer_jar,
        "GET",
        &format!("{approvals}/diff"),
        None,
        200,
    )
    .await;
    assert_eq!(approval_diff, current_diff);
    let added = current_diff[0]["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["op"] == "insert")
        .unwrap();
    assert!(added["text"].as_str().unwrap().contains("Friday"));
    assert_eq!(added["author"]["authorId"], format!("user:{}", owner.id));

    let expected_history = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let items = request(addr, &owner_jar, "GET", &versions, None, 200).await;
            if items.as_array().unwrap().len() == 4 {
                break items;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("wait for auto version");
    assert_eq!(expected_history[0]["versionNum"], 4);
    let latest = expected_history[0]["id"].as_str().unwrap();
    let history_diff_path = format!("{auto_path}/diff?compareTo={latest}");
    assert_eq!(
        request(addr, &reviewer_jar, "GET", &history_diff_path, None, 200).await,
        current_diff
    );

    writer.send_close().await;
    drop(writer);
    let shallow = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let stored = store.load_room_state(doc.id).await.unwrap();
            if stored.snapshot_epoch > 0 && hub.active_room_count() == 0 {
                break stored;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("idle room shallow compaction");
    assert_eq!(shallow.snapshot_epoch, 1);
    assert_eq!(store.count_doc_updates(doc.id).await.unwrap(), 0);
    assert!(LoroDoc::from_snapshot(&shallow.snapshot_blob)
        .unwrap()
        .is_shallow());
    assert_eq!(
        request(addr, &reviewer_jar, "GET", &history_diff_path, None, 200).await,
        current_diff
    );

    let ws_path = format!("{path}/ws");
    let mut clean = RawWsClient::connect(addr, &ws_path, Some(&owner_jar))
        .await
        .unwrap();
    let mut dirty = RawWsClient::connect(addr, &ws_path, Some(&owner_jar))
        .await
        .unwrap();
    let stale_vv = loro.oplog_vv().encode();
    clean
        .send_binary(&encode_sync_step1(0, 0, false, &stale_vv))
        .await;
    let reset = frame(&mut clean, |frame| {
        frame.starts_with(&[MSG_SYNC, SYNC_FULL_RESET])
    })
    .await;
    let epoch = u64::from_be_bytes(reset[2..10].try_into().unwrap());
    assert_eq!(epoch, 1);
    assert_eq!(u64::from_be_bytes(reset[10..18].try_into().unwrap()), 0);
    let client = LoroDoc::from_snapshot(&reset[18..]).unwrap();
    configure_loro_styles(&client);
    assert!(client.is_shallow());
    assert_eq!(
        markdown(&client).trim(),
        format!("The release is ready for Friday.\n\n{UNTOUCHED}")
    );
    let before_restore = client.oplog_vv();

    dirty
        .send_binary(&encode_sync_step1(0, 0, true, &stale_vv))
        .await;
    let error = expect_auth(&mut dirty, Some("ERR_EPOCH_STALE"), 0).await;
    assert!(error.reason.unwrap().contains("preserve local edits"));
    assert_eq!(error.snapshot_epoch, epoch);
    assert_eq!(
        error.baseline_markdown.as_deref().unwrap(),
        markdown(&client)
    );
    dirty.send_binary(&encode_sync_update(0, &[1])).await;
    let update_error = expect_auth(&mut dirty, Some("ERR_EPOCH_STALE"), 0).await;
    assert_eq!(update_error.baseline_markdown, error.baseline_markdown);
    dirty.send_close().await;
    assert_anchor(addr, &owner_jar, &path, &client, &anchor).await;

    let stale = client.fork();
    block_text(&stale, 0).insert(0, "stale").unwrap();
    let discarded = stale.export(ExportMode::updates(&before_restore)).unwrap();
    let restored = request(
        addr,
        &owner_jar,
        "POST",
        &format!("{auto_path}/restore"),
        None,
        201,
    )
    .await;
    assert_eq!(restored["kind"], "restore");
    assert_eq!(restored["versionNum"], 5);
    let update = frame(&mut clean, |frame| {
        frame.starts_with(&[MSG_SYNC, SYNC_EPOCH_UPDATE])
    })
    .await;
    client.import(&update[18..]).unwrap();
    assert!(client.oplog_vv() > before_restore);
    assert_eq!(
        markdown(&client).trim(),
        format!("The release is ready.\n\n{UNTOUCHED}")
    );
    clean
        .send_binary(&encode_sync_update(epoch, &discarded))
        .await;
    let restored_auth = expect_auth(&mut clean, None, 1).await;
    assert_eq!(restored_auth.snapshot_epoch, epoch);
    event(
        &mut clean,
        "version.created",
        json!({"id": doc.id, "versionId": restored["id"]}),
    )
    .await;

    expect_auth(&mut clean, Some("ERR_RESTORE_EPOCH"), 1).await;
    clean
        .send_binary(&encode_sync_step1(
            epoch,
            0,
            true,
            &client.oplog_vv().encode(),
        ))
        .await;
    let restore_error = expect_auth(&mut clean, Some("ERR_RESTORE_EPOCH"), 1).await;
    assert_eq!(restore_error.snapshot_epoch, epoch);
    assert_eq!(
        restore_error.baseline_markdown.as_deref().unwrap(),
        markdown(&client)
    );
    assert_anchor(addr, &owner_jar, &path, &client, &anchor).await;

    let persisted = store.load_room_state(doc.id).await.unwrap();
    assert_eq!(persisted.restore_epoch, 1);
    assert_eq!(persisted.snapshot_epoch, 1);
    assert_eq!(
        store
            .get_doc_content_md(doc.id)
            .await
            .unwrap()
            .unwrap()
            .trim(),
        format!("The release is ready.\n\n{UNTOUCHED}")
    );
    let history = request(addr, &reviewer_jar, "GET", &versions, None, 200).await;
    assert_eq!(
        &history.as_array().unwrap()[1..],
        expected_history.as_array().unwrap()
    );
    assert_eq!(
        request(addr, &reviewer_jar, "GET", &history_diff_path, None, 200).await,
        current_diff
    );

    let requested = request(
        addr,
        &owner_jar,
        "POST",
        &review_request,
        Some(json!({"reviewerIds":[reviewer.id, owner.id]})),
        200,
    )
    .await;
    assert_eq!(requested["reviewers"].as_array().unwrap().len(), 2);
    let approve = |jar| {
        request(
            addr,
            jar,
            "POST",
            &approvals,
            Some(
                json!({"status":"approved","expectedFrontiersHash":paraph_core::frontiers_hash(&client)}),
            ),
            200,
        )
    };
    assert_eq!(approve(&reviewer_jar).await["reviewStatus"], "in_review");
    edit(
        &mut clean,
        &client,
        epoch,
        1,
        "The release goes live on Monday.",
    )
    .await;
    expect_version(&mut clean).await;
    let split_approval = approve(&owner_jar).await;
    assert_eq!(split_approval["reviewStatus"], "approved_outdated");
    assert_eq!(split_approval["freshness"]["status"], "outdated");
    assert_eq!(
        request(addr, &owner_jar, "GET", &approvals, None, 200).await["freshness"],
        split_approval["freshness"]
    );
    let diff = request(
        addr,
        &owner_jar,
        "GET",
        &format!("{approvals}/diff"),
        None,
        200,
    )
    .await;
    assert_eq!(
        diff[0]["oldBlock"]["content"][0]["text"],
        "The release is ready."
    );
    assert_eq!(
        diff[0]["newBlock"]["content"][0]["text"],
        "The release goes live on Monday."
    );
    let final_approval = approve(&reviewer_jar).await;
    assert_eq!(final_approval["reviewStatus"], "approved");
    assert_eq!(final_approval["freshness"], json!({"status":"fresh"}));

    let pending = store
        .upsert_oidc_user("test", "pending", "pending@example.com", "Riley", None, 6)
        .await
        .unwrap();
    for user_id in [pending.id, outsider.id] {
        store
            .upsert_doc_member(doc.id, user_id, Role::Comment, owner.id)
            .await
            .unwrap();
    }
    let outsider_jar = session(&store, cookies, outsider.id).await;
    request(
        addr,
        &owner_jar,
        "POST",
        &review_request,
        Some(json!({"reviewerIds":[owner.id, reviewer.id, outsider.id, pending.id]})),
        200,
    )
    .await;
    assert_eq!(approve(&reviewer_jar).await["reviewStatus"], "in_review");
    edit(
        &mut clean,
        &client,
        epoch,
        1,
        "The release goes live on Tuesday.",
    )
    .await;
    expect_version(&mut clean).await;
    let changes = request(
        addr,
        &outsider_jar,
        "POST",
        &approvals,
        Some(json!({"status":"changes_requested"})),
        200,
    )
    .await;
    assert_eq!(changes["reviewStatus"], "changes_requested");
    assert_eq!(changes["freshness"]["status"], "outdated");

    let narrowed = request(
        addr,
        &owner_jar,
        "POST",
        &review_request,
        Some(json!({"reviewerIds":[owner.id]})),
        200,
    )
    .await;
    assert_eq!(narrowed["reviewStatus"], "in_review");
    assert!(narrowed["freshness"].is_null());
    assert_eq!(narrowed["reviewers"].as_array().unwrap().len(), 1);
    assert_eq!(narrowed["reviewers"][0]["reviewerId"], owner.id.to_string());
    assert_eq!(narrowed["reviewers"][0]["status"], "pending");
    assert_eq!(
        request(
            addr,
            &reviewer_jar,
            "POST",
            &approvals,
            Some(json!({"status":"approved","expectedFrontiersHash":paraph_core::frontiers_hash(&client)})),
            403
        )
        .await["code"],
        "REVIEW_NOT_REQUESTED"
    );

    let before_suggestion = client.oplog_vv();
    apply_raw_markdown_edit(
        &client,
        &format!("The release goes live on Wednesday.\n\n{UNTOUCHED}"),
        WriteMode::AsSuggestion {
            sug_id: "test-review".into(),
            now_ms: 1,
        },
        &VerifiedActor {
            actor_key: format!("user:{}", owner.id),
            display_name: owner.display_name.clone(),
            role: Role::Owner,
        },
    )
    .unwrap();
    clean
        .send_binary(&encode_epoch_update(
            epoch,
            1,
            &client
                .export(ExportMode::updates(&before_suggestion))
                .unwrap(),
        ))
        .await;
    expect_version(&mut clean).await;
    assert_eq!(approve(&owner_jar).await["reviewStatus"], "in_review");
    let before_resolution = client.oplog_vv();
    reject_suggestion(&client, "test-review").unwrap();
    clean
        .send_binary(&encode_epoch_update(
            epoch,
            1,
            &client
                .export(ExportMode::updates(&before_resolution))
                .unwrap(),
        ))
        .await;
    event(
        &mut clean,
        "approval.updated",
        json!({"id":doc.id,"reviewStatus":"approved_outdated"}),
    )
    .await;
    assert_eq!(
        store
            .get_doc_by_id(doc.id)
            .await
            .unwrap()
            .unwrap()
            .review_status,
        "approved_outdated"
    );

    let audit = store
        .list_audit_logs(&AuditLogQuery {
            actor_user_id: None,
            doc_id: Some(doc.id),
            ..Default::default()
        })
        .await
        .unwrap();
    for action in [
        "approval.requested",
        "approval.submitted",
        "version.restored",
    ] {
        assert!(
            audit.items.iter().any(|entry| entry.action == action),
            "missing {action}"
        );
    }

    clean.send_close().await;
    exercise_preserving_restore(
        &store,
        addr,
        (&owner_jar, owner.id),
        (&reviewer_jar, reviewer.id),
    )
    .await;
    hub.shutdown_all().await.unwrap();
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

async fn exercise_preserving_restore(
    store: &DbStore,
    addr: SocketAddr,
    (owner_jar, owner): (&CookieJar, Uuid),
    (editor_jar, editor): (&CookieJar, Uuid),
) {
    let doc = store
        .create_doc(CreateDocInput {
            owner_id: Some(owner),
            ..Default::default()
        })
        .await
        .unwrap();
    store
        .upsert_doc_member(doc.id, editor, Role::Edit, owner)
        .await
        .unwrap();
    let path = format!("/api/v1/docs/{}", doc.id);
    let versions = format!("{path}/versions");
    let (mut owner_ws, _, owner_doc) =
        handshake_ws_auth(addr, &doc.id.to_string(), owner_jar).await;
    edit(
        &mut owner_ws,
        &owner_doc,
        0,
        0,
        "Keep this sentence. Delete this sentence.",
    )
    .await;
    expect_version(&mut owner_ws).await;
    let anchor = anchor_comment(addr, owner_jar, &path, &owner_doc).await;
    let original = request(
        addr,
        owner_jar,
        "POST",
        &versions,
        Some(json!({"label":"Before deletion"})),
        201,
    )
    .await;
    let (mut editor_ws, _, editor_doc) =
        handshake_ws_auth(addr, &doc.id.to_string(), editor_jar).await;
    let vv = editor_doc.oplog_vv();
    let first = block_text(&editor_doc, 0);
    let keep = "Keep this sentence.".chars().count();
    first.delete(keep, first.len_unicode() - keep).unwrap();
    editor_doc.commit();
    editor_ws
        .send_binary(&encode_sync_update(
            0,
            &editor_doc.export(ExportMode::updates(&vv)).unwrap(),
        ))
        .await;
    expect_version(&mut editor_ws).await;
    let revised = request(
        addr,
        editor_jar,
        "POST",
        &versions,
        Some(json!({"label":"After deletion"})),
        201,
    )
    .await;
    let original_path = format!("{versions}/{}", original["id"].as_str().unwrap());
    let revised_id = revised["id"].as_str().unwrap();
    let diff = request(
        addr,
        owner_jar,
        "GET",
        &format!("{original_path}/diff?compareTo={revised_id}"),
        None,
        200,
    )
    .await;
    let deletion = diff[0]["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["op"] == "delete")
        .unwrap();
    assert!(deletion["text"]
        .as_str()
        .unwrap()
        .contains("Delete this sentence."));
    assert_eq!(deletion["author"]["authorId"], format!("user:{editor}"));

    request(
        addr,
        owner_jar,
        "POST",
        &format!("{original_path}/restore"),
        None,
        201,
    )
    .await;
    let update = frame(&mut editor_ws, |frame| {
        frame.starts_with(&[MSG_SYNC, SYNC_EPOCH_UPDATE])
    })
    .await;
    editor_doc.import(&update[18..]).unwrap();
    assert_eq!(
        block_text(&editor_doc, 0).to_string(),
        "Keep this sentence. Delete this sentence."
    );
    assert_anchor(addr, owner_jar, &path, &editor_doc, &anchor).await;
    let state = store.load_room_state(doc.id).await.unwrap();
    assert_eq!(state.snapshot_epoch, 0);
    assert_eq!(state.restore_epoch, 1);
    let vv = editor_doc.oplog_vv();
    children(&editor_doc).delete(0, 1).unwrap();
    editor_doc.commit();
    editor_ws
        .send_binary(&encode_epoch_update(
            0,
            1,
            &editor_doc.export(ExportMode::updates(&vv)).unwrap(),
        ))
        .await;
    expect_version(&mut editor_ws).await;
    let without_block = request(
        addr,
        owner_jar,
        "POST",
        &versions,
        Some(json!({"label":"Without the first block"})),
        201,
    )
    .await;
    assert_eq!(without_block["createdBy"], owner.to_string());
    let compare_to = without_block["id"].as_str().unwrap();
    let diff = request(
        addr,
        owner_jar,
        "GET",
        &format!("{original_path}/diff?compareTo={compare_to}"),
        None,
        200,
    )
    .await;
    let deleted_block = diff
        .as_array()
        .unwrap()
        .iter()
        .find(|block| block["newIndex"].is_null())
        .unwrap();
    let deletion = &deleted_block["segments"][0];
    assert_eq!(deletion["op"], "delete");
    assert_eq!(deletion["author"]["authorId"], format!("user:{editor}"));
    owner_ws.send_close().await;
    opposite_decisions(store, addr, owner, editor, owner_jar, editor_jar).await;
    concurrent_review(store, addr, owner, editor, owner_jar, editor_jar).await;
    editor_ws.send_close().await;
}

async fn opposite_decisions(
    store: &DbStore,
    addr: SocketAddr,
    owner: Uuid,
    editor: Uuid,
    first: &CookieJar,
    second: &CookieJar,
) {
    for (winner, loser, expected) in [
        ("accept", "reject", "axc"),
        ("reject", "accept", "abc"),
        ("accept_all", "reject_all", "axc"),
        ("reject_all", "accept_all", "abc"),
    ] {
        let doc = store
            .create_doc(CreateDocInput {
                owner_id: Some(owner),
                ..Default::default()
            })
            .await
            .unwrap();
        store
            .upsert_doc_member(doc.id, editor, Role::Edit, owner)
            .await
            .unwrap();
        let path = format!("/api/v1/docs/{}", doc.id);
        for (mode, markdown) in [("edit", "abc"), ("suggest", "axc")] {
            request(
                addr,
                first,
                "POST",
                &format!("{path}/import-markdown"),
                Some(json!({"mode":mode,"markdown":markdown})),
                200,
            )
            .await;
        }
        let (mut a, _, left) = handshake_ws_auth(addr, &doc.id.to_string(), first).await;
        let (mut b, _, right) = handshake_ws_auth(addr, &doc.id.to_string(), second).await;
        let resolve = format!("{path}/suggestions/resolve");
        let intent = |replica: &LoroDoc, action: &str| {
            let item = paraph_core::extract_open_suggestions(replica)
                .unwrap()
                .remove(0);
            if action.ends_with("_all") {
                json!({"action":action,"suggestions":[{"id":item.id,"revision":item.revision}]})
            } else {
                json!({"action":action,"suggestionId":item.id,"revision":item.revision})
            }
        };
        let first_request = intent(&left, winner);
        let second_request = intent(&right, loser);
        let saved = request(addr, first, "POST", &resolve, Some(first_request), 200).await;
        let conflict = request(addr, second, "POST", &resolve, Some(second_request), 409).await;
        assert_eq!(conflict["code"], "SUGGESTION_CONFLICT");
        for (ws, replica) in [(&mut a, &left), (&mut b, &right)] {
            let update = frame(ws, |f| f.starts_with(&[MSG_SYNC, 2])).await;
            replica.import(&update[10..]).unwrap();
            assert_eq!(markdown(replica).trim(), expected);
            assert_eq!(paraph_core::frontiers_hash(replica), saved["frontiersHash"]);
            ws.send_close().await;
        }
        let undone = request(
            addr,
            first,
            "POST",
            &resolve,
            Some(json!({"action":"undo","decisionId":saved["decisionId"]})),
            200,
        )
        .await;
        assert_eq!(undone["openSuggestionsCount"], 1);
    }
}

async fn receive_edit(peer: &mut RawWsClient, doc: &LoroDoc) {
    let bytes = frame(peer, |f| f.starts_with(&[MSG_SYNC, 2])).await;
    doc.import(&bytes[10..]).unwrap();
}

fn append(doc: &LoroDoc, block: usize, content: &str) -> Vec<u8> {
    let before = doc.oplog_vv();
    let text = block_text(doc, block);
    text.insert(text.len_unicode(), content).unwrap();
    doc.commit();
    encode_epoch_update(0, 0, &doc.export(ExportMode::updates(&before)).unwrap())
}

async fn concurrent_review(
    store: &DbStore,
    addr: SocketAddr,
    owner: Uuid,
    editor: Uuid,
    reviewer: &CookieJar,
    author: &CookieJar,
) {
    let doc = store
        .create_doc(CreateDocInput {
            owner_id: Some(owner),
            ..Default::default()
        })
        .await
        .unwrap();
    store
        .upsert_doc_member(doc.id, editor, Role::Edit, owner)
        .await
        .unwrap();
    let path = format!("/api/v1/docs/{}", doc.id);
    let resolve = format!("{path}/suggestions/resolve");
    let (mut a, _, left) = handshake_ws_auth(addr, &doc.id.to_string(), reviewer).await;
    let (mut b, _, right) = handshake_ws_auth(addr, &doc.id.to_string(), author).await;
    let actor = VerifiedActor {
        actor_key: format!("user:{editor}"),
        display_name: "Alex".into(),
        role: Role::Edit,
    };
    let suggest = |block, id: &str| {
        paraph_core::build_suggest_text_edit(
            &right,
            &block_text(&right, block).id(),
            0..0,
            "new ",
            &actor,
            id,
            &paraph_core::SuggestCoalesceContext::fresh(1000),
        )
        .unwrap();
    };
    let before = right.oplog_vv();
    let paragraphs: Vec<_> = (0..26)
        .map(|i| json!({"type":"paragraph","content":[{"type":"text","text":format!("line {i}")}]}))
        .collect();
    import_prosemirror_json(
        &right,
        &serde_json::to_vec(&json!({"type":"doc","content":paragraphs})).unwrap(),
    )
    .unwrap();
    for i in 0..23 {
        suggest(i, &format!("review-{i}"));
    }
    b.send_binary(&encode_epoch_update(
        0,
        0,
        &right.export(ExportMode::updates(&before)).unwrap(),
    ))
    .await;
    receive_edit(&mut a, &left).await;
    let seen = paraph_core::extract_open_suggestions(&left).unwrap();
    let listed = request(
        addr,
        reviewer,
        "GET",
        &format!("{path}/suggestions"),
        None,
        200,
    )
    .await;
    assert_eq!(listed["items"], json!(seen));
    let decision = |i: usize, action: &str| json!({"action":action,"suggestionId":seen[i].id,"revision":seen[i].revision});
    let mut last = Value::Null;
    for i in 0..20 {
        // The author types between rendering and each decision.
        b.send_binary(&append(&right, 25, ".")).await;
        receive_edit(&mut a, &left).await;
        // Hold the reviewer's own update until after the HTTP response.
        let delayed = (i == 0).then(|| append(&left, 24, " pending"));
        let action = if i % 2 == 0 { "accept" } else { "reject" };
        last = request(
            addr,
            reviewer,
            "POST",
            &resolve,
            Some(decision(i, action)),
            200,
        )
        .await;
        receive_edit(&mut a, &left).await;
        receive_edit(&mut b, &right).await;
        if let Some(bytes) = delayed {
            a.send_binary(&bytes).await;
            receive_edit(&mut b, &right).await;
        }
        assert_eq!(markdown(&left), markdown(&right));
        assert!(markdown(&right).contains("line 24 pending"));
        assert_eq!(
            block_text(&right, i).to_string().starts_with("new "),
            i % 2 == 0
        );
    }
    let undo = |result: &Value| json!({"action":"undo","decisionId":result["decisionId"]});
    request(addr, author, "POST", &resolve, Some(undo(&last)), 409).await;
    for (step, count) in [(" undo", 4), (" redo", 3)] {
        b.send_binary(&append(&right, 25, step)).await;
        receive_edit(&mut a, &left).await;
        last = request(addr, reviewer, "POST", &resolve, Some(undo(&last)), 200).await;
        for (ws, replica) in [(&mut a, &left), (&mut b, &right)] {
            receive_edit(ws, replica).await;
            assert_eq!(
                paraph_core::extract_open_suggestions(replica)
                    .unwrap()
                    .len(),
                count
            );
            assert!(block_text(replica, 25).to_string().ends_with(step));
        }
        assert_eq!(markdown(&left), markdown(&right));
    }

    let before = right.oplog_vv();
    block_text(&right, 20).insert(1, "changed").unwrap();
    right.commit();
    suggest(23, "arrived");
    b.send_binary(&encode_epoch_update(
        0,
        0,
        &right.export(ExportMode::updates(&before)).unwrap(),
    ))
    .await;
    receive_edit(&mut a, &left).await;
    let hash = paraph_core::frontiers_hash(&left);
    request(
        addr,
        reviewer,
        "POST",
        &resolve,
        Some(decision(20, "accept")),
        409,
    )
    .await;
    let report = request(
        addr,
        reviewer,
        "GET",
        &format!("{path}/approvals"),
        None,
        200,
    )
    .await;
    assert_eq!(report["frontiersHash"], hash);
    let proposals: Vec<_> = seen[20..]
        .iter()
        .map(|s| json!({"id":s.id,"revision":s.revision}))
        .collect();
    let saved = request(
        addr,
        reviewer,
        "POST",
        &resolve,
        Some(json!({"action":"accept_all","suggestions":proposals})),
        200,
    )
    .await;
    assert_eq!(saved["outcome"]["resolutions"].as_array().unwrap().len(), 2);
    assert_eq!(saved["outcome"]["skipped"].as_array().unwrap().len(), 2);
    for (ws, replica) in [(&mut a, &left), (&mut b, &right)] {
        receive_edit(ws, replica).await;
        let open = paraph_core::extract_open_suggestions(replica).unwrap();
        assert_eq!(
            open.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["review-20", "arrived"]
        );
    }
    // Changing the accepted range itself makes an inverse ambiguous.
    let before = right.oplog_vv();
    block_text(&right, 21).delete(1, 1).unwrap();
    right.commit();
    b.send_binary(&encode_epoch_update(
        0,
        0,
        &right.export(ExportMode::updates(&before)).unwrap(),
    ))
    .await;
    receive_edit(&mut a, &left).await;
    request(addr, reviewer, "POST", &resolve, Some(undo(&saved)), 409).await;
    a.send_close().await;
    b.send_close().await;
}
