//! Backlink index over accepted Markdown: `[[slug]]` wiki-links and `/d/<slug>` links.

use std::collections::BTreeSet;

use sqlx::{PgConnection, Postgres, QueryBuilder, Sqlite, SqliteConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{now_rfc3339_utc, validate_slug, DbStore};
use crate::error::ServerError;

/// Bounds the per-document index so a pathological document cannot fan out unboundedly.
const MAX_LINKS_PER_DOC: usize = 256;
/// `backfill_markers` row recorded once existing documents' links are indexed.
pub(crate) const BACKFILL: &str = "doc_links_v1";
/// Visible backlinks returned per request.
pub(crate) const MAX_BACKLINKS: usize = 200;
pub(crate) const BACKLINK_PAGE: usize = 200;

fn db_error(source: sqlx::Error) -> ServerError {
    ServerError::DbQuery {
        context: "doc link index",
        source,
    }
}

/// Internal document slugs referenced outside fenced code blocks and inline code spans.
/// Blockquote markers are stripped first, so fences inside quotes are recognised, and code spans
/// may continue across the lines of one paragraph. A fence opened inside a blockquote ends with
/// that blockquote even if it is never closed.
pub(crate) fn linked_slugs(markdown: &str) -> BTreeSet<String> {
    let mut slugs = BTreeSet::new();
    // Marker, run length, and the blockquote depth it opened at.
    let mut fence: Option<(u8, usize, usize)> = None;
    let mut paragraph = String::new();
    let mut previous_depth = 0;
    for raw in markdown.lines() {
        let (line, depth) = strip_quote_markers(raw);
        if fence.is_some_and(|(_, _, opened)| depth < opened) {
            fence = None;
        }
        if depth != previous_depth {
            scan_paragraph(&mut paragraph, &mut slugs);
            previous_depth = depth;
        }
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() <= 3 {
            if let Some(c @ (b'`' | b'~')) = trimmed.as_bytes().first().copied() {
                let run = trimmed.bytes().take_while(|&b| b == c).count();
                let rest = &trimmed[run..];
                if run >= 3 {
                    match fence {
                        None if !(c == b'`' && rest.contains('`')) => {
                            scan_paragraph(&mut paragraph, &mut slugs);
                            fence = Some((c, run, depth));
                            continue;
                        }
                        Some((open, len, _))
                            if open == c && run >= len && rest.trim().is_empty() =>
                        {
                            fence = None;
                            continue;
                        }
                        _ => {}
                    }
                }
            }
        }
        if fence.is_some() {
            continue;
        }
        if line.trim().is_empty() {
            scan_paragraph(&mut paragraph, &mut slugs);
        } else {
            paragraph.push_str(line);
            paragraph.push('\n');
        }
        if slugs.len() >= MAX_LINKS_PER_DOC {
            break;
        }
    }
    scan_paragraph(&mut paragraph, &mut slugs);
    slugs
}

/// Removes leading `>` blockquote markers, each optionally indented and followed by a space,
/// and returns the rest of the line with the number of markers removed.
fn strip_quote_markers(mut line: &str) -> (&str, usize) {
    let mut depth = 0;
    loop {
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() > 3 {
            return (line, depth);
        }
        match trimmed.strip_prefix('>') {
            Some(after) => {
                line = after.strip_prefix(' ').unwrap_or(after);
                depth += 1;
            }
            None => return (line, depth),
        }
    }
}

fn scan_paragraph(paragraph: &mut String, slugs: &mut BTreeSet<String>) {
    if !paragraph.is_empty() {
        scan_text(&unescape(&strip_code_spans(paragraph)), slugs);
        paragraph.clear();
    }
}

fn strip_code_spans(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
        let mut j = i + run;
        let mut close = None;
        while j < bytes.len() {
            if bytes[j] == b'`' {
                let len = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                if len == run {
                    close = Some(j);
                    break;
                }
                j += len;
            } else {
                j += 1;
            }
        }
        match close {
            Some(end) => {
                out.push_str(&text[start..i]);
                out.push(' ');
                i = end + run;
                start = i;
            }
            None => i += run,
        }
    }
    out.push_str(&text[start..]);
    out
}

