CREATE TABLE api_tokens (
    id UUID PRIMARY KEY NOT NULL,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    token_prefix TEXT NOT NULL,
    token_hash BYTEA NOT NULL UNIQUE,
    role_ceiling TEXT NOT NULL CHECK (role_ceiling IN ('view','comment','suggest','edit','owner')),
    scope_type TEXT NOT NULL DEFAULT 'all' CHECK (scope_type IN ('all','team','doc')),
    scope_team_id UUID REFERENCES teams(id) ON DELETE CASCADE,
    scope_doc_id UUID REFERENCES docs(id) ON DELETE CASCADE,
    allow_admin BOOLEAN NOT NULL DEFAULT FALSE,
    expires_at TIMESTAMPTZ,
    last_used_at TIMESTAMPTZ,
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ,
    CHECK ((scope_type = 'team') = (scope_team_id IS NOT NULL)),
    CHECK ((scope_type = 'doc') = (scope_doc_id IS NOT NULL))
);
CREATE INDEX idx_api_tokens_user_created ON api_tokens (user_id, created_at DESC);
