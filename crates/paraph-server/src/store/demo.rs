use super::approvals::{ApprovalWrite, ReviewDecision, ReviewDocument};
use super::comments::{CommentActor, CommentAnchor, CommentBody, CommentMutation, NewComment};
use super::teams::{GrantChange, TeamChange, TeamInput};
use super::versions::{NewVersion, VersionContent, VersionKind};
use super::*;
use loro::{Container, ContainerTrait, LoroText, ValueOrContainer};
use paraph_core::{apply_raw_markdown_edit, VerifiedActor, WriteMode, CHILDREN_KEY, ROOT_DOC_KEY};

const TEAM: &str = "fernway";
const DOCS_TEAM: &str = "paraph-docs";
const SOURCE_URL: &str = "https://github.com/mr-karan/paraph/blob/main/";
struct Document {
    slug: &'static str,
    title: &'static str,
    tag: &'static str,
    body: &'static str,
    minutes_ago: i64,
}
macro_rules! document {
    ($slug:literal, $title:literal, $tag:literal, $minutes:literal) => {
        Document {
            slug: $slug,
            title: $title,
            tag: $tag,
            minutes_ago: $minutes,
            body: include_str!(concat!("demo/", $slug, ".md")),
        }
    };
}
const DOCUMENTS: [Document; 6] = [
    document!("jobs-rfc", "RFC: Run background jobs in Postgres", "rfc", 7),
    document!("spring-launch", "Spring launch plan", "launch", 23),
    document!(
        "incident-review",
        "Incident review: lost order emails",
        "incident",
        48
    ),
    document!(
        "oncall-runbook",
        "On-call runbook: job queue",
        "runbook",
        1630
    ),
    document!(
        "checkout-metrics",
        "How we measure checkout",
        "metrics",
        305
    ),
    document!("weekly-notes", "Product weekly, 12 March", "notes", 16),
];

// Guests without access to the member list see the color hashed from the actor key.
// Pick fresh IDs that give the same color in the text, comments and margin.
fn demo_id(color: i16, key: impl Fn(Uuid) -> String) -> Uuid {
    loop {
        let id = Uuid::now_v7();
        if crate::auth::token_color_index(&key(id)) == color {
            return id;
        }
    }
}

fn ago(minutes: i64) -> OffsetDateTime {
    OffsetDateTime::now_utc() - time::Duration::minutes(minutes)
}

macro_rules! guide {
    ($slug:literal) => {
        (
            $slug,
            include_str!(concat!("../../../../docs/", $slug, ".md")),
        )
    };
}
/// The repository's own guides, shown as documents that guests can suggest changes to.
const GUIDES: [(&str, &str); 5] = [
    guide!("architecture"),
    guide!("git-sync"),
    guide!("mcp-agents"),
    guide!("authentication"),
    guide!("self-hosting"),
];

