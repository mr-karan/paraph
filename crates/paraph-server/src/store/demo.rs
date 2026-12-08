use super::approvals::{ApprovalWrite, ReviewDecision, ReviewDocument};
use super::comments::{CommentActor, CommentAnchor, CommentBody, CommentMutation, NewComment};
use super::teams::{TeamChange, TeamInput};
use super::versions::{NewVersion, VersionContent, VersionKind};
use super::*;
use loro::{Container, ValueOrContainer};
use paraph_core::{apply_raw_markdown_edit, VerifiedActor, WriteMode, CHILDREN_KEY, ROOT_DOC_KEY};

const TEAM: &str = "river-street";
const PEOPLE: [&str; 5] = [
    "Maya Ferreira",
    "Priya Nair",
    "Samir Okafor",
    "Elena Rostova",
    "Jonas Lind",
];

struct Document {
    slug: &'static str,
    title: &'static str,
    tag: &'static str,
    body: &'static str,
}
macro_rules! document {
    ($slug:literal, $title:literal, $tag:literal) => {
        Document {
            slug: $slug,
            title: $title,
            tag: $tag,
            body: include_str!(concat!("demo/", $slug, ".md")),
        }
    };
}
const DOCUMENTS: [Document; 5] = [
    document!("queue-rfc", "RFC: One digest per depot", "decision"),
    document!("launch-plan", "River Street launch plan", "pilot"),
    document!("field-notes", "Night shift meeting notes", "fieldwork"),
    document!(
        "dispatch-runbook",
        "Dispatch recovery runbook",
        "operations"
    ),
    document!("queue-model", "Depot queue model", "design"),
];

fn actor(user: &UserRecord, role: Role) -> VerifiedActor {
    crate::auth::user_actor(user, None, role)
}

impl DbStore {
    pub(crate) async fn database_bytes(&self) -> Result<u64, ServerError> {
        let bytes: i64 =
            match self {
                Self::Sqlite(db) => sqlx::query_scalar(
                    "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()",
                )
                .fetch_one(&db.read_pool)
                .await,
                Self::Postgres(db) => {
                    sqlx::query_scalar("SELECT pg_database_size(current_database())")
                        .fetch_one(&db.pool)
                        .await
                }
            }
            .map_err(versions::history_error("measure demo database"))?;
        Ok(bytes as u64)
    }

    pub(crate) async fn create_demo_guest(&self) -> Result<UserRecord, ServerError> {
        const BIRDS: [&str; 16] = [
            "Heron", "Finch", "Wren", "Swift", "Pipit", "Kestrel", "Owl", "Robin", "Tern", "Lark",
            "Plover", "Sparrow", "Falcon", "Crane", "Ibis", "Raven",
        ];
        let random = rand::random::<u8>();
        let name = format!("Guest {}", BIRDS[usize::from(random % 16)]);
        self.demo_user(&name, i16::from((random / 16) % 8), true)
            .await
    }

    async fn demo_user(
        &self,
        name: &str,
        color: i16,
        join: bool,
    ) -> Result<UserRecord, ServerError> {
        let user = Uuid::now_v7();
        let email = format!("{user}@demo.invalid");
        database!(self, write_pool, |pool, id, _now| {
            let mut tx = pool.begin().await.map_err(team_db_error)?;
            sqlx::query(
                "INSERT INTO users(id,email,display_name,color_index) VALUES ($1,$2,$3,$4)",
            )
            .bind(id(user))
            .bind(&email)
            .bind(name)
            .bind(color)
            .execute(&mut *tx)
            .await
            .map_err(team_db_error)?;
            if join {
                let result = sqlx::query("INSERT INTO team_members(team_id,user_id,role,source) SELECT id,$1,'member','manual' FROM teams WHERE slug=$2")
                    .bind(id(user)).bind(TEAM).execute(&mut *tx).await.map_err(team_db_error)?;
                if result.rows_affected() != 1 {
                    return Err(ServerError::Storage("demo team missing".into()));
                }
            }
            tx.commit().await.map_err(team_db_error)?;
        });
        self.get_user_by_id(user).await?.ok_or_else(teams::missing)
    }

