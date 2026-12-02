CREATE TABLE folders (
    id UUID PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (char_length(btrim(name)) BETWEEN 1 AND 120),
    parent_id UUID REFERENCES folders(id) ON DELETE CASCADE,
    owner_id UUID REFERENCES users(id) ON DELETE SET NULL,
    team_id UUID REFERENCES teams(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX folders_team_parent_name_idx ON folders(team_id, parent_id, name);
CREATE INDEX folders_owner_parent_name_idx ON folders(owner_id, parent_id, name);
CREATE INDEX folders_parent_idx ON folders(parent_id);

ALTER TABLE docs ADD COLUMN folder_id UUID REFERENCES folders(id) ON DELETE SET NULL;
CREATE INDEX docs_folder_id_idx ON docs(folder_id);

CREATE TABLE doc_links (
    source_doc_id UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    target_doc_id UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    updated_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (source_doc_id, target_doc_id)
);

CREATE INDEX doc_links_target_idx ON doc_links(target_doc_id, source_doc_id);

-- One-time data backfills; a row records that a backfill committed.
CREATE TABLE backfill_markers (
    name TEXT PRIMARY KEY NOT NULL,
    completed_at TIMESTAMPTZ NOT NULL
);
