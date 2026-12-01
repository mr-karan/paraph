CREATE TABLE api_tokens (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    token_prefix TEXT NOT NULL,
    token_hash BLOB NOT NULL UNIQUE,
    role_ceiling TEXT NOT NULL CHECK (role_ceiling IN ('view','comment','suggest','edit','owner')),
    scope_type TEXT NOT NULL DEFAULT 'all' CHECK (scope_type IN ('all','team','doc')),
    scope_team_id TEXT REFERENCES teams(id) ON DELETE CASCADE,
    scope_doc_id TEXT REFERENCES docs(id) ON DELETE CASCADE,
    allow_admin INTEGER NOT NULL DEFAULT 0 CHECK (allow_admin IN (0,1)),
    expires_at TEXT,
    last_used_at TEXT,
    created_by TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at TEXT NOT NULL,
    revoked_at TEXT,
    CHECK ((scope_type = 'team') = (scope_team_id IS NOT NULL)),
    CHECK ((scope_type = 'doc') = (scope_doc_id IS NOT NULL))
);
CREATE INDEX idx_api_tokens_user_created ON api_tokens (user_id, created_at DESC);