    pub(crate) async fn seed_demo_workspace(&self) -> Result<(), ServerError> {
        let mut people = Vec::new();
        for (i, name) in PEOPLE.iter().enumerate() {
            people.push(self.demo_user(name, (i % 8) as i16, false).await?);
        }
        let owner = &people[0];
        let reviewer = &people[1];
        let team = self
            .save_team(
                owner.id,
                None,
                TeamInput {
                    name: Some("River Street dispatch".into()),
                    slug: Some(TEAM.into()),
                    ..Default::default()
                },
            )
            .await?;
        for person in &people {
            self.change_membership(team, TeamChange::Add(person.id, "member"))
                .await?;
        }
        let planning = self
            .insert_folder("Service planning", None, owner.id, Some(team))
            .await?;
        let operations = self
            .insert_folder("Depot operations", None, owner.id, Some(team))
            .await?;
        let mut ids = Vec::new();
        for spec in DOCUMENTS {
            let doc = self
                .create_doc(CreateDocInput {
                    owner_id: Some(owner.id),
                    team_id: Some(team),
                    folder_id: Some(if matches!(spec.tag, "operations" | "fieldwork") {
                        operations.id
                    } else {
                        planning.id
                    }),
                    slug: Some(spec.slug.into()),
                    title: Some(spec.title.into()),
                    tags: vec![spec.tag.into()],
                })
                .await?;
            let content = LoroDoc::new();
            init_empty_doc(&content)?;
            apply_raw_markdown_edit(
                &content,
                spec.body,
                WriteMode::DirectEdit,
                &actor(owner, Role::Edit),
            )?;
            match spec.slug {
                "launch-plan" => {
                    self.seed_approval(doc.id, &content, owner, reviewer, "Tuesday pilot")
                        .await?;
                    apply_raw_markdown_edit(
                        &content,
                        &spec.body.replace("Tuesday", "Thursday"),
                        WriteMode::DirectEdit,
                        &actor(owner, Role::Edit),
                    )?;
                    self.create_version(
                        doc.id,
                        version(&content, owner, VersionKind::Manual, "Thursday pilot")?,
                        false,
                    )
                    .await?;
                    self.set_review_status(doc.id, ReviewStatus::ApprovedOutdated)
                        .await?;
                }
                "queue-rfc" => {
                    let claude = self.demo_token(owner, doc.id, "Claude").await?;
                    let cursor = self.demo_token(reviewer, doc.id, "Cursor").await?;
                    let cursor_actor =
                        crate::auth::user_actor(reviewer, Some((cursor, "Cursor")), Role::Suggest);
                    let claude_actor =
                        crate::auth::user_actor(owner, Some((claude, "Claude")), Role::Suggest);
                    let claude_suggestion = seed_suggestion(
                        &content,
                        &spec.body.replace(
                            "every route has reported its overnight count",
                            "the night supervisor confirms the final route count",
                        ),
                        &claude_actor,
                    )?;
                    seed_suggestion(
                        &content,
                        &spec.body.replace(
                            "Record missing routes",
                            "Record missing routes and their last check-in",
                        ),
                        &actor(reviewer, Role::Suggest),
                    )?;
                    let acceptance = spec.body.replace(
                        "Send exactly one digest per depot.",
                        "Send exactly one digest per depot. Check the dispatch log for a second send after each late arrival.",
                    );
                    seed_suggestion(&content, &acceptance, &cursor_actor)?;
                    let author = CommentActor {
                        token_id: Some(claude),
                        display_name: &claude_actor.display_name,
                        ..comment_actor(owner)
                    };
                    let explanation = format!(
                        "Dispatch needs one person to call the count final. @[{}](user:{}), can the night supervisor confirm it at handover?",
                        reviewer.display_name, reviewer.id
                    );
                    let reply = CommentActor {
                        token_id: Some(cursor),
                        display_name: &cursor_actor.display_name,
                        ..comment_actor(reviewer)
                    };
                    let confirmation = format!(
                        "@[River Street dispatch](team:{team}) confirmed the supervisor records the final count in the handover book."
                    );
                    self.seed_thread(
                        doc.id,
                        &content,
                        Some(claude_suggestion),
                        (author, explanation),
                        (reply, confirmation),
                    )
                    .await?;
                }
                "field-notes" => {
                    self.seed_thread(
                        doc.id,
                        &content,
                        None,
                        (
                            comment_actor(owner),
                            format!(
                                "@[{}](user:{}) did the night supervisor confirm this?",
                                reviewer.display_name, reviewer.id
                            ),
                        ),
                        (
                            comment_actor(reviewer),
                            "Yes. We checked the cutoff against the handover book on Friday."
                                .into(),
                        ),
                    )
                    .await?;
                    let revision = format!(
                        "{}\n\nRecord the route number beside each late count.",
                        spec.body.trim_end()
                    );
                    seed_suggestion(&content, &revision, &actor(reviewer, Role::Suggest))?;
                }
                "dispatch-runbook" => {
                    self.seed_approval(
                        doc.id,
                        &content,
                        owner,
                        &people[2],
                        "Dispatch recovery checklist",
                    )
                    .await?;
                }
                _ => {}
            }
            self.compact_room_snapshot(CompactionInput {
                doc_id: doc.id,
                snapshot_epoch: 0,
                last_seq: 0,
                version_vector: content.oplog_vv().encode(),
                frontiers: content.oplog_frontiers().encode(),
                shallow_since_frontiers: None,
                snapshot_blob: content
                    .export(ExportMode::Snapshot)
                    .map_err(paraph_core::CoreError::from)?,
                content_md: Some(
                    project_markdown(&content, MarkdownExportMode::AcceptedBaseline)?.markdown,
                ),
                open_suggestions_count: Some(
                    paraph_core::extract_open_suggestions(&content)?.len() as i32,
                ),
            })
            .await?;
            ids.push(doc.id);
        }
        for id in ids {
            self.refresh_doc_links(id).await?;
        }
        Ok(())
    }

