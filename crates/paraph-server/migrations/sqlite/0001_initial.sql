-- Paraph initial SQLite (WAL + FTS5) schema

-- 1. Users (OIDC identities + optional break-glass local admin)
CREATE TABLE users (
    id                  TEXT PRIMARY KEY,
    oidc_issuer         TEXT,
    oidc_subject        TEXT,
    email               TEXT NOT NULL UNIQUE,
    display_name        TEXT NOT NULL,
    avatar_url          TEXT,
    color_index         INTEGER NOT NULL DEFAULT 0 CHECK (color_index BETWEEN 0 AND 7),
    is_instance_admin   INTEGER NOT NULL DEFAULT 0 CHECK (is_instance_admin IN (0, 1)),
    password_hash       TEXT,
    created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_seen_at        TEXT,
    UNIQUE (oidc_issuer, oidc_subject)
);

-- 2. Authenticated Browser Sessions
CREATE TABLE sessions (
    token_hash          BLOB PRIMARY KEY,
    user_id             TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    ip_addr             TEXT,
    user_agent          TEXT,
    created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_active_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    expires_at          TEXT NOT NULL,
    revoked_at          TEXT
);
CREATE INDEX idx_sessions_user ON sessions (user_id) WHERE revoked_at IS NULL;

-- 3. Documents
CREATE TABLE docs (
    id                      TEXT PRIMARY KEY,
    slug                    TEXT NOT NULL UNIQUE,
    title                   TEXT NOT NULL DEFAULT 'Untitled',
    owner_id                TEXT NOT NULL REFERENCES users(id),
    tags                    TEXT NOT NULL DEFAULT '[]',
    review_status           TEXT NOT NULL DEFAULT 'draft'
                            CHECK (review_status IN ('draft', 'in_review', 'approved', 'approved_outdated', 'changes_requested')),
    restore_epoch           INTEGER NOT NULL DEFAULT 0,
    content_md              TEXT NOT NULL DEFAULT '',
    open_suggestions_count  INTEGER NOT NULL DEFAULT 0,
    open_comments_count     INTEGER NOT NULL DEFAULT 0,
    created_at              TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at              TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    trashed_at              TEXT
);
CREATE INDEX idx_docs_owner ON docs (owner_id, updated_at DESC) WHERE trashed_at IS NULL;

-- FTS5 full-text search index over non-trashed documents (keyed by docs.rowid for O(log N) trigger updates)
CREATE VIRTUAL TABLE docs_fts USING fts5(
    title,
    content_md,
    tokenize = 'porter unicode61'
);

CREATE TRIGGER docs_fts_after_insert
AFTER INSERT ON docs
WHEN NEW.trashed_at IS NULL
BEGIN
    INSERT INTO docs_fts (rowid, title, content_md)
    VALUES (NEW.rowid, NEW.title, NEW.content_md);
END;

CREATE TRIGGER docs_fts_after_update
AFTER UPDATE OF title, content_md, trashed_at ON docs
BEGIN
    DELETE FROM docs_fts WHERE rowid = OLD.rowid;
    INSERT INTO docs_fts (rowid, title, content_md)
    SELECT NEW.rowid, NEW.title, NEW.content_md
    WHERE NEW.trashed_at IS NULL;
END;

CREATE TRIGGER docs_fts_after_delete
AFTER DELETE ON docs
BEGIN
    DELETE FROM docs_fts WHERE rowid = OLD.rowid;
END;

-- 4. Explicit Document Members
CREATE TABLE doc_members (
    doc_id              TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    user_id             TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role                TEXT NOT NULL CHECK (role IN ('view', 'comment', 'suggest', 'edit', 'owner')),
    added_by            TEXT REFERENCES users(id),
    created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (doc_id, user_id)
);

-- 5. Capability Share Links
CREATE TABLE share_links (
    id                  TEXT PRIMARY KEY,
    doc_id              TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    label               TEXT NOT NULL DEFAULT '',
    token_hash          BLOB NOT NULL UNIQUE,
    role                TEXT NOT NULL CHECK (role IN ('view', 'comment', 'suggest', 'edit')),
    require_login       INTEGER NOT NULL DEFAULT 0 CHECK (require_login IN (0, 1)),
    password_hash       TEXT,
    expires_at          TEXT,
    max_uses            INTEGER,
    use_count           INTEGER NOT NULL DEFAULT 0,
    created_by          TEXT NOT NULL REFERENCES users(id),
    created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    revoked_at          TEXT
);
CREATE INDEX idx_share_links_doc ON share_links (doc_id) WHERE revoked_at IS NULL;

