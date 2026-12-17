//! One binary for all integration tests, so the server is linked once.

mod attachments_export_backup;
mod auth_and_acl;
mod comments_and_mentions;
mod demo;
mod folders_and_backlinks;
mod git_sync;
mod markdown_import_export;
mod mcp_and_tokens;
mod notifications_and_webhooks;
mod store_and_persistence;
mod support;
mod teams_and_admin;
mod templates;
mod versions_and_approvals;
mod ws_sync_and_ephemeral;
