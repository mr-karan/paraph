use loro::{
    Container, ContainerID, ContainerTrait, ExportMode, LoroDoc, LoroList, LoroMap, LoroValue,
    ToJson, UndoManager, ValueOrContainer,
};
use paraph_core::BlockProtection::{Comment, Plain, RemoteCursor};
use paraph_core::{
    accept_all_suggestions, accept_suggestion, build_suggest_block_attr,
    build_suggest_delete_multiblock, build_suggest_format_edit, build_suggest_insert_blocks,
    build_suggest_join_blocks, build_suggest_split_paragraph, build_suggest_split_paragraph_utf16,
    build_suggest_text_edit, configure_loro_styles, export_prosemirror_json,
    extract_open_suggestions, import_prosemirror_json, project_markdown, reject_all_suggestions,
    reject_suggestion, summarize_doc, validate_doc_schema, validate_suggest_update,
    withdraw_own_suggestion, FormatOp, MarkdownExportMode, Role, SuggestCoalesceContext,
    SuggestOpResult, SuggestionKind, VerifiedActor, ViewProjection, ATTRIBUTES_KEY, CHILDREN_KEY,
    NODE_NAME_KEY, ROOT_DOC_KEY,
};
use serde_json::{json, Value};

const MAX_BYTES: usize = 1_000_000;

struct SplitMix64(u64);

impl SplitMix64 {
    fn pick(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
        ((value ^ (value >> 31)) % limit as u64) as usize
    }
}

fn actor(name: &str) -> VerifiedActor {
    VerifiedActor {
        actor_key: format!("user:{name}"),
        display_name: name.to_owned(),
        role: Role::Suggest,
    }
}

fn paragraph(text: &str) -> Value {
    json!({"type": "paragraph", "content": [{"type": "text", "text": text}]})
}

fn document(blocks: &[Value]) -> LoroDoc {
    let doc = LoroDoc::new();
    let pm = json!({"type": "doc", "content": blocks});
    import_prosemirror_json(&doc, &serde_json::to_vec(&pm).unwrap()).unwrap();
    doc
}

fn markdown(doc: &LoroDoc) -> String {
    project_markdown(doc, MarkdownExportMode::AcceptedBaseline)
        .unwrap()
        .markdown
}

fn pm(doc: &LoroDoc, mode: ViewProjection) -> Vec<u8> {
    export_prosemirror_json(doc, mode).unwrap()
}

fn map_at(list: &LoroList, index: usize) -> LoroMap {
    match list.get(index) {
        Some(ValueOrContainer::Container(Container::Map(map))) => map,
        _ => panic!("expected a block at index {index}"),
    }
}

fn child_list(node: &LoroMap) -> LoroList {
    match node.get(CHILDREN_KEY) {
        Some(ValueOrContainer::Container(Container::List(list))) => list,
        _ => panic!("expected a children list"),
    }
}

fn attrs(node: &LoroMap) -> LoroMap {
    match node.get(ATTRIBUTES_KEY) {
        Some(ValueOrContainer::Container(Container::Map(map))) => map,
        _ => panic!("expected attributes"),
    }
}

fn blocks(doc: &LoroDoc) -> LoroList {
    child_list(&doc.get_map(ROOT_DOC_KEY))
}

fn text(doc: &LoroDoc, index: usize) -> ContainerID {
    let node = map_at(&blocks(doc), index);
    match child_list(&node).get(0) {
        Some(ValueOrContainer::Container(Container::Text(text))) => text.id(),
        None => node.id(),
        _ => panic!("expected a text block"),
    }
}

fn submit(
    doc: &LoroDoc,
    shadow: &mut Option<LoroDoc>,
    actor: &VerifiedActor,
    result: &SuggestOpResult,
) {
    let delta = validate_suggest_update(doc, shadow, &result.update_bytes, actor, MAX_BYTES)
        .unwrap_or_else(|error| panic!("honest update {} rejected: {error}", result.sug_id));
    assert!(delta.touched_suggestion_ids.contains(&result.sug_id));
    doc.import(&result.update_bytes).unwrap();
    validate_doc_schema(doc).unwrap();
    assert_eq!(
        summarize_doc(doc).unwrap().open_suggestion_count,
        extract_open_suggestions(doc).unwrap().len()
    );
}

fn undo_once(doc: &LoroDoc, perform: impl FnOnce(&LoroDoc)) {
    let before = pm(doc, ViewProjection::Full);
    let baseline = markdown(doc);
    let mut undo = UndoManager::new(doc);
    perform(doc);
    assert_eq!(undo.undo_count(), 1);
    assert!(undo.undo().unwrap());
    assert_eq!(undo.undo_count(), 0);
    assert_eq!(pm(doc, ViewProjection::Full), before);
    assert_eq!(markdown(doc), baseline);
}

