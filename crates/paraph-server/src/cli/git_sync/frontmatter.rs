//! Deterministic YAML frontmatter for synced documents, with a tolerant reader for hand edits.

use serde::Serialize;
use uuid::Uuid;

/// Fields rendered into a document file.
pub(super) struct Rendered<'a> {
    pub(super) id: Uuid,
    pub(super) slug: &'a str,
    pub(super) title: &'a str,
    pub(super) tags: &'a [String],
    pub(super) folder: &'a str,
}

impl Rendered<'_> {
    pub(super) fn file(&self, body: &str) -> String {
        let mut out = format!(
            "---\nparaph_id: {}\nslug: {}\ntitle: {}\ntags: {}\nfolder: {}\n---\n\n",
            self.id,
            self.slug,
            json(self.title),
            json(self.tags),
            json(self.folder),
        );
        let body = body.trim_end_matches('\n');
        if !body.is_empty() {
            out.push_str(body);
            out.push('\n');
        }
        out
    }
}

/// JSON strings and arrays are valid YAML flow scalars and sequences.
fn json<T: Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).expect("frontmatter values serialize")
}

/// Frontmatter and body parsed from a Markdown file.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Parsed {
    pub(super) unknown_metadata: bool,
    pub(super) id: Option<Uuid>,
    pub(super) slug: Option<String>,
    pub(super) title: Option<String>,
    pub(super) tags: Option<Vec<String>>,
    pub(super) body: String,
}

pub(super) fn parse_file(text: &str) -> Parsed {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return Parsed {
            body: text.to_owned(),
            ..Parsed::default()
        };
    };
    let mut lines = rest.split_inclusive('\n');
    let mut header = Vec::new();
    let mut closed = false;
    for line in lines.by_ref() {
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        header.push(line.trim_end());
    }
    if !closed {
        return Parsed {
            body: text.to_owned(),
            ..Parsed::default()
        };
    }
    let body: String = lines.collect();
    let mut parsed = Parsed {
        body: body
            .strip_prefix("\r\n")
            .or_else(|| body.strip_prefix('\n'))
            .unwrap_or(&body)
            .to_owned(),
        ..Parsed::default()
    };
    let mut index = 0;
    while index < header.len() {
        let line = header[index];
        index += 1;
        let Some((key, value)) = line.split_once(':') else {
            parsed.unknown_metadata |= !line.trim().is_empty();
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "paraph_id" => parsed.id = Uuid::parse_str(&scalar(value)).ok(),
            "slug" => parsed.slug = Some(scalar(value)),
            "title" => parsed.title = Some(scalar(value)),
            "tags" if value.is_empty() => {
                let mut tags = Vec::new();
                while let Some(item) = header
                    .get(index)
                    .and_then(|l| l.trim_start().strip_prefix("- "))
                {
                    tags.push(scalar(item.trim()));
                    index += 1;
                }
                parsed.tags = Some(tags);
            }
            "tags" => parsed.tags = Some(sequence(value)),
            "folder" => {}
            _ => parsed.unknown_metadata = true,
        }
    }
    parsed
}

fn scalar(raw: &str) -> String {
    if raw.starts_with('"') {
        if let Ok(value) = serde_json::from_str(raw) {
            return value;
        }
    }
    if let Some(inner) = raw.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
        return inner.replace("''", "'");
    }
    raw.to_owned()
}

fn sequence(raw: &str) -> Vec<String> {
    if let Ok(values) = serde_json::from_str(raw) {
        return values;
    }
    raw.trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|item| scalar(item.trim()))
        .filter(|item| !item.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmatter_round_trips_and_tolerates_hand_edits() {
        let id = Uuid::now_v7();
        let tags = vec!["a".to_owned(), "b \"q\"".to_owned()];
        let file = Rendered {
            id,
            slug: "note",
            title: "Title: \"quoted\"",
            tags: &tags,
            folder: "Eng/RFCs",
        }
        .file("# Heading\n\nBody\n\n");
        assert!(file.ends_with("# Heading\n\nBody\n"));
        let parsed = parse_file(&file);
        assert_eq!(parsed.id, Some(id));
        assert_eq!(parsed.title.as_deref(), Some("Title: \"quoted\""));
        assert_eq!(parsed.tags, Some(tags));
        assert_eq!(parsed.body, "# Heading\n\nBody\n");

        let hand = parse_file("---\ntitle: 'It''s'\ntags:\n  - x\n  - y\n---\nText\n");
        assert_eq!(hand.title.as_deref(), Some("It's"));
        assert_eq!(hand.tags, Some(vec!["x".into(), "y".into()]));
        assert_eq!(hand.body, "Text\n");
        assert_eq!(parse_file("no frontmatter").body, "no frontmatter");
        assert_eq!(parse_file("---\nunclosed").body, "---\nunclosed");
    }
}
