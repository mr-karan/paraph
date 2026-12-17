use loro::{Container, ContainerTrait, ExportMode, LoroDoc, LoroText, ToJson, ValueOrContainer};
use paraph_core::{
    apply_raw_markdown_edit, check_approval_staleness, compute_frontiers_attestation_hash,
    diff_prosemirror_versions, export_prosemirror_json, init_empty_doc, parse_markdown_to_blocks,
    project_markdown, project_markdown_with_comments, validate_doc_schema, validate_suggest_update,
    ApprovalFreshness, AuthorAttribution, DiffOp, DiffSide, LineBadge, LineBadgeKind,
    MarkdownDiffStats, MarkdownExportMode, ResolvedCommentSpan, Role, VerifiedActor,
    ViewProjection, WriteMode, CHILDREN_KEY, ROOT_DOC_KEY,
};
use serde_json::json;

fn actor(role: Role) -> VerifiedActor {
    VerifiedActor {
        actor_key: "user:alex".into(),
        display_name: "Alex".into(),
        role,
    }
}

fn edit(doc: &LoroDoc, markdown: &str) -> MarkdownDiffStats {
    apply_raw_markdown_edit(doc, markdown, WriteMode::DirectEdit, &actor(Role::Edit)).unwrap()
}

fn document(markdown: &str) -> LoroDoc {
    let doc = LoroDoc::new();
    init_empty_doc(&doc).unwrap();
    edit(&doc, markdown);
    validate_doc_schema(&doc).unwrap();
    doc
}

fn text_at(doc: &LoroDoc, block: usize, child: usize) -> LoroText {
    let Some(ValueOrContainer::Container(Container::List(blocks))) =
        doc.get_map(ROOT_DOC_KEY).get(CHILDREN_KEY)
    else {
        panic!("missing document blocks");
    };
    let Some(ValueOrContainer::Container(Container::Map(block))) = blocks.get(block) else {
        panic!("missing block");
    };
    let Some(ValueOrContainer::Container(Container::List(children))) = block.get(CHILDREN_KEY)
    else {
        panic!("missing text block children");
    };
    let Some(ValueOrContainer::Container(Container::Text(text))) = children.get(child) else {
        panic!("missing text container");
    };
    text
}

fn markdown(doc: &LoroDoc) -> String {
    project_markdown(doc, MarkdownExportMode::AcceptedBaseline)
        .unwrap()
        .markdown
}

fn baseline(doc: &LoroDoc) -> Vec<u8> {
    export_prosemirror_json(doc, ViewProjection::AcceptedBaseline).unwrap()
}

fn suggest_meta(id: &str) -> loro::LoroValue {
    loro::LoroValue::from_json(&json!({
        "id": id, "authorId": "user:maya", "authorName": "Maya", "createdAt": 1, "parentId": null
    }).to_string())
}

#[test]
fn markdown_suggestions_track_whole_words_and_phrases() {
    for (before, after, deleted, inserted) in [
        (
            "Hold the digest until every route has reported its overnight count.",
            "Hold the digest until the night supervisor confirms the final route count.",
            vec!["every route has reported its overnight"],
            vec!["the night supervisor confirms the final route"],
        ),
        (
            "A late route.",
            "A later route.",
            vec!["late"],
            vec!["later"],
        ),
        (
            "Routes close.",
            "Routes close. Send one digest.",
            vec![],
            vec![" Send one digest."],
        ),
        ("Ready, dispatch.", "Ready; dispatch.", vec![","], vec![";"]),
        (
            "north—intercontinental—east",
            "north:intercontinental:east",
            vec!["—", "—"],
            vec![":", ":"],
        ),
        ("到站，发车。", "到港，发车。", vec!["站"], vec!["港"]),
        (
            "Driver 👩🏽‍🚒 ready.",
            "Driver 👩🏽‍🔧 ready.",
            vec!["👩🏽‍🚒"],
            vec!["👩🏽‍🔧"],
        ),
        (
            "red depot east",
            "tan depot west",
            vec!["red", "east"],
            vec!["tan", "west"],
        ),
    ] {
        let doc = document(before);
        apply_raw_markdown_edit(
            &doc,
            after,
            WriteMode::AsSuggestion {
                sug_id: "change".into(),
                now_ms: 1,
            },
            &actor(Role::Suggest),
        )
        .unwrap();
        let rich = text_at(&doc, 0, 0).get_richtext_value().to_json_value();
        let marked = |key: &str| -> Vec<&str> {
            rich.as_array()
                .unwrap()
                .iter()
                .filter(|run| !run["attributes"][key].is_null())
                .map(|run| run["insert"].as_str().unwrap())
                .collect()
        };
        assert_eq!(marked("suggestionDelete:change"), deleted, "{before}");
        assert_eq!(marked("suggestionInsert:change"), inserted, "{after}");
        assert_eq!(markdown(&doc), before);
        paraph_core::accept_suggestion(&doc, "change").unwrap();
        assert_eq!(markdown(&doc), after);
    }
}

fn assert_edit_round_trip(before: &str, after: &str) {
    let doc = document(before);
    let proposed = doc.fork();
    apply_raw_markdown_edit(
        &proposed,
        after,
        WriteMode::AsSuggestion {
            sug_id: "change".into(),
            now_ms: 1,
        },
        &actor(Role::Suggest),
    )
    .unwrap();
    let rejected = proposed.fork();
    paraph_core::reject_suggestion(&rejected, "change").unwrap();
    assert_eq!(
        text_at(&rejected, 0, 0).to_string(),
        before,
        "reject {before:?} → {after:?}"
    );
    paraph_core::accept_suggestion(&proposed, "change").unwrap();
    assert_eq!(
        text_at(&proposed, 0, 0).to_string(),
        after,
        "accept {before:?} → {after:?}"
    );
    edit(&doc, after);
    assert_eq!(
        text_at(&doc, 0, 0).to_string(),
        after,
        "direct {before:?} → {after:?}"
    );
}

