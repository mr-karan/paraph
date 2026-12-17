use serde_json::{json, Value};

// A trailing question mark marks an optional tool argument.
pub(crate) const TOOLS: &[(&str, &str, &str)] = &[
    (
        "docs_list",
        "Search accessible documents",
        "q? status? teamId? scope? tag? folderId? limit? offset?",
    ),
    (
        "templates_list",
        "List available document templates",
        "teamId?",
    ),
    (
        "list_folders",
        "List accessible personal and team folders",
        "teamId? scope?",
    ),
    (
        "get_backlinks",
        "List accessible documents that link to a document",
        "docId",
    ),
    ("doc_read", "Read the current document", "docId mode?"),
    (
        "doc_outline",
        "Read the document heading hierarchy",
        "docId",
    ),
    (
        "doc_create",
        "Create a document from Markdown or a template",
        "title? markdown? tags? teamId? templateId? folderId?",
    ),
    (
        "doc_update_meta",
        "Update document metadata or trash status",
        "docId title? tags? trashed?",
    ),
    (
        "doc_edit_markdown",
        "Replace Markdown directly or propose changes",
        "docId markdown mode expectedFrontiersHash?",
    ),
    (
        "doc_patch_section",
        "Replace one section body or one exact substring",
        "docId heading? oldText? newText mode expectedFrontiersHash?",
    ),
    ("suggestions_list", "List open suggestions", "docId"),
    (
        "suggestion_resolve",
        "Use suggestionId and revision from suggestions_list for one proposal, or suggestions containing each reviewed id and revision for bulk decisions.",
        "docId action suggestionId? revision? suggestions?",
    ),
    (
        "comments_list",
        "List document discussions",
        "docId status?",
    ),
    (
        "comment_create",
        "Start a document discussion",
        "docId bodyMd quotedText? suggestionId?",
    ),
    (
        "comment_reply",
        "Reply to a discussion",
        "docId commentId bodyMd",
    ),
    (
        "comment_resolve",
        "Resolve or reopen a discussion",
        "docId commentId resolved",
    ),
    ("versions_list", "List document versions", "docId limit?"),
    ("version_create", "Save a named version", "docId label?"),
    (
        "version_diff",
        "Compare a version with another version or current text",
        "docId fromVersionId toVersionId?",
    ),
    ("approvals_list", "List document approvals", "docId"),
    (
        "review_request",
        "Request review from users or teams",
        "docId reviewerIds? teamIds?",
    ),
    (
        "approval_submit",
        "Submit a nominated reviewer’s decision. Approval requires expectedFrontiersHash from doc_read. API tokens require Edit or Owner.",
        "docId status note? expectedFrontiersHash?",
    ),
    ("doc_members_list", "List document members", "docId"),
    (
        "doc_member_upsert",
        "Set a user's document role",
        "docId userId? email? role ifMissing?",
    ),
    ("doc_teams_list", "List document team grants", "docId"),
    (
        "doc_team_upsert",
        "Set a team's document role",
        "docId teamId role ifMissing?",
    ),
    ("share_links_list", "List document share links", "docId"),
    (
        "share_link_create",
        "Create a document share link",
        "docId label? role requireLogin? expiresInSecs? maxUses?",
    ),
    ("teams_list", "List workspace teams", "q? scope?"),
    ("users_search", "Search workspace users", "q? limit?"),
    (
        "audit_logs_list",
        "Search the instance audit log",
        "docId? actorUserId? action? limit? offset?",
    ),
];
fn kind(key: &str) -> &'static str {
    match key {
        "limit" | "offset" | "expiresInSecs" | "maxUses" => "integer",
        "trashed" | "resolved" | "ifMissing" | "requireLogin" => "boolean",
        "tags" | "reviewerIds" | "teamIds" | "suggestions" => "array",
        _ => "string",
    }
}
pub(super) fn tools() -> Value {
    let tools: Vec<_> = TOOLS
        .iter()
        .map(|(name, description, args)| {
            let mut properties = json!({});
            let mut required = Vec::new();
            for field in args.split_whitespace() {
                let key = field.trim_end_matches('?');
                if key == field {
                    required.push(key);
                }
                let mut schema = json!({"type":kind(key)});
                if key == "folderId"
                    || (key == "teamId" && matches!(*name, "templates_list" | "list_folders"))
                {
                    schema["format"] = json!("uuid");
                }
                if key == "suggestions" {
                    schema["items"] = json!({"type":"object","properties":{"id":{"type":"string"},"revision":{"type":"string"}},"required":["id","revision"],"additionalProperties":false});
                } else if kind(key) == "array" {
                    schema["items"] = json!({"type":"string"});
                }
                let options: &[&str] = match (*name, key) {
                    ("doc_read", "mode") => &["accepted", "critic"],
                    ("doc_edit_markdown" | "doc_patch_section", "mode") => &["edit", "suggest"],
                    ("suggestion_resolve", "action") => {
                        &["accept", "reject", "accept_all", "reject_all"]
                    }
                    ("approval_submit", "status") => &["approved", "changes_requested"],
                    ("list_folders", "scope") => &["personal", "all"],
                    _ => &[],
                };
                if !options.is_empty() {
                    schema["enum"] = json!(options);
                }
                properties[key] = schema;
            }
            let mut tool = json!({
                "name":name,
                "description":description,
                "inputSchema":{
                    "type":"object",
                    "properties":properties,
                    "required":required,
                    "additionalProperties":false
                }
            });
            if matches!(*name, "templates_list" | "list_folders" | "get_backlinks") {
                tool["annotations"] = json!({"readOnlyHint":true});
            }
            tool
        })
        .collect();
    json!({"tools":tools})
}

pub(super) fn validate(name: &str, args: &Value) -> Result<(), String> {
    let fields = TOOLS
        .iter()
        .find(|(n, _, _)| *n == name)
        .ok_or("unknown tool")?
        .2;
    let object = args.as_object().ok_or("expected an arguments object")?;
    if object.keys().any(|k| {
        !fields
            .split_whitespace()
            .any(|f| f.trim_end_matches('?') == k)
    }) {
        return Err("unknown argument".into());
    }
    for field in fields.split_whitespace() {
        let key = field.trim_end_matches('?');
        let Some(v) = object.get(key) else {
            if key != field {
                continue;
            }
            return Err(format!("missing {key}"));
        };
        if !match kind(key) {
            "string" => v.is_string(),
            "boolean" => v.is_boolean(),
            "integer" => v.as_u64().is_some(),
            "array" if key == "suggestions" => v.is_array(),
            "array" => v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
            _ => false,
        } {
            return Err(format!("invalid {key}"));
        }
    }
    Ok(())
}
pub(super) const PROMPTS: &[(&str, &str)] = &[
("write_rfc","Draft an RFC with context, goals, proposed changes, alternatives and unresolved questions."),
("review_doc_as_suggestions","Read the document and propose specific improvements using suggestion mode."),
("address_review_comments","Read open comments and suggest changes addressing the reviewers' concerns. Reply to each thread with the proposed resolution."),
("summarize_changes_since_approval","Identify the latest approved version and summarize subsequent changes using the version diff."),
];
