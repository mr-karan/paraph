-- Capability share-link grant cookies (server-issued 256-bit opaque grants; never store raw sl_ tokens in cookies)
CREATE TABLE share_link_grants (
    token_hash      BLOB PRIMARY KEY,
    share_link_id   TEXT NOT NULL REFERENCES share_links(id) ON DELETE CASCADE,
    doc_id          TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    anon_id         TEXT NOT NULL,
    created_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    expires_at      TEXT
);
CREATE INDEX idx_share_link_grants_link ON share_link_grants (share_link_id);
CREATE INDEX idx_share_link_grants_doc  ON share_link_grants (doc_id);
