-- Capability share-link grant cookies (server-issued 256-bit opaque grants; never store raw sl_ tokens in cookies)
CREATE TABLE share_link_grants (
    token_hash      BYTEA PRIMARY KEY,
    share_link_id   UUID NOT NULL REFERENCES share_links(id) ON DELETE CASCADE,
    doc_id          UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    anon_id         TEXT NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at      TIMESTAMPTZ
);
CREATE INDEX idx_share_link_grants_link ON share_link_grants (share_link_id);
CREATE INDEX idx_share_link_grants_doc  ON share_link_grants (doc_id);