/// Projected Markdown escapes brackets and underscores in text, so `[[a_b]]` arrives as `\[\[a\_b\]\]`.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek().is_some_and(char::is_ascii_punctuation) {
            continue;
        }
        out.push(ch);
    }
    out
}

fn scan_text(text: &str, slugs: &mut BTreeSet<String>) {
    let mut rest = text;
    while let Some(start) = rest.find("[[") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else { break };
        let target = after[..end].split('|').next().unwrap_or_default();
        insert(target.split('#').next().unwrap_or_default(), slugs);
        rest = &after[end + 2..];
    }

    let mut rest = text;
    while let Some(start) = rest.find("](") {
        rest = &rest[start + 2..];
        insert_href(rest, slugs);
    }

    // Reference definitions: `[label]: /d/slug`.
    for line in text.lines() {
        if let Some(body) = line.trim_start().strip_prefix('[') {
            if let Some(close) = body.find("]:") {
                insert_href(&body[close + 2..], slugs);
            }
        }
    }
}

fn insert_href(raw: &str, slugs: &mut BTreeSet<String>) {
    let href = raw.trim_start().trim_start_matches('<');
    let Some(path) = href.strip_prefix("/d/") else {
        return;
    };
    let end = path
        .find(|c: char| c.is_whitespace() || matches!(c, ')' | '>' | '?' | '#' | '/' | '"'))
        .unwrap_or(path.len());
    insert(&path[..end], slugs);
}

fn insert(candidate: &str, slugs: &mut BTreeSet<String>) {
    if slugs.len() < MAX_LINKS_PER_DOC {
        if let Ok(slug) = validate_slug(candidate) {
            slugs.insert(slug);
        }
    }
}

pub(crate) async fn refresh_sqlite(
    conn: &mut SqliteConnection,
    source: Uuid,
    markdown: &str,
) -> Result<(), ServerError> {
    let source = source.to_string();
    sqlx::query("DELETE FROM doc_links WHERE source_doc_id = ?1")
        .bind(&source)
        .execute(&mut *conn)
        .await
        .map_err(db_error)?;
    let slugs = linked_slugs(markdown);
    if slugs.is_empty() {
        return Ok(());
    }
    let mut query = QueryBuilder::<Sqlite>::new(
        "INSERT INTO doc_links (source_doc_id, target_doc_id, updated_at) SELECT ",
    );
    query
        .push_bind(source.clone())
        .push(", id, ")
        .push_bind(now_rfc3339_utc())
        .push(" FROM docs WHERE trashed_at IS NULL AND id <> ")
        .push_bind(source)
        .push(" AND slug IN (");
    let mut values = query.separated(", ");
    for slug in slugs {
        values.push_bind(slug);
    }
    query.push(")");
    query.build().execute(conn).await.map_err(db_error)?;
    Ok(())
}

pub(crate) async fn refresh_pg(
    conn: &mut PgConnection,
    source: Uuid,
    markdown: &str,
) -> Result<(), ServerError> {
    sqlx::query("DELETE FROM doc_links WHERE source_doc_id = $1")
        .bind(source)
        .execute(&mut *conn)
        .await
        .map_err(db_error)?;
    let slugs = linked_slugs(markdown);
    if slugs.is_empty() {
        return Ok(());
    }
    let mut query = QueryBuilder::<Postgres>::new(
        "INSERT INTO doc_links (source_doc_id, target_doc_id, updated_at) SELECT ",
    );
    query
        .push_bind(source)
        .push(", id, ")
        .push_bind(OffsetDateTime::now_utc())
        .push(" FROM docs WHERE trashed_at IS NULL AND id <> ")
        .push_bind(source)
        .push(" AND slug IN (");
    let mut values = query.separated(", ");
    for slug in slugs {
        values.push_bind(slug);
    }
    query.push(")");
    query.build().execute(conn).await.map_err(db_error)?;
    Ok(())
}

