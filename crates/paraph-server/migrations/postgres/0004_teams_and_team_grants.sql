CREATE TABLE teams (
    id UUID PRIMARY KEY NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    color_index SMALLINT NOT NULL DEFAULT 0 CHECK (color_index BETWEEN 0 AND 7),
    oidc_group_name TEXT UNIQUE,
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE team_members (
    team_id UUID NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('member', 'lead')),
    source TEXT NOT NULL DEFAULT 'manual' CHECK (source IN ('manual', 'oidc')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (team_id, user_id)
);
CREATE INDEX idx_team_members_user ON team_members (user_id, team_id);

CREATE TABLE doc_team_grants (
    doc_id UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    team_id UUID NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('view', 'comment', 'suggest', 'edit')),
    added_by UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (doc_id, team_id)
);
CREATE INDEX idx_doc_team_grants_team ON doc_team_grants (team_id, doc_id);

ALTER TABLE docs ADD COLUMN team_id UUID REFERENCES teams(id) ON DELETE SET NULL;
CREATE INDEX idx_docs_team ON docs (team_id, updated_at DESC) WHERE trashed_at IS NULL;

CREATE VIEW effective_doc_members AS
SELECT doc_id, user_id,
       CASE MAX(CASE role WHEN 'owner' THEN 5 WHEN 'edit' THEN 4 WHEN 'suggest' THEN 3
                          WHEN 'comment' THEN 2 ELSE 1 END)
           WHEN 5 THEN 'owner' WHEN 4 THEN 'edit' WHEN 3 THEN 'suggest'
           WHEN 2 THEN 'comment' ELSE 'view' END AS role
FROM (
    SELECT doc_id, user_id, role FROM doc_members
    UNION ALL
    SELECT g.doc_id, m.user_id, g.role
    FROM doc_team_grants g JOIN team_members m ON m.team_id = g.team_id
) AS grants
GROUP BY doc_id, user_id;