#[test]
fn fuzz_inline_proposals() {
    let mut random = SplitMix64(0x1a90);
    let alice = actor("Alice");
    let source = "zero one two three";
    for case in 0..320 {
        let doc = document(&[paragraph(source)]);
        let peer = doc.fork();
        let cid = text(&doc, 0);
        let lo = random.pick(source.len() - 1) + 1;
        let hi = lo + random.pick(source.len() - lo) + 1;
        let op = random.pick(4);
        let mut expected = source.to_owned();
        let mut mark = None;
        let ctx = SuggestCoalesceContext::fresh(case);
        let proposal = match op {
            0..=2 => {
                let range = if op == 0 { lo..lo } else { lo..hi };
                let value = if op == 1 { "" } else { "XYZ🙂" };
                expected.replace_range(range.clone(), value);
                build_suggest_text_edit(&peer, &cid, range, value, &alice, "edit", &ctx)
            }
            _ => {
                let kind = ["bold", "italic", "strike", "code", "link"][random.pick(5)];
                mark = Some(kind);
                let attrs = (kind == "link").then(|| json!({"href": "https://example.org"}));
                build_suggest_format_edit(
                    &peer,
                    &cid,
                    lo..hi,
                    kind,
                    attrs,
                    FormatOp::Add,
                    &alice,
                    "edit",
                    case,
                )
            }
        }
        .unwrap();
        submit(&doc, &mut None, &alice, &proposal);
        let open = extract_open_suggestions(&doc).unwrap();
        assert_eq!(open[0].author_name, "Alice");
        assert_eq!(open[0].created_at, case);
        assert_eq!(open[0].anchor_container_id, cid);
        assert_eq!(
            open[0].kind,
            [
                SuggestionKind::Insert,
                SuggestionKind::Delete,
                SuggestionKind::Replace,
                SuggestionKind::Format
            ][op]
        );
        assert_eq!(markdown(&doc), source);
        undo_once(&doc, |doc| {
            accept_suggestion(doc, "edit").unwrap();
            assert!(extract_open_suggestions(doc).unwrap().is_empty());
            if let Some(kind) = mark {
                let pm: Value =
                    serde_json::from_slice(&pm(doc, ViewProjection::AcceptedBaseline)).unwrap();
                let run = pm["content"][0]["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|run| run["text"] == source[lo..hi])
                    .unwrap();
                assert_eq!(run["marks"][0]["type"], kind);
            } else {
                assert_eq!(markdown(doc), expected);
            }
        });
        reject_suggestion(&doc, "edit").unwrap();
        assert_eq!(markdown(&doc), source);
        assert!(extract_open_suggestions(&doc).unwrap().is_empty());
    }
}

#[test]
fn fuzz_structural_proposals() {
    let mut random = SplitMix64(0x8247);
    let alice = actor("Alice");
    for case in 0..320 {
        let doc = document(&[paragraph("Alpha"), paragraph("Bravo"), paragraph("Charlie")]);
        let peer = doc.fork();
        let list = blocks(&doc);
        let id = list.id();
        let before = markdown(&doc);
        let clean_pm = pm(&doc, ViewProjection::AcceptedBaseline);
        let sources = ["Alpha", "Bravo", "Charlie"];
        let index = random.pick(sources.len());
        let mut expected = sources.map(str::to_owned).to_vec();
        let (proposal, kind) = match random.pick(7) {
            0 => {
                let at = random.pick(sources[index].len() + 1);
                let (left, right) = sources[index].split_at(at);
                expected.splice(index..index + 1, [left.to_owned(), right.to_owned()]);
                (
                    build_suggest_split_paragraph(
                        &peer,
                        &map_at(&list, index).id(),
                        at,
                        &alice,
                        "blocks",
                        case,
                    ),
                    SuggestionKind::BlockSplit,
                )
            }
            1 => {
                let at = index.min(1);
                expected.splice(at..at + 2, [format!("{}{}", sources[at], sources[at + 1])]);
                (
                    build_suggest_join_blocks(
                        &peer,
                        &map_at(&list, at).id(),
                        &alice,
                        "blocks",
                        case,
                    ),
                    SuggestionKind::BlockJoin,
                )
            }
            2 => {
                let end = index + 1 + random.pick(3 - index);
                expected.drain(index..end);
                (
                    build_suggest_delete_multiblock(&peer, &id, index..end, &alice, "blocks", case),
                    if end - index == 1 {
                        SuggestionKind::BlockDelete
                    } else {
                        SuggestionKind::MultiBlock
                    },
                )
            }
            3 => {
                let at = index + 1;
                expected.splice(at..at, ["Delta".to_owned(), "Echo".to_owned()]);
                (
                    build_suggest_insert_blocks(
                        &peer,
                        &id,
                        at,
                        &[paragraph("Delta"), paragraph("Echo")],
                        &alice,
                        "blocks",
                        case,
                    ),
                    SuggestionKind::MultiBlock,
                )
            }
            4 => {
                let level = random.pick(6) + 1;
                expected[index] = format!("{} {}", "#".repeat(level), sources[index]);
                let attrs = json!({"level": level});
                (
                    build_suggest_block_attr(
                        &peer,
                        &id,
                        index..index + 1,
                        "heading",
                        attrs.as_object().unwrap(),
                        &alice,
                        "blocks",
                        case,
                    ),
                    SuggestionKind::BlockAttr,
                )
            }
            5 => {
                expected.splice(0..2, ["> Alpha\n>\n> Bravo".to_owned()]);
                (
                    build_suggest_block_attr(
                        &peer,
                        &id,
                        0..2,
                        "blockquote",
                        &Default::default(),
                        &alice,
                        "blocks",
                        case,
                    ),
                    SuggestionKind::BlockAttr,
                )
            }
            _ => {
                expected.splice(1..3, ["- Bravo\n- Charlie".to_owned()]);
                (
                    build_suggest_block_attr(
                        &peer,
                        &id,
                        1..3,
                        "bulletList",
                        &Default::default(),
                        &alice,
                        "blocks",
                        case,
                    ),
                    SuggestionKind::BlockAttr,
                )
            }
        };
        submit(&doc, &mut None, &alice, &proposal.unwrap());
        assert_eq!(extract_open_suggestions(&doc).unwrap()[0].kind, kind);
        assert_eq!(markdown(&doc), before, "case {case} {kind:?}");
        assert_eq!(pm(&doc, ViewProjection::AcceptedBaseline), clean_pm);
        let imported = LoroDoc::new();
        let full = pm(&doc, ViewProjection::Full);
        import_prosemirror_json(&imported, &full).unwrap();
        assert_eq!(pm(&imported, ViewProjection::Full), full);
        undo_once(&doc, |doc| {
            accept_suggestion(doc, "blocks").unwrap();
            assert!(extract_open_suggestions(doc).unwrap().is_empty());
            assert_eq!(markdown(doc), expected.join("\n\n"), "case {case} {kind:?}");
        });

        if random.pick(2) == 0 {
            let withdrawn = withdraw_own_suggestion(&doc.fork(), "blocks", &alice).unwrap();
            validate_suggest_update(&doc, &mut None, &withdrawn, &alice, MAX_BYTES).unwrap();
            doc.import(&withdrawn).unwrap();
        } else {
            reject_suggestion(&doc, "blocks").unwrap();
        }
        assert_eq!(markdown(&doc), before);
        assert!(extract_open_suggestions(&doc).unwrap().is_empty());
    }
}

#[test]
fn fuzz_nested_resolution_orders() {
    let mut random = SplitMix64(0x5a2f);
    let alice = actor("Alice");
    let bob = actor("Bob");
    for case in 0..512 {
        let doc = document(&[paragraph("Plan")]);
        let list = blocks(&doc);
        let mut shadow = None;
        let block_parent = random.pick(2) == 0;
        let peer = doc.fork();
        let proposal = if block_parent {
            build_suggest_insert_blocks(
                &peer,
                &list.id(),
                1,
                &[paragraph("Intro"), paragraph("réd 🦊 green")],
                &alice,
                "parent",
                case,
            )
        } else {
            build_suggest_text_edit(
                &peer,
                &text(&doc, 0),
                4..4,
                " réd 🦊 green",
                &alice,
                "parent",
                &SuggestCoalesceContext::fresh(case),
            )
        }
        .unwrap();
        submit(&doc, &mut shadow, &alice, &proposal);
        let (block_index, start) = if block_parent { (2, 0) } else { (0, 5) };
        let old = "réd 🦊 green";
        let target = text(&doc, block_index);
        let bytes: Vec<_> = old
            .char_indices()
            .map(|(i, _)| i)
            .chain([old.len()])
            .collect();
        let len = bytes.len() - 1;
        let lo = random.pick(len);
        let hi = lo + 1 + random.pick(len - lo);
        let insert = ["étoile", "🎨", "limón"][random.pick(3)];
        let mut changed = old.to_owned();
        changed.replace_range(bytes[lo]..bytes[hi], insert);
        let peer = doc.fork();
        let child = build_suggest_text_edit(
            &peer,
            &target,
            start + lo..start + hi,
            insert,
            &bob,
            "child",
            &SuggestCoalesceContext::fresh(case + 1),
        )
        .unwrap();
        assert_eq!(child.parent_id.as_deref(), Some("parent"));
        submit(&doc, &mut shadow, &bob, &child);
        let open = extract_open_suggestions(&doc).unwrap();
        let parent = open.iter().find(|item| item.id == "parent").unwrap();
        assert_eq!(parent.child_ids, ["child"]);
        assert_eq!(markdown(&doc), "Plan");
        let published = |suffix: &str| {
            if block_parent {
                format!("Plan\n\nIntro\n\n{suffix}")
            } else {
                format!("Plan {suffix}")
            }
        };
        undo_once(&doc, |doc| match case % 4 {
            0 => {
                accept_suggestion(doc, "child").unwrap();
                assert_eq!(markdown(doc), "Plan");
                assert_eq!(extract_open_suggestions(doc).unwrap()[0].id, "parent");
            }
            1 => {
                reject_suggestion(doc, "child").unwrap();
                assert_eq!(markdown(doc), "Plan");
            }
            2 => {
                accept_suggestion(doc, "parent").unwrap();
                let remaining = extract_open_suggestions(doc).unwrap();
                assert_eq!(remaining.len(), 1);
                assert_eq!(remaining[0].id, "child");
                assert_eq!(remaining[0].parent_id, None);
                assert_eq!(markdown(doc), published(old));
            }
            _ => {
                let cascade = reject_suggestion(doc, "parent").unwrap();
                assert_eq!(cascade.cascaded_child_ids, ["child"]);
                assert_eq!(markdown(doc), "Plan");
            }
        });
        let expected = match case % 4 {
            0 => {
                accept_suggestion(&doc, "child").unwrap();
                accept_suggestion(&doc, "parent").unwrap();
                published(&changed)
            }
            1 => {
                reject_suggestion(&doc, "child").unwrap();
                accept_suggestion(&doc, "parent").unwrap();
                published(old)
            }
            2 => {
                accept_suggestion(&doc, "parent").unwrap();
                if random.pick(2) == 0 {
                    accept_suggestion(&doc, "child").unwrap();
                    published(&changed)
                } else {
                    reject_suggestion(&doc, "child").unwrap();
                    published(old)
                }
            }
            _ => {
                reject_suggestion(&doc, "parent").unwrap();
                "Plan".to_owned()
            }
        };
        assert_eq!(markdown(&doc), expected);
        assert!(extract_open_suggestions(&doc).unwrap().is_empty());
    }
}

#[test]
fn fuzz_bulk_undo_and_reject_forged_deltas() {
    let mut random = SplitMix64(0xa114);
    let alice = actor("Alice");
    let bob = actor("Bob");
    for case in 0..128 {
        let doc = document(&[paragraph("Alpha"), paragraph("Bravo")]);
        let list = blocks(&doc);
        let mut shadow = None;
        let proposal = build_suggest_insert_blocks(
            &doc.fork(),
            &list.id(),
            2,
            &[paragraph("Charlie")],
            &alice,
            "parent",
            case,
        )
        .unwrap();
        submit(&doc, &mut shadow, &alice, &proposal);
        let selected = if random.pick(2) == 0 { "A" } else { "AB" };
        let count = if selected == "A" { 1 } else { 2 };
        let child = build_suggest_text_edit(
            &doc.fork(),
            &text(&doc, 2),
            0..count,
            selected,
            &bob,
            "child",
            &SuggestCoalesceContext::fresh(case),
        )
        .unwrap();
        submit(&doc, &mut shadow, &bob, &child);
        let other =
            build_suggest_delete_multiblock(&doc.fork(), &list.id(), 1..2, &alice, "other", case)
                .unwrap();
        submit(&doc, &mut shadow, &alice, &other);
        assert_eq!(markdown(&doc), "Alpha\n\nBravo");

        let before = pm(&doc, ViewProjection::Full);
        let rogue = doc.fork();
        configure_loro_styles(&rogue);
        let start = rogue.oplog_vv();
        let list = blocks(&rogue);
        match random.pick(6) {
            0 => list.delete(0, 1).unwrap(),
            1 => {
                let block = list.push_container(LoroMap::new()).unwrap();
                block.insert(NODE_NAME_KEY, "paragraph").unwrap();
            }
            2 => {
                attrs(&map_at(&list, 0)).insert("suggestionBlock", serde_json::from_value::<LoroValue>(
                    json!({"id": "bad", "op":"delete", "authorId":"user:Bob", "authorName":"Bob", "createdAt":case})
                ).unwrap()).unwrap();
            }
            3 => attrs(&map_at(&list, 0)).insert("level", 4).unwrap(),
            4 => {
                attrs(&map_at(&list, 0)).insert("suggestionBlock", serde_json::from_value::<LoroValue>(
                    json!({"id": "bad", "op":"attr", "authorId":"user:Alice", "authorName":"Alice", "createdAt":case, "previousType":"heading", "previousAttrs":{"level":4}})
                ).unwrap()).unwrap();
            }
            _ => {
                rogue.get_text(text(&doc, 2)).mark(1..2, "suggestionDelete:bad", serde_json::from_value::<LoroValue>(
                    json!({"id":"bad", "authorId":"user:Alice", "authorName":"Alice", "createdAt":case, "parentId":"missing"})
                ).unwrap()).unwrap();
            }
        }
        rogue.commit();
        let bytes = rogue.export(ExportMode::updates(&start)).unwrap();
        assert!(validate_suggest_update(&doc, &mut shadow, &bytes, &alice, MAX_BYTES).is_err());
        assert!(shadow.is_none());
        assert_eq!(pm(&doc, ViewProjection::Full), before);

        undo_once(&doc, |doc| {
            let outcome = accept_all_suggestions(doc).unwrap();
            assert_eq!(outcome.resolutions.len(), 3);
            let suffix = &"Charlie"[count..];
            assert_eq!(markdown(doc), format!("Alpha\n\n{selected}{suffix}"));
            assert!(extract_open_suggestions(doc).unwrap().is_empty());
        });
        undo_once(&doc, |doc| {
            let outcome = reject_all_suggestions(doc).unwrap();
            assert_eq!(outcome.resolutions.len(), 2);
            assert_eq!(
                outcome
                    .resolutions
                    .iter()
                    .find(|result| result.sug_id == "parent")
                    .unwrap()
                    .cascaded_child_ids,
                ["child"]
            );
            assert_eq!(markdown(doc), "Alpha\n\nBravo");
            assert!(extract_open_suggestions(doc).unwrap().is_empty());
        });
    }
}

#[test]
fn removes_each_content_mark_only_on_acceptance() {
    let alice = actor("Alice");
    for kind in ["bold", "italic", "strike", "code", "link"] {
        let mut mark = json!({"type": kind});
        if kind == "link" {
            mark["attrs"] = json!({"href": "https://example.org"});
        }
        let doc = document(&[json!({
            "type": "paragraph",
            "content": [{"type": "text", "text": "text", "marks": [mark]}]
        })]);
        let before = markdown(&doc);
        let proposal = build_suggest_format_edit(
            &doc.fork(),
            &text(&doc, 0),
            0..4,
            kind,
            None,
            FormatOp::Remove,
            &alice,
            "remove",
            1,
        )
        .unwrap();
        submit(&doc, &mut None, &alice, &proposal);
        assert_eq!(markdown(&doc), before);
        undo_once(&doc, |doc| {
            accept_suggestion(doc, "remove").unwrap();
            assert_eq!(markdown(doc), "text");
        });
        reject_suggestion(&doc, "remove").unwrap();
        assert_eq!(markdown(&doc), before);
    }
}

#[test]
fn owner_and_token_edits_nest_under_each_others_insertions() {
    let owner = actor("Maya");
    let token = VerifiedActor {
        actor_key: format!("{}/token:claude", owner.actor_key),
        display_name: "Claude · via Maya".into(),
        role: Role::Suggest,
    };
    for (outer, inner) in [(&owner, &token), (&token, &owner)] {
        for block in [false, true] {
            let doc = document(&[paragraph("Start")]);
            let insert = if block {
                build_suggest_insert_blocks(
                    &doc.fork(),
                    &blocks(&doc).id(),
                    1,
                    &[paragraph("ABC")],
                    outer,
                    "outer",
                    1,
                )
            } else {
                build_suggest_text_edit(
                    &doc.fork(),
                    &text(&doc, 0),
                    5..5,
                    "ABC",
                    outer,
                    "outer",
                    &SuggestCoalesceContext::fresh(1),
                )
            }
            .unwrap();
            submit(&doc, &mut None, outer, &insert);
            let pos = if block { 1 } else { 6 };
            let target = text(&doc, usize::from(block));
            let text_edit = |range| {
                build_suggest_text_edit(
                    &doc.fork(),
                    &target,
                    range,
                    "x",
                    inner,
                    "inner",
                    &SuggestCoalesceContext::fresh(2),
                )
            };
            for (child, expected) in [
                (text_edit(pos..pos), "AxBC"),
                (text_edit(pos..pos + 1), "AxC"),
                (
                    build_suggest_format_edit(
                        &doc.fork(),
                        &target,
                        pos..pos + 1,
                        "bold",
                        None,
                        FormatOp::Add,
                        inner,
                        "inner",
                        2,
                    ),
                    "A**B**C",
                ),
            ] {
                let child = child.unwrap();
                assert_eq!(child.parent_id.as_deref(), Some("outer"), "{expected}");
                let nested = doc.fork();
                submit(&nested, &mut None, inner, &child);
                let accepted = nested.fork();
                accept_suggestion(&accepted, "inner").unwrap();
                accept_suggestion(&accepted, "outer").unwrap();
                assert!(markdown(&accepted).contains(expected), "{expected}");
                assert_eq!(
                    reject_suggestion(&nested, "outer")
                        .unwrap()
                        .cascaded_child_ids,
                    ["inner"]
                );
                assert_eq!(markdown(&nested), "Start");
            }
        }
    }
}

#[test]
fn empty_inserted_paragraph_keeps_new_text_nested() {
    let alice = actor("Alice");
    let bob = actor("Bob");
    let doc = document(&[paragraph("Start")]);
    let mut shadow = None;
    let proposal = build_suggest_insert_blocks(
        &doc.fork(),
        &blocks(&doc).id(),
        1,
        &[paragraph("")],
        &alice,
        "outer",
        1,
    )
    .unwrap();
    submit(&doc, &mut shadow, &alice, &proposal);
    let proposal = build_suggest_text_edit(
        &doc.fork(),
        &text(&doc, 1),
        0..0,
        "Hello",
        &bob,
        "inner",
        &SuggestCoalesceContext::fresh(2),
    )
    .unwrap();
    assert_eq!(proposal.parent_id.as_deref(), Some("outer"));
    submit(&doc, &mut shadow, &bob, &proposal);
    let accepted = doc.fork();
    accept_suggestion(&accepted, "inner").unwrap();
    let node = map_at(&blocks(&accepted), 1);
    let Some(ValueOrContainer::Container(Container::Text(text))) = child_list(&node).get(0) else {
        panic!("missing nested text");
    };
    let metadata = text.get_richtext_value().to_json_value();
    let parent = &metadata[0]["attributes"]["suggestionInsert:outer"];
    assert_eq!(parent["id"], "outer");
    for field in ["op", "previousType", "previousAttrs"] {
        assert!(parent.get(field).is_none());
    }
    assert_eq!(
        reject_suggestion(&doc, "outer").unwrap().cascaded_child_ids,
        ["inner"]
    );
    assert_eq!(markdown(&doc), "Start");
}

#[test]
fn bulk_accept_reports_bad_format_and_resolves_the_other_suggestion() {
    let doc = document(&[
        json!({
            "type": "paragraph",
            "content": [{"type": "text", "text": "add", "marks": [{"type": "suggestionInsert", "attrs": {
                "id": "add", "authorId": "user:Alice", "authorName": "Alice", "createdAt": 1
            }}]}]
        }),
        json!({
            "type": "paragraph",
            "content": [{"type": "text", "text": "bad", "marks": [{"type": "suggestionFormat", "attrs": {
                "id": "bad", "authorId": "user:Alice", "authorName": "Alice", "createdAt": 2,
                "op": "add", "markType": "link", "markAttrs": {"href": "javascript:alert(1)"}
            }}]}]
        }),
    ]);
    let mut undo = UndoManager::new(&doc);
    let outcome = accept_all_suggestions(&doc).unwrap();
    assert_eq!(outcome.resolutions[0].sug_id, "add");
    assert_eq!(outcome.skipped[0].sug_id, "bad");
    assert_eq!(extract_open_suggestions(&doc).unwrap()[0].id, "bad");
    assert_eq!(markdown(&doc), "add\n\nbad");
    assert!(undo.undo().unwrap());
    assert_eq!(extract_open_suggestions(&doc).unwrap().len(), 2);
}

#[test]
fn resolves_imported_join_split_and_attr_markers() {
    for (op, accept, expected) in [
        ("join", true, "Hello world"),
        ("join", false, "Hello \n\nworld"),
        ("split", true, "Hello \n\nworld"),
        ("split", false, "Hello "),
    ] {
        let doc = document(&[
            paragraph("Hello "),
            json!({
                "type": "paragraph",
                "attrs": {"suggestionBlock": {
                    "id": "structural", "op": op, "authorId": "user:Alice", "authorName": "Alice", "createdAt": 1
                }},
                "content": [{"type": "text", "text": "world"}]
            }),
        ]);
        if accept {
            accept_suggestion(&doc, "structural").unwrap();
        } else {
            reject_suggestion(&doc, "structural").unwrap();
        }
        assert_eq!(markdown(&doc), expected);
    }

    let doc = document(&[json!({
        "type": "heading",
        "attrs": {"level": 3, "suggestionBlock": {
            "id": "change", "op": "attr", "authorId": "user:Alice", "authorName": "Alice", "createdAt": 1,
            "previousType": "paragraph", "previousAttrs": {}
        }},
        "content": [{"type": "text", "text": "Title"}]
    })]);
    assert_eq!(
        pm(&doc, ViewProjection::AcceptedBaseline),
        pm(&document(&[paragraph("Title")]), ViewProjection::Full)
    );
    undo_once(&doc, |doc| {
        reject_suggestion(doc, "change").unwrap();
        assert_eq!(markdown(doc), "Title");
    });
    accept_suggestion(&doc, "change").unwrap();
    assert_eq!(markdown(&doc), "### Title");
}

fn structural_meta(id: &str, op: &str, parent: Option<&str>) -> LoroValue {
    LoroValue::from_json(
        &json!({
            "id": id, "op": op, "authorId": "user:Alice", "authorName": "Alice",
            "createdAt": 1, "parentId": parent
        })
        .to_string(),
    )
}

fn append_map(list: &LoroList, name: &str) -> (LoroMap, LoroMap, LoroList) {
    let node = list.push_container(LoroMap::new()).unwrap();
    node.insert(NODE_NAME_KEY, name).unwrap();
    let attrs = node
        .insert_container(ATTRIBUTES_KEY, LoroMap::new())
        .unwrap();
    let children = node
        .insert_container(CHILDREN_KEY, LoroList::new())
        .unwrap();
    (node, attrs, children)
}

fn assert_update_rejected(doc: &LoroDoc, peer: &LoroDoc) {
    peer.commit();
    let update = peer.export(ExportMode::updates(&doc.oplog_vv())).unwrap();
    let mut shadow = None;
    assert!(
        validate_suggest_update(doc, &mut shadow, &update, &actor("Alice"), MAX_BYTES).is_err()
    );
    assert!(shadow.is_none());
}

#[test]
fn inserted_blocks_require_matching_attribution_on_inline_leaves() {
    for op in ["split", "insert"] {
        for leaf in ["image", "hardBreak"] {
            let doc = document(&[paragraph("Original")]);
            let peer = doc.fork();
            let (_, attrs, children) = append_map(&blocks(&peer), "paragraph");
            attrs
                .insert("suggestionBlock", structural_meta("structural", op, None))
                .unwrap();
            let (_, attrs, _) = append_map(&children, leaf);
            if leaf == "image" {
                attrs.insert("src", "https://example.org/leaf.png").unwrap();
            }
            assert_update_rejected(&doc, &peer);
            validate_doc_schema(&peer).unwrap();
            assert_eq!(markdown(&peer), "Original");
            assert_eq!(
                pm(&peer, ViewProjection::AcceptedBaseline),
                pm(&doc, ViewProjection::AcceptedBaseline)
            );
            reject_suggestion(&peer, "structural").unwrap();
            assert_eq!(
                pm(&peer, ViewProjection::Full),
                pm(&doc, ViewProjection::Full)
            );
        }
    }
}

#[test]
fn rejects_stray_attr_replacements_and_nonadjacent_joins() {
    let rule = json!({"type": "horizontalRule"});
    let doc = document(&[paragraph("First"), rule.clone(), paragraph("Last")]);
    let peer = doc.fork();
    attrs(&map_at(&blocks(&peer), 0))
        .insert("suggestionBlock", structural_meta("proposal", "attr", None))
        .unwrap();
    let (_, replacement_attrs, _) = append_map(&blocks(&peer), "paragraph");
    replacement_attrs
        .insert(
            "suggestionBlock",
            structural_meta("proposal", "insert", None),
        )
        .unwrap();
    assert_update_rejected(&doc, &peer);

    for i in [0, 2] {
        let peer = doc.fork();
        let siblings = blocks(&peer);
        let (source, replacement) = (
            map_at(&siblings, i),
            siblings.insert_container(i + 1, LoroMap::new()).unwrap(),
        );
        replacement.insert(NODE_NAME_KEY, "paragraph").unwrap();
        replacement
            .insert_container(ATTRIBUTES_KEY, LoroMap::new())
            .unwrap()
            .insert("suggestionBlock", structural_meta("join", "insert", None))
            .unwrap();
        attrs(&source)
            .insert("suggestionBlock", structural_meta("join", "join", None))
            .unwrap();
        peer.commit();
        let update = peer.export(ExportMode::updates(&doc.oplog_vv())).unwrap();
        let error = validate_suggest_update(&doc, &mut None, &update, &actor("Alice"), MAX_BYTES)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("preceding compatible text block"),
            "{error}"
        );
    }
}