impl DbStore {
    /// Re-indexes one document from its stored accepted Markdown.
    pub(crate) async fn refresh_doc_links(&self, doc: Uuid) -> Result<(), ServerError> {
        match self {
            Self::Sqlite(db) => {
                let mut tx = db
                    .write_pool
                    .begin_with("BEGIN IMMEDIATE")
                    .await
                    .map_err(db_error)?;
                let markdown: String =
                    sqlx::query_scalar("SELECT content_md FROM docs WHERE id = ?1")
                        .bind(doc.to_string())
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(db_error)?
                        .ok_or_else(|| ServerError::DocNotFound(doc.to_string()))?;
                refresh_sqlite(&mut tx, doc, &markdown).await?;
                tx.commit().await.map_err(db_error)
            }
            Self::Postgres(db) => {
                let mut tx = db.pool.begin().await.map_err(db_error)?;
                let markdown: String =
                    sqlx::query_scalar("SELECT content_md FROM docs WHERE id = $1 FOR UPDATE")
                        .bind(doc)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(db_error)?
                        .ok_or_else(|| ServerError::DocNotFound(doc.to_string()))?;
                refresh_pg(&mut tx, doc, &markdown).await?;
                tx.commit().await.map_err(db_error)
            }
        }
    }

    /// One page of non-trashed documents linking to `target`, ordered by
    /// `(updated_at DESC, id DESC)` and continuing after `after`. Callers filter each source
    /// through document access rules and keep paging until they have enough visible ones.
    pub(crate) async fn backlink_page(
        &self,
        target: Uuid,
        after: Option<&BacklinkCursor>,
    ) -> Result<Vec<BacklinkCursor>, ServerError> {
        let postgres = matches!(self, Self::Postgres(_));
        let sql = if postgres {
            "SELECT CAST(d.id AS TEXT), CAST(d.updated_at AS TEXT)
             FROM doc_links l JOIN docs d ON d.id = l.source_doc_id
             WHERE l.target_doc_id = $1 AND d.trashed_at IS NULL
               AND ($2::text IS NULL OR d.updated_at < $2::timestamptz
                    OR (d.updated_at = $2::timestamptz AND d.id < $3))
             ORDER BY d.updated_at DESC, d.id DESC LIMIT $4"
        } else {
            "SELECT CAST(d.id AS TEXT), CAST(d.updated_at AS TEXT)
             FROM doc_links l JOIN docs d ON d.id = l.source_doc_id
             WHERE l.target_doc_id = $1 AND d.trashed_at IS NULL
               AND ($2 IS NULL OR d.updated_at < $2 OR (d.updated_at = $2 AND d.id < $3))
             ORDER BY d.updated_at DESC, d.id DESC LIMIT $4"
        };
        let rows: Vec<(String, String)> = database!(self, read_pool, |pool, id, _now| {
            sqlx::query_as(sql)
                .bind(id(target))
                .bind(after.map(|c| c.updated_at.clone()))
                .bind(after.map(|c| id(c.id)))
                .bind(BACKLINK_PAGE as i64)
                .fetch_all(pool)
                .await
                .map_err(db_error)?
        });
        rows.into_iter()
            .map(|(raw, updated_at)| {
                let id = Uuid::parse_str(&raw)
                    .map_err(|err| ServerError::Storage(format!("doc id: {err}")))?;
                Ok(BacklinkCursor { id, updated_at })
            })
            .collect()
    }
}

/// Keyset position of a backlink source; `updated_at` is the database's own text form so it
/// compares exactly like the ordering column.
pub(crate) struct BacklinkCursor {
    pub(crate) id: Uuid,
    updated_at: String,
}

/// Re-indexes a connection's documents inside an open transaction.
pub(crate) trait LinkIndex {
    async fn refresh_links(&mut self, source: Uuid, markdown: &str) -> Result<(), ServerError>;
    /// Replaces the whole index from every active document's stored Markdown.
    async fn rebuild_links(&mut self) -> Result<(), ServerError>;
}

impl LinkIndex for SqliteConnection {
    async fn refresh_links(&mut self, source: Uuid, markdown: &str) -> Result<(), ServerError> {
        refresh_sqlite(self, source, markdown).await
    }