#[test]
fn shifted_insert_and_delete_ranges_round_trip() {
    for (before, after) in [
        ("👩🏽‍🚒is", "is , is . 本"),
        (
            "passingilfailss本passing,failingnotpassing",
            "passing il fail    ss passing , 本 not",
        ),
        ("can't is x x 👩🏽‍🚒 the ,", "pass a x 👩🏽‍🚒 the ,"),
        ("The test is passing", "The build is failing"),
    ] {
        assert_edit_round_trip(before, after);
        let diff = diff_prosemirror_versions(
            &baseline(&document(before)),
            &baseline(&document(after)),
            &[],
        )
        .unwrap();
        for (omit, expected) in [(DiffOp::Insert, before), (DiffOp::Delete, after)] {
            let side: String = diff[0]
                .segments
                .iter()
                .filter(|s| s.op != omit)
                .map(|s| s.text.as_str())
                .collect();
            assert_eq!(side, expected);
        }
    }
}

#[test]
fn code_and_link_replacements_resolve_with_the_original_format() {
    for (before, after) in [
        ("Use `first` here.", "Use `last` here."),
        (
            "See [first](https://example.org).",
            "See [last](https://example.org).",
        ),
    ] {
        let doc = document(before);
        apply_raw_markdown_edit(
            &doc,
            after,
            WriteMode::AsSuggestion {
                sug_id: "change".into(),
                now_ms: 1,
            },
            &actor(Role::Suggest),
        )
        .unwrap();
        let rejected = doc.fork();
        paraph_core::reject_suggestion(&rejected, "change").unwrap();
        assert_eq!(markdown(&rejected), before);
        paraph_core::accept_suggestion(&doc, "change").unwrap();
        assert_eq!(markdown(&doc), after);
    }
}

const MAYA: &str = "user:maya";
const CLAUDE: &str = "user:alex/token:claude";

fn assert_pending_edit_merges(before: &str, edits: [(&str, &str); 2], expected: &str) {
    let doc = document(before);
    for (id, (key, source)) in ["first", "second"].into_iter().zip(edits) {
        apply_raw_markdown_edit(
            &doc,
            source,
            WriteMode::AsSuggestion {
                sug_id: id.into(),
                now_ms: 1,
            },
            &VerifiedActor {
                actor_key: key.into(),
                display_name: id.into(),
                role: Role::Suggest,
            },
        )
        .unwrap();
    }
    for order in [["first", "second"], ["second", "first"]] {
        let merged = doc.fork();
        for id in order {
            paraph_core::accept_suggestion(&merged, id).unwrap();
        }
        assert_eq!(
            text_at(&merged, 0, 0).to_string(),
            expected,
            "{before:?}, {edits:?}, {order:?}"
        );
    }
}

#[test]
fn folding_keeps_pending_insertions_on_either_side_of_an_equal_word() {
    for (before, rewrite) in [
        ("The test is passing", "The build is failing"),
        ("The build is failing", "The test is passing"),
    ] {
        for insertion in [" very is ", " is very "] {
            assert_pending_edit_merges(
                before,
                [
                    (MAYA, &before.replace(" is ", insertion)),
                    (CLAUDE, rewrite),
                ],
                &rewrite.replace(" is ", insertion),
            );
        }
    }
}

// The folded rewrite stores one deletion followed by one insertion. It has no
// shared glyph for "is" on which to anchor a subsequent insertion on both sides
// of the rewrite. The later text inherits the deletion and disappears on accept.
#[test]
#[ignore = "inserting into an already folded replacement needs an anchor in both versions"]
fn insertion_submitted_after_a_folded_rewrite_survives_acceptance() {
    for insertion in [" very is ", " is very "] {
        assert_pending_edit_merges(
            "The test is passing",
            [
                (CLAUDE, "The build is failing"),
                (MAYA, &"The test is passing".replace(" is ", insertion)),
            ],
            &"The build is failing".replace(" is ", insertion),
        );
    }
}

#[test]
fn seeded_word_edits_round_trip() {
    const TOKENS: &[&str] = &[
        "is",
        "fail",
        "passing",
        "can't",
        "the",
        "x",
        "本",
        "夜",
        "👩🏽‍🚒",
        "🚚",
        ",",
        ".",
        " ",
        "   ",
    ];
    let mut state = 0x6c6f726fu64;
    let mut pick = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    let mut checked = 0;
    while checked < 3000 {
        let mut phrase = || {
            let count = 2 + pick(9);
            (0..count)
                .map(|_| TOKENS[pick(TOKENS.len())])
                .collect::<String>()
        };
        let before = phrase();
        let after = phrase();
        let (before, after) = (before.trim(), after.trim());
        if !before.is_empty() && !after.is_empty() && before != after {
            assert_edit_round_trip(before, after);
            // Keep the shared word and its delimiters unique, so both flanks can
            // contain arbitrary whitespace and still have one expected merge.
            if checked % 5 == 0 {
                let (pending, middle) = match pick(3) {
                    0 => ("train/🚚/of/depot", "🚚/of"),
                    1 => ("train/of/🚚/depot", "of/🚚"),
                    _ => ("train/depot", ""),
                };
                let expected = if middle.is_empty() {
                    format!("{before}/{after}")
                } else {
                    format!("{before}/{middle}/{after}")
                };
                assert_pending_edit_merges(
                    "train/of/depot",
                    [(MAYA, pending), (CLAUDE, &format!("{before}/of/{after}"))],
                    &expected,
                );
            }
            checked += 1;
        }
    }
}

#[test]
fn folded_replacement_preserves_another_authors_pending_word() {
    for mark in ["suggestionDelete:maya", "suggestionFormat:maya:bold"] {
        let doc = document("The test is passing");
        let text = text_at(&doc, 0, 0);
        let mut meta = suggest_meta("maya").to_json_value();
        if mark.starts_with("suggestionFormat:") {
            meta["markType"] = json!("bold");
            meta["op"] = json!("add");
        }
        text.mark(9..11, mark, loro::LoroValue::from_json(&meta.to_string()))
            .unwrap();
        doc.commit();
        let stats = apply_raw_markdown_edit(
            &doc,
            "The build is failing",
            WriteMode::AsSuggestion {
                sug_id: "agent".into(),
                now_ms: 2,
            },
            &actor(Role::Suggest),
        )
        .unwrap();
        assert!(stats.superseded_suggestion_ids.is_empty());
        paraph_core::accept_suggestion(&doc, "agent").unwrap();
        assert_eq!(markdown(&doc), "The build is failing");
        let open = paraph_core::extract_open_suggestions(&doc).unwrap();
        assert_eq!(
            open.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["maya"]
        );
        let runs = text.get_richtext_value().to_json_value();
        let marked = runs
            .as_array()
            .unwrap()
            .iter()
            .filter(|run| !run["attributes"][mark].is_null())
            .map(|run| run["insert"].as_str().unwrap())
            .collect::<String>();
        assert_eq!(marked, "is");
        paraph_core::accept_suggestion(&doc, "maya").unwrap();
        let expected = if mark.starts_with("suggestionFormat:") {
            "The build **is** failing"
        } else {
            "The build  failing"
        };
        assert_eq!(markdown(&doc), expected);
    }
}

