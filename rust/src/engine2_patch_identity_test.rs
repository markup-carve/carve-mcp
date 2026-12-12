use super::*;

#[test]
fn patch_keeps_canonical_children_when_only_parent_has_id() {
    let mut ast = parse("A *bold* word.\n", false).expect("parse fixture");
    ast["children"][0]["id"] = json!("paragraph-id");
    let result = apply_patch(
        &ast,
        &[json!({"op":"remove", "path":"/children/0/children/1"})],
    )
    .expect("patch fixture");
    assert_eq!(result["source"], "A  word.\n");
    assert_eq!(result["ast"]["children"][0]["id"], "paragraph-id");
    let children = result["ast"]["children"][0]["children"]
        .as_array()
        .expect("canonical children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["value"], "A  word.");
}

#[test]
fn patch_renumbers_references_after_text_merge() {
    let mut ast =
        parse("[^a]: A\n\n[^b]: B\n\nFirst [^a] and [^b].\n", false).expect("parse fixture");
    ast["id"] = json!("host-root");
    let mut children = ast["children"][2]["children"]
        .as_array()
        .expect("references")
        .clone();
    children.swap(1, 3);
    children.insert(1, json!({"type":"text", "value":"EXTRA "}));
    let result = apply_patch(
        &ast,
        &[json!({"op":"replace", "path":"/children/2/children",
        "value":children})],
    )
    .expect("patch fixture");
    let references: Vec<_> = result["ast"]["children"][2]["children"]
        .as_array()
        .expect("patched children")
        .iter()
        .filter(|node| node["type"] == "footnote_ref")
        .collect();
    assert_eq!(result["ast"]["id"], "host-root");
    assert_eq!(references[0]["number"], 1);
    assert_eq!(references[1]["number"], 2);
}

#[test]
fn patch_keeps_ids_on_canonically_trimmed_text() {
    let mut ast = parse("Hello\n", false).expect("parse fixture");
    ast["id"] = json!("root-id");
    ast["children"][0]["children"][0]["id"] = json!("text-id");
    let result = apply_patch(
        &ast,
        &[json!({"op":"replace",
        "path":"/children/0/children/0/value", "value":"Hello "})],
    )
    .expect("patch fixture");
    assert_eq!(result["source"], "Hello\n");
    assert_eq!(result["ast"]["id"], "root-id");
    assert_eq!(result["ast"]["children"][0]["children"][0]["id"], "text-id");
    assert_eq!(
        result["ast"]["children"][0]["children"][0]["value"],
        "Hello"
    );
}

#[test]
fn patch_renumbers_inline_footnotes_after_text_merge() {
    let mut ast = parse("A ^[one] and ^[two].\n", false).expect("parse fixture");
    ast["id"] = json!("host-root");
    let mut children = ast["children"][0]["children"]
        .as_array()
        .expect("inline notes")
        .clone();
    children.swap(1, 3);
    children.insert(1, json!({"type":"text", "value":"EXTRA "}));
    let result = apply_patch(
        &ast,
        &[json!({"op":"replace", "path":"/children/0/children",
        "value":children})],
    )
    .expect("patch fixture");
    let notes: Vec<_> = result["ast"]["children"][0]["children"]
        .as_array()
        .expect("patched children")
        .iter()
        .filter(|node| node["type"] == "inline_footnote")
        .collect();
    assert_eq!(result["ast"]["id"], "host-root");
    assert_eq!(notes[0]["number"], 1);
    assert_eq!(notes[1]["number"], 2);
}

#[test]
fn patch_refreshes_resolved_table_alignment() {
    let mut ast = parse("|={>} H |= Q |\n| a | b |\n", false).expect("parse fixture");
    ast["id"] = json!("host-root");
    let result = apply_patch(
        &ast,
        &[json!({"op":"replace",
        "path":"/children/0/children/0/children/0/children/0/align", "value":"left"})],
    )
    .expect("patch fixture");
    assert_eq!(result["ast"]["id"], "host-root");
    assert_eq!(
        result["ast"]["children"][0]["columns"][0]["resolvedAlign"],
        "left"
    );
    let source = result["source"].as_str().expect("written source");
    let reparsed =
        crate::ast_patch2::without_positions(&parse(source, false).expect("reparse fixture"));
    assert_eq!(
        result["ast"]["children"][0]["columns"],
        reparsed["children"][0]["columns"]
    );
}

#[test]
fn patch_keeps_distinct_direct_link_destinations_after_text_merge() {
    let mut ast = parse(
        "A[one](https://one.example)[two](https://two.example)\n",
        false,
    )
    .expect("parse fixture");
    ast["id"] = json!("host-root");
    let result = apply_patch(
        &ast,
        &[json!({"op":"add", "path":"/children/0/children/1",
        "value":{"type":"text", "value":"B", "id":"added"}})],
    )
    .expect("patch fixture");
    let links: Vec<_> = result["ast"]["children"][0]["children"]
        .as_array()
        .expect("inline nodes")
        .iter()
        .filter(|node| node["type"] == "link")
        .map(|node| node["href"].clone())
        .collect();
    assert_eq!(
        links,
        vec![json!("https://one.example"), json!("https://two.example")]
    );
    assert_eq!(result["ast"]["id"], "host-root");
}

#[test]
fn patch_refreshes_definition_resolved_fields() {
    let mut abbreviation =
        parse("*[HTML]: HyperText Markup Language\n\nHTML\n", false).expect("parse abbreviation");
    abbreviation["id"] = json!("host-root");
    let changed = apply_patch(
        &abbreviation,
        &[json!({"op":"replace",
        "path":"/children/0/expansion", "value":"New expansion"})],
    )
    .expect("patch abbreviation");
    assert_eq!(
        changed["ast"]["children"][1]["children"][0]["expansion"],
        "New expansion"
    );
    let mut link = parse("[foo]: https://a.example \"Old\"\n\n[foo]\n", false).expect("parse link");
    link["id"] = json!("host-root");
    let changed = apply_patch(
        &link,
        &[json!({"op":"replace",
        "path":"/children/0/tooltip", "value":"New"})],
    )
    .expect("patch link");
    assert_eq!(
        changed["ast"]["children"][1]["children"][0]["tooltip"],
        "New"
    );
}

#[test]
fn patch_refreshes_keyed_use_after_text_merge() {
    let mut ast = parse("*[HTML]: Old\n\nA HTML.\n", false).expect("parse fixture");
    ast["id"] = json!("host-root");
    let result = apply_patch(
        &ast,
        &[
            json!({"op":"replace", "path":"/children/0/expansion", "value":"New"}),
            json!({"op":"add", "path":"/children/1/children/0",
                "value":{"type":"text", "value":"B"}}),
        ],
    )
    .expect("patch fixture");
    let use_node = result["ast"]["children"][1]["children"]
        .as_array()
        .expect("inline nodes")
        .iter()
        .find(|node| node["type"] == "abbreviation")
        .expect("abbreviation use");
    assert_eq!(use_node["expansion"], "New");
    assert_eq!(result["ast"]["id"], "host-root");
}

#[test]
fn patch_refreshes_caption_number_after_text_merge() {
    let mut ast = parse("![i](a.png)\n^ Figure #: cap\n", false).expect("parse fixture");
    ast["id"] = json!("host-root");
    let result = apply_patch(
        &ast,
        &[
            json!({"op":"add", "path":"/children/0/caption/children/0/children/1",
            "value":{"type":"text", "value":"Extra "}}),
            json!({"op":"replace", "path":"/children/0/caption/children/0/children/2/n",
            "value":99}),
        ],
    )
    .expect("patch fixture");
    assert_eq!(
        result["ast"]["children"][0]["caption"]["children"][0]["children"][2]["n"],
        1
    );
    assert_eq!(result["ast"]["id"], "host-root");
}

#[test]
fn patch_trims_retained_terminal_text_fragment() {
    let mut ast = parse("A\n", false).expect("parse fixture");
    ast["id"] = json!("host-root");
    let result = apply_patch(
        &ast,
        &[json!({"op":"add", "path":"/children/0/children/1",
        "value":{"type":"text", "value":"B ", "id":"added"}})],
    )
    .expect("patch fixture");
    assert_eq!(result["source"], "AB\n");
    assert_eq!(result["ast"]["children"][0]["children"][0]["value"], "A");
    assert_eq!(result["ast"]["children"][0]["children"][1]["value"], "B");
    assert_eq!(result["ast"]["children"][0]["children"][1]["id"], "added");
}

#[test]
fn patch_canonicalizes_unrelated_id_free_paragraph() {
    let ast = parse("= Before\n\nA *bold* word.\n", false).expect("parse fixture");
    let result = apply_patch(
        &ast,
        &[
            json!({"op":"add", "path":"/children/0/children/1",
            "value":{"type":"text", "value":" After", "id":"added"}}),
            json!({"op":"remove", "path":"/children/1/children/1"}),
        ],
    )
    .expect("patch fixture");
    assert_eq!(result["ast"]["children"][0]["children"][1]["id"], "added");
    let source = result["source"].as_str().expect("written source");
    let reparsed =
        crate::ast_patch2::without_positions(&parse(source, false).expect("reparse fixture"));
    assert_eq!(result["ast"]["children"][1], reparsed["children"][1]);
}