-- 6. Loro CRDT Persistence: Compacted Snapshots + Incremental Update WAL
CREATE TABLE doc_snapshots (
    doc_id                      TEXT PRIMARY KEY REFERENCES docs(id) ON DELETE CASCADE,
    snapshot_epoch              INTEGER NOT NULL DEFAULT 0,
    last_seq                    INTEGER NOT NULL DEFAULT 0,
    version_vector              BLOB NOT NULL,
    frontiers                   BLOB NOT NULL,
    shallow_since_frontiers     BLOB,
    snapshot_blob               BLOB NOT NULL,
    byte_size                   INTEGER NOT NULL,
    updated_at                  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE doc_updates (
    doc_id              TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    seq                 INTEGER NOT NULL,
    snapshot_epoch      INTEGER NOT NULL,
    actor_user_id       TEXT REFERENCES users(id) ON DELETE SET NULL,
    actor_link_id       TEXT REFERENCES share_links(id) ON DELETE SET NULL,
    actor_key           TEXT NOT NULL,
    update_blob         BLOB NOT NULL,
    created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (doc_id, seq)
);

-- 7. Suggestions Metadata Projection & Card Discussion Threads
CREATE TABLE suggestions (
    doc_id              TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    id                  TEXT NOT NULL,
    parent_id           TEXT,
    author_user_id      TEXT REFERENCES users(id) ON DELETE SET NULL,
    author_link_id      TEXT REFERENCES share_links(id) ON DELETE SET NULL,
    author_key          TEXT NOT NULL,
    author_name         TEXT NOT NULL,
    status              TEXT NOT NULL DEFAULT 'open'
                        CHECK (status IN ('open', 'accepted', 'rejected', 'superseded')),
    summary_text        TEXT NOT NULL DEFAULT '',
    resolved_by         TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    resolved_at         TEXT,
    PRIMARY KEY (doc_id, id)
);

-- 8. Anchored Comments (Loro Binary Cursors) & Threaded Replies
CREATE TABLE comments (
    id                      TEXT PRIMARY KEY,
    doc_id                  TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    suggestion_id           TEXT,
    start_cursor            BLOB,
    end_cursor              BLOB,
    start_container_id      TEXT,
    end_container_id        TEXT,
    quoted_text             TEXT NOT NULL DEFAULT '',
    anchor_orphaned         INTEGER NOT NULL DEFAULT 0 CHECK (anchor_orphaned IN (0, 1)),
    status                  TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved')),
    created_by_user_id      TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_by_link_id      TEXT REFERENCES share_links(id) ON DELETE SET NULL,
    created_by_name         TEXT NOT NULL,
    resolved_by_user_id     TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at              TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    resolved_at             TEXT
);
CREATE INDEX idx_comments_doc ON comments (doc_id, status);

CREATE TABLE comment_messages (
    id                  TEXT PRIMARY KEY,
    comment_id          TEXT NOT NULL REFERENCES comments(id) ON DELETE CASCADE,
    author_user_id      TEXT REFERENCES users(id) ON DELETE SET NULL,
    author_name         TEXT NOT NULL,
    body_md             TEXT NOT NULL,
    mentions            TEXT NOT NULL DEFAULT '[]',
    created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    edited_at           TEXT
);
CREATE INDEX idx_comment_messages_parent ON comment_messages (comment_id, created_at ASC);

-- 9. Version History & Cryptographic Doc Sign-Off Approvals
CREATE TABLE doc_versions (
    id                  TEXT PRIMARY KEY,
    doc_id              TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    version_num         INTEGER NOT NULL,
    label               TEXT,
    kind                TEXT NOT NULL CHECK (kind IN ('auto', 'manual', 'approval', 'restore', 'import')),
    snapshot_epoch      INTEGER NOT NULL,
    version_vector      BLOB NOT NULL,
    frontiers           BLOB NOT NULL,
    frontiers_hash      BLOB NOT NULL,
    pm_json_zstd        BLOB NOT NULL,
    content_md_zstd     BLOB NOT NULL,
    authors_summary     TEXT NOT NULL DEFAULT '[]',
    created_by          TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    UNIQUE (doc_id, version_num)
);

CREATE TABLE doc_approvals (
    id                  TEXT PRIMARY KEY,
    doc_id              TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    reviewer_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    requested_by        TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status              TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'changes_requested')),
    version_id          TEXT REFERENCES doc_versions(id),
    frontiers_hash      BLOB,
    note                TEXT,
    requested_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    decided_at          TEXT,
    UNIQUE (doc_id, reviewer_id)
);

-- 10. Content-Addressed Image Attachments
CREATE TABLE attachments (
    id                  TEXT PRIMARY KEY,
    doc_id              TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    sha256_hex          TEXT NOT NULL,
    mime_type           TEXT NOT NULL,
    byte_size           INTEGER NOT NULL,
    original_filename   TEXT NOT NULL,
    uploaded_by         TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX idx_attachments_doc ON attachments (doc_id);

-- 11. Append-Only Audit Log
CREATE TABLE audit_logs (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    occurred_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    actor_user_id       TEXT REFERENCES users(id) ON DELETE SET NULL,
    actor_link_id       TEXT REFERENCES share_links(id) ON DELETE SET NULL,
    actor_anon_id       TEXT,
    ip_addr             TEXT,
    user_agent          TEXT,
    doc_id              TEXT,
    action              TEXT NOT NULL,
    metadata            TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX idx_audit_doc_time ON audit_logs (doc_id, occurred_at DESC);
CREATE INDEX idx_audit_time     ON audit_logs (occurred_at DESC);