#[test]
fn raw_edit_preserves_exact_anchors_and_pending_suggestions() {
    use loro::cursor::Side;

    let doc = document("A kep word remains.\n\nRewrite all of this.\n\nStill here.");
    let first = text_at(&doc, 0, 0);
    let last = text_at(&doc, 2, 0);
    first
        .mark(6..10, "suggestionDelete:word", suggest_meta("word"))
        .unwrap();
    last.insert(6, "right ").unwrap();
    last.mark(6..12, "suggestionInsert:right", suggest_meta("right"))
        .unwrap();
    doc.commit();

    let word = first.get_cursor(7, Side::Middle).unwrap();
    let remains = first.get_cursor(13, Side::Middle).unwrap();
    let here = last.get_cursor(13, Side::Middle).unwrap();
    let last_rich = last.get_richtext_value();

    let stats = edit(
        &doc,
        "A keep word remains.\n\nA new paragraph.\n\nStill here.",
    );
    assert_eq!(
        stats,
        MarkdownDiffStats {
            blocks_unchanged: 1,
            blocks_modified: 2,
            ..MarkdownDiffStats::default()
        }
    );
    assert_eq!(first.id(), text_at(&doc, 0, 0).id());
    let recreated = first.get_cursor(8, Side::Middle).unwrap();
    assert_eq!(
        (word.id, &word.container, word.side),
        (recreated.id, &recreated.container, recreated.side)
    );
    assert_eq!(doc.get_cursor_pos(&word).unwrap().current.pos, 8);
    let recreated = first.get_cursor(14, Side::Middle).unwrap();
    assert_eq!(
        (remains.id, &remains.container, remains.side),
        (recreated.id, &recreated.container, recreated.side)
    );
    assert_eq!(doc.get_cursor_pos(&remains).unwrap().current.pos, 14);
    assert_eq!(last.id(), text_at(&doc, 2, 0).id());
    let recreated = last.get_cursor(13, Side::Middle).unwrap();
    assert_eq!(
        (here.id, &here.container, here.side),
        (recreated.id, &recreated.container, recreated.side)
    );
    assert_eq!(doc.get_cursor_pos(&here).unwrap().current.pos, 13);
    assert_eq!(last_rich, last.get_richtext_value());
    assert!(first
        .get_richtext_value()
        .to_json_value()
        .to_string()
        .contains("suggestionDelete:word"));

    let version = doc.oplog_vv();
    assert_eq!(edit(&doc, &markdown(&doc)).blocks_unchanged, 3);
    assert_eq!(version, doc.oplog_vv());
}

#[test]
fn partial_supersession_preserves_unaffected_marks_and_is_unreported() {
    let doc = document("hello world");
    let text = text_at(&doc, 0, 0);
    text.mark(0..11, "suggestionDelete:shared", suggest_meta("shared"))
        .unwrap();
    doc.commit();

    let stats = edit(&doc, "**hello** planet");
    assert!(stats.superseded_suggestion_ids.is_empty());
    let review = project_markdown(&doc, MarkdownExportMode::CriticMarkup)
        .unwrap()
        .markdown;
    assert_eq!(markdown(&doc), "**hello** planet");
    assert!(review.starts_with("**hello**"));
    assert!(!review.contains("{--**hello**"));
    assert!(review.contains("{-- "));
}

