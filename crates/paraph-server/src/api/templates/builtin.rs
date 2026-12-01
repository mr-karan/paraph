use crate::store::templates::TemplateItem;
use time::OffsetDateTime;

pub(super) fn items() -> impl Iterator<Item = TemplateItem> {
    [
        (
            "builtin:blank",
            "Blank document",
            "general",
            "Start with an empty page.",
            "",
        ),
        (
            "builtin:rfc",
            "RFC / Technical spec",
            "engineering",
            "Structured technical proposal with context, architecture diagram, and rollout plan.",
            include_str!("rfc.md"),
        ),
        (
            "builtin:adr",
            "Architecture decision record",
            "engineering",
            "Document context, decision, status, and consequences.",
            include_str!("adr.md"),
        ),
        (
            "builtin:meeting-notes",
            "Meeting notes",
            "meetings",
            "Capture attendees, agenda, decisions, and action items.",
            include_str!("meeting.md"),
        ),
        (
            "builtin:postmortem",
            "Incident postmortem",
            "operations",
            "Blameless incident summary, timeline table, root cause, and follow-ups.",
            include_str!("postmortem.md"),
        ),
    ]
    .into_iter()
    .map(|(id, name, category, description, body)| TemplateItem {
        id: id.into(),
        name: name.into(),
        category: category.into(),
        description: description.into(),
        body_md: body.into(),
        builtin: true,
        team_id: None,
        team_name: None,
        created_by: None,
        created_at: OffsetDateTime::UNIX_EPOCH,
        updated_at: OffsetDateTime::UNIX_EPOCH,
    })
}