#[test]
fn pending_sources_block_inline_proposals_and_live_edits_conflict_on_accept() {
    let alice = actor("Alice");
    let bob = actor("Bob");
    for op in ["split", "join", "attr"] {
        let doc = document(&[paragraph("Source"), paragraph("Second")]);
        let peer = doc.fork();
        let list = blocks(&doc);
        let first = map_at(&list, 0);
        let result = match op {
            "split" => build_suggest_split_paragraph(&peer, &first.id(), 3, &alice, op, 1),
            "join" => build_suggest_join_blocks(&peer, &first.id(), &alice, op, 1),
            _ => build_suggest_block_attr(
                &peer,
                &list.id(),
                0..1,
                "heading",
                json!({"level": 2}).as_object().unwrap(),
                &alice,
                op,
                1,
            ),
        }
        .unwrap();
        submit(&doc, &mut None, &alice, &result);
        let text_id = text(&doc, 0);
        assert!(build_suggest_text_edit(
            &doc,
            &text_id,
            0..0,
            "x",
            &bob,
            "blocked",
            &SuggestCoalesceContext::fresh(2)
        )
        .is_err());
        let forged = doc.fork();
        forged.get_text(text_id.clone()).mark(0..1, "suggestionDelete:blocked", LoroValue::from_json(
            &json!({"id":"blocked", "authorId":"user:Alice", "authorName":"Alice", "createdAt":2}).to_string()
        )).unwrap();
        assert_update_rejected(&doc, &forged);

        doc.get_text(text_id).insert(0, "Live ").unwrap();
        doc.commit();
        let version = doc.oplog_vv();
        let full = pm(&doc, ViewProjection::Full);
        let err = accept_suggestion(&doc, op).unwrap_err();
        assert!(
            err.to_string().contains("conflicts with changes"),
            "{op}: {err}"
        );
        assert_eq!(pm(&doc, ViewProjection::Full), full);
        assert_eq!(doc.oplog_vv(), version);
        assert_eq!(accept_all_suggestions(&doc).unwrap().skipped[0].sug_id, op);

        reject_suggestion(&doc, op).unwrap();
        assert_eq!(markdown(&doc), "Live Source\n\nSecond");
    }
}

