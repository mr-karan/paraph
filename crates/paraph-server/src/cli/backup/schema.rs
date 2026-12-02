pub(super) struct Table {
    pub name: &'static str,
    pub key: &'static str,
    pub blobs: &'static [&'static str],
    pub booleans: &'static [&'static str],
    pub json_text: &'static [&'static str],
}

const FOLDER_ORDER: &str = "(WITH RECURSIVE up(id) AS (SELECT t.parent_id
    UNION SELECT f.parent_id FROM folders f JOIN up ON f.id = up.id)
    SELECT COUNT(*) FROM up WHERE id IS NOT NULL), t.id";

// Foreign-key order. JSON-backed SQLite text retains its original formatting in the archive.
pub(super) const TABLES: &[Table] = &[
    Table::new("users", "id").booleans(&["is_instance_admin"]),
    Table::new("sessions", "token_hash").blobs(&["token_hash"]),
    Table::new("teams", "id"),
    Table::new("team_members", "team_id, user_id"),
    // Parents before children, so each row's parent_id already exists on restore.
    Table::new("folders", FOLDER_ORDER),
    Table::new("docs", "id").json_text(&["tags"]),
    Table::new("doc_links", "source_doc_id, target_doc_id"),
    Table::new("api_tokens", "id")
        .blobs(&["token_hash"])
        .booleans(&["allow_admin"]),
    Table::new("doc_members", "doc_id, user_id"),
    Table::new("doc_team_grants", "doc_id, team_id"),
    Table::new("share_links", "id")
        .blobs(&["token_hash"])
        .booleans(&["require_login"]),
    Table::new("share_link_grants", "token_hash").blobs(&["token_hash"]),
    Table::new("doc_snapshots", "doc_id").blobs(&[
        "version_vector",
        "frontiers",
        "shallow_since_frontiers",
        "snapshot_blob",
    ]),
    Table::new("doc_updates", "doc_id, seq").blobs(&["update_blob"]),
    Table::new("suggestions", "doc_id, id"),
    Table::new("comments", "id")
        .blobs(&["start_cursor", "end_cursor"])
        .booleans(&["anchor_orphaned"]),
    Table::new("comment_messages", "id").json_text(&["mentions"]),
    Table::new("doc_versions", "id")
        .blobs(&[
            "version_vector",
            "frontiers",
            "frontiers_hash",
            "pm_json_zstd",
            "content_md_zstd",
        ])
        .json_text(&["authors_summary"]),
    Table::new("doc_approvals", "id").blobs(&["frontiers_hash"]),
    Table::new("attachments", "id"),
    Table::new("notifications", "id"),
    Table::new("webhooks", "id").booleans(&["enabled"]),
    Table::new("templates", "id"),
    Table::new("audit_logs", "id").json_text(&["metadata"]),
];

impl Table {
    const fn new(name: &'static str, key: &'static str) -> Self {
        Self {
            name,
            key,
            blobs: &[],
            booleans: &[],
            json_text: &[],
        }
    }

    const fn blobs(mut self, fields: &'static [&'static str]) -> Self {
        self.blobs = fields;
        self
    }

    const fn booleans(mut self, fields: &'static [&'static str]) -> Self {
        self.booleans = fields;
        self
    }

    const fn json_text(mut self, fields: &'static [&'static str]) -> Self {
        self.json_text = fields;
        self
    }

    pub(super) fn member(&self) -> String {
        format!("tables/{}.ndjson", self.name)
    }

    pub(super) fn staging_name(&self) -> String {
        format!("{}.ndjson", self.name)
    }
}