/// Split a guide into its title and a body whose links work inside Paraph.
fn guide_parts(source: &str) -> (&str, String) {
    let (title, body) = source.split_once('\n').unwrap_or((source, ""));
    let mut out = String::with_capacity(body.len());
    let mut rest = body.trim_start();
    while let Some(middle) = rest.find("](") {
        let (Some(start), Some(length)) = (rest[..middle].rfind('['), rest[middle..].find(')'))
        else {
            break;
        };
        let end = middle + length;
        let (label, target) = (&rest[start + 1..middle], &rest[middle + 2..end]);
        out.push_str(&rest[..start]);
        if target.starts_with('#') {
            out.push_str(label);
        } else if let Some(path) = target.strip_prefix("../") {
            out.push_str(&format!("[{label}]({SOURCE_URL}{path})"));
        } else if let Some((slug, _)) = target
            .split_once(".md")
            .filter(|(slug, _)| GUIDES.iter().any(|(guide, _)| guide == slug))
        {
            out.push_str(&format!("[[{slug}]]"));
        } else {
            out.push_str(&rest[start..=end]);
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    (title.trim_start_matches("# ").trim(), out)
}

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
        let user = if join {
            Uuid::now_v7()
        } else {
            demo_id(color, |id| format!("user:{id}"))
        };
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
                let result = sqlx::query("INSERT INTO team_members(team_id,user_id,role,source) SELECT id,$1,'member','manual' FROM teams WHERE slug IN ($2,$3)")
                    .bind(id(user)).bind(TEAM).bind(DOCS_TEAM).execute(&mut *tx).await.map_err(team_db_error)?;
                if result.rows_affected() != 2 {
                    return Err(ServerError::Storage("demo team missing".into()));
                }
            }
            tx.commit().await.map_err(team_db_error)?;
        });
        self.get_user_by_id(user).await?.ok_or_else(teams::missing)
    }

    async fn seed_guides(&self) -> Result<(), ServerError> {
        let owner = self.demo_user("Paraph", 5, false).await?;
        let team = self
            .save_team(
                owner.id,
                None,
                TeamInput {
                    name: Some("Paraph docs".into()),
                    slug: Some(DOCS_TEAM.into()),
                    ..Default::default()
                },
            )
            .await?;
        self.change_membership(team, TeamChange::Add(owner.id, "member"))
            .await?;
        let mut ids = Vec::new();
        for (slug, source) in GUIDES {
            let (title, body) = guide_parts(source);
            let doc = self
                .create_doc(CreateDocInput {
                    owner_id: Some(owner.id),
                    team_id: Some(team),
                    folder_id: None,
                    slug: Some(slug.into()),
                    title: Some(title.into()),
                    tags: Vec::new(),
                })
                .await?;
            // Guests suggest here, so the guides keep their text until the next reset.
            self.change_grant(doc.id, team, owner.id, GrantChange::Update("suggest"))
                .await?;
            let content = LoroDoc::new();
            init_empty_doc(&content)?;
            apply_raw_markdown_edit(
                &content,
                &body,
                WriteMode::DirectEdit,
                &actor(&owner, Role::Edit),
            )?;
            self.save_demo_content(doc.id, &content).await?;
            ids.push(doc.id);
        }
        for id in ids {
            self.refresh_doc_links(id).await?;
        }
        Ok(())
    }

    async fn save_demo_content(&self, id: Uuid, content: &LoroDoc) -> Result<(), ServerError> {
        self.compact_room_snapshot(CompactionInput {
            doc_id: id,
            snapshot_epoch: 0,
            last_seq: 0,
            version_vector: content.oplog_vv().encode(),
            frontiers: content.oplog_frontiers().encode(),
            shallow_since_frontiers: None,
            snapshot_blob: content
                .export(ExportMode::Snapshot)
                .map_err(paraph_core::CoreError::from)?,
            content_md: Some(
                project_markdown(content, MarkdownExportMode::AcceptedBaseline)?.markdown,
            ),
            open_suggestions_count: Some(
                paraph_core::extract_open_suggestions(content)?.len() as i32
            ),
        })
        .await?;
        Ok(())
    }

    pub(crate) async fn seed_demo_workspace(&self) -> Result<(), ServerError> {
        self.seed_guides().await?;
        let people = [
            self.demo_user("Maya Ferreira", 0, false).await?,
            self.demo_user("Priya Nair", 1, false).await?,
            self.demo_user("Samir Okafor", 2, false).await?,
            self.demo_user("Elena Rostova", 3, false).await?,
            self.demo_user("Jonas Lind", 4, false).await?,
        ];
        let [maya, priya, samir, elena, jonas] = &people;
        let team = self
            .save_team(
                maya.id,
                None,
                TeamInput {
                    name: Some("Fernway".into()),
                    slug: Some(TEAM.into()),
                    ..Default::default()
                },
            )
            .await?;
        for person in &people {
            self.change_membership(team, TeamChange::Add(person.id, "member"))
                .await?;
        }
        let engineering = self
            .insert_folder("Engineering", None, maya.id, Some(team))
            .await?;
        let launches = self
            .insert_folder("Launches", None, maya.id, Some(team))
            .await?;
        let mut ids = Vec::new();
        for spec in DOCUMENTS {
            let owner = match spec.slug {
                "incident-review" | "oncall-runbook" => samir,
                "checkout-metrics" => priya,
                "weekly-notes" => elena,
                _ => maya,
            };
            let doc = self
                .create_doc(CreateDocInput {
                    owner_id: Some(owner.id),
                    team_id: Some(team),
                    folder_id: Some(if matches!(spec.tag, "launch" | "metrics" | "notes") {
                        launches.id
                    } else {
                        engineering.id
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
            let suggest = |who: &VerifiedActor, old: &str, new: &str, minutes| {
                seed_suggestion(&content, old, new, who, minutes)
            };
            match spec.slug {
                "spring-launch" => {
                    self.seed_approval(
                        doc.id,
                        &content,
                        owner,
                        priya,
                        "18 March launch",
                        Some("Checked the stock count and delivery dates."),
                    )
                    .await?;
                    apply_raw_markdown_edit(
                        &content,
                        &spec.body.replace("18 March", "19 March"),
                        WriteMode::DirectEdit,
                        &actor(owner, Role::Edit),
                    )?;
                    self.create_version(
                        doc.id,
                        version(&content, owner, VersionKind::Manual, "19 March launch")?,
                        false,
                    )
                    .await?;
                    self.set_review_status(doc.id, ReviewStatus::ApprovedOutdated)
                        .await?;
                }
                "jobs-rfc" => {
                    let claude = self.demo_token(owner, doc.id, "Claude", 5).await?;
                    let cursor = self.demo_token(priya, doc.id, "Cursor", 6).await?;
                    let claude_actor =
                        crate::auth::user_actor(owner, Some((claude, "Claude")), Role::Suggest);
                    let cursor_actor =
                        crate::auth::user_actor(priya, Some((cursor, "Cursor")), Role::Suggest);
                    suggest(
                        &actor(priya, Role::Suggest),
                        "Nobody noticed for two hours",
                        "Customers told us two hours later",
                        52,
                    )?;
                    suggest(&actor(jonas, Role::Suggest), "already ", "", 39)?;
                    let retry = suggest(
                        &claude_actor,
                        "five times",
                        "five times with a growing delay",
                        34,
                    )?;
                    suggest(
                        &actor(elena, Role::Suggest),
                        "looks at it.",
                        "looks at it. Page on-call when the oldest job is over five minutes old.",
                        18,
                    )?;
                    suggest(&actor(samir, Role::Suggest), "4", "6", 12)?;
                    suggest(&cursor_actor, "ten", "thirty", 7)?;
                    self.seed_thread(
                        doc.id,
                        &content,
                        Some(retry),
                        "with a growing delay",
                        31,
                        &[
                            (
                                CommentActor {
                                    token_id: Some(claude),
                                    display_name: &claude_actor.display_name,
                                    ..comment_actor(owner)
                                },
                                format!(
                                    "@[{}](user:{}), how long between retries?",
                                    priya.display_name, priya.id
                                ),
                            ),
                            (
                                comment_actor(priya),
                                "Start at 10 seconds. Double it each time.".into(),
                            ),
                            (
                                comment_actor(owner),
                                "Agreed. That gives the mail server time to recover.".into(),
                            ),
                        ],
                    )
                    .await?;
                    self.seed_thread(doc.id, &content, None, "oldest open transaction", 21, &[
                        (comment_actor(samir), format!("@[Fernway](team:{team}) who can watch this during the first sale?")),
                        (comment_actor(elena), "I can cover the first hour.".into()),
                        (comment_actor(jonas), "I’ll take the next one.".into()),
                    ]).await?;
                }
                "incident-review" => {
                    suggest(
                        &actor(elena, Role::Suggest),
                        "during a sale",
                        "during the fern sale",
                        84,
                    )?;
                    suggest(
                        &actor(samir, Role::Suggest),
                        "the last batch",
                        "the last two minutes",
                        48,
                    )?;
                    self.seed_thread(
                        doc.id,
                        &content,
                        None,
                        "312 customers",
                        79,
                        &[
                            (
                                comment_actor(maya),
                                format!(
                                    "@[{}](user:{}) did any of them get two receipts?",
                                    priya.display_name, priya.id
                                ),
                            ),
                            (
                                comment_actor(priya),
                                "No. I matched all 312 delivery IDs to separate orders.".into(),
                            ),
                        ],
                    )
                    .await?;
                    self.seed_approval(doc.id, &content, owner, priya, "Incident timeline", None)
                        .await?;
                }
                "oncall-runbook" => {
                    self.seed_approval(
                        doc.id,
                        &content,
                        owner,
                        maya,
                        "Receipt recovery",
                        Some("Replayed a test order and checked for duplicates."),
                    )
                    .await?;
                }
                _ => {}
            }
            self.save_demo_content(doc.id, &content).await?;
            database!(self, write_pool, |pool, id, _now, ts| {
                sqlx::query("UPDATE docs SET created_at=$1, updated_at=$2 WHERE id=$3")
                    .bind(ts(ago(4320)))
                    .bind(ts(ago(spec.minutes_ago)))
                    .bind(id(doc.id))
                    .execute(pool)
                    .await
                    .map_err(team_db_error)?;
                let updated = spec.minutes_ago;
                sqlx::query("UPDATE doc_versions SET created_at=CASE version_num WHEN 1 THEN $1 WHEN 2 THEN $2 ELSE $3 END WHERE doc_id=$4")
                    .bind(ts(ago(updated + 180))).bind(ts(ago(updated + 65)))
                    .bind(ts(ago(updated))).bind(id(doc.id)).execute(pool).await.map_err(team_db_error)?;
                sqlx::query("UPDATE doc_approvals SET requested_at=$1, decided_at=CASE WHEN decided_at IS NULL THEN NULL ELSE $2 END WHERE doc_id=$3")
                    .bind(ts(ago(updated + 180))).bind(ts(ago(updated + 65)))
                    .bind(id(doc.id)).execute(pool).await.map_err(team_db_error)?;
            });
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
        color: i16,
    ) -> Result<Uuid, ServerError> {
        let raw = crate::auth::tokens::generate_api_token();
        let key = demo_id(color, |id| crate::auth::token_actor_key(owner.id, id));
        self.insert_token_with_id(
            key,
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
        Ok(key)
    }

    async fn seed_approval(
        &self,
        id: Uuid,
        doc: &LoroDoc,
        owner: &UserRecord,
        reviewer: &UserRecord,
        label: &str,
        approval: Option<&str>,
    ) -> Result<(), ServerError> {
        let current = ReviewDocument {
            doc,
            max_doc_bytes: 1024 * 1024,
            open_suggestions: paraph_core::extract_open_suggestions(doc)?.len() as i32,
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
        let Some(note) = approval else { return Ok(()) };
        self.write_approval(
            id,
            reviewer.id,
            ApprovalWrite::Submit {
                decision: ReviewDecision::Approved,
                note: Some(note.into()),
                version: Some(Box::new(version(
                    doc,
                    reviewer,
                    VersionKind::Approval,
                    "Approved",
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
        quote: &str,
        minutes: i64,
        messages: &[(CommentActor<'_>, String)],
    ) -> Result<(), ServerError> {
        let (text, range) = demo_range(doc, quote)?;
        let anchor = |pos| -> Result<CommentAnchor, ServerError> {
            let cursor = text
                .get_cursor(pos, Default::default())
                .ok_or_else(|| ServerError::Storage("missing demo cursor".into()))?;
            Ok(CommentAnchor {
                cursor: Some(cursor.encode()),
                container_id: Some(cursor.container.to_string()),
            })
        };
        let (author, body) = &messages[0];
        let mut thread = self
            .mutate_comment(
                id,
                author,
                CommentMutation::Create(Box::new(NewComment {
                    suggestion_id,
                    start: anchor(range.start)?,
                    end: anchor(range.end)?,
                    quoted_text: quote.into(),
                    body: CommentBody::parse(body.clone())?,
                })),
            )
            .await?
            .comment;
        for (reply, body) in &messages[1..] {
            thread = self
                .mutate_comment(
                    id,
                    reply,
                    CommentMutation::Reply {
                        comment_id: thread.id,
                        body: CommentBody::parse(body.clone())?,
                    },
                )
                .await?
                .comment;
        }
        database!(self, write_pool, |pool, id, _now, ts| {
            sqlx::query("UPDATE comments SET created_at=$1 WHERE id=$2")
                .bind(ts(ago(minutes)))
                .bind(id(thread.id))
                .execute(pool)
                .await
                .map_err(team_db_error)?;
            for (index, message) in thread.messages.iter().enumerate() {
                sqlx::query("UPDATE comment_messages SET created_at=$1 WHERE id=$2")
                    .bind(ts(ago(minutes - 4 * index as i64)))
                    .bind(id(message.id))
                    .execute(pool)
                    .await
                    .map_err(team_db_error)?;
            }
        });
        Ok(())
    }
}

// Locate the same text for comments and tracked edits, including inside table cells.
fn demo_range(
    doc: &LoroDoc,
    quote: &str,
) -> Result<(LoroText, std::ops::Range<usize>), ServerError> {
    fn find(node: loro::LoroMap, quote: &str) -> Option<(LoroText, usize)> {
        let ValueOrContainer::Container(Container::List(children)) = node.get(CHILDREN_KEY)? else {
            return None;
        };
        (0..children.len()).find_map(|i| match children.get(i)? {
            ValueOrContainer::Container(Container::Map(child)) => find(child, quote),
            ValueOrContainer::Container(Container::Text(text)) => {
                let body = text.to_string();
                let (before, _) = body.split_once(quote)?;
                Some((text, before.chars().count()))
            }
            _ => None,
        })
    }
    let (text, start) = find(doc.get_map(ROOT_DOC_KEY), quote)
        .ok_or_else(|| ServerError::Storage(format!("missing demo text: {quote}")))?;
    Ok((text, start..start + quote.chars().count()))
}

fn seed_suggestion(
    doc: &LoroDoc,
    old: &str,
    new: &str,
    actor: &VerifiedActor,
    minutes: i64,
) -> Result<String, ServerError> {
    let (text, mut range) = demo_range(doc, old)?;
    let replacement = if let Some(addition) = new.strip_prefix(old) {
        range.start = range.end;
        addition
    } else {
        new
    };
    let sug_id = Uuid::now_v7().to_string();
    paraph_core::build_suggest_text_edit(
        doc,
        &text.id(),
        range,
        replacement,
        actor,
        &sug_id,
        &paraph_core::SuggestCoalesceContext::fresh(
            (ago(minutes).unix_timestamp_nanos() / 1_000_000) as i64,
        ),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_links_work_inside_the_demo() {
        let (title, body) = guide_parts(
            "# Title\n\nSee [git-sync.md](git-sync.md#layout), [Upgrades](#upgrades), [`deploy/`](../deploy) and [Loro](https://loro.dev).\n",
        );
        assert_eq!(title, "Title");
        assert_eq!(
            body,
            "See [[git-sync]], Upgrades, [`deploy/`](https://github.com/mr-karan/paraph/blob/main/deploy) and [Loro](https://loro.dev).\n"
        );
        for (slug, source) in GUIDES {
            let (title, body) = guide_parts(source);
            assert!(source.starts_with("# ") && !title.is_empty(), "{slug}");
            for link in body.split("](").skip(1) {
                assert!(
                    link.starts_with("https://") || link.starts_with("http://"),
                    "{slug} keeps a relative link: {}",
                    link.split(')').next().unwrap_or_default()
                );
            }
        }
    }
}