#[test]
fn staged_attr_uses_live_baseline_and_can_be_withdrawn_after_attr_edit() {
    let doc = document(&[json!({"type":"heading", "attrs":{"level":1},
        "content":[{"type":"text", "text":"Source"}]})]);
    let alice = actor("Alice");
    let peer = doc.fork();
    let proposal = build_suggest_block_attr(
        &peer,
        &blocks(&doc).id(),
        0..1,
        "paragraph",
        &Default::default(),
        &alice,
        "attr",
        1,
    )
    .unwrap();
    submit(&doc, &mut None, &alice, &proposal);
    attrs(&map_at(&blocks(&doc), 0)).insert("level", 3).unwrap();
    doc.commit();

    let baseline: Value =
        serde_json::from_slice(&pm(&doc, ViewProjection::AcceptedBaseline)).unwrap();
    assert_eq!(baseline["content"][0]["attrs"]["level"], 3);
    let update = withdraw_own_suggestion(&doc.fork(), "attr", &alice).unwrap();
    validate_suggest_update(&doc, &mut None, &update, &alice, MAX_BYTES).unwrap();
    doc.import(&update).unwrap();
    assert_eq!(markdown(&doc), "### Source");
    assert!(extract_open_suggestions(&doc).unwrap().is_empty());
}

