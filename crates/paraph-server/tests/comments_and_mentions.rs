mod support;

use std::net::SocketAddr;

use argon2::password_hash::Encoding;
use loro::cursor::Side;
use loro::{Container, ExportMode, ValueOrContainer};
use paraph_core::Role;
use paraph_server::auth::cookies::CookiePolicy;
use paraph_server::auth::tokens::{generate_cap_grant_token, generate_session_token, sha256_bytes};
use paraph_server::rooms::protocol::{encode_sync_update, MSG_DOC_EVENT, MSG_SYNC, SYNC_UPDATE};
use paraph_server::store::{AuditLogQuery, CreateDocInput, CreateShareLinkInput};
use paraph_server::{build_app, Config, DbStore};
use serde_json::{json, Value};
use time::{Duration, OffsetDateTime};
use tokio::net::TcpListener;
use uuid::Uuid;

use support::{
    handshake_ws_auth, http_req, CookieJar, EphemeralPostgres, EphemeralSqlite, RawWsClient,
};

#[tokio::test]
async fn sqlite_comments_and_mentions() {
    let db = EphemeralSqlite::create();
    exercise(db.url()).await;
}

#[tokio::test]
async fn postgres_comments_and_mentions() {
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
            OffsetDateTime::now_utc() + Duration::days(1),
        )
        .await
        .unwrap();
    let mut jar = CookieJar::default();
    let name = cookies.session_cookie_name();
    jar.absorb_set_cookies(&[format!("{name}={token}")]);
    assert!(jar.get(name).is_some());
    jar
}

async fn guest(store: &DbStore, cookies: CookiePolicy, doc_id: Uuid, link_id: Uuid) -> CookieJar {
    let token = generate_cap_grant_token();
    let anon_id = Uuid::now_v7().simple().to_string();
    store
        .redeem_share_link_and_mint_grant(link_id, &sha256_bytes(&token), &anon_id, 1)
        .await
        .unwrap()
        .expect("mint guest grant");
    let mut jar = CookieJar::default();
    jar.absorb_set_cookies(&[format!("{}={token}", cookies.cap_cookie_name(doc_id))]);
    jar
}

async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    jar: &CookieJar,
    body: Option<Value>,
    status: u16,
) -> Value {
    let response = http_req(addr, method, path, Some(&mut jar.clone()), body.as_ref()).await;
    assert_eq!(
        response.status,
        status,
        "{method} {path}: {}",
        response.text()
    );
    assert!(response
        .header("content-type")
        .unwrap()
        .starts_with("application/json"));
    let value = response.json();
    value[if status < 400 { "data" } else { "error" }].clone()
}

async fn expect_event(peer: &mut RawWsClient, kind: &str, comment: &Value) {
    loop {
        let frame = peer.recv_binary().await;
        if frame[0] == MSG_DOC_EVENT {
            assert_eq!(frame[1], 0);
            assert_eq!(
                serde_json::from_slice::<Value>(&frame[2..]).unwrap(),
                json!({ "type": kind, "data": { "comment": comment } })
            );
            return;
        }
    }
}

fn base64(input: &[u8]) -> String {
    let mut output = vec![0; Encoding::B64.encoded_len(input)];
    Encoding::B64.encode(input, &mut output).unwrap().to_owned()
}