#[test]
fn gfm_round_trip_preserves_structure_and_escapes_raw_html() {
    let source = r#"# Heading

> Quote with **bold**, *italic*, ~~strike~~, and `code`.

3. ordered
4. next

- [x] first
- [ ] second
  - child

| Left | Mid | Right |
| :--- | :---: | ---: |
| a\|b | `a\|b` | [link](https://example.org "title") |

```rust
fn main() {}

```

[local](/notes) ![alt](/api/v1/attachments/x.png "Image") [paren](https://example.org/one(two))\
next

---

<script>alert(1)</script>

[unsafe](javascript:alert) ![unsafe image](javascript:alert)"#;

    let blocks = parse_markdown_to_blocks(source).unwrap();
    let doc = document(source);
    let projected = markdown(&doc);
    assert!(projected.contains("| :--- | :---: | ---: |"));
    assert!(projected.contains("- [x] first"));
    assert!(projected.contains("![alt](/api/v1/attachments/x.png \"Image\")"));
    assert!(projected.contains("```rust\nfn main() {}\n\n```"));
    assert!(projected.contains(r"\<script\>alert(1)\</script\>"));
    assert!(!projected.contains("javascript:"));
    assert_eq!(parse_markdown_to_blocks(&projected).unwrap(), blocks);

    let version = doc.oplog_vv();
    assert_eq!(edit(&doc, &projected).blocks_unchanged, blocks.len());
    assert_eq!(doc.oplog_vv(), version);
}

#[test]
fn revision_as_suggestion_keeps_baseline_and_groups_text_format_and_blocks() {
    let doc = document("The old fox.\n\nKeep me.\n\n---");
    let before = doc.fork();
    let vv = before.oplog_vv();
    let stats = apply_raw_markdown_edit(
        &doc,
        "The **new** fox.\n\nKeep me.\n\n> Inserted.",
        WriteMode::AsSuggestion {
            sug_id: "revision".into(),
            now_ms: 23,
        },
        &actor(Role::Suggest),
    )
    .unwrap();
    assert_eq!(
        stats,
        MarkdownDiffStats {
            blocks_unchanged: 1,
            blocks_modified: 1,
            blocks_inserted: 1,
            blocks_deleted: 1,
            ..MarkdownDiffStats::default()
        }
    );
    assert_eq!(markdown(&doc), "The old fox.\n\nKeep me.\n\n---");
    let update = doc.export(ExportMode::updates(&vv)).unwrap();
    let result = validate_suggest_update(
        &before,
        &mut None,
        &update,
        &actor(Role::Suggest),
        1_000_000,
    )
    .unwrap();
    assert_eq!(result.touched_suggestion_ids, ["revision"]);
    let critic = project_markdown(&doc, MarkdownExportMode::CriticMarkup)
        .unwrap()
        .markdown;
    assert!(critic.contains("{~~old~>"));
    assert!(critic.contains("{++> "));
    assert!(critic.contains("{-------}"));
}

#[test]
fn comments_and_suggestions_follow_rendered_lines_and_utf16_offsets() {
    let doc = document("First.\n\nEmoji 😀 **bold**.  \nNext line.\n\n```txt\ncode\nline two\n```");
    let first_line = text_at(&doc, 1, 0);
    let second_line = text_at(&doc, 1, 2);
    let code = text_at(&doc, 2, 0);
    second_line
        .mark(0..4, "suggestionDelete:one", suggest_meta("one"))
        .unwrap();
    second_line
        .mark(5..9, "suggestionDelete:one", suggest_meta("one"))
        .unwrap();
    code.mark(5..9, "suggestionDelete:two", suggest_meta("two"))
        .unwrap();
    doc.commit();
    let comments = [
        ResolvedCommentSpan {
            comment_id: "emoji".into(),
            container_id: first_line.id().to_string(),
            start_utf16: 6,
            end_utf16: 8,
            author_name: "Maya".into(),
            body_preview: "Nice".into(),
        },
        ResolvedCommentSpan {
            comment_id: "word".into(),
            container_id: second_line.id().to_string(),
            start_utf16: 5,
            end_utf16: 9,
            author_name: "Alex".into(),
            body_preview: "Check".into(),
        },
        ResolvedCommentSpan {
            comment_id: "code".into(),
            container_id: code.id().to_string(),
            start_utf16: 5,
            end_utf16: 9,
            author_name: "Maya".into(),
            body_preview: "Test".into(),
        },
    ];
    let expected = vec![
        LineBadge {
            line: 3,
            kind: LineBadgeKind::Comment,
            count: 1,
        },
        LineBadge {
            line: 4,
            kind: LineBadgeKind::Comment,
            count: 1,
        },
        LineBadge {
            line: 4,
            kind: LineBadgeKind::Suggestion,
            count: 1,
        },
        LineBadge {
            line: 8,
            kind: LineBadgeKind::Comment,
            count: 1,
        },
        LineBadge {
            line: 8,
            kind: LineBadgeKind::Suggestion,
            count: 1,
        },
    ];
    let clean =
        project_markdown_with_comments(&doc, MarkdownExportMode::AcceptedBaseline, &comments)
            .unwrap();
    assert_eq!(clean.markdown, markdown(&doc));
    assert_eq!(clean.line_badges, expected);
    let critic =
        project_markdown_with_comments(&doc, MarkdownExportMode::CriticMarkup, &comments).unwrap();
    assert_eq!(critic.line_badges, expected);
    assert!(critic
        .markdown
        .lines()
        .nth(2)
        .unwrap()
        .contains("{==😀==}{>>Maya: Nice<<} **bold**"));
    assert_eq!(
        critic.markdown.lines().nth(3).unwrap(),
        "{--Next--} {=={--line--}==}{>>Alex: Check<<}."
    );
    assert!(critic
        .markdown
        .lines()
        .nth(7)
        .unwrap()
        .contains("{=={--line--}==}{>>Maya: Test<<}"));
    assert!(project_markdown(&doc, MarkdownExportMode::CriticMarkup)
        .unwrap()
        .line_badges
        .is_empty());
}

#[test]
fn approval_detects_baseline_and_redline_changes_and_diffs_versions() {
    let digest = compute_frontiers_attestation_hash(b"frontiers", b"baseline");
    assert_eq!(
        digest,
        [
            203, 8, 46, 126, 15, 79, 106, 129, 168, 170, 193, 177, 15, 130, 66, 241, 250, 209, 58,
            93, 35, 187, 38, 197, 207, 182, 97, 184, 28, 122, 110, 30,
        ]
    );
    assert_ne!(
        digest,
        compute_frontiers_attestation_hash(b"other", b"baseline")
    );

    let doc = document("Keep.\n\nA cat.\n\n---");
    let approved = baseline(&doc);
    let split_text = br#"{"content":[{"content":[{"type":"text","text":"Keep."}],"type":"paragraph"},{"content":[{"text":"A ","type":"text"},{"marks":[],"type":"text","text":"cat."}],"type":"paragraph"},{"type":"horizontalRule","attrs":{},"content":[]}],"type":"doc"}"#;
    assert_eq!(
        check_approval_staleness(split_text, &doc).unwrap(),
        ApprovalFreshness::Fresh
    );

    let text = text_at(&doc, 0, 0);
    text.mark(0..4, "suggestionDelete:pending", suggest_meta("pending"))
        .unwrap();
    assert_eq!(
        check_approval_staleness(&approved, &doc).unwrap(),
        ApprovalFreshness::Outdated { edit_count: 1 }
    );
    text.unmark(0..4, "suggestionDelete:pending").unwrap();
    assert_eq!(
        check_approval_staleness(&approved, &doc).unwrap(),
        ApprovalFreshness::Fresh
    );

    edit(&doc, "Keep.\n\nA bat.\n\n> New block.");
    let author = AuthorAttribution {
        side: DiffSide::New,
        block_index: 1,
        author_id: "user:alex".into(),
        author_name: "Alex".into(),
    };
    assert_eq!(
        check_approval_staleness(&approved, &doc).unwrap(),
        ApprovalFreshness::Outdated { edit_count: 3 }
    );
    let version_diff =
        diff_prosemirror_versions(&approved, &baseline(&doc), std::slice::from_ref(&author))
            .unwrap();
    assert_eq!(version_diff.len(), 4);
    assert_eq!(version_diff[0].segments[0].op, DiffOp::Equal);
    let inline: Vec<_> = version_diff[1]
        .segments
        .iter()
        .map(|s| (s.op, s.text.as_str()))
        .collect();
    assert_eq!(
        inline,
        [
            (DiffOp::Equal, "A "),
            (DiffOp::Delete, "cat"),
            (DiffOp::Insert, "bat"),
            (DiffOp::Equal, ".")
        ]
    );
    assert_eq!(version_diff[1].segments[2].author.as_ref(), Some(&author));
    assert_eq!(version_diff[2].segments[0].op, DiffOp::Delete);
    assert_eq!(version_diff[3].segments[0].op, DiffOp::Insert);
}

#[test]
fn version_diffs_replace_words_and_fold_short_equal_runs() {
    use DiffOp::{Delete, Equal, Insert};

    for (before, after, expected) in [
        (
            "Tuesday",
            "Thursday",
            vec![(Delete, "Tuesday"), (Insert, "Thursday")],
        ),
        (
            "The test is passing.",
            "The build is failing.",
            vec![
                (Equal, "The "),
                (Delete, "test is passing"),
                (Insert, "build is failing"),
                (Equal, "."),
            ],
        ),
        (
            "Ready, go",
            "Ready! go",
            vec![
                (Equal, "Ready"),
                (Delete, ","),
                (Insert, "!"),
                (Equal, " go"),
            ],
        ),
        (
            "到站。",
            "到港。",
            vec![(Equal, "到"), (Delete, "站"), (Insert, "港"), (Equal, "。")],
        ),
        (
            "Go 👩🏽‍🚒",
            "Go 👩🏽‍🔧",
            vec![(Equal, "Go "), (Delete, "👩🏽‍🚒"), (Insert, "👩🏽‍🔧")],
        ),
        // A mark boundary inside a word must participate in the comparison.
        (
            "Tuesday",
            "**Tues**day",
            vec![(Delete, "Tuesday"), (Insert, "Tuesday")],
        ),
    ] {
        let diff = diff_prosemirror_versions(
            &baseline(&document(before)),
            &baseline(&document(after)),
            &[],
        )
        .unwrap();
        let segments: Vec<_> = diff[0]
            .segments
            .iter()
            .map(|s| (s.op, s.text.as_str()))
            .collect();
        assert_eq!(segments, expected, "{before} → {after}");
    }
}

#[test]
fn version_diffs_preserve_list_item_and_table_cell_boundaries() {
    use DiffOp::{Delete, Equal, Insert};

    for (before, after) in [
        ("- one\n- two", "- uno\n- dos"),
        (
            "| one | two |\n| --- | --- |",
            "| uno | dos |\n| --- | --- |",
        ),
    ] {
        let diff = diff_prosemirror_versions(
            &baseline(&document(before)),
            &baseline(&document(after)),
            &[],
        )
        .unwrap();
        let segments: Vec<_> = diff[0]
            .segments
            .iter()
            .map(|s| (s.op, s.text.as_str()))
            .collect();
        assert_eq!(
            segments,
            [
                (Delete, "one"),
                (Insert, "uno"),
                (Equal, "\n"),
                (Delete, "two"),
                (Insert, "dos")
            ],
            "{before}"
        );
    }
}

#[test]
fn hidden_insertions_keep_their_ids_and_badges_when_another_block_changes() {
    let doc = document("Start.\n\nInvisible\n\nLast.");
    let hidden = text_at(&doc, 1, 0);
    hidden
        .mark(0..9, "suggestionInsert:hidden", suggest_meta("hidden"))
        .unwrap();
    doc.commit();
    let stats = edit(&doc, "Start.\n\nLatest.");
    assert_eq!(stats.blocks_deleted, 0);
    assert_eq!(stats.blocks_modified, 1);
    assert_eq!(text_at(&doc, 1, 0).id(), hidden.id());
    assert_eq!(markdown(&doc), "Start.\n\nLatest.");
    let projected =
        project_markdown_with_comments(&doc, MarkdownExportMode::AcceptedBaseline, &[]).unwrap();
    assert_eq!(projected.markdown, markdown(&doc));
    assert_eq!(
        projected.line_badges,
        [LineBadge {
            line: 1,
            kind: LineBadgeKind::Suggestion,
            count: 1
        }]
    );
}

#[test]
fn conflicting_block_suggestion_fails_before_any_live_changes() {
    let doc = document("# Heading\n\nText.");
    let mode = |id: &str| WriteMode::AsSuggestion {
        sug_id: id.into(),
        now_ms: 10,
    };
    apply_raw_markdown_edit(
        &doc,
        "## Heading\n\nText.",
        mode("one"),
        &actor(Role::Suggest),
    )
    .unwrap();
    let version = doc.oplog_vv();
    let result = apply_raw_markdown_edit(
        &doc,
        "### Heading\n\nEdited.",
        mode("two"),
        &actor(Role::Suggest),
    );
    assert!(result.is_err());
    assert_eq!(doc.oplog_vv(), version);
    assert_eq!(markdown(&doc), "# Heading\n\nText.");
}

#[test]
fn adding_a_heading_marker_keeps_the_original_text_and_cursor() {
    let doc = document("Existing title");
    let original = text_at(&doc, 0, 0);
    let cursor = original.get_cursor(3, Default::default()).unwrap();
    let stats = edit(&doc, "## Existing title");
    let heading = text_at(&doc, 0, 0);
    assert_eq!(stats.blocks_modified, 1);
    assert_eq!(heading.id(), original.id());
    assert_eq!(
        heading.get_cursor(3, Default::default()).unwrap().id,
        cursor.id
    );
    assert_eq!(markdown(&doc), "## Existing title");
}

#[test]
fn a_pending_list_split_survives_an_edit_elsewhere() {
    let doc = LoroDoc::new();
    let pm = json!({
        "type": "doc", "content": [
            {
                "type": "bulletList", "content": [
                    {
                        "type": "listItem", "content": [
                            {"type": "paragraph", "content": [{"type": "text", "text": "first "}]}
                        ]
                    },
                    {
                        "type": "listItem", "attrs": {"suggestionBlock": {
                            "id": "split", "authorId": "user:maya", "authorName": "Maya",
                            "createdAt": 1, "op": "split"
                        }},
                        "content": [
                            {"type": "paragraph", "content": [{"type": "text", "text": "tail"}]}
                        ]
                    }
                ]
            },
            {"type": "paragraph", "content": [{"type": "text", "text": "old"}]}
        ]
    });
    paraph_core::import_prosemirror_json(&doc, &serde_json::to_vec(&pm).unwrap()).unwrap();
    assert_eq!(markdown(&doc), "- first \n\nold");
    let stats = edit(&doc, "- first \n\nnew");
    assert_eq!(stats.blocks_unchanged, 1);
    assert_eq!(stats.blocks_modified, 1);
    assert_eq!(markdown(&doc), "- first \n\nnew");
    let full: serde_json::Value =
        serde_json::from_slice(&export_prosemirror_json(&doc, ViewProjection::Full).unwrap())
            .unwrap();
    assert_eq!(full["content"][0], pm["content"][0]);

    let stats = edit(&doc, "- first piece\n\nnew");
    assert_eq!(stats.blocks_unchanged, 1);
    assert_eq!(stats.blocks_modified, 1);
    assert_eq!(markdown(&doc), "- first piece\n\nnew");
}

#[test]
fn unrelated_raw_append_preserves_non_round_tripping_blocks_and_tiptap_defaults() {
    let text = |text: &str| json!({"type":"text", "text":text});
    let paragraph = |children: Vec<_>| json!({"type":"paragraph", "content":children});
    let doc = LoroDoc::new();
    let cell = json!({"type":"tableHeader", "attrs":{"colspan":1,"rowspan":1,"align":"left"},
        "content":[paragraph(vec![text("Line 1"), json!({"type":"hardBreak"}), text("Line 2")])]});
    let pm = json!({"type":"doc","content":[
        paragraph(vec![json!({"type":"text","text":"link","marks":[{"type":"link",
            "attrs":{"href":"https://example.org", "target":"_blank", "rel":"noopener", "title":null}}]})]),
        paragraph(vec![]),
        paragraph(vec![text(" leading and trailing ")]),
        paragraph(vec![text("    indented")]),
        paragraph(vec![text("foo\n===")]),
        json!({"type":"heading","attrs":{"level":2},"content":[text("Title #")]}),
        json!({"type":"table","content":[{"type":"tableRow","content":[cell]}]}),
        paragraph(vec![]),
    ]});
    paraph_core::import_prosemirror_json(&doc, &serde_json::to_vec(&pm).unwrap()).unwrap();
    let full = || {
        serde_json::from_slice::<serde_json::Value>(
            &export_prosemirror_json(&doc, ViewProjection::Full).unwrap(),
        )
        .unwrap()
    };
    let original = full();
    let source = format!("{}\n\nAppended", markdown(&doc));
    let stats = edit(&doc, &source);
    assert_eq!(stats.blocks_modified, 0);
    assert_eq!(stats.blocks_deleted, 0);
    assert_eq!(stats.blocks_unchanged, 8);
    assert_eq!(stats.blocks_inserted, 1);
    let edited = full();
    let remaining: Vec<_> = edited["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|block| block["content"][0]["text"] != "Appended")
        .cloned()
        .collect();
    assert_eq!(json!(remaining), original["content"]);
}

#[test]
fn forty_thousand_character_rewrites_have_bounded_diff_work() {
    let doc = document(&"a".repeat(40_000));
    let old = baseline(&doc);
    let replacement = "b".repeat(40_000);
    let start = std::time::Instant::now();
    assert_eq!(edit(&doc, &replacement).blocks_modified, 1);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "raw edit took {:?}",
        start.elapsed()
    );
    assert_eq!(markdown(&doc), replacement);
    let current = baseline(&doc);
    let start = std::time::Instant::now();
    let diff = diff_prosemirror_versions(&old, &current, &[]).unwrap();
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "approval diff took {:?}",
        start.elapsed()
    );
    assert_eq!(diff[0].segments[0].text.len(), 40_000);
    assert_eq!(diff[0].segments[1].text, replacement);
}

#[test]
fn approving_full_snapshot_with_open_suggestions_is_fresh_until_edit_or_resolution() {
    let doc = document("# Title\n\nBefore");
    apply_raw_markdown_edit(
        &doc,
        "## Title\n\nBefore",
        WriteMode::AsSuggestion {
            sug_id: "heading".into(),
            now_ms: 1,
        },
        &actor(Role::Suggest),
    )
    .unwrap();
    let approved = export_prosemirror_json(&doc, ViewProjection::Full).unwrap();
    assert_eq!(
        check_approval_staleness(&approved, &doc).unwrap(),
        ApprovalFreshness::Fresh
    );

    let resolved = doc.fork();
    paraph_core::reject_suggestion(&resolved, "heading").unwrap();
    assert!(matches!(
        check_approval_staleness(&approved, &resolved).unwrap(),
        ApprovalFreshness::Outdated { .. }
    ));

    edit(&doc, "# Title\n\nAfter");
    assert!(matches!(
        check_approval_staleness(&approved, &doc).unwrap(),
        ApprovalFreshness::Outdated { .. }
    ));
    paraph_core::accept_suggestion(&doc, "heading").unwrap();
    assert_eq!(markdown(&doc), "## Title\n\nAfter");
}

#[test]
fn attribution_indexes_are_side_specific_and_block_metadata_changes_are_flagged() {
    let old = document("---\n\nOld");
    let new = document("## New");
    let old_author = AuthorAttribution {
        side: DiffSide::Old,
        block_index: 0,
        author_id: "old".into(),
        author_name: "Old".into(),
    };
    let new_author = AuthorAttribution {
        side: DiffSide::New,
        block_index: 0,
        author_id: "new".into(),
        author_name: "New".into(),
    };
    assert_eq!(serde_json::to_value(&old_author).unwrap()["side"], "old");
    assert_eq!(serde_json::to_value(&new_author).unwrap()["side"], "new");
    let diff = diff_prosemirror_versions(
        &baseline(&old),
        &baseline(&new),
        &[old_author.clone(), new_author.clone()],
    )
    .unwrap();
    let removed = diff
        .iter()
        .find(|block| block.old_index == Some(0))
        .unwrap();
    let changed = diff
        .iter()
        .find(|block| block.new_index == Some(0))
        .unwrap();
    assert_eq!(removed.segments[0].author.as_ref(), Some(&old_author));
    assert_eq!(changed.segments[1].author.as_ref(), Some(&new_author));
    assert!(changed.type_changed);
    assert!(changed.attrs_changed);
    assert!(!removed.type_changed);
    assert!(!removed.attrs_changed);
}

#[test]
fn fully_superseded_suggestion_is_absent_and_raw_edit_undo_restores_it() {
    let doc = document("old text");
    let text = text_at(&doc, 0, 0);
    text.mark(0..8, "suggestionDelete:pending", suggest_meta("pending"))
        .unwrap();
    doc.commit();
    let before = export_prosemirror_json(&doc, ViewProjection::Full).unwrap();
    let mut undo = loro::UndoManager::new(&doc);
    undo.add_exclude_origin_prefix("sys:");
    let stats = edit(&doc, "zzz");
    assert_eq!(stats.superseded_suggestion_ids, ["pending"]);
    assert!(paraph_core::extract_open_suggestions(&doc)
        .unwrap()
        .is_empty());
    assert!(undo.undo().unwrap());
    assert_eq!(
        export_prosemirror_json(&doc, ViewProjection::Full).unwrap(),
        before
    );
}

#[test]
fn critic_markup_escapes_braces_and_notes_each_overlapping_comment_once() {
    let doc = document(r"\{ab++\}cd");
    let text = text_at(&doc, 0, 0);
    let comments =
        [(0, 5, "First"), (2, 8, "Second")].map(|(start, end, label)| ResolvedCommentSpan {
            comment_id: label.into(),
            container_id: text.id().to_string(),
            start_utf16: start,
            end_utf16: end,
            author_name: label.into(),
            body_preview: "{note}".into(),
        });
    text.mark(0..6, "suggestionDelete:brace", suggest_meta("brace"))
        .unwrap();
    doc.commit();
    let critic = project_markdown_with_comments(&doc, MarkdownExportMode::CriticMarkup, &comments)
        .unwrap()
        .markdown;
    assert!(critic.contains(r"\{a"), "{critic}");
    assert!(critic.contains(r"\}"));
    assert_eq!(critic.matches(r"{>>First: \{note\}<<}").count(), 1);
    assert_eq!(critic.matches(r"{>>Second: \{note\}<<}").count(), 1);
    assert!(critic.find("{>>First").unwrap() < critic.find("{>>Second").unwrap());
}

#[test]
fn approval_hash_frames_inputs_and_invalid_pm_returns_errors() {
    assert_ne!(
        compute_frontiers_attestation_hash(b"ab", b"c"),
        compute_frontiers_attestation_hash(b"a", b"bc")
    );
    let invalid =
        br#"{"type":"doc","content":[{"type":"paragraph","content":[{"text":"missing type"}]}]}"#;
    assert!(diff_prosemirror_versions(invalid, invalid, &[]).is_err());
}

#[test]
fn raw_block_conversion_preserves_existing_inline_suggestions() {
    let doc = document("Title");
    text_at(&doc, 0, 0)
        .mark(0..2, "suggestionDelete:pending", suggest_meta("pending"))
        .unwrap();
    doc.commit();
    let version = doc.oplog_vv();
    let error = apply_raw_markdown_edit(
        &doc,
        "## Title",
        WriteMode::AsSuggestion {
            sug_id: "attr".into(),
            now_ms: 1,
        },
        &actor(Role::Suggest),
    )
    .unwrap_err();
    assert!(error.to_string().contains("block with open suggestions"));
    assert_eq!(doc.oplog_vv(), version);
    assert_eq!(
        paraph_core::extract_open_suggestions(&doc).unwrap()[0].id,
        "pending"
    );
}

// Original, compact fixtures modelled on the badge, guide and licence sections
// of the clap, Tokio and Serde READMEs. No upstream prose or assets are copied.
const REPOSITORY_FIXTURES: &[&str] = &[
    r#"# Parser

[![CI](https://img.shields.io/a)](https://example.com/build)
[![crate](./badges/crate.svg "Release")](../release "Versions")

See [the guide](docs/index.md) and ![shot](./assets/a.png). [Spaces](<docs/user guide.md>)

[MIT](LICENSE-MIT) or [Apache](LICENSE-APACHE)"#,
    r#"# Runtime

See [the guide][read] and [API](#api).

[read]: docs/index.md "Read me"

## API

1. [x] deploy
2. [ ] rollback
   - [ ] verify

[Mirror](git+ssh://host/repo) · [Call](tel:+123) · [Search](?q=x)"#,
    r#"### Formats \#

A claim.[^1] More.[^1]

[^1]: note with **emphasis** and [a link](../formats.md)

    Second paragraph.

f
\==="#,
];

#[test]
fn repository_markdown_round_trips_the_input_tree() {
    for source in REPOSITORY_FIXTURES {
        let doc = document(source);
        let expected = parse_markdown_to_blocks(source).unwrap();
        let export = markdown(&doc);
        assert_eq!(
            expected,
            parse_markdown_to_blocks(&export).unwrap(),
            "{export}"
        );
        assert_eq!(baseline(&doc), baseline(&document(&export)));
        assert!(edit(&doc, &format!("Nearby edit.\n\n{export}"))
            .warnings
            .is_empty());
        assert_eq!(
            expected,
            &parse_markdown_to_blocks(&markdown(&doc)).unwrap()[1..]
        );
    }
    let exports = REPOSITORY_FIXTURES
        .iter()
        .map(|source| markdown(&document(source)))
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "[the guide](docs/index.md",
        "![shot](./assets/a.png)",
        "[![CI](https://img.shields.io/a)](https://example.com/build)",
        "[API](#api)",
        "(git+ssh://host/repo)",
        "(tel:+123)",
        "1. [x] deploy\n2. [ ] rollback",
        "A claim.[^1]",
        "[^1]: note",
        "\n\n    Second paragraph.",
        r"### Formats \#",
        "f\n\\===",
    ] {
        assert!(
            exports.contains(expected),
            "{expected} missing in {exports}"
        );
    }
}

#[test]
fn markdown_suggest_role_round_trips_each_change() {
    for (old, new) in [
        ("Guide", "[Guide](docs/index.md)"),
        ("[Guide](#one)", "[Guide](#two)"),
        ("[Guide](docs/index.md)", "[Guide](../other.md)"),
        (
            "[Guide](https://old.example)",
            "[Guide](https://new.example)",
        ),
        ("Image", "![shot](./assets/a.png)"),
        ("![shot](a.png)", "![shot](b.png)"),
        ("![CI](badge.svg)", "[![CI](badge.svg)](build)"),
        ("[![CI](badge.svg)](build)", "[![CI](badge.svg)](other)"),
        ("Claim.", "Claim.[^1]\n\n[^1]: One\n\n    Two"),
        (
            "Claim.[^1]\n\n[^1]: One",
            "Claim.[^1]\n\n[^1]: One\n\n    Two",
        ),
        ("No tasks", "2. [x] deploy\n3. [ ] rollback"),
        ("2. [x] deploy", "3. [ ] deploy"),
        ("### hi", r"### hi \#"),
        ("f", "f\n\\==="),
        ("One", "**One**"),
        ("**One**", "*One*"),
    ] {
        let doc = document(old);
        let before = baseline(&doc);
        let stats = apply_raw_markdown_edit(
            &doc,
            new,
            WriteMode::AsSuggestion {
                sug_id: "revision".into(),
                now_ms: 1,
            },
            &actor(Role::Suggest),
        )
        .unwrap_or_else(|e| panic!("{old} -> {new}: {e}"));
        assert!(stats.warnings.is_empty());
        assert_eq!(baseline(&doc), before, "{old} -> {new}");
        let discarded = doc.fork();
        paraph_core::reject_suggestion(&discarded, "revision").unwrap();
        assert_eq!(baseline(&discarded), before, "{old} -> {new}");
        paraph_core::accept_suggestion(&doc, "revision").unwrap();
        assert_eq!(markdown(&doc), new, "{old} -> {new}");
        assert_eq!(
            parse_markdown_to_blocks(new).unwrap(),
            parse_markdown_to_blocks(&markdown(&doc)).unwrap()
        );
        assert!(paraph_core::extract_open_suggestions(&doc)
            .unwrap()
            .is_empty());
    }
}

#[test]
fn format_review_identifies_both_states_in_summary_and_critic() {
    for (before, after, changes) in [
        (
            "[Download](https://old.example/file)",
            "[Download](https://new.example/file)",
            vec!["https://old.example/file", "https://new.example/file"],
        ),
        (
            "[![CI](badge.svg)](old)",
            "[![CI](badge.svg)](new)",
            vec!["old", "new"],
        ),
        ("One", "**One**", vec!["bold off → on"]),
        ("**One**", "*One*", vec!["bold on → off", "italic off → on"]),
    ] {
        let doc = document(before);
        apply_raw_markdown_edit(
            &doc,
            after,
            WriteMode::AsSuggestion {
                sug_id: "fmt".into(),
                now_ms: 2,
            },
            &actor(Role::Suggest),
        )
        .unwrap();
        let summary = paraph_core::extract_open_suggestions(&doc)
            .unwrap()
            .remove(0)
            .summary_text;
        let critic = project_markdown(&doc, MarkdownExportMode::CriticMarkup)
            .unwrap()
            .markdown;
        assert!(
            critic.contains("{>>Format:") || critic.contains("{--"),
            "{critic}"
        );
        assert!(!critic.contains("{{>>"), "{critic}");
        for change in changes {
            assert!(summary.contains(change), "{summary}");
            assert!(critic.contains(change), "{critic}");
        }
        assert_eq!(markdown(&doc), before);
    }
}

#[test]
fn warns_about_loss_and_keeps_blocked_urls_out_of_the_document() {
    let doc = document("Safe");
    let stats = edit(&doc, "---\ntitle: Demo\n---\n\n<a>raw</a>\n\n[bad](JaVaScRiPt:x) ![alt](data:text/plain,x)\n\n[unused]: file.md");
    for warning in [
        "Front matter",
        "Raw HTML",
        "Blocked link",
        "Blocked image",
        "Unused",
    ] {
        assert!(
            stats.warnings.iter().any(|w| w.contains(warning)),
            "{stats:?}"
        );
    }
    assert!(!markdown(&doc).contains("JaVaScRiPt"));
    assert!(!markdown(&doc).contains("data:"));
    assert!(edit(&doc, "```html\n<div>\n```").warnings.is_empty());
}

#[test]
fn repository_version_snapshots_and_diffs_keep_non_text_changes() {
    let old = "[![CI](badge.svg)](old) [guide](one)\n\nNote.[^a]\n\n[^a]: text\n\n2. [x] deploy";
    let new = "[![CI](badge.svg)](new) [guide](two)\n\nNote.[^b]\n\n[^b]: text\n\n3. [ ] deploy";
    let doc = document(old);
    let snapshot = baseline(&doc);
    edit(&doc, new);
    let changes = diff_prosemirror_versions(&snapshot, &baseline(&doc), &[]).unwrap();
    let changed = changes
        .iter()
        .flat_map(|block| &block.segments)
        .filter(|segment| segment.op != DiffOp::Equal)
        .map(|segment| segment.text.as_str())
        .collect::<String>();
    for expected in ["old", "new", "one", "two", "[^a]", "[^b]", "[x]", "[ ]"] {
        assert!(
            changed.contains(expected),
            "{expected} missing in {changed}"
        );
    }
    let restored = LoroDoc::new();
    paraph_core::import_prosemirror_json(&restored, &snapshot).unwrap();
    assert_eq!(markdown(&restored), old);
}

#[test]
fn image_link_cannot_bypass_destination_validation() {
    for href in [
        "javascript:alert(1)",
        "data:text/html,bad",
        "file:///tmp/file",
        "vbscript:bad",
        "java\tscript:bad",
    ] {
        let pm = json!({"type":"doc","content":[{"type":"paragraph","content":[
            {"type":"image","attrs":{"src":"./ok.svg", "href":href}}
        ]}]});
        assert!(paraph_core::import_prosemirror_json(
            &LoroDoc::new(),
            &serde_json::to_vec(&pm).unwrap()
        )
        .is_err());
    }
}