#[test]
fn utf16_split_preserves_unicode_and_attributes_inline_leaves() {
    let doc = document(&[json!({"type":"paragraph", "content":[
        {"type":"text", "text":"é😀z"}, {"type":"hardBreak"},
        {"type":"image", "attrs":{"src":"https://example.org/a.png", "alt":"é"}}
    ]})]);
    let alice = actor("Alice");
    let block = map_at(&blocks(&doc), 0).id();
    assert!(
        build_suggest_split_paragraph_utf16(&doc.fork(), &block, 2, &alice, "split", 1).is_err()
    );
    let proposal =
        build_suggest_split_paragraph_utf16(&doc.fork(), &block, 3, &alice, "split", 1).unwrap();
    submit(&doc, &mut None, &alice, &proposal);
    assert_eq!(markdown(&doc), "é😀z  \n![é](https://example.org/a.png)");
    accept_suggestion(&doc, "split").unwrap();
    assert_eq!(
        markdown(&doc),
        "é😀\n\nz  \n![é](https://example.org/a.png)"
    );
}

#[test]
fn structural_inline_children_need_the_enclosing_block_parent_and_cascade() {
    let doc = document(&[paragraph("Start")]);
    let bob = actor("Bob");
    let proposal = build_suggest_insert_blocks(
        &doc.fork(),
        &blocks(&doc).id(),
        1,
        &[paragraph("")],
        &bob,
        "outer",
        1,
    )
    .unwrap();
    submit(&doc, &mut None, &bob, &proposal);
    for parent in [None, Some("wrong"), Some("outer")] {
        let peer = doc.fork();
        let list = child_list(&map_at(&blocks(&peer), 1));
        let (_, attrs, _) = append_map(&list, "hardBreak");
        attrs
            .insert(
                "suggestionBlock",
                structural_meta("inner", "insert", parent),
            )
            .unwrap();
        peer.commit();
        let update = peer.export(ExportMode::updates(&doc.oplog_vv())).unwrap();
        let result = validate_suggest_update(&doc, &mut None, &update, &actor("Alice"), MAX_BYTES);
        assert_eq!(result.is_ok(), parent == Some("outer"));
        if result.is_ok() {
            doc.import(&update).unwrap();
        }
    }
    assert_eq!(
        reject_suggestion(&doc, "outer").unwrap().cascaded_child_ids,
        ["inner"]
    );
    assert_eq!(markdown(&doc), "Start");
}

#[test]
fn rejecting_one_parent_preserves_shared_child_spans_under_the_other_parent() {
    let (alice, bob, charlie) = (actor("Alice"), actor("Bob"), actor("Charlie"));
    let doc = document(&[paragraph("x")]);
    let target = text(&doc, 0);
    for (author, id, offset, input) in [(&alice, "left", 0, "é"), (&bob, "right", 2, "😀")] {
        let proposal = build_suggest_text_edit(
            &doc.fork(),
            &target,
            offset..offset,
            input,
            author,
            id,
            &SuggestCoalesceContext::fresh(1),
        )
        .unwrap();
        submit(&doc, &mut None, author, &proposal);
    }
    let proposal = build_suggest_text_edit(
        &doc.fork(),
        &target,
        0..3,
        "",
        &charlie,
        "shared",
        &SuggestCoalesceContext::fresh(2),
    )
    .unwrap();
    submit(&doc, &mut None, &charlie, &proposal);
    assert_eq!(
        reject_suggestion(&doc, "left").unwrap().cascaded_child_ids,
        ["shared"]
    );
    assert!(extract_open_suggestions(&doc)
        .unwrap()
        .iter()
        .any(|s| s.id == "shared"));
    accept_suggestion(&doc, "right").unwrap();
    assert_eq!(markdown(&doc), "x😀");
    accept_suggestion(&doc, "shared").unwrap();
    assert_eq!(markdown(&doc), "");
}