async fn exercise(db_url: &str) {
    let store = DbStore::connect(db_url).await.unwrap();
    let owner = store
        .upsert_oidc_user(
            "test",
            "owner",
            "briar.private@example.com",
            "Z Owner",
            None,
            5,
        )
        .await
        .unwrap();
    let commenter = store
        .upsert_oidc_user(
            "test",
            "commenter",
            "commenter@example.com",
            "M Commenter",
            Some("https://example.com/avatar.png"),
            3,
        )
        .await
        .unwrap();
    let viewer = store
        .upsert_oidc_user("test", "viewer", "viewer@example.com", "V Viewer", None, 2)
        .await
        .unwrap();
    let outsider = store
        .upsert_oidc_user(
            "test",
            "workspace",
            "workspace@example.com",
            "A Workspace",
            None,
            1,
        )
        .await
        .unwrap();
    let admin = store
        .upsert_local_admin("admin@example.com", "Admin", "unused", 1)
        .await
        .unwrap();
    let doc = store
        .create_doc(CreateDocInput {
            owner_id: Some(owner.id),
            ..Default::default()
        })
        .await
        .unwrap();
    for (user_id, role) in [
        (viewer.id, Role::View),
        (commenter.id, Role::Comment),
        (admin.id, Role::Comment),
    ] {
        store
            .upsert_doc_member(doc.id, user_id, role, owner.id)
            .await
            .unwrap();
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut config = Config::default();
    config.app.public_url = format!("http://{addr}");
    let cookies = CookiePolicy::from_public_url(&config.app.public_url);
    let owner_jar = session(&store, cookies, owner.id).await;
    let commenter_jar = session(&store, cookies, commenter.id).await;
    let viewer_jar = session(&store, cookies, viewer.id).await;
    let admin_jar = session(&store, cookies, admin.id).await;
    let (app, hub) = build_app(config, store.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let doc_path = format!("/api/v1/docs/{}", doc.id);
    let comments = format!("{doc_path}/comments");
    let mentions = format!("{doc_path}/mentions");
    let empty = request(addr, "GET", &comments, &viewer_jar, None, 200).await;
    assert_eq!(
        empty,
        json!({ "comments": [], "openCount": 0, "resolvedCount": 0 })
    );

    let (mut peer, peer_access, _) =
        handshake_ws_auth(addr, &doc.id.to_string(), &viewer_jar).await;
    assert_eq!(peer_access.role, Role::View);
    let (mut editor, editor_access, loro_doc) =
        handshake_ws_auth(addr, &doc.id.to_string(), &owner_jar).await;
    let previous = loro_doc.oplog_vv();
    let Some(ValueOrContainer::Container(Container::List(blocks))) =
        loro_doc.get_map("doc").get("children")
    else {
        panic!("missing document blocks");
    };
    let Some(ValueOrContainer::Container(Container::Map(block))) = blocks.get(0) else {
        panic!("missing paragraph");
    };
    let Some(ValueOrContainer::Container(Container::List(children))) = block.get("children") else {
        panic!("missing paragraph children");
    };
    let Some(ValueOrContainer::Container(Container::Text(text))) = children.get(0) else {
        panic!("missing text");
    };
    text.insert(0, "one 🐈 two three").unwrap();
    loro_doc.commit();
    let update = loro_doc.export(ExportMode::updates(&previous)).unwrap();
    editor
        .send_binary(&encode_sync_update(editor_access.snapshot_epoch, &update))
        .await;
    loop {
        let frame = peer.recv_binary().await;
        if frame[..2] == [MSG_SYNC, SYNC_UPDATE] {
            assert_eq!(&frame[10..], update);
            break;
        }
    }
    let start = text.get_cursor(4, Side::Right).unwrap();
    let end = text.get_cursor(9, Side::Left).unwrap();
    let invalid_cursors = ["*invalid*", "AAAA", &"A".repeat(688)];
    for cursor in invalid_cursors {
        let error = request(
            addr,
            "POST",
            &comments,
            &commenter_jar,
            Some(json!({ "bodyMd": "Bad anchor", "startCursor": cursor })),
            400,
        )
        .await;
        assert_eq!(error["code"], "INVALID_COMMENT_CURSOR");
    }
    let initial = json!({
        "bodyMd": "  Check this  ",
        "quotedText": "🐈 two",
        "startCursor": base64(&start.encode()),
        "endCursor": base64(&end.encode()),
        "startContainerId": start.container.to_string(),
        "suggestionId": "example-suggestion",
    });
    request(
        addr,
        "POST",
        &comments,
        &viewer_jar,
        Some(initial.clone()),
        403,
    )
    .await;
    let created = request(addr, "POST", &comments, &commenter_jar, Some(initial), 201).await;
    let root = &created["comment"];
    let comment_id = root["id"].as_str().unwrap();
    let root_message_id = root["messages"][0]["id"].as_str().unwrap();
    assert_eq!(root["quotedText"], "🐈 two");
    assert_eq!(root["endContainerId"], end.container.to_string());
    assert_eq!(root["suggestionId"], "example-suggestion");
    assert_eq!(root["messages"][0]["bodyMd"], "Check this");
    assert_eq!(root["messages"][0]["displayName"], commenter.display_name);
    assert_eq!(
        root["messages"][0]["avatarUrl"],
        json!(commenter.avatar_url)
    );
    assert_eq!(root["messages"][0]["colorIndex"], commenter.color_index);
    expect_event(&mut peer, "comment.upserted", root).await;
    assert_eq!(
        store
            .get_doc_by_id(doc.id)
            .await
            .unwrap()
            .unwrap()
            .open_comments_count,
        1
    );

    let thread_path = format!("{comments}/{comment_id}");
    let anchor_path = format!("{thread_path}/anchor");
    let orphan = json!({ "anchorOrphaned": true });
    request(
        addr,
        "PATCH",
        &anchor_path,
        &commenter_jar,
        Some(orphan.clone()),
        403,
    )
    .await;
    let anchor = json!({
        "startCursor": base64(&text.get_cursor(0, Side::Right).unwrap().encode()),
        "endCursor": base64(&end.encode()),
        "endContainerId": end.container.to_string(),
        "anchorOrphaned": false,
    });
    let invalid = request(
        addr,
        "PATCH",
        &anchor_path,
        &owner_jar,
        Some(json!({ "startCursor": "AAAA", "endCursor": anchor["endCursor"] })),
        400,
    )
    .await;
    assert_eq!(invalid["code"], "INVALID_COMMENT_CURSOR");
    let members = format!("{doc_path}/members");
    let grant = json!({ "userId": outsider.id, "role": "comment", "ifMissing": true });
    request(
        addr,
        "POST",
        &members,
        &commenter_jar,
        Some(grant.clone()),
        403,
    )
    .await;
    let original = request(
        addr,
        "POST",
        &members,
        &owner_jar,
        Some(json!({ "userId": outsider.id, "role": "edit" })),
        201,
    )
    .await;
    let existing = request(addr, "POST", &members, &owner_jar, Some(grant.clone()), 201).await;
    assert_eq!(existing, original);
    let existing_owner = request(
        addr,
        "POST",
        &members,
        &owner_jar,
        Some(json!({ "userId": owner.id, "role": "comment", "ifMissing": true })),
        201,
    )
    .await;
    assert_eq!(existing_owner["role"], "owner");
    assert_eq!(existing_owner["isOwner"], true);
    let editor_jar = session(&store, cookies, outsider.id).await;
    let orphaned = request(
        addr,
        "PATCH",
        &anchor_path,
        &editor_jar,
        Some(orphan.clone()),
        200,
    )
    .await;
    let orphaned = &orphaned["comment"];
    assert_eq!(orphaned["anchorOrphaned"], true);
    for field in [
        "startCursor",
        "endCursor",
        "startContainerId",
        "endContainerId",
        "quotedText",
    ] {
        assert_eq!(
            orphaned[field], root[field],
            "{field} changed when the anchor was orphaned"
        );
    }
    expect_event(&mut peer, "comment.upserted", orphaned).await;
    let repeated = request(addr, "PATCH", &anchor_path, &editor_jar, Some(orphan), 200).await;
    assert_eq!(&repeated["comment"], orphaned);
    let refreshed = request(
        addr,
        "PATCH",
        &anchor_path,
        &editor_jar,
        Some(anchor.clone()),
        200,
    )
    .await;
    assert_eq!(
        refreshed["comment"]["startContainerId"],
        start.container.to_string()
    );
    assert_eq!(
        refreshed["comment"]["startCursor"]
            .as_str()
            .unwrap()
            .trim_end_matches('='),
        anchor["startCursor"]
    );
    assert_ne!(refreshed["comment"]["startCursor"], orphaned["startCursor"]);
    assert_eq!(refreshed["comment"]["quotedText"], root["quotedText"]);
    assert_eq!(refreshed["comment"]["anchorOrphaned"], false);
    expect_event(&mut peer, "comment.upserted", &refreshed["comment"]).await;
    assert_eq!(
        request(addr, "GET", &comments, &viewer_jar, None, 200).await["comments"][0],
        refreshed["comment"]
    );
    store.remove_doc_member(doc.id, outsider.id).await.unwrap();

    let reply_path = format!("{thread_path}/messages");
    let resolve = format!("{thread_path}/resolve");
    let reopen = format!("{thread_path}/reopen");
    let root_path = format!("{reply_path}/{root_message_id}");
    for path in [&reply_path, &resolve, &reopen] {
        request(
            addr,
            "POST",
            path,
            &viewer_jar,
            Some(json!({ "bodyMd": "Forbidden" })),
            403,
        )
        .await;
    }
    request(addr, "GET", &mentions, &viewer_jar, None, 403).await;
    let mention = format!("@[Owner](user:{})", owner.id);
    let body = format!(
        "{mention} @[Missing](user:{}) @[Invalid](user:bad) {mention}",
        Uuid::now_v7()
    );
    let replied = request(
        addr,
        "POST",
        &reply_path,
        &commenter_jar,
        Some(json!({ "bodyMd": body })),
        201,
    )
    .await;
    let reply = &replied["comment"]["messages"][1];
    assert_eq!(reply["mentions"], json!([owner.id]));
    assert_eq!(replied["comment"]["messages"][0]["id"], root_message_id);
    expect_event(&mut peer, "comment.upserted", &replied["comment"]).await;
    let reply_message_path = format!("{reply_path}/{}", reply["id"].as_str().unwrap());

    store
        .update_doc_member_role(doc.id, commenter.id, Role::View)
        .await
        .unwrap();
    request(
        addr,
        "PATCH",
        &reply_message_path,
        &commenter_jar,
        Some(json!({"bodyMd": "Forbidden"})),
        403,
    )
    .await;
    request(
        addr,
        "DELETE",
        &reply_message_path,
        &commenter_jar,
        None,
        403,
    )
    .await;
    store
        .update_doc_member_role(doc.id, commenter.id, Role::Comment)
        .await
        .unwrap();

    let edited = request(
        addr,
        "PATCH",
        &reply_message_path,
        &commenter_jar,
        Some(json!({ "bodyMd": "My edit" })),
        200,
    )
    .await;
    assert_eq!(edited["comment"]["messages"][1]["mentions"], json!([]));
    assert!(edited["comment"]["messages"][1]["editedAt"].is_string());
    expect_event(&mut peer, "comment.upserted", &edited["comment"]).await;
    let removed = request(
        addr,
        "DELETE",
        &reply_message_path,
        &commenter_jar,
        None,
        200,
    )
    .await;
    assert_eq!(removed["comment"]["messages"].as_array().unwrap().len(), 1);
    expect_event(&mut peer, "comment.upserted", &removed["comment"]).await;

    let replied = request(
        addr,
        "POST",
        &reply_path,
        &owner_jar,
        Some(json!({ "bodyMd": "Owner reply" })),
        201,
    )
    .await;
    expect_event(&mut peer, "comment.upserted", &replied["comment"]).await;
    let owner_reply_id = replied["comment"]["messages"][1]["id"].as_str().unwrap();
    let owner_reply_path = format!("{reply_path}/{owner_reply_id}");
    let edit = json!({ "bodyMd": "Moderated" });
    request(
        addr,
        "PATCH",
        &owner_reply_path,
        &commenter_jar,
        Some(edit.clone()),
        403,
    )
    .await;
    request(addr, "DELETE", &owner_reply_path, &commenter_jar, None, 403).await;
    let admin_edit = request(
        addr,
        "PATCH",
        &owner_reply_path,
        &admin_jar,
        Some(edit.clone()),
        200,
    )
    .await;
    expect_event(&mut peer, "comment.upserted", &admin_edit["comment"]).await;
    let owner_edit = request(addr, "PATCH", &root_path, &owner_jar, Some(edit), 200).await;
    expect_event(&mut peer, "comment.upserted", &owner_edit["comment"]).await;
    let cannot_delete = request(addr, "DELETE", &root_path, &owner_jar, None, 400).await;
    assert_eq!(cannot_delete["code"], "CANNOT_DELETE_ROOT_MESSAGE");

    let workspace = request(addr, "GET", &mentions, &commenter_jar, None, 200).await;
    assert!(workspace["items"][0]["isCollaborator"].as_bool().unwrap());
    assert_eq!(
        workspace["items"].as_array().unwrap().last().unwrap()["userId"],
        json!(outsider.id)
    );
    let link = store
        .create_share_link(CreateShareLinkInput {
            doc_id: doc.id,
            label: "Guests".into(),
            token_hash: vec![1; 32],
            role: Role::Comment,
            require_login: false,
            password_hash: None,
            expires_at: None,
            max_uses: None,
            created_by: owner.id,
        })
        .await
        .unwrap();
    let guest_jar = guest(&store, cookies, doc.id, link.id).await;
    let mut admin_with_link = admin_jar.clone();
    admin_with_link.cookies.extend(guest_jar.cookies.clone());
    store.remove_doc_member(doc.id, admin.id).await.unwrap();
    let admin_access = request(addr, "GET", &doc_path, &admin_with_link, None, 200).await;
    assert_eq!(admin_access["effectiveRole"], "comment");
    request(addr, "POST", &members, &admin_with_link, Some(grant), 403).await;
    store
        .upsert_doc_member(doc.id, admin.id, Role::Comment, owner.id)
        .await
        .unwrap();
    let other_guest = guest(&store, cookies, doc.id, link.id).await;
    let visible = request(addr, "GET", &mentions, &guest_jar, None, 200).await;
    assert_eq!(visible["items"].as_array().unwrap().len(), 4);
    assert!(visible["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|user| user["isCollaborator"] == true));
    for query in ["%40", "briar.private", "example.com", "workspace"] {
        assert_eq!(
            request(
                addr,
                "GET",
                &format!("{mentions}?q={query}"),
                &guest_jar,
                None,
                200
            )
            .await,
            json!({"items":[],"teams":[]}),
            "guest search matched {query}"
        );
    }
    for query in ["Z%20Own".into(), owner.id.to_string()] {
        let found = request(
            addr,
            "GET",
            &format!("{mentions}?q={query}"),
            &guest_jar,
            None,
            200,
        )
        .await;
        assert_eq!(found["items"].as_array().unwrap().len(), 1);
        assert_eq!(found["items"][0]["userId"], json!(owner.id));
    }
    let signed_in = request(
        addr,
        "GET",
        &format!("{mentions}?q=briar.private"),
        &commenter_jar,
        None,
        200,
    )
    .await;
    assert_eq!(signed_in["items"][0]["userId"], json!(owner.id));

    let guest_reply = request(
        addr,
        "POST",
        &reply_path,
        &guest_jar,
        Some(json!({ "bodyMd": format!(
            "@[Workspace](user:{}) @[Braced](user:{}) @[URN](user:{}) @[Simple](user:{})",
            outsider.id, owner.id.braced(), owner.id.urn(), owner.id.simple(),
        ) })),
        201,
    )
    .await;
    expect_event(&mut peer, "comment.upserted", &guest_reply["comment"]).await;
    assert_eq!(guest_reply["comment"]["messages"][2]["mentions"], json!([]));
    let guest_id = guest_reply["comment"]["messages"][2]["id"]
        .as_str()
        .unwrap();
    let guest_path = format!("{reply_path}/{guest_id}");
    request(addr, "DELETE", &guest_path, &other_guest, None, 403).await;
    let guest_edit = request(
        addr,
        "PATCH",
        &guest_path,
        &guest_jar,
        Some(json!({"bodyMd": format!(
            "@[Workspace](user:{}) @[Owner](user:{}) @[Member](user:{})",
            outsider.id, owner.id, commenter.id,
        )})),
        200,
    )
    .await;
    assert_eq!(
        guest_edit["comment"]["messages"][2]["mentions"],
        json!([owner.id, commenter.id])
    );
    let persisted = request(addr, "GET", &comments, &guest_jar, None, 200).await;
    assert_eq!(
        persisted["comments"][0]["messages"][2]["mentions"],
        json!([owner.id, commenter.id])
    );
    expect_event(&mut peer, "comment.upserted", &guest_edit["comment"]).await;
    let owner_deleted = request(addr, "DELETE", &guest_path, &owner_jar, None, 200).await;
    expect_event(&mut peer, "comment.upserted", &owner_deleted["comment"]).await;

    let (resolved, retry) = tokio::join!(
        request(addr, "POST", &resolve, &commenter_jar, None, 200),
        request(addr, "POST", &resolve, &commenter_jar, None, 200),
    );
    assert_eq!(resolved, retry);
    assert_eq!(resolved["comment"]["status"], "resolved");
    expect_event(&mut peer, "comment.resolved", &resolved["comment"]).await;
    assert_eq!(
        store
            .get_doc_by_id(doc.id)
            .await
            .unwrap()
            .unwrap()
            .open_comments_count,
        0
    );
    let filtered = request(
        addr,
        "GET",
        &format!("{comments}?status=open"),
        &viewer_jar,
        None,
        200,
    )
    .await;
    assert_eq!(
        filtered,
        json!({ "comments": [], "openCount": 0, "resolvedCount": 1 })
    );
    let reopened = request(addr, "POST", &reopen, &commenter_jar, None, 200).await;
    assert_eq!(reopened["comment"]["status"], "open");
    assert_eq!(reopened["comment"]["resolvedAt"], Value::Null);
    expect_event(&mut peer, "comment.reopened", &reopened["comment"]).await;
    request(addr, "POST", &reopen, &commenter_jar, None, 200).await;
    assert_eq!(
        store
            .get_doc_by_id(doc.id)
            .await
            .unwrap()
            .unwrap()
            .open_comments_count,
        1
    );
    let list = request(addr, "GET", &comments, &viewer_jar, None, 200).await;
    assert_eq!(list["comments"], json!([reopened["comment"]]));

    // A thread belongs to one document. Another document's path cannot reach it, even for a
    // user who owns both documents.
    let other = store
        .create_doc(CreateDocInput {
            owner_id: Some(owner.id),
            ..Default::default()
        })
        .await
        .unwrap();
    let foreign = format!("/api/v1/docs/{}/comments/{comment_id}", other.id);
    let foreign_message = format!("{foreign}/messages/{owner_reply_id}");
    let wrong_doc = json!({ "bodyMd": "Wrong document" });
    for (method, path, payload) in [
        (
            "POST",
            format!("{foreign}/messages"),
            Some(wrong_doc.clone()),
        ),
        ("POST", format!("{foreign}/resolve"), None),
        ("POST", format!("{foreign}/reopen"), None),
        ("PATCH", format!("{foreign}/anchor"), Some(anchor.clone())),
        ("PATCH", foreign_message.clone(), Some(wrong_doc)),
        ("DELETE", foreign_message, None),
    ] {
        let error = request(addr, method, &path, &owner_jar, payload, 404).await;
        assert_eq!(error["code"], "COMMENT_NOT_FOUND", "{method} {path}");
    }
    assert_eq!(
        request(addr, "GET", &comments, &viewer_jar, None, 200).await,
        list
    );

    request(addr, "DELETE", &doc_path, &owner_jar, None, 200).await;
    for path in [&comments, &reply_path, &resolve, &reopen] {
        let error = request(
            addr,
            "POST",
            path,
            &commenter_jar,
            Some(json!({"bodyMd": "Trashed"})),
            410,
        )
        .await;
        assert_eq!(error["code"], "DOC_TRASHED");
    }
    request(
        addr,
        "PATCH",
        &root_path,
        &owner_jar,
        Some(json!({"bodyMd": "Trashed"})),
        410,
    )
    .await;
    request(addr, "PATCH", &anchor_path, &owner_jar, Some(anchor), 410).await;
    request(addr, "DELETE", &root_path, &owner_jar, None, 410).await;
    request(
        addr,
        "POST",
        &reply_path,
        &guest_jar,
        Some(json!({"bodyMd": "Trashed"})),
        410,
    )
    .await;
    assert!(matches!(
        store
            .mutate_comment(
                doc.id,
                &paraph_server::store::comments::CommentActor {
                    token_id: None,
                    user_id: Some(owner.id),
                    link_id: None,
                    anon_id: None,
                    display_name: &owner.display_name,
                    can_moderate: true,
                },
                paraph_server::store::comments::CommentMutation::SetStatus {
                    comment_id: comment_id.parse().unwrap(),
                    status: paraph_server::store::comments::CommentStatus::Resolved,
                },
            )
            .await,
        Err(paraph_server::error::ServerError::DocTrashed(_))
    ));
    assert_eq!(
        store
            .get_doc_by_id(doc.id)
            .await
            .unwrap()
            .unwrap()
            .open_comments_count,
        1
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
        "comment.create",
        "comment.reply",
        "comment.edit",
        "comment.delete",
        "comment.resolve",
        "comment.reopen",
        "comment.reanchor",
    ] {
        assert!(
            audit.items.iter().any(|entry| entry.action == action
                && entry.metadata == json!({ "commentId": comment_id })),
            "missing audit event {action}"
        );
    }
    for (action, count) in [
        ("comment.resolve", 1),
        ("comment.reopen", 1),
        ("comment.reanchor", 2),
        ("acl.member_upsert", 1),
    ] {
        assert_eq!(
            audit
                .items
                .iter()
                .filter(|entry| entry.action == action)
                .count(),
            count,
            "{action}"
        );
    }
    drop(peer);
    editor.send_close().await;
    drop(editor);
    hub.shutdown_all().await.unwrap();
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}
