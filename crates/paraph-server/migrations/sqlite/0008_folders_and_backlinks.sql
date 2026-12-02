CREATE TABLE folders (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 120),
    parent_id TEXT REFERENCES folders(id) ON DELETE CASCADE,
    owner_id TEXT REFERENCES users(id) ON DELETE SET NULL,
    team_id TEXT REFERENCES teams(id) ON DELETE CASCADE,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX folders_team_parent_name_idx ON folders(team_id, parent_id, name);
CREATE INDEX folders_owner_parent_name_idx ON folders(owner_id, parent_id, name);
CREATE INDEX folders_parent_idx ON folders(parent_id);

ALTER TABLE docs ADD COLUMN folder_id TEXT REFERENCES folders(id) ON DELETE SET NULL;
CREATE INDEX docs_folder_id_idx ON docs(folder_id);

CREATE TABLE doc_links (
    source_doc_id TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    target_doc_id TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (source_doc_id, target_doc_id)
);

CREATE INDEX doc_links_target_idx ON doc_links(target_doc_id, source_doc_id);

-- One-time data backfills; a row records that a backfill committed.
CREATE TABLE backfill_markers (
    name TEXT PRIMARY KEY NOT NULL,
    completed_at TEXT NOT NULL
);