#[test]
fn bulk_accept_skips_an_invalid_imported_join() {
    let doc = document(&[
        json!({"type":"paragraph", "attrs":{"suggestionBlock":structural_meta("join", "join", None).to_json_value()},
            "content":[{"type":"text", "text":"First"}]}),
        json!({"type":"paragraph", "attrs":{"suggestionBlock":structural_meta("remove", "delete", None).to_json_value()},
            "content":[{"type":"text", "text":"Second"}]}),
    ]);
    let outcome = accept_all_suggestions(&doc).unwrap();
    assert_eq!(outcome.skipped[0].sug_id, "join");
    assert_eq!(outcome.resolutions[0].sug_id, "remove");
    assert_eq!(markdown(&doc), "First");
}

#[test]
fn resolution_treats_separated_same_id_blocks_as_distinct_groups() {
    let doc = document(&[
        json!({"type":"heading", "attrs":{"level":3, "suggestionBlock":{
            "id":"scope", "op":"attr", "authorId":"user:Alice", "authorName":"Alice",
            "createdAt":1, "previousType":"paragraph", "previousAttrs":{}
        }}, "content":[{"type":"text", "text":"First"}]}),
        paragraph("Middle"),
        json!({"type":"paragraph", "attrs":{"suggestionBlock":structural_meta("scope", "insert", None).to_json_value()},
            "content":[{"type":"text", "text":"Last"}]}),
    ]);
    let baseline: Value =
        serde_json::from_slice(&pm(&doc, ViewProjection::AcceptedBaseline)).unwrap();
    assert_eq!(baseline["content"][0]["type"], "paragraph");
    accept_suggestion(&doc, "scope").unwrap();
    assert_eq!(markdown(&doc), "### First\n\nMiddle\n\nLast");
}

#[test]
fn accept_conflicts_when_a_staged_replacement_loses_its_source() {
    let doc = document(&[paragraph("Source"), paragraph("Other")]);
    let alice = actor("Alice");
    let proposal = build_suggest_split_paragraph(
        &doc.fork(),
        &map_at(&blocks(&doc), 0).id(),
        3,
        &alice,
        "split",
        1,
    )
    .unwrap();
    submit(&doc, &mut None, &alice, &proposal);
    blocks(&doc).delete(0, 1).unwrap();
    doc.commit();
    assert_eq!(markdown(&doc), "Other");
    let error = accept_suggestion(&doc, "split").unwrap_err();
    assert!(error.to_string().contains("source block range"));
    reject_suggestion(&doc, "split").unwrap();
    assert_eq!(markdown(&doc), "Other");
}

#[test]
fn bulk_reject_reports_cycles_and_resolves_independent_suggestions() {
    let proposal = |id, parent| {
        json!({"type":"paragraph", "content":[
            {"type":"text", "text":id, "marks":[{"type":"suggestionInsert", "attrs": {
                "id":id, "authorId":"user:Alice", "authorName":"Alice",
                "createdAt":1, "parentId":parent
            }}]}
        ]})
    };
    let doc = document(&[
        proposal("a", Some("b")),
        proposal("b", Some("a")),
        proposal("c", None),
    ]);
    let outcome = reject_all_suggestions(&doc).unwrap();
    assert_eq!(outcome.resolutions[0].sug_id, "c");
    assert_eq!(
        outcome
            .skipped
            .iter()
            .map(|item| item.sug_id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(extract_open_suggestions(&doc).unwrap().len(), 2);
}

#[test]
fn malformed_unicode_format_label_returns_schema_error() {
    let doc = document(&[paragraph("Text")]);
    doc.get_text(text(&doc, 0)).mark(0..1, "suggestionFormat:fmt:é",
        LoroValue::from_json(r#"{"id":"fmt","op":"add","authorId":"user:Alice","authorName":"Alice","createdAt":1}"#),
    ).unwrap();
    doc.commit();
    let error = extract_open_suggestions(&doc).unwrap_err();
    assert!(error.to_string().contains("suggestionFormat:fmt:é"));
}

fn both_orders(base: &LoroDoc, a: &LoroDoc, b: &LoroDoc) -> [LoroDoc; 2] {
    let update = |peer: &LoroDoc| {
        peer.commit();
        peer.export(ExportMode::updates(&base.oplog_vv())).unwrap()
    };
    let (a, b) = (update(a), update(b));
    let docs = [(&a, &b), (&b, &a)].map(|(first, second)| {
        let merged = base.fork();
        merged.import(first).unwrap();
        merged.import(second).unwrap();
        validate_doc_schema(&merged).unwrap();
        merged
    });
    assert_eq!(
        pm(&docs[0], ViewProjection::Full),
        pm(&docs[1], ViewProjection::Full)
    );
    docs
}

fn assert_conflict(doc: &LoroDoc, id: &str) {
    let before = pm(doc, ViewProjection::Full);
    let version = doc.oplog_vv();
    let err = accept_suggestion(doc, id).unwrap_err();
    assert!(err.to_string().contains("conflict"), "{err}");
    assert_eq!(version, doc.oplog_vv());
    assert_eq!(before, pm(doc, ViewProjection::Full));
    let suggestions = extract_open_suggestions(doc).unwrap();
    let card = json!(suggestions.iter().find(|s| s.id == id).unwrap());
    let reason = card["conflict"].as_str().unwrap();
    assert!(err.to_string().contains(reason));
    let bulk = doc.fork();
    let outcome = accept_all_suggestions(&bulk).unwrap();
    assert!(outcome
        .skipped
        .iter()
        .any(|s| s.sug_id == id && s.reason.contains(reason)));
    let single = doc.fork();
    for suggestion in &suggestions {
        let accepted = accept_suggestion(&single, &suggestion.id).is_ok();
        assert_eq!(
            accepted,
            outcome
                .resolutions
                .iter()
                .any(|r| r.sug_id == suggestion.id)
        );
    }
    assert_eq!(
        pm(&single, ViewProjection::Full),
        pm(&bulk, ViewProjection::Full)
    );

    let bulk = doc.fork();
    assert!(reject_all_suggestions(&bulk).unwrap().skipped.is_empty());
    let single = doc.fork();
    for suggestion in suggestions {
        reject_suggestion(&single, &suggestion.id).unwrap();
    }
    assert_eq!(
        pm(&single, ViewProjection::Full),
        pm(&bulk, ViewProjection::Full)
    );
    reject_suggestion(doc, id).unwrap();
}

#[test]
fn guarded_block_replacement_preserves_pending_price() {
    let base = document(&[
        json!({"type":"heading","attrs":{"level":1},"content":[{"type":"text","text":"Pay $10 now."}]}),
    ]);
    let (a, b) = (base.fork(), base.fork());
    build_suggest_text_edit(
        &a,
        &text(&base, 0),
        7..7,
        "00",
        &actor("Alice"),
        "price",
        &SuggestCoalesceContext::fresh(1),
    )
    .unwrap();
    let convert = |doc: &LoroDoc| {
        paraph_core::build_suggest_replace_blocks(
            doc,
            &blocks(doc).id(),
            0..1,
            &[
                json!({"type":"bulletList","content":[{"type":"listItem","content":[paragraph("Pay $1000 now.")]}]}),
            ],
            true,
            &actor("Bob"),
            "list",
            2,
        )
    };
    convert(&b).unwrap();
    for doc in both_orders(&base, &a, &b) {
        // Model a pre-fix client that saw the pending price and hashed it into its source.
        let full: Value = serde_json::from_slice(&pm(&a, ViewProjection::Full)).unwrap();
        use sha2::{Digest, Sha256};
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&full["content"][0]).unwrap())
        );
        let source = attrs(&map_at(&blocks(&doc), 0));
        let mut meta = source
            .get("suggestionBlock")
            .unwrap()
            .get_deep_value()
            .to_json_value();
        meta["sourceDigest"] = digest.into();
        source
            .insert("suggestionBlock", LoroValue::from_json(&meta.to_string()))
            .unwrap();
        doc.commit();
        let delta = doc.export(ExportMode::updates(&a.oplog_vv())).unwrap();
        assert!(validate_suggest_update(&a, &mut None, &delta, &actor("Bob"), MAX_BYTES).is_err());
        assert_conflict(&doc, "list");
        assert_eq!(markdown(&doc), "# Pay $10 now.");
        assert_eq!(extract_open_suggestions(&doc).unwrap()[0].id, "price");
    }
    assert!(convert(&a).is_err());
}

