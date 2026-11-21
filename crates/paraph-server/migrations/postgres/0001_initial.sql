-- Paraph initial PostgreSQL 15+ schema

-- 1. Users (OIDC identities + optional break-glass local admin)
CREATE TABLE users (
    id                  UUID PRIMARY KEY,
    oidc_issuer         TEXT,
    oidc_subject        TEXT,
    email               TEXT NOT NULL UNIQUE,
    display_name        TEXT NOT NULL,
    avatar_url          TEXT,
    color_index         SMALLINT NOT NULL DEFAULT 0 CHECK (color_index BETWEEN 0 AND 7),
    is_instance_admin   BOOLEAN NOT NULL DEFAULT FALSE,
    password_hash       TEXT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at        TIMESTAMPTZ,
    UNIQUE (oidc_issuer, oidc_subject)
);

-- 2. Authenticated Browser Sessions
CREATE TABLE sessions (
    token_hash          BYTEA PRIMARY KEY,
    user_id             UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    ip_addr             TEXT,
    user_agent          TEXT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_active_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at          TIMESTAMPTZ NOT NULL,
    revoked_at          TIMESTAMPTZ
);
CREATE INDEX idx_sessions_user ON sessions (user_id) WHERE revoked_at IS NULL;

-- 3. Documents
CREATE TABLE docs (
    id                      UUID PRIMARY KEY,
    slug                    TEXT NOT NULL UNIQUE,
    title                   TEXT NOT NULL DEFAULT 'Untitled',
    owner_id                UUID NOT NULL REFERENCES users(id),
    tags                    TEXT[] NOT NULL DEFAULT '{}',
    review_status           TEXT NOT NULL DEFAULT 'draft'
                            CHECK (review_status IN ('draft', 'in_review', 'approved', 'approved_outdated', 'changes_requested')),
    restore_epoch           BIGINT NOT NULL DEFAULT 0,
    content_md              TEXT NOT NULL DEFAULT '',
    search_tsv              TSVECTOR GENERATED ALWAYS AS (
                                setweight(to_tsvector('english', coalesce(title, '')), 'A') ||
                                setweight(to_tsvector('english', coalesce(content_md, '')), 'B')
                            ) STORED,
    open_suggestions_count  INT NOT NULL DEFAULT 0,
    open_comments_count     INT NOT NULL DEFAULT 0,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    trashed_at              TIMESTAMPTZ
);
CREATE INDEX idx_docs_search ON docs USING GIN (search_tsv) WHERE trashed_at IS NULL;
CREATE INDEX idx_docs_owner  ON docs (owner_id, updated_at DESC) WHERE trashed_at IS NULL;

-- 4. Explicit Document Members
CREATE TABLE doc_members (
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    user_id             UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role                TEXT NOT NULL CHECK (role IN ('view', 'comment', 'suggest', 'edit', 'owner')),
    added_by            UUID REFERENCES users(id),
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (doc_id, user_id)
);

-- 5. Capability Share Links
CREATE TABLE share_links (
    id                  UUID PRIMARY KEY,
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    label               TEXT NOT NULL DEFAULT '',
    token_hash          BYTEA NOT NULL UNIQUE,
    role                TEXT NOT NULL CHECK (role IN ('view', 'comment', 'suggest', 'edit')),
    require_login       BOOLEAN NOT NULL DEFAULT FALSE,
    password_hash       TEXT,
    expires_at          TIMESTAMPTZ,
    max_uses            INT,
    use_count           INT NOT NULL DEFAULT 0,
    created_by          UUID NOT NULL REFERENCES users(id),
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    revoked_at          TIMESTAMPTZ
);
CREATE INDEX idx_share_links_doc ON share_links (doc_id) WHERE revoked_at IS NULL;