    async fn demo_token(
        &self,
        owner: &UserRecord,
        doc: Uuid,
        name: &str,
    ) -> Result<Uuid, ServerError> {
        let raw = crate::auth::tokens::generate_api_token();
        let record = self
            .insert_token(
                owner.id,
                &tokens::CreateToken {
                    name: name.into(),
                    role_ceiling: Role::Suggest,
                    scope_type: Some("doc".into()),
                    scope_doc_id: Some(doc),
                    scope_team_id: None,
                    expires_in_days: None,
                    allow_admin: false,
                },
                &raw,
            )
            .await?;
        record
            .id
            .parse()
            .map_err(|e: uuid::Error| ServerError::Storage(e.to_string()))
    }

    async fn seed_approval(
        &self,
        id: Uuid,
        doc: &LoroDoc,
        owner: &UserRecord,
        reviewer: &UserRecord,
        label: &str,
    ) -> Result<(), ServerError> {
        let current = ReviewDocument {
            doc,
            max_doc_bytes: 1024 * 1024,
            open_suggestions: 0,
            previous_status: ReviewStatus::Draft,
        };
        let audit = |user, action: &str| NewAuditLog {
            actor_token_id: None,
            actor_user_id: Some(user),
            actor_link_id: None,
            actor_anon_id: None,
            ip_addr: None,
            user_agent: None,
            doc_id: Some(id),
            action: action.into(),
            metadata: serde_json::json!({}),
        };
        self.create_version(id, version(doc, owner, VersionKind::Manual, label)?, false)
            .await?;
        self.write_approval(
            id,
            owner.id,
            ApprovalWrite::Request {
                reviewer_ids: vec![reviewer.id],
            },
            audit(owner.id, "review.requested"),
            &current,
        )
        .await?;
        self.write_approval(
            id,
            reviewer.id,
            ApprovalWrite::Submit {
                decision: ReviewDecision::Approved,
                note: Some("Checked the handover steps with dispatch.".into()),
                version: Some(Box::new(version(
                    doc,
                    reviewer,
                    VersionKind::Approval,
                    "Dispatch approved",
                )?)),
            },
            audit(reviewer.id, "review.approved"),
            &current,
        )
        .await?;
        Ok(())
    }

    async fn seed_thread(
        &self,
        id: Uuid,
        doc: &LoroDoc,
        suggestion_id: Option<String>,
        (author, body): (CommentActor<'_>, String),
        (reply, reply_body): (CommentActor<'_>, String),
    ) -> Result<(), ServerError> {
        let missing = || ServerError::Storage("missing demo paragraph".into());
        let list = |node: loro::LoroMap| match node.get(CHILDREN_KEY) {
            Some(ValueOrContainer::Container(Container::List(children))) => Some(children),
            _ => None,
        };
        let blocks = list(doc.get_map(ROOT_DOC_KEY)).ok_or_else(missing)?;
        let Some(ValueOrContainer::Container(Container::Map(block))) = blocks.get(0) else {
            return Err(missing());
        };
        let Some(ValueOrContainer::Container(Container::Text(text))) =
            list(block).and_then(|children| children.get(0))
        else {
            return Err(missing());
        };
        let anchor = |pos| -> Result<CommentAnchor, ServerError> {
            let cursor = text
                .get_cursor(pos, Default::default())
                .ok_or_else(missing)?;
            Ok(CommentAnchor {
                cursor: Some(cursor.encode()),
                container_id: Some(cursor.container.to_string()),
            })
        };
        let quote = text
            .to_string()
            .split_whitespace()
            .take(4)
            .collect::<Vec<_>>()
            .join(" ");
        let thread = self
            .mutate_comment(
                id,
                &author,
                CommentMutation::Create(Box::new(NewComment {
                    suggestion_id,
                    start: anchor(0)?,
                    end: anchor(quote.chars().count())?,
                    quoted_text: quote,
                    body: CommentBody::parse(body)?,
                })),
            )
            .await?;
        self.mutate_comment(
            id,
            &reply,
            CommentMutation::Reply {
                comment_id: thread.comment.id,
                body: CommentBody::parse(reply_body)?,
            },
        )
        .await?;
        Ok(())
    }
}

fn seed_suggestion(
    doc: &LoroDoc,
    revision: &str,
    actor: &VerifiedActor,
) -> Result<String, ServerError> {
    let sug_id = Uuid::now_v7().to_string();
    apply_raw_markdown_edit(
        doc,
        revision,
        WriteMode::AsSuggestion {
            sug_id: sug_id.clone(),
            now_ms: (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64,
        },
        actor,
    )?;
    Ok(sug_id)
}

fn comment_actor(user: &UserRecord) -> CommentActor<'_> {
    CommentActor {
        token_id: None,
        user_id: Some(user.id),
        link_id: None,
        anon_id: None,
        display_name: &user.display_name,
        can_moderate: false,
    }
}

fn version(
    doc: &LoroDoc,
    user: &UserRecord,
    kind: VersionKind,
    label: &str,
) -> Result<NewVersion, ServerError> {
    NewVersion::capture(
        doc,
        0,
        kind,
        Some(label.into()),
        Some(user.id),
        None,
        &VersionContent::capture(doc, &Default::default())?,
    )
}