#[test]
fn guarded_inline_deletion_preserves_new_text() {
    for raw in [false, true] {
        let base = document(&[paragraph("abcd")]);
        let (a, b) = (base.fork(), base.fork());
        if raw {
            paraph_core::apply_raw_markdown_edit(
                &a,
                "ad",
                paraph_core::WriteMode::AsSuggestion {
                    sug_id: "del".into(),
                    now_ms: 1,
                },
                &actor("Alice"),
            )
            .unwrap();
        } else {
            build_suggest_text_edit(
                &a,
                &text(&base, 0),
                1..3,
                "",
                &actor("Alice"),
                "del",
                &SuggestCoalesceContext::fresh(1),
            )
            .unwrap();
        }
        b.get_text(text(&base, 0)).insert(2, "X").unwrap();
        for doc in both_orders(&base, &a, &b) {
            assert_conflict(&doc, "del");
            assert_eq!(markdown(&doc), "abXcd");
        }
    }
}

#[test]
fn guarded_inline_deletion_preserves_other_proposal() {
    let base = document(&[paragraph("Pick green now.")]);
    for (first, second) in [(2, 1), (1, 2)] {
        let (a, b) = (base.fork(), base.fork());
        a.set_peer_id(first).unwrap();
        b.set_peer_id(second).unwrap();
        for (doc, name, id, replacement) in [(&a, "Alice", "del", ""), (&b, "Bob", "color", "blue")]
        {
            build_suggest_text_edit(
                doc,
                &text(&base, 0),
                5..10,
                replacement,
                &actor(name),
                id,
                &SuggestCoalesceContext::fresh(1),
            )
            .unwrap();
        }
        for doc in both_orders(&base, &a, &b) {
            assert_conflict(&doc, "del");
            assert_eq!(extract_open_suggestions(&doc).unwrap()[0].id, "color");
            accept_suggestion(&doc, "color").unwrap();
            assert_eq!(markdown(&doc), "Pick blue now.");
        }
    }
}

#[test]
fn guarded_multiblock_deletion_preserves_edits() {
    let base = document(&[paragraph("one"), paragraph("two"), paragraph("three")]);
    let (a, b) = (base.fork(), base.fork());
    build_suggest_delete_multiblock(&a, &blocks(&a).id(), 0..2, &actor("Alice"), "del", 1).unwrap();
    b.get_text(text(&base, 1)).insert(2, "X").unwrap();
    for doc in both_orders(&base, &a, &b) {
        assert_conflict(&doc, "del");
        assert_eq!(markdown(&doc), "one\n\ntwXo\n\nthree");
    }
}

#[test]
fn fuzz_accept_preserves_unselected_text() {
    let mut rng = SplitMix64(0xa9a31f);
    let cases = std::env::var("PARAPH_FUZZ_CASES").map_or(320, |s| s.parse().unwrap());
    // Distinct glyphs let the oracle identify the original selection without reading marks.
    let source = "abcéδ🙂ghijkl";
    let len = source.chars().count();
    for case in 0..cases {
        let base = document(&[paragraph(source)]);
        let (a, b) = (base.fork(), base.fork());
        let cid = text(&base, 0);
        let lo = rng.pick(len);
        let hi = lo + 1 + rng.pick(len - lo);
        let selected: String = source.chars().skip(lo).take(hi - lo).collect();
        let replacement = ["", "ΩZ"][rng.pick(2)];
        build_suggest_text_edit(
            &a,
            &cid,
            lo..hi,
            replacement,
            &actor("Alice"),
            "edit",
            &SuggestCoalesceContext::fresh(case),
        )
        .unwrap();
        let pos = rng.pick(len + 1);
        let proposed = rng.pick(2) == 0;
        if proposed {
            build_suggest_text_edit(
                &b,
                &cid,
                pos..pos,
                "新X",
                &actor("Bob"),
                "other",
                &SuggestCoalesceContext::fresh(case),
            )
            .unwrap();
        } else {
            b.get_text(cid.clone()).insert(pos, "新X").unwrap();
        }
        let results = both_orders(&base, &a, &b).map(|doc| {
            let before = pm(&doc, ViewProjection::Full);
            let live = doc.get_text(cid.clone());
            let expected: String = live
                .to_string()
                .chars()
                .filter(|c| !selected.contains(*c))
                .collect();
            let accepted = accept_suggestion(&doc, "edit").is_ok();
            if accepted {
                assert_eq!(live.to_string(), expected, "case {case}");
                let baseline = if proposed {
                    expected.replace("新X", "")
                } else {
                    expected
                };
                assert_eq!(markdown(&doc), baseline, "case {case}");
                assert_eq!(
                    extract_open_suggestions(&doc).unwrap().len(),
                    usize::from(proposed)
                );
            } else {
                assert_eq!(before, pm(&doc, ViewProjection::Full), "case {case}");
                reject_suggestion(&doc, "edit").unwrap();
            }
            (accepted, pm(&doc, ViewProjection::Full))
        });
        assert_eq!(results[0], results[1], "case {case}");
    }
    eprintln!("{cases} generated cases, both merge orders");
}

#[test]
fn coalesced_deletions_check_each_original_span() {
    let doc = document(&[paragraph("abbbbc")]);
    let target = text(&doc, 0);
    let alice = actor("Alice");
    build_suggest_text_edit(
        &doc,
        &target,
        1..3,
        "",
        &alice,
        "del",
        &SuggestCoalesceContext::fresh(1),
    )
    .unwrap();
    let stale = doc.fork();
    let coalesce = |doc: &LoroDoc, start| {
        let update = build_suggest_text_edit(
            doc,
            &target,
            start..start + 2,
            "",
            &alice,
            "second",
            &SuggestCoalesceContext::with_active("del", 1, 2),
        )
        .unwrap();
        assert_eq!(update.sug_id, "del");
    };
    coalesce(&doc, 3);
    accept_suggestion(&doc, "del").unwrap();
    assert_eq!(markdown(&doc), "ac");
    stale.get_text(target.clone()).insert(2, "X").unwrap();
    coalesce(&stale, 4);
    assert_conflict(&stale, "del");
    assert_eq!(markdown(&stale), "abXbbbc");
}

#[test]
fn legacy_deletions_resolve_the_marked_content() {
    let doc = document(&[
        json!({"type":"paragraph","content":[
            {"type":"text","text":"keep"},
            {"type":"text","text":"old","marks":[{"type":"suggestionDelete","attrs":{
                "id":"text","authorId":"user:Alice","authorName":"Alice","createdAt":1
            }}]}
        ]}),
        json!({"type":"paragraph","attrs":{"suggestionBlock":structural_meta("block","delete",None).to_json_value()},
    "content":[{"type":"text","text":"removed"}]}),
    ]);
    let rejected = doc.fork();
    assert_eq!(
        reject_all_suggestions(&rejected).unwrap().resolutions.len(),
        2
    );
    assert_eq!(markdown(&rejected), "keepold\n\nremoved");
    assert_eq!(accept_all_suggestions(&doc).unwrap().resolutions.len(), 2);
    assert_eq!(markdown(&doc), "keep");
}