-- 6. Loro CRDT Persistence: Compacted Snapshots + Incremental Update WAL
CREATE TABLE doc_snapshots (
    doc_id                      UUID PRIMARY KEY REFERENCES docs(id) ON DELETE CASCADE,
    snapshot_epoch              BIGINT NOT NULL DEFAULT 0,
    last_seq                    BIGINT NOT NULL DEFAULT 0,
    version_vector              BYTEA NOT NULL,
    frontiers                   BYTEA NOT NULL,
    shallow_since_frontiers     BYTEA,
    snapshot_blob               BYTEA NOT NULL,
    byte_size                   INT NOT NULL,
    updated_at                  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE doc_updates (
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    seq                 BIGINT GENERATED ALWAYS AS IDENTITY,
    snapshot_epoch      BIGINT NOT NULL,
    actor_user_id       UUID REFERENCES users(id) ON DELETE SET NULL,
    actor_link_id       UUID REFERENCES share_links(id) ON DELETE SET NULL,
    actor_key           TEXT NOT NULL,
    update_blob         BYTEA NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (doc_id, seq)
);

-- 7. Suggestions Metadata Projection & Card Discussion Threads
CREATE TABLE suggestions (
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    id                  TEXT NOT NULL,
    parent_id           TEXT,
    author_user_id      UUID REFERENCES users(id) ON DELETE SET NULL,
    author_link_id      UUID REFERENCES share_links(id) ON DELETE SET NULL,
    author_key          TEXT NOT NULL,
    author_name         TEXT NOT NULL,
    status              TEXT NOT NULL DEFAULT 'open'
                        CHECK (status IN ('open', 'accepted', 'rejected', 'superseded')),
    summary_text        TEXT NOT NULL DEFAULT '',
    resolved_by         UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    resolved_at         TIMESTAMPTZ,
    PRIMARY KEY (doc_id, id)
);

-- 8. Anchored Comments (Loro Binary Cursors) & Threaded Replies
CREATE TABLE comments (
    id                      UUID PRIMARY KEY,
    doc_id                  UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    suggestion_id           TEXT,
    start_cursor            BYTEA,
    end_cursor              BYTEA,
    start_container_id      TEXT,
    end_container_id        TEXT,
    quoted_text             TEXT NOT NULL DEFAULT '',
    anchor_orphaned         BOOLEAN NOT NULL DEFAULT FALSE,
    status                  TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved')),
    created_by_user_id      UUID REFERENCES users(id) ON DELETE SET NULL,
    created_by_link_id      UUID REFERENCES share_links(id) ON DELETE SET NULL,
    created_by_name         TEXT NOT NULL,
    resolved_by_user_id     UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    resolved_at             TIMESTAMPTZ
);
CREATE INDEX idx_comments_doc ON comments (doc_id, status);

CREATE TABLE comment_messages (
    id                  UUID PRIMARY KEY,
    comment_id          UUID NOT NULL REFERENCES comments(id) ON DELETE CASCADE,
    author_user_id      UUID REFERENCES users(id) ON DELETE SET NULL,
    author_name         TEXT NOT NULL,
    body_md             TEXT NOT NULL,
    mentions            UUID[] NOT NULL DEFAULT '{}',
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    edited_at           TIMESTAMPTZ
);
CREATE INDEX idx_comment_messages_parent ON comment_messages (comment_id, created_at ASC);

-- 9. Version History & Cryptographic Doc Sign-Off Approvals
CREATE TABLE doc_versions (
    id                  UUID PRIMARY KEY,
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    version_num         INT NOT NULL,
    label               TEXT,
    kind                TEXT NOT NULL CHECK (kind IN ('auto', 'manual', 'approval', 'restore', 'import')),
    snapshot_epoch      BIGINT NOT NULL,
    version_vector      BYTEA NOT NULL,
    frontiers           BYTEA NOT NULL,
    frontiers_hash      BYTEA NOT NULL,
    pm_json_zstd        BYTEA NOT NULL,
    content_md_zstd     BYTEA NOT NULL,
    authors_summary     JSONB NOT NULL DEFAULT '[]',
    created_by          UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (doc_id, version_num)
);

CREATE TABLE doc_approvals (
    id                  UUID PRIMARY KEY,
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    reviewer_id         UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    requested_by        UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status              TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'changes_requested')),
    version_id          UUID REFERENCES doc_versions(id),
    frontiers_hash      BYTEA,
    note                TEXT,
    requested_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    decided_at          TIMESTAMPTZ,
    UNIQUE (doc_id, reviewer_id)
);

-- 10. Content-Addressed Image Attachments
CREATE TABLE attachments (
    id                  UUID PRIMARY KEY,
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    sha256_hex          TEXT NOT NULL,
    mime_type           TEXT NOT NULL,
    byte_size           BIGINT NOT NULL,
    original_filename   TEXT NOT NULL,
    uploaded_by         UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_attachments_doc ON attachments (doc_id);

-- 11. Append-Only Audit Log
CREATE TABLE audit_logs (
    id                  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    occurred_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    actor_user_id       UUID REFERENCES users(id) ON DELETE SET NULL,
    actor_link_id       UUID REFERENCES share_links(id) ON DELETE SET NULL,
    actor_anon_id       TEXT,
    ip_addr             TEXT,
    user_agent          TEXT,
    doc_id              UUID,
    action              TEXT NOT NULL,
    metadata            JSONB NOT NULL DEFAULT '{}'
);
CREATE INDEX idx_audit_doc_time ON audit_logs (doc_id, occurred_at DESC);
CREATE INDEX idx_audit_time     ON audit_logs (occurred_at DESC);
