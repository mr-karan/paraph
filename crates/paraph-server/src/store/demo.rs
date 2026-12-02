use super::approvals::{ApprovalWrite, ReviewDecision, ReviewDocument};
use super::comments::{CommentActor, CommentAnchor, CommentBody, CommentMutation, NewComment};
use super::teams::{TeamChange, TeamInput};
use super::versions::{NewVersion, VersionContent, VersionKind};
use super::*;
use loro::{Container, ValueOrContainer};
use paraph_core::{apply_raw_markdown_edit, VerifiedActor, WriteMode, CHILDREN_KEY, ROOT_DOC_KEY};

const TEAM: &str = "river-street";
const PEOPLE: [&str; 9] = [
    "Alice Park",
    "Bob Chen",
    "Maya Ferreira",
    "Alex Rivera",
    "Priya Nair",
    "Samir Okafor",
    "Elena Rostova",
    "Jonas Lind",
    "editorial-bot",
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
    VerifiedActor {
        actor_key: format!("user:{}", user.id),
        display_name: user.display_name.clone(),
        role,
    }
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
        let owner = &people[2];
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
        for person in &people[..8] {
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
            let mut suggestions = 0;
            match spec.slug {
                "launch-plan" => {
                    self.seed_approval(doc.id, &content, owner, &people[4])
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
                "queue-rfc" | "field-notes" => {
                    let writer = if spec.slug == "queue-rfc" {
                        &people[4]
                    } else {
                        &people[8]
                    };
                    if spec.slug == "field-notes" {
                        self.upsert_doc_member(doc.id, writer.id, Role::Suggest, owner.id)
                            .await?;
                    }
                    self.seed_thread(doc.id, &content, &people[2], &people[4])
                        .await?;
                    let revision = format!(
                        "{}\n\nRecord the route number beside each late count.",
                        spec.body.trim_end()
                    );
                    apply_raw_markdown_edit(
                        &content,
                        &revision,
                        WriteMode::AsSuggestion {
                            sug_id: Uuid::now_v7().to_string(),
                            now_ms: OffsetDateTime::now_utc().unix_timestamp() * 1000,
                        },
                        &actor(writer, Role::Suggest),
                    )?;
                    suggestions = 1;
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
                open_suggestions_count: Some(suggestions),
            })
            .await?;
            ids.push(doc.id);
        }
        for id in ids {
            self.refresh_doc_links(id).await?;
        }
        Ok(())
    }

    async fn seed_approval(
        &self,
        id: Uuid,
        doc: &LoroDoc,
        owner: &UserRecord,
        reviewer: &UserRecord,
    ) -> Result<(), ServerError> {
        let current = ReviewDocument {
            doc,
            max_doc_bytes: 1024 * 1024,
            open_suggestions: 0,
            previous_status: ReviewStatus::Draft,
        };
        let audit = |user, action: &str| NewAuditLog {
            actor_user_id: Some(user),
            actor_link_id: None,
            actor_anon_id: None,
            ip_addr: None,
            user_agent: None,
            doc_id: Some(id),
            action: action.into(),
            metadata: serde_json::json!({}),
        };
        self.create_version(
            id,
            version(doc, owner, VersionKind::Manual, "Tuesday pilot")?,
            false,
        )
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
                note: Some("Confirmed the Tuesday roster with dispatch.".into()),
                version: Some(Box::new(version(
                    doc,
                    reviewer,
                    VersionKind::Approval,
                    "Dispatch sign-off",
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
        author: &UserRecord,
        reviewer: &UserRecord,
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
                &comment_actor(author),
                CommentMutation::Create(Box::new(NewComment {
                    suggestion_id: None,
                    start: anchor(0)?,
                    end: anchor(quote.chars().count())?,
                    quoted_text: quote,
                    body: CommentBody::parse(format!(
                        "@[{}](user:{}) did the night supervisor confirm this?",
                        reviewer.display_name, reviewer.id
                    ))?,
                })),
            )
            .await?;
        self.mutate_comment(
            id,
            &comment_actor(reviewer),
            CommentMutation::Reply {
                comment_id: thread.comment.id,
                body: CommentBody::parse(
                    "Yes. We checked the cutoff against the handover book on Friday.".into(),
                )?,
            },
        )
        .await?;
        Ok(())
    }
}

fn comment_actor(user: &UserRecord) -> CommentActor<'_> {
    CommentActor {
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
        &VersionContent::capture(doc, &Default::default())?,
    )
}