#[test]
fn proposal_revisions_follow_covered_text_and_nested_edits_only() {
    let doc = document(&[paragraph("First second"), paragraph("Tail")]);
    let revision = |id: &str| {
        extract_open_suggestions(&doc)
            .unwrap()
            .into_iter()
            .find(|s| s.id == id)
            .unwrap()
            .revision
    };
    let alice = actor("Alice");
    let bob = actor("Bob");
    build_suggest_format_edit(
        &doc,
        &text(&doc, 0),
        6..12,
        "bold",
        None,
        FormatOp::Add,
        &alice,
        "format",
        1,
    )
    .unwrap();
    let formatted = revision("format");
    let Some(Container::Text(line)) = doc.get_container(text(&doc, 0)) else {
        panic!()
    };
    line.insert(0, "Prefix ").unwrap();
    doc.commit();
    assert_eq!(revision("format"), formatted);
    build_suggest_text_edit(
        &doc,
        &text(&doc, 1),
        4..4,
        " change",
        &alice,
        "other",
        &SuggestCoalesceContext::fresh(2),
    )
    .unwrap();
    assert_eq!(revision("format"), formatted);
    line.insert(15, "x").unwrap();
    doc.commit();
    assert_ne!(revision("format"), formatted);
    build_suggest_insert_blocks(
        &doc,
        &blocks(&doc).id(),
        2,
        &[paragraph("New block")],
        &alice,
        "parent",
        3,
    )
    .unwrap();
    let parent = revision("parent");
    build_suggest_text_edit(
        &doc,
        &text(&doc, 2),
        1..2,
        "altered",
        &bob,
        "child",
        &SuggestCoalesceContext::fresh(4),
    )
    .unwrap();
    assert_ne!(revision("parent"), parent);
    let updated = revision("parent");
    let Some(Container::Text(child)) = doc.get_container(text(&doc, 2)) else {
        panic!()
    };
    let pos = child.to_string().find("altered").unwrap();
    child.insert(pos + 2, "!").unwrap();
    doc.commit();
    assert_ne!(revision("parent"), updated);
    assert_eq!(
        extract_open_suggestions(&doc).unwrap(),
        extract_open_suggestions(&doc.fork()).unwrap()
    );
}

#[test]
fn reordering_around_an_annotated_block_preserves_its_identity_and_concurrent_edits() {
    let doc = document(&[paragraph("Keep"), paragraph("Other")]);
    let original = map_at(&blocks(&doc), 0).id();
    let id = text(&doc, 0);
    let cursor = doc
        .get_text(id.clone())
        .get_cursor(2, loro::cursor::Side::Middle)
        .unwrap();
    let writer = actor("Writer");
    let format = build_suggest_format_edit(
        &doc.fork(),
        &id,
        0..4,
        "bold",
        None,
        FormatOp::Add,
        &writer,
        "format",
        1,
    )
    .unwrap();
    submit(&doc, &mut None, &writer, &format);
    let before = doc.oplog_vv();
    assert!(paraph_core::edit_block(&doc, 0, None, Plain, Plain).is_err());
    assert!(paraph_core::edit_block(&doc, 1, Some(0), Comment, Plain).is_err());
    assert_eq!(doc.oplog_vv(), before);
    let peer = doc.fork();
    let vv = doc.oplog_vv();
    peer.get_text(id.clone()).insert(0, "Also ").unwrap();
    peer.commit();

    let mut undo = UndoManager::new(&doc);
    let siblings = blocks(&doc);
    paraph_core::edit_block(&doc, 0, Some(1), Plain, Plain).unwrap();
    doc.import(&peer.export(ExportMode::updates(&vv)).unwrap())
        .unwrap();
    for index in [1, 0] {
        assert_eq!(map_at(&siblings, index).id(), original);
        assert_eq!(text(&doc, index), id);
        assert_eq!(doc.get_cursor_pos(&cursor).unwrap().current.pos, 7);
        let open = extract_open_suggestions(&doc).unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, "format");
        assert_eq!(open[0].author_id, writer.actor_key);
        if index == 1 {
            assert_eq!(markdown(&doc), "Other\n\nAlso Keep");
            assert!(undo.undo().unwrap());
        }
    }
    assert_eq!(markdown(&doc), "Also Keep\n\nOther");
}

#[test]
fn moving_a_plain_block_preserves_all_three_crossed_siblings_and_concurrent_typing() {
    let doc = document(&[
        paragraph("A"),
        paragraph("B"),
        paragraph("C"),
        paragraph("D"),
    ]);
    let ids = (0..4).map(|i| text(&doc, i)).collect::<Vec<_>>();
    let peer = doc.fork();
    let vv = doc.oplog_vv();
    peer.get_text(ids[1].clone()).insert(1, "!").unwrap();
    peer.commit();

    let mut undo = UndoManager::new(&doc);
    paraph_core::edit_block(&doc, 3, Some(0), Plain, Plain).unwrap();
    assert_ne!(text(&doc, 0), ids[3]);
    doc.import(&peer.export(ExportMode::updates(&vv)).unwrap())
        .unwrap();
    assert_eq!(markdown(&doc), "D\n\nA\n\nB!\n\nC");
    for (i, id) in ids[..3].iter().enumerate() {
        assert_eq!(&text(&doc, i + 1), id);
    }
    assert!(undo.undo().unwrap());
    assert_eq!(markdown(&doc), "A\n\nB!\n\nC\n\nD");
    for (i, id) in ids[..3].iter().enumerate() {
        assert_eq!(&text(&doc, i), id);
    }
}

#[test]
fn comments_outrank_cursor_hints_and_two_cursors_favour_copying_one_block() {
    let doc = document(&[paragraph("A"), paragraph("B"), paragraph("C")]);
    let first = text(&doc, 0);
    let middle = text(&doc, 1);
    assert!(paraph_core::edit_block(&doc, 0, Some(2), Comment, Comment).is_err());
    assert!(paraph_core::edit_block(&doc, 0, None, Comment, Plain).is_err());
    paraph_core::edit_block(&doc, 0, Some(2), RemoteCursor, RemoteCursor).unwrap();
    assert_ne!(text(&doc, 2), first);
    assert_eq!(text(&doc, 0), middle);
    paraph_core::edit_block(&doc, 2, Some(0), RemoteCursor, Comment).unwrap();
    assert_eq!(text(&doc, 1), middle);
}

#[test]
fn list_reinsertion_does_not_forward_concurrent_typing_to_the_copy() {
    let doc = document(&[paragraph("First"), paragraph("Second")]);
    let peer = doc.fork();
    let original = text(&doc, 0);
    peer.get_text(original.clone()).insert(0, "New ").unwrap();
    peer.commit();
    paraph_core::edit_block(&doc, 0, Some(1), Plain, Plain).unwrap();
    assert_ne!(text(&doc, 1), original);
    doc.import(&peer.export(ExportMode::updates(&doc.oplog_vv())).unwrap())
        .unwrap();
    assert_eq!(markdown(&doc), "Second\n\nFirst");
}

#[test]
fn block_commands_use_indices_and_never_grant_suggesters_raw_moves() {
    let doc = document(&[paragraph("Same"), paragraph("Same"), paragraph("Last")]);
    let peer = doc.fork();
    let selected = text(&peer, 1);
    paraph_core::edit_block(&peer, 1, Some(0), Comment, Plain).unwrap();
    assert_eq!(text(&peer, 0), selected);
    assert_update_rejected(&doc, &peer);
    paraph_core::edit_block(&peer, 0, Some(2), RemoteCursor, Plain).unwrap();
    assert_eq!(text(&peer, 2), selected);
    assert_eq!(markdown(&peer), "Same\n\nLast\n\nSame");
    paraph_core::edit_block(&peer, 2, Some(0), Comment, RemoteCursor).unwrap();
    assert_eq!(text(&peer, 0), selected);
    for _ in 0..3 {
        paraph_core::edit_block(&peer, 0, None, Plain, Plain).unwrap();
        validate_doc_schema(&peer).unwrap();
    }
    assert_eq!(blocks(&peer).len(), 1);
    assert_eq!(markdown(&peer), "");
}