    async fn rebuild_links(&mut self) -> Result<(), ServerError> {
        sqlx::query("DELETE FROM doc_links")
            .execute(&mut *self)
            .await
            .map_err(db_error)?;
        let docs: Vec<(String, String)> =
            sqlx::query_as("SELECT id, content_md FROM docs WHERE trashed_at IS NULL")
                .fetch_all(&mut *self)
                .await
                .map_err(db_error)?;
        for (id, markdown) in docs {
            let id = Uuid::parse_str(&id)
                .map_err(|err| ServerError::Storage(format!("doc id: {err}")))?;
            refresh_sqlite(self, id, &markdown).await?;
        }
        Ok(())
    }
}

impl LinkIndex for PgConnection {
    async fn refresh_links(&mut self, source: Uuid, markdown: &str) -> Result<(), ServerError> {
        refresh_pg(self, source, markdown).await
    }

    async fn rebuild_links(&mut self) -> Result<(), ServerError> {
        sqlx::query("DELETE FROM doc_links")
            .execute(&mut *self)
            .await
            .map_err(db_error)?;
        let docs: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT id, content_md FROM docs WHERE trashed_at IS NULL")
                .fetch_all(&mut *self)
                .await
                .map_err(db_error)?;
        for (id, markdown) in docs {
            refresh_pg(self, id, &markdown).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slugs(markdown: &str) -> Vec<String> {
        linked_slugs(markdown).into_iter().collect()
    }

    #[test]
    fn extracts_wiki_and_path_links_outside_code() {
        let markdown = "See [[alpha]] and [[beta|Beta doc]] plus [x](/d/gamma?v=1#top).\n\
             [ref]: /d/delta\n\
             `[[ignored-inline]]` and ``[y](/d/ignored-double)``\n\
             ```md\n[[ignored-fence]] [z](/d/ignored-fence-link)\n```\n\
             ~~~\n[[ignored-tilde]]\n~~~\n\
             After \\[\\[escaped\\_slug\\]\\] and [ext](https://example.com/d/nope) [[bad slug]]";
        assert_eq!(
            slugs(markdown),
            ["alpha", "beta", "delta", "escaped_slug", "gamma"]
        );
    }

    #[test]
    fn extracts_links_from_projected_markdown() {
        let actor = paraph_core::VerifiedActor {
            actor_key: "user:test".into(),
            display_name: "Test".into(),
            role: paraph_core::Role::Edit,
        };
        let source =
            "See [[wiki_target]] and [doc](/d/path-target#intro).\n\n```\n[[code-only]]\n```\n";
        let projected = crate::store::build_initial_doc_snapshot(Some((source, actor)), usize::MAX)
            .unwrap()
            .content_md;
        assert_eq!(
            slugs(&projected),
            ["path-target", "wiki_target"],
            "{projected}"
        );
    }

    #[test]
    fn code_spans_continue_across_lines_until_the_paragraph_ends() {
        assert_eq!(
            slugs("Start `code\n[[hidden]] more` then [[shown]]\n\nNew ` paragraph\n\n[[after]] `"),
            ["after", "shown"]
        );
    }

    #[test]
    fn fences_inside_blockquotes_hide_their_content() {
        let markdown = "> Quote [[quoted]]\n> ```\n> [[fenced]]\n> ```\n>  > ~~~\n>  > [[nested]]\n>  > ~~~\n\n[[outside]]";
        assert_eq!(slugs(markdown), ["outside", "quoted"]);
    }

    #[test]
    fn unclosed_fence_ends_with_its_blockquote() {
        let markdown =
            "> ```\n> [[fenced]]\n\n[[outside]]\n\n> > ~~~\n> > [[deep]]\n> [[shallower]]";
        assert_eq!(slugs(markdown), ["outside", "shallower"]);
    }

    #[test]
    fn unterminated_fence_hides_remaining_lines() {
        assert_eq!(slugs("[[a]]\n````\n[[b]]\n```\n[[c]]"), ["a"]);
        assert_eq!(slugs("``` `x` ```\n[[still-visible]]"), ["still-visible"]);
    }
}
