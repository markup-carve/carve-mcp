//! Each test fails on the behavior it was written against: source edits, losses,
//! links and includes that did not do what the tool answered.
use super::*;
use crate::workspace::ReviewConfiguration;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

fn call<T: serde::de::DeserializeOwned>(input: Value) -> Parameters<T> {
    Parameters(serde_json::from_value(input).unwrap())
}

fn ok(result: CallToolResult) -> Value {
    let value = result.structured_content.unwrap_or_default();
    assert_ne!(result.is_error, Some(true), "{value}");
    value
}

fn refused(result: CallToolResult) -> Value {
    let value = result.structured_content.unwrap_or_default();
    assert_eq!(result.is_error, Some(true), "{value}");
    value
}

fn project(files: &[(&str, &str)], write: bool) -> (PathBuf, CarveServer) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "carve-mcp-integrity-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&root).unwrap();
    for (path, content) in files {
        let target = root.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, content).unwrap();
    }
    let workspace = Workspace::new(
        std::slice::from_ref(&root),
        write,
        ReviewConfiguration::default(),
    )
    .unwrap();
    (root, CarveServer::with_workspace(Some(workspace)))
}

fn replace(source: &str, selector: Value, text: &str) -> CallToolResult {
    CarveServer::default().replace_source(call(json!({
        "source": source, "selector": selector, "text": text, "includeSource": true})))
}

fn plan(source: &str, selector: Value, edit: Value) -> CallToolResult {
    CarveServer::default().plan_ast_edit(call(
        json!({"source": source, "selector": selector, "edit": edit}),
    ))
}

fn patched(source: &str, plan: &Value) -> String {
    let edit = &plan["sourcePatch"]["edits"][0];
    let at = |key: &str| edit[key].as_u64().unwrap() as usize;
    let mut result = source.to_owned();
    result.replace_range(
        at("start")..at("end"),
        edit["replacement"].as_str().unwrap(),
    );
    result
}

fn render(arguments: Value) -> CallToolResult {
    CarveServer::default().render(call(arguments))
}

fn list<'a>(value: &'a Value, key: &str) -> Vec<&'a str> {
    let rows = value.as_array().unwrap();
    rows.iter().map(|row| row[key].as_str().unwrap()).collect()
}

fn review(server: &CarveServer, arguments: Value) -> Value {
    ok(server.review_workspace(call(arguments)))
}

#[test]
fn a_replacement_keeps_the_attribute_lines_of_its_block() {
    let by_id = |id: &str| json!({"kind": "id", "value": id});
    for (source, id, text, start, result) in [
        ("{#x}\nHello\n", "x", "New", 5, "{#x}\nNew\n"),
        (
            "{#cafe}\r\n= Café\r\n",
            "cafe",
            "= Tea",
            9,
            "{#cafe}\r\n= Tea\r\n",
        ),
        (
            "\u{feff}{#x}\nHello\n",
            "x",
            "New",
            8,
            "\u{feff}{#x}\nNew\n",
        ),
    ] {
        let value = ok(replace(source, by_id(id), text));
        assert_eq!(value["source"], result);
        assert_eq!(value["start"], start);
    }
    let blocks = ok(CarveServer::default().get_block(call(json!({
        "source": "{#x}\n{*Hi*}\nHello", "selector": by_id("x")}))));
    let block = &blocks["blocks"][0];
    assert_eq!((&block["start"], &block["end"]), (&json!(5), &json!(17)));
    assert_eq!(block["source"], "{*Hi*}\nHello");
}

#[test]
fn a_replacement_counts_its_shift_in_bytes() {
    let first = json!({"kind": "ast-path", "value": "/children/0"});
    assert_eq!(ok(replace("a\n\nX", first, "😀"))["source"], "😀\n\nX");
}

#[test]
fn a_cell_replacement_cannot_realign_the_column() {
    let cell = json!({"kind": "ast-path", "value": "/children/0/children/0/children/0/children/0"});
    let source = "|= A |= B |\n| 1 | 2 |\n";
    let failure = refused(replace(source, cell.clone(), "={>} A "));
    assert_eq!(failure["reason"], "surroundings-changed");
    assert_eq!(
        ok(replace(source, cell, "= Z "))["source"],
        "|= Z |= B |\n| 1 | 2 |\n"
    );
}

#[test]
fn a_retitled_heading_keeps_its_id_only_where_it_would_change() {
    let heading = json!({"kind": "node-type", "value": "heading"});
    let retitle = |source: &str, text: &str| {
        let value = ok(plan(
            source,
            heading.clone(),
            json!({"kind": "replace-text", "text": text}),
        ));
        assert!(
            value["notices"]
                .to_string()
                .contains("Preserved heading ID")
        );
        patched(source, &value)
    };
    let edited = retitle("= A`code`B\n\n[go](#AcodeB)\n", "A  B");
    assert!(edited.contains("{#AcodeB}"), "{edited}");
    assert!(lint_scoped(&edited, &[], None, false).unwrap().is_empty());
    assert_eq!(retitle("= A *b*\n", "A b"), "= A b\n");
}

#[test]
fn no_operation_removes_a_definition_still_in_use() {
    let node = json!({"type": "paragraph", "children": [{"type": "text", "value": "Changed"}]});
    let failure = refused(plan(
        "Hi[^a]\n\n[^a]: Note\n",
        json!({"kind": "footnote-label", "value": "a"}),
        json!({"kind": "replace-node", "node": node}),
    ));
    assert_eq!(
        failure["error"],
        "Cannot delete footnote “a” while references remain."
    );
    let failure = refused(plan(
        "See [l][].\n\n[l]: /u\n",
        json!({"kind": "node-type", "value": "link_reference_definition"}),
        json!({"kind": "delete-node"}),
    ));
    assert_eq!(
        failure["error"],
        "Cannot delete link definition “l” while references remain."
    );
}

#[test]
fn a_reversible_patch_must_reverse_from_its_own_source() {
    let before = crate::engine2::parse("A\n", false).unwrap();
    let mut after = crate::engine2::parse("B\n", false).unwrap();
    let plain = ok(CarveServer::default()
        .create_reversible_ast_patch(call(json!({"before": before, "after": after}))));
    after["children"][0]["id"] = json!("foo");
    let failure = refused(
        CarveServer::default()
            .create_reversible_ast_patch(call(json!({"before": before, "after": after}))),
    );
    assert_eq!(failure["reason"], "not-reversible");

    // The same patch from an older server or the TypeScript one.
    let mut patch = plain;
    let forward = crate::engine2::create_patch(&before, &after).unwrap();
    let inverse = crate::engine2::create_patch(&after, &before).unwrap();
    patch["forward"] = forward["operations"].clone();
    patch["inverse"] = inverse["operations"].clone();
    patch["afterFingerprint"] = json!(crate::ast_patch2::fingerprint(&after));
    let failure = refused(
        CarveServer::default()
            .apply_reversible_ast_patch(call(json!({"source": "A\n", "patch": patch}))),
    );
    assert_eq!(failure["reason"], "not-reversible");
}

#[test]
fn authored_metadata_named_like_a_source_field_is_compared() {
    let tree = |value: &str| {
        let mut tree = crate::engine2::parse("Body\n", true).unwrap();
        tree["metadata"] = json!({"fields": {"stages": {"kind": "string", "value": value}}});
        tree
    };
    let count =
        |before: Value, after: Value| {
            ok(CarveServer::default()
            .create_ast_patch(call(json!({"before": before, "after": after}))))["operationCount"]
            .clone()
        };
    assert_eq!(count(tree("old"), tree("new")), 1);
    let moved = |source| crate::engine2::parse(source, true).unwrap();
    assert_eq!(count(moved("Body\n"), moved("\nBody\n")), 0);
}

#[test]
fn selectors_reach_metadata_and_citation_locators() {
    let mut tree = crate::engine2::parse("Body\n", false).unwrap();
    let text = |value: &str| json!([{"type": "text", "value": value}]);
    tree["metadata"] = json!({"title": text("Title"),
        "fields": {"note": {"kind": "inlines", "value": text("Deep")}}});
    let selector = json!({"kind": "node-type", "value": "text"});
    let value =
        ok(CarveServer::default()
            .select_ast_nodes(call(json!({"ast": tree, "selector": selector}))));
    assert_eq!(
        list(&value["matches"], "path"),
        [
            "/children/0/children/0",
            "/metadata/title/0",
            "/metadata/fields/note/value/0"
        ]
    );
    let citation = json!({"type": "citation", "locator": {"children": text("p. 3")}});
    let paths: Vec<_> = ast_nodes(&citation)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(paths, ["", "/locator/children/0"]);
}

#[test]
fn a_fix_is_automatic_only_when_it_removes_its_finding() {
    let fixes = |source: &str| {
        ok(CarveServer::default().diagnose_and_fix(call(json!({"source": source}))))["fixes"]
            .clone()
    };
    let in_code = fixes("::: note\n\n```\nx");
    assert!(
        list(&in_code, "applicability")
            .iter()
            .all(|kind| *kind == "writer-review")
    );
    assert_eq!(fixes("::: note\n\nx")[0]["applicability"], "automatic");
    let full = fixes(&format!("::: note\n\n{}", "a".repeat(999_990)));
    assert_eq!(list(&full, "applicability"), ["writer-review"]);
}

#[test]
fn a_strict_render_that_lost_content_fails() {
    for sanitize in [true, false] {
        let failure = refused(render(
            json!({"source": "[x](javascript:foo)", "target": "html",
            "strictLosses": true, "sanitizeUrls": sanitize}),
        ));
        assert_eq!(failure["totalLosses"], 1);
        assert_eq!(list(&failure["losses"], "code"), ["destination-denied"]);
    }
    let failure = refused(render(
        json!({"source": "{#a}\n= Hi", "target": "markdown", "strictLosses": true}),
    ));
    assert_eq!(
        list(&failure["losses"], "code"),
        ["markdown-attributes-dropped"]
    );
    let links = "[x](javascript:a) ".repeat(5);
    let failure = refused(render(json!({"source": links, "target": "html",
        "strictLosses": true, "maxRenderLosses": 1})));
    assert_eq!(failure["losses"].as_array().unwrap().len(), 1);
    assert_eq!(
        (&failure["totalLosses"], &failure["truncated"]),
        (&json!(5), &json!(true))
    );
}

#[test]
fn a_strict_failure_counts_render_losses_only() {
    let source = format!("{}[x](javascript:a)\n", "{#d}\nP.\n\n".repeat(110));
    let failure = refused(render(
        json!({"source": source, "target": "html", "strictLosses": true}),
    ));
    assert_eq!(list(&failure["losses"], "code"), ["destination-denied"]);
    assert_eq!(
        (&failure["totalLosses"], &failure["truncated"]),
        (&json!(1), &json!(false))
    );
}

#[test]
fn losses_are_counted_in_full_and_listed_up_to_the_maximum() {
    let table = vec!["|= A | < |\n| 1 | 2 |\n"; 105].join("\n");
    let links = vec!["[x](javascript:foo)\n"; 105].join("\n");
    let summary = |value: Value| {
        (
            value["losses"].as_array().unwrap().len(),
            value["totalLosses"].as_u64().unwrap(),
            value["truncated"] == true,
        )
    };
    for (source, target) in [(table, "markdown"), (links, "html")] {
        let some = json!({"source": source, "target": target});
        let mut all = some.clone();
        all["maxRenderLosses"] = json!(200);
        assert_eq!(summary(ok(render(all))), (105, 105, false));
        assert_eq!(summary(ok(render(some))), (100, 105, true));
    }
    let capped = ok(render(json!({"source": "{#a}\n= Hi", "target": "markdown",
        "sanitizeUrls": false, "maxRenderLosses": 0})));
    assert_eq!(summary(capped), (0, 1, true));
    let hidden = ok(render(
        json!({"source": "[x](javascript:a)", "target": "html", "sanitizeUrls": false}),
    ));
    assert_eq!(summary(hidden), (0, 0, false));
}

#[test]
fn render_applies_heading_shift_and_profile() {
    let value = |target: &str, extra: Value| {
        let mut input = json!({"source": "= Hi\n", "target": target});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        render(input)
    };
    let text = |result| ok(result)["value"].as_str().unwrap().to_owned();
    let shift = json!({"headingShift": 2});
    assert!(text(value("html", shift.clone())).contains("<h3"));
    assert!(text(value("markdown", shift.clone())).starts_with("### Hi"));
    refused(value("plain", shift.clone()));
    refused(value("ansi", shift));
    refused(value("html", json!({"headingShift": 6})));
    let minimal = json!({"profile": "minimal"});
    assert!(!text(value("html", minimal.clone())).contains("<h1"));
    assert!(ok(value("html", minimal))["totalLosses"].as_u64().unwrap() > 0);
    refused(value(
        "markdown",
        json!({"profile": "minimal", "strictLosses": true}),
    ));
    for bad in [
        json!({"profile": "bogus"}),
        json!({"citationMode": "oops"}),
        json!({"headingIds": "bogus"}),
        json!({"unknown": 1}),
    ] {
        let mut input = json!({"source": "x", "target": "html"});
        input
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert!(
            serde_json::from_value::<RenderInput>(input).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn heading_shift_reaches_an_expanded_include() {
    let (_, server) = project(&[("part.crv", "= Part\n")], false);
    let html = ok(
        server.render(call(json!({"source": "{{ part.crv }}\n", "target": "html",
        "headingShift": 2, "includeRootIndex": 0}))),
    );
    assert!(html["value"].as_str().unwrap().contains("<h3"), "{html}");
}

#[test]
fn render_offers_citations_and_image_fences() {
    let svg = "``` img\n<svg xmlns=\"http://www.w3.org/2000/svg\"><title>Dot</title><circle r=\"1\"/></svg>\n```\n";
    let html = |source: &str, extra: Value| {
        let mut input = json!({"source": source, "target": "html"});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        ok(render(input))["value"].as_str().unwrap().to_owned()
    };
    assert_ne!(
        html(svg, json!({"extensions": ["imgFence"]})),
        html(svg, json!({}))
    );
    let cited = ":cite[doe]\n\n::: bibliography\n:: doe\nDoe, J. (2020). Book.\n:::\n";
    let numbered = html(cited, json!({"extensions": ["citations"]}));
    assert_ne!(numbered, html(cited, json!({})));
}

#[test]
fn bbcode_is_imported() {
    let value = ok(CarveServer::default().migrate(call(
        json!({"format": "bbcode", "source": "[b]bold[/b] [i]é[/i]"}),
    )));
    assert_eq!(value["value"], "*bold* /é/\n");
}

#[test]
fn dependencies_are_paths_below_the_root() {
    let files = [("sub/part.crv", "{{ deep.crv }}\n"), ("data.json", "{}\n")];
    let (_, server) = project(&files, false);
    let dependencies = |source: &str, path: Option<&str>| {
        let mut input = json!({"source": source, "includeRootIndex": 0});
        if let Some(path) = path {
            input["sourcePath"] = json!(path);
        }
        ok(server.parse(call(input)))["includes"]["dependencies"].clone()
    };
    let expected = json!([{"path": "sub/gone.crv", "resolved": false},
        {"path": "sub/part.crv", "resolved": true}, {"path": "sub/deep.crv", "resolved": false}]);
    for path in ["sub/main.crv", "sub\\main.crv"] {
        assert_eq!(
            dependencies("{{ gone.crv }}\n\n{{ part.crv }}\n", Some(path)),
            expected
        );
    }
    assert_eq!(
        dependencies("{{ data.json }}\n\n{{ data.json @code:json }}\n", None),
        json!([{"path": "data.json", "resolved": true}])
    );
}

#[test]
fn a_refused_include_does_not_say_whether_the_file_exists() {
    let (_, server) = project(&[(".env", "x\n"), ("data.json", "{}\n")], false);
    let rules = |path: &str| {
        let input = json!({"source": format!("{{{{ {path} }}}}\n"), "includeRootIndex": 0});
        let value = ok(server.parse(call(input)));
        value["includes"]["warnings"].clone()
    };
    for path in [".env", ".gone", "data.json", "gone.json"] {
        assert_eq!(
            list(&rules(path), "rule"),
            ["include-outside-root"],
            "{path}"
        );
    }
    assert_eq!(list(&rules("gone.crv"), "rule"), ["include-not-found"]);
}

#[test]
fn include_findings_are_located_in_the_supplied_source() {
    let (_, server) = project(
        &[
            ("main.crv", "Old text on disk that is longer.\n"),
            ("part.crv", "See [x][missing].\n"),
        ],
        false,
    );
    let source = "= 🐜\r\n\r\n{{ part.crv }}\r\n";
    let value = ok(server.lint(call(
        json!({"source": source, "includeRootIndex": 0, "sourcePath": "main.crv"}),
    )));
    let site = &value["warnings"][0]["includedBy"][0];
    assert_eq!((&site["start"], &site["end"]), (&json!(8), &json!(22)));

    let value = ok(server.lint(call(
        json!({"source": "{{ gone.crv }}", "includeRootIndex": 0}),
    )));
    assert_eq!(value["warnings"][0]["path"], "/children/0");
    let value = ok(server.lint(call(json!({"source": "{{ gone.crv }}"}))));
    assert_eq!(value["warnings"][0]["path"], "/children/0");
}

#[test]
fn render_losses_say_where_they_are() {
    let (_, server) = project(&[], false);
    let value = ok(server.render(call(
        json!({"source": "{{ missing.crv }}", "target": "html", "includeRootIndex": 0}),
    )));
    let loss = &value["losses"][0];
    assert!(
        loss["message"].as_str().unwrap().contains("missing.crv"),
        "{loss}"
    );
    assert_eq!(loss["path"], "/children/0");
    assert_eq!(loss["range"], json!({"startOffset": 0, "endOffset": 17}));

    let value = ok(render(
        json!({"source": "{#a}\n= 🤔", "target": "markdown"}),
    ));
    assert_eq!(
        value["losses"][0]["range"],
        json!({"startOffset": 0, "endOffset": 11})
    );
}

#[test]
fn failures_carry_their_reason_and_details() {
    let paragraph = json!({"kind": "node-type", "value": "paragraph"});
    let result = replace("Hi\n", paragraph.clone(), "= Heading");
    let text = serde_json::to_value(&result.content[0]).unwrap()["text"].clone();
    let failure = refused(result);
    assert_eq!(failure["reason"], "node-kind-changed");
    assert_eq!(failure["error"], text);

    let failure = refused(
        CarveServer::default().replace_source(call(json!({"source": "Hi\n",
        "selector": paragraph, "text": "Ho", "expectedSha256": "0".repeat(64)}))),
    );
    assert_eq!(failure["reason"], "stale-source");
    assert_eq!(failure["sha256"], crate::blocks::sha256_text("Hi\n"));
}

fn reviewed(server: &CarveServer, text: &str) -> CallToolResult {
    server.reviewed_edit(call(json!({"rootIndex": 0, "path": "a.crv", "text": text,
        "selector": {"kind": "ast-path", "value": "/children/1"}})))
}

#[test]
fn a_reviewed_edit_checks_the_links_the_parser_sees() {
    let (_, server) = project(
        &[("a.crv", "One\n\nTwo\n"), ("b c.crv", "{#note}\nB\n")],
        false,
    );
    for text in [
        "[see](missing%20file.md)",
        "[see](missing(a).md)",
        "[see](b%20c.crv#missing%2Did)",
        "[link][ref]\n\n[ref]: missing.md",
        "[see](missing.md?lang=en)",
        "[see](bad%2.md)",
    ] {
        let failure = refused(reviewed(&server, text));
        assert_eq!(failure["reason"], "new-project-findings", "{text}");
        assert_eq!(failure["introduced"].as_array().unwrap().len(), 1, "{text}");
    }
    for text in ["\\[see](missing.md)", "[see](b%20c.crv?x=1#note)"] {
        ok(reviewed(&server, text));
    }
}

#[test]
fn a_reviewed_edit_resolves_includes() {
    let files = [
        ("a.crv", "{#same}\nOne\n\nTwo\n"),
        ("part.crv", "Part\n"),
        ("twin.crv", "{#same}\nP.\n"),
    ];
    let (_, server) = project(&files, false);
    ok(reviewed(&server, "Two\n\n{{ part.crv }}"));
    refused(reviewed(&server, "Two\n\n{{ gone.crv }}"));
    let failure = refused(reviewed(&server, "Two\n\n{{ twin.crv }}"));
    assert_eq!(failure["reason"], "new-lint-findings");
    assert_eq!(
        failure["error"],
        "The replacement introduces lint findings: duplicate-id (twin.crv line 1)."
    );
}

#[test]
fn undo_refusals_name_their_reason() {
    let (root, server) = project(&[("a.crv", "One\n\nTwo\n")], true);
    let sha = crate::blocks::sha256_text("One\n\nTwo\n");
    let receipt = ok(
        server.reviewed_edit(call(json!({"rootIndex": 0, "path": "a.crv",
        "text": "Three", "expectedSha256": sha, "dryRun": false,
        "selector": {"kind": "ast-path", "value": "/children/1"}}))),
    )["undoReceipt"]
        .clone();
    let undo = |receipt: Value| server.undo_reviewed_edit(call(json!({"receipt": receipt})));
    assert_eq!(refused(undo(json!("{}")))["reason"], "invalid-receipt");
    std::fs::write(root.join("a.crv"), "Other\n").unwrap();
    assert_eq!(refused(undo(receipt.clone()))["reason"], "stale-undo");
    std::fs::write(root.join("a.crv"), "One\n\nThree\n").unwrap();
    ok(undo(receipt));
    assert_eq!(
        std::fs::read_to_string(root.join("a.crv")).unwrap(),
        "One\n\nTwo\n"
    );
}

#[test]
fn a_strict_review_resolves_includes_and_fails_a_bounded_scan() {
    let files = [("a.crv", "{{ part.crv }}\n"), ("part.crv", "Part\n")];
    let (root, server) = project(&files, false);
    let strict = json!({"rootIndex": 0, "strict": true});
    let value = review(&server, strict.clone());
    assert_eq!(value["valid"], true, "{value}");
    assert_eq!(value["ruleCounts"], json!({}));
    assert_eq!(value["includeDependencies"][0]["dependency"], "part.crv");
    let bounded = review(&server, json!({"rootIndex": 0, "strict": true, "limit": 1}));
    assert_eq!(bounded["valid"], false);
    std::fs::write(root.join("a.crv"), "{{ gone.crv }}\n").unwrap();
    assert_eq!(
        review(&server, strict)["ruleCounts"],
        json!({"include-warning": 1})
    );
}

#[test]
fn a_strict_review_lists_a_finding_the_included_file_does_not_report() {
    let image = "![](x.png)\n";
    let rules = |part: &str| {
        let (_, server) = project(
            &[("a.crv", &format!("{{{{ {part} }}}}\n")), (part, image)],
            false,
        );
        let value = review(&server, json!({"rootIndex": 0, "strict": true}));
        value["ruleCounts"]["a11y/image-alt"].clone()
    };
    assert_eq!(rules("part.txt"), 1);
    assert_eq!(rules("part.crv"), 1);
}

#[test]
fn a_strict_review_lists_an_inherited_finding_once() {
    let counts = |files: &[(&str, &str)]| {
        let (_, server) = project(files, false);
        let value = review(&server, json!({"rootIndex": 0, "strict": true}));
        let files = value["files"].as_array().unwrap().iter();
        files
            .filter(|file| file["warningCount"] != 0)
            .map(|file| {
                (
                    file["path"].as_str().unwrap().to_owned(),
                    file["warningCount"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let nested = counts(&[
        ("a.crv", "{{ b.crv }}\n"),
        ("b.crv", "{#x}\nB.\n\n{{ c.crv }}\n"),
        ("c.crv", "{#x}\nC.\n"),
    ]);
    assert_eq!(nested, [("b.crv".to_owned(), json!(1))]);
}

#[test]
fn a_file_outside_the_scan_is_not_missing() {
    let source = "[x](gone.md?lang=en) [y](z.md?lang=en)\n";
    let (_, server) = project(&[("a.crv", source), ("z.md", "x\n")], false);
    for limit in [1, 500] {
        let value = review(&server, json!({"rootIndex": 0, "limit": limit}));
        assert_eq!(
            list(&value["projectWarnings"], "target"),
            ["gone.md?lang=en"]
        );
    }
}

#[test]
fn files_are_listed_by_code_point() {
    let files = ["a.crv", "B.crv", "é.crv", "z.crv", "a/x.crv", "a-b.crv"].map(|name| (name, ""));
    let (_, server) = project(&files, false);
    let value = ok(server.list_files(call(json!({"rootIndex": 0}))));
    assert_eq!(
        value["files"],
        json!(["B.crv", "a-b.crv", "a.crv", "a/x.crv", "z.crv", "é.crv"])
    );
}

#[test]
fn bounds_are_refused_instead_of_clamped() {
    let (_, server) = project(&[("a.crv", "x\n")], false);
    for bounds in [
        json!({"limit": 0}),
        json!({"limit": 2001}),
        json!({"maxDepth": 26}),
    ] {
        let mut input = json!({"rootIndex": 0});
        input
            .as_object_mut()
            .unwrap()
            .extend(bounds.as_object().unwrap().clone());
        refused(server.list_files(call(input.clone())));
        refused(server.review_workspace(call(input.clone())));
        refused(server.reference_graph(call(input)));
    }
}

#[test]
fn an_empty_source_path_is_refused() {
    let (_, server) = project(&[], false);
    let input = json!({"source": "x", "includeRootIndex": 0, "sourcePath": ""});
    refused(server.parse(call(input.clone())));
    refused(server.lint(call(input)));
}

#[test]
fn a_read_only_server_refuses_dry_run() {
    let (_, server) = project(&[("a.crv", "One\n\nTwo\n")], false);
    let input = json!({"rootIndex": 0, "path": "a.crv", "text": "New", "dryRun": true,
        "selector": {"kind": "ast-path", "value": "/children/1"}});
    refused(server.replace_source(call(input.clone())));
    refused(server.reviewed_edit(call(input)));
}

#[test]
fn the_reference_graph_resolves_each_kind_of_target() {
    let files = [
        (
            "a.crv",
            "{#note}\nA.\n\n[see](#note) [b](b%20c.crv?x=1#note) [no](#gone)\n\n*[HTML]: Hyper Text\n\nHTML\n",
        ),
        ("b c.crv", "{#note}\nB\n"),
    ];
    let (_, server) = project(&files, false);
    let graph = ok(server.reference_graph(call(json!({"rootIndex": 0}))));
    assert_eq!(list(&graph["brokenReferences"], "id"), ["#gone"]);
    let use_of = graph["references"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "abbreviation")
        .unwrap();
    assert_eq!(
        (&use_of["id"], &use_of["resolved"]),
        (&json!("HTML"), &json!(true))
    );

    let source = "{#note}\nA.\n\n</#note> [a](%2Fa.crv)\n";
    let (_, server) = project(&[("a.crv", source), ("%2Fa.crv", "x\n")], false);
    let graph = ok(server.reference_graph(call(json!({"rootIndex": 0}))));
    assert_eq!(list(&graph["brokenReferences"], "id"), ["note", "%2Fa.crv"]);
}

#[test]
fn every_tool_refuses_unknown_properties_and_publishes_an_output_schema() {
    let (_, server) = project(&[], true);
    let tools = server.tools.list_all();
    assert!(tools.len() > 20);
    for tool in tools {
        assert_eq!(
            tool.input_schema.get("additionalProperties"),
            Some(&json!(false)),
            "{}",
            tool.name
        );
        assert!(tool.output_schema.is_some(), "{}", tool.name);
    }
}

#[test]
fn selector_length_depends_on_the_kind() {
    let selector = serde_json::to_value(schemars::schema_for!(AstSelectorInput)).unwrap();
    assert_eq!(selector["else"]["properties"]["value"]["maxLength"], 256);
    let id = json!({"kind": "id", "value": "x".repeat(257)});
    refused(replace("Hi\n", id, "Ho"));
}

#[test]
fn the_prompts_name_the_documented_workflows() {
    let prompts = writer_prompts();
    let text = |name: &str| prompts.iter().find(|prompt| prompt.0 == name).unwrap().3;
    assert!(text("convert-markdown").contains("format gfm"));
    assert!(text("review-workspace").contains("carve_prepare_workspace_edits"));
}

#[test]
fn suppressed_parse_findings_are_not_losses() {
    let source = "{{ gone.crv }}\n\n".repeat(101);
    let (_, server) = project(&[], false);
    for extra in [json!({}), json!({"includeRootIndex": 0})] {
        let mut input = json!({"source": source, "target": "html", "maxRenderLosses": 200});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let value = ok(server.render(call(input)));
        let listed = value["losses"].as_array().unwrap().len();
        assert_eq!(value["totalLosses"], listed);
        assert_eq!(value["truncated"], false);
    }
}

#[test]
fn a_fragment_keeps_every_number_sign() {
    let source = "[x](b.crv#ok#bad) [y](#top#bad)\n";
    let files = [("a.crv", source), ("b.crv", "{#ok}\nB\n")];
    let (_, server) = project(&files, false);
    let value = review(&server, json!({"rootIndex": 0}));
    assert_eq!(list(&value["projectWarnings"], "target"), ["b.crv#ok#bad"]);
    let graph = ok(server.reference_graph(call(json!({"rootIndex": 0}))));
    assert_eq!(
        list(&graph["brokenReferences"], "targetId"),
        ["ok#bad", "top#bad"]
    );
}

#[test]
fn a_link_is_located_by_line_and_utf16_column() {
    let source = "\u{1F41C} é\n\n\u{1F41C} [a](x.crv) [b](y.crv)\r\n[c](z.crv)\n";
    let markdown = "é\n\n\u{1F41C} [a](x.crv)\n";
    let (_, server) = project(&[("a.crv", source), ("b.md", markdown)], false);
    let value = review(&server, json!({"rootIndex": 0}));
    let places: Vec<_> = value["projectWarnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["line"].as_u64().unwrap(),
                row["column"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(places, [(3, 8), (3, 19), (4, 5), (3, 8)]);
}

#[test]
fn a_file_included_twice_has_a_path_for_each_place() {
    let files = [
        ("p.crv", "A\n\n{{ gone.crv }}\n"),
        ("q.crv", "{{ p.crv }}\n"),
    ];
    let (_, server) = project(&files, false);
    let value = ok(
        server.render(call(json!({"target": "html", "includeRootIndex": 0,
        "source": "{{ p.crv }}\n\n{{ p.crv }}\n\n{{ q.crv }}\n"}))),
    );
    assert_eq!(
        list(&value["losses"], "path"),
        [
            "/children/0/children/1",
            "/children/1/children/1",
            "/children/2/children/0/children/1"
        ]
    );
    let chain = |index: usize| value["losses"][index]["includedBy"].clone();
    assert_eq!(
        chain(1),
        json!([{"range": {"startOffset": 13, "endOffset": 24}}])
    );
    assert_eq!(
        chain(2),
        json!([{"range": {"startOffset": 26, "endOffset": 37}},
            {"file": "q.crv", "range": {"startOffset": 0, "endOffset": 11}}])
    );
}

#[test]
fn one_call_reads_each_include_once() {
    let (root, server) = project(&[("part.crv", "Before\n")], false);
    let scope = server.include_scope(Some(0), None).unwrap().unwrap();
    let source = "{{ part.crv }}\n\n{{ late.crv }}\n";
    let render = || {
        let (value, report) = crate::engine2::render_document(
            source,
            "html",
            &RenderSettings::default(),
            Some(&scope),
            None,
        )
        .unwrap();
        (value, report)
    };
    let first = render();
    assert!(first.0["html"].as_str().unwrap().contains("Before"));
    std::fs::write(root.join("part.crv"), "After\n").unwrap();
    std::fs::write(root.join("late.crv"), "Late\n").unwrap();
    assert_eq!(render(), first);
}

#[test]
fn an_include_finding_names_the_occurrence_that_failed() {
    let files = [("a.crv", "{{ b.crv }}\n"), ("b.crv", "{{ a.crv }}\n")];
    let (_, server) = project(&files, false);
    let source = "{{ a.crv }}\n\n{{ b.crv }}\n";
    let paths = [
        "/children/0/children/0/children/0",
        "/children/1/children/0/children/0",
    ];
    let input = json!({"source": source, "target": "html", "includeRootIndex": 0});
    let rendered = ok(server.render(call(input)));
    assert_eq!(list(&rendered["losses"], "path"), paths);
    for source_path in [None, Some("main.crv")] {
        let mut input = json!({"source": source, "includeRootIndex": 0});
        if let Some(path) = source_path {
            input["sourcePath"] = json!(path);
        }
        let linted = ok(server.lint(call(input)));
        assert_eq!(list(&linted["warnings"], "path"), paths);
        assert_eq!(linted["warnings"][1]["includedBy"][0]["start"], 13);
    }
}

#[test]
fn an_oversized_include_is_refused_by_size_or_as_non_text() {
    let (root, server) = project(&[], false);
    std::fs::write(root.join("huge.txt"), "é".repeat(4_500_000)).unwrap();
    std::fs::write(root.join("binary.txt"), vec![0; 9_000_000]).unwrap();
    let input = json!({"source": "{{ huge.txt }}\n\n{{ binary.txt }}\n", "includeRootIndex": 0});
    let parsed = ok(server.parse(call(input)));
    assert_eq!(
        list(&parsed["includes"]["warnings"], "rule"),
        ["include-budget", "include-non-text"]
    );
    assert_eq!(parsed["children"][0]["file"], "huge.txt");
    let input =
        json!({"source": "{{ huge.txt }}\n", "sourcePath": "huge.txt", "includeRootIndex": 0});
    let warnings = ok(server.parse(call(input)))["includes"]["warnings"].clone();
    assert_eq!(list(&warnings, "rule"), ["include-cycle"]);
}

/// Includes of 4 MB and `large` times 7 MB, of which an expansion takes the first.
fn fill_snapshot(root: &std::path::Path, large: usize) -> String {
    std::fs::write(root.join("first.txt"), "a ".repeat(2_000_000)).unwrap();
    let mut source = "{{ first.txt }}\n\n".to_owned();
    for index in 0..large {
        let name = format!("part{index}.txt");
        std::fs::write(root.join(&name), "a ".repeat(3_500_000)).unwrap();
        source.push_str(&format!("{{{{ {name} }}}}\n\n"));
    }
    source
}

#[test]
fn a_full_snapshot_refuses_by_size_and_gives_every_pass_the_same_files() {
    let (root, server) = project(&[("small.txt", "Small\n")], false);
    let mut source = fill_snapshot(&root, 6);
    source.push_str("{{ small.txt }}\n");
    let scope = server.include_scope(Some(0), None).unwrap().unwrap();
    let render = || {
        let settings = RenderSettings::default();
        crate::engine2::render_document(&source, "html", &settings, Some(&scope), None).unwrap()
    };
    let first = render();
    assert_eq!(scope.kept_bytes(), 32_000_006);
    let report = first.1.as_ref().unwrap();
    assert_eq!(list(&report["warnings"], "rule"), ["include-budget"; 6]);
    assert!(first.0["html"].as_str().unwrap().contains("<p>Small</p>"));
    for name in ["first.txt", "part0.txt", "part5.txt", "small.txt"] {
        std::fs::write(root.join(name), "Changed\n").unwrap();
    }
    assert_eq!(render(), first);
}

#[test]
fn files_past_the_snapshot_are_refused_by_size_in_every_tool() {
    let (root, server) = project(&[], false);
    let mut source = fill_snapshot(&root, 4);
    std::fs::write(root.join("rest.txt"), "a".repeat(1_554_432)).unwrap();
    std::fs::write(root.join("late.txt"), "x").unwrap();
    source.push_str("{{ rest.txt }}\n\n{{ late.txt }}\n\n{{ late.txt }}\n");
    let input = json!({"source": source, "includeRootIndex": 0});
    let parsed = ok(server.parse(call(input.clone())))["includes"].clone();
    let linted = ok(server.lint(call(input)));
    for warnings in [&parsed["warnings"], &linted["warnings"]] {
        assert_eq!(list(warnings, "rule"), ["include-budget"; 6]);
        assert_eq!(
            warnings[5]["message"],
            "Include \"late.txt\" was not expanded: the included texts reach the size cap of 33554432 bytes."
        );
    }
    let own = json!({"source": source, "sourcePath": "late.txt", "includeRootIndex": 0});
    let warnings = ok(server.parse(call(own)))["includes"]["warnings"].clone();
    assert_eq!(warnings[5]["rule"], "include-cycle");
    let last = parsed["dependencies"].as_array().unwrap().last().unwrap();
    assert_eq!(*last, json!({"path": "late.txt", "resolved": false}));

    let scope = server.include_scope(Some(0), None).unwrap().unwrap();
    let render = || {
        let settings = RenderSettings::default();
        crate::engine2::render_document(&source, "html", &settings, Some(&scope), None).unwrap()
    };
    let first = render();
    std::fs::write(root.join("late.txt"), "y").unwrap();
    assert_eq!(render(), first);
}

#[test]
fn an_html_render_builds_the_text_of_an_oversized_file_once_per_include() {
    let (root, server) = project(&[], false);
    std::fs::write(root.join("huge.txt"), "a ".repeat(4_500_000)).unwrap();
    let scope = server.include_scope(Some(0), None).unwrap().unwrap();
    let source = "{{ huge.txt }}\n\n".repeat(3);
    let settings = RenderSettings::default();
    let (value, report) =
        crate::engine2::render_document(&source, "html", &settings, Some(&scope), None).unwrap();
    assert_eq!(scope.fillers(), 3);
    assert_eq!(
        list(&report.unwrap()["warnings"], "rule"),
        ["include-budget"; 3]
    );
    let losses = &value["diagnostics"];
    assert_eq!(list(losses, "code"), ["include-unresolved"; 3]);
    assert_eq!(
        list(losses, "path"),
        ["/children/0", "/children/1", "/children/2"]
    );
}

#[test]
fn a_binary_file_is_opened_once_for_all_its_includes() {
    let (root, server) = project(&[], false);
    std::fs::write(root.join("binary.txt"), vec![0; 8_000_000]).unwrap();
    let scope = server.include_scope(Some(0), None).unwrap().unwrap();
    let source = "{{ binary.txt }}\n\n".repeat(1_000);
    let parse = || {
        crate::engine2::parse_included(&source, &scope, &RenderSettings::default())
            .unwrap()
            .report
    };
    let first = parse();
    assert_eq!(first["warnings"][0]["rule"], "include-non-text");
    assert_eq!((scope.opened_files(), scope.kept_bytes()), (1, 0));
    std::fs::write(root.join("binary.txt"), "Text\n").unwrap();
    assert_eq!(parse(), first);
    assert_eq!(scope.opened_files(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn an_include_reads_a_file_whose_name_is_not_utf_8() {
    use std::os::unix::ffi::OsStrExt;
    let files = [
        ("sub/part\u{fffd}.crv", "Other\n"),
        ("sub/next.crv", "Next\n"),
        ("next.crv", "Wrong\n"),
    ];
    let (root, server) = project(&files, false);
    let name = std::path::Path::new("sub").join(std::ffi::OsStr::from_bytes(b"part\xff.crv"));
    std::fs::write(root.join(&name), "Linked\n\n{{ next.crv }}\n").unwrap();
    std::os::unix::fs::symlink(&name, root.join("link.crv")).unwrap();
    let source = "{{ link.crv }}\n\n{{ sub/part\u{fffd}.crv }}\n";
    let input = json!({"source": source, "target": "html", "includeRootIndex": 0});
    assert_eq!(
        ok(server.render(call(input)))["value"],
        "<p>Linked</p>\n<p>Next</p>\n<p>Other</p>"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn files_whose_names_are_not_utf_8_stay_apart() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, os::unix::fs::symlink};
    let files = [
        ("bad\u{fffd}/next.crv", "Wrong\n"),
        ("part\u{fffd}.crv", "Real\n"),
    ];
    let (root, server) = project(&files, false);
    let directory = OsStr::from_bytes(b"bad\xff");
    std::fs::create_dir(root.join(directory)).unwrap();
    std::fs::write(root.join(directory).join("a.crv"), "A\n\n{{ next.crv }}\n").unwrap();
    std::fs::write(
        root.join(directory).join("next.crv"),
        "Next\n\n{{ gone.crv }}\n",
    )
    .unwrap();
    std::fs::write(
        root.join(OsStr::from_bytes(b"part\xff.crv")),
        "One\n\n{{ two.crv }}\n",
    )
    .unwrap();
    std::fs::write(root.join(OsStr::from_bytes(b"part\xfe.crv")), "Two\n").unwrap();
    symlink(directory, root.join("linked")).unwrap();
    symlink(OsStr::from_bytes(b"part\xff.crv"), root.join("one.crv")).unwrap();
    symlink(OsStr::from_bytes(b"part\xfe.crv"), root.join("two.crv")).unwrap();
    let render = |source: &str, path: &str| {
        ok(server.render(call(
            json!({"source": source, "sourcePath": path, "target": "html", "includeRootIndex": 0}),
        )))
    };
    let nested = render("{{ linked/a.crv }}\n", "main.crv");
    assert_eq!(
        nested["value"],
        "<p>A</p>\n<p>Next</p>\n<p>{{ gone.crv }}</p>"
    );
    assert_eq!(
        nested["includes"]["dependencies"],
        json!([
            {"path": "bad\\xFF/a.crv", "resolved": true},
            {"path": "bad\\xFF/next.crv", "resolved": true},
            {"path": "bad\\xFF/gone.crv", "resolved": false},
        ])
    );
    // One name must not look like a cycle to the other.
    let apart = render("{{ one.crv }}\n", "part\u{fffd}.crv");
    assert_eq!(apart["value"], "<p>One</p>\n<p>Two</p>");
    let listed = server.workspace.as_ref().unwrap().list(0, 10, 500).unwrap();
    assert_eq!(
        listed["files"],
        json!([
            "bad\\xFF/a.crv",
            "bad\\xFF/next.crv",
            "bad\u{fffd}/next.crv",
            "part\\xFE.crv",
            "part\\xFF.crv",
            "part\u{fffd}.crv",
        ])
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_name_that_spells_an_escaped_byte_is_another_file() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, os::unix::fs::symlink};
    let (root, server) = project(&[("a\\xFF.crv", "Spelled\n"), ("b\\x.crv", "")], false);
    let byte = OsStr::from_bytes(b"a\xff.crv");
    std::fs::write(root.join(byte), "Byte\n\n{{ spelled.crv }}\n").unwrap();
    symlink(byte, root.join("byte.crv")).unwrap();
    symlink("a\\xFF.crv", root.join("spelled.crv")).unwrap();
    let rendered = ok(server.render(call(
        json!({"source": "{{ byte.crv }}\n", "sourcePath": "main.crv", "target": "html", "includeRootIndex": 0}),
    )));
    assert_eq!(rendered["value"], "<p>Byte</p>\n<p>Spelled</p>");
    let listed = server.workspace.as_ref().unwrap().list(0, 10, 500).unwrap();
    assert_eq!(
        listed["files"],
        json!(["a\\x5CxFF.crv", "a\\xFF.crv", "b\\x.crv"])
    );
}

#[test]
fn a_review_checks_markdown_reference_links() {
    let source = "# Guide

See [the page][Gone], [also  gone][], [gone] and ![shot][gone].
[![shot](a.png)][gone] [escaped\\]][gone] [text][other] [ok][here] [bad]
[inline](missing.md), `[gone]`, \\[gone], [gone][nowhere], [note]

```
[gone]
```

[Gone]: gone.md \"Title\"
[gone]: here.md
[also
gone]: <also gone.md>
> [here]: here.md#top
[bad]: a\\_b.md
[unused]: unused.md
[^gone]: footnote.md
[note]: this is text
";
    let (_, server) = project(&[("guide.md", source), ("here.md", "# Top\n")], false);
    let value = review(&server, json!({"rootIndex": 0}));
    let found: Vec<_> = value["projectWarnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["target"].as_str().unwrap(),
                row["line"].as_u64().unwrap(),
                row["column"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("gone.md", 3, 5),
            ("also gone.md", 3, 23),
            ("gone.md", 3, 39),
            ("gone.md", 4, 1),
            ("gone.md", 4, 24),
            ("a_b.md", 4, 67),
            ("missing.md", 5, 10),
        ]
    );
}

#[test]
fn a_review_reads_markdown_as_markdown() {
    for (source, targets) in [
        ("    [ref]\n\n<!-- [ref] -->\n\n[ref]: gone.md\n", vec![]),
        ("See [ref]\n[ref]: gone.md\n", vec![]),
        ("- [ref]: gone.md\n\n[ref]\n", vec!["gone.md"]),
        ("[here](ok.md \"[ref]\")\n\n[ref]: gone.md\n", vec![]),
        ("[ref]\n\n[ref]: a&amp;b.md\n", vec!["a&b.md"]),
        ("[SS]\n\n[\u{df}]: gone.md\n", vec!["gone.md"]),
        ("\\![ref]\n\n[ref]: gone.md\n", vec!["gone.md"]),
        ("![see [docs](gone.md)](ok.md)\n", vec![]),
        ("Text\n\n[^1]: see [a](gone.md)\n", vec!["gone.md"]),
        (
            "x[^1]\n\n[^1]: one\n\n[^1]: [a](gone.md)\n",
            vec!["gone.md"],
        ),
        ("[r]\n\n[r]: gone.md\n[r]: later.md\n", vec!["gone.md"]),
        ("a [\u{1}] b\n\n[r]: gone.md\n", vec![]),
        (
            "- [x] done\n\n  [x]\n- a [x] b\n\n[x]: gone.md\n",
            vec!["gone.md"; 2],
        ),
        (
            "> [a\n> \\]b][]\n>\n> [a \\]b]:\n>   gone.md\n",
            vec!["gone.md"],
        ),
    ] {
        let (_, server) = project(&[("guide.md", source), ("ok.md", "")], false);
        let value = review(&server, json!({"rootIndex": 0}));
        assert_eq!(
            list(&value["projectWarnings"], "target"),
            targets,
            "{source}"
        );
    }
}

#[test]
fn a_review_reads_the_definitions_that_commonmark_reads() {
    let long = "\u{e9}".repeat(600);
    let other = "\u{e8}".repeat(600);
    let table = "| a | b |\n|---|---|\n| x | y |\n";
    for (source, found) in [
        // A table that follows in the same paragraph.
        (format!("[r]: gone.md\n{table}\n[r]\n"), vec![(6, 1)]),
        (
            format!("[r]: gone.md \"[r]\"\r\n[s]: ok.md\r\n{table}\n[r] [s]\n"),
            vec![(7, 1)],
        ),
        (
            "[r]: gone.md\r| a |\r|---|\r| [r] |\r".to_owned(),
            vec![(1, 28)],
        ),
        (
            "> [r]: gone.md\n> | a |\n> |---|\n> | [r] |\n".to_owned(),
            vec![(4, 5)],
        ),
        (
            "- [r]: gone.md\n  | a |\n  |---|\n  | [r] |\n".to_owned(),
            vec![(4, 5)],
        ),
        // The header of a table is no definition.
        ("[r]: gone.md|b\n---|---\n\n[r]\n".to_owned(), vec![]),
        ("[r]:\ngone.md|b\n---|---\n\n[r]\n".to_owned(), vec![]),
        (format!("Text\n[r]: gone.md\n{table}\n[r]\n"), vec![]),
        // A label has 999 characters at most.
        (format!("[{long}]\n\n[{long}]: gone.md\n"), vec![(1, 1)]),
        (
            format!("a [b][{long}] [c]\n\n[{long}]: gone.md\n[c]: gone.md\n"),
            vec![(1, 3), (1, 609)],
        ),
        (
            format!("[b][{other}]\n\n[{long}]: gone.md\n[b]: gone.md\n"),
            vec![],
        ),
        (
            format!("[b][{long}]\n\n[{other}]: ok.md\n[{long}]: gone.md\n[b]: ok.md\n"),
            vec![(1, 1)],
        ),
        (format!("![b][{long}]\n\n[{long}]: gone.md\n"), vec![]),
        (
            format!("> [b][{long}\n> x]\n>\n> [{long}\n> x]: gone.md\n"),
            vec![(1, 3)],
        ),
        (
            format!("[{0}]\n\n[{0}]: gone.md\n", "a".repeat(999)),
            vec![(1, 1)],
        ),
        (
            format!("[{0}] [b][{0}]\n\n[{0}]: gone.md\n", "a".repeat(1000)),
            vec![],
        ),
        (
            // More labels than there are fillers.
            (0..40).fold(String::new(), |text, n| {
                let label = format!("{n}{}\u{20ac}", "a".repeat(990));
                let label = format!("{label}{}", char::from_u32(0x4e00 + n).unwrap());
                let label = format!("{label}{}", "b".repeat(999 - label.chars().count()));
                format!("{text}[t][{label}]\n\n[{label}]: gone.md\n\n")
            }),
            (0..40).map(|n| (n * 4 + 1, 1)).collect(),
        ),
        // Brackets before a label are no label themselves.
        (
            format!("[b][{other}] ![b][{other}] [a][b][{other}]\n\n[b]: gone.md\n"),
            vec![(1, 1214)],
        ),
        (
            format!("[z][a][b][{other}]\n\n[a]: ok.md\n[b]: gone.md\n"),
            vec![],
        ),
        (format!("[b][][{other}]\n\n[b]: gone.md\n"), vec![(1, 1)]),
        (format!("[b][{long}\n]\n\n[b]: gone.md\n"), vec![]),
        // A label can end with a line ending.
        (
            format!("[t][{long}]\n\n[{long}\n]: gone.md\n"),
            vec![(1, 1)],
        ),
        (
            format!("> [t][{long}\r\n> ]\r\n\r\n[{long}]: gone.md\r\n"),
            vec![(1, 3)],
        ),
        // The header of a table keeps its place.
        (
            "[a](ok.md) t\n    | [z](gone.md) |\n|---|\n".to_owned(),
            vec![(2, 11)],
        ),
        (
            "> [a](ok.md) t\n> 2. x | y\n> ---|---\n[r]: gone.md\n\n[r]\n".to_owned(),
            vec![(6, 1)],
        ),
        (
            "> - [r]: gone.md\n>     | [r] |\n>     |---|\n>     | [r] |\n".to_owned(),
            vec![(2, 9), (4, 9)],
        ),
        (
            "- [r]: gone.md\n\t\t| [r] |\n  |---|\n  | [r] |\n".to_owned(),
            vec![(2, 5), (4, 5)],
        ),
        // A mark that no quote takes is part of the label.
        (
            "[a\n    > b]: gone.md\n\n[a > b] [a b]\n".to_owned(),
            vec![(4, 1)],
        ),
        (
            "> [a\n>     > b]: gone.md\n> | x |\n> |---|\n\n[a > b] [a b]\n".to_owned(),
            vec![(6, 1)],
        ),
        // Text in brackets that is no label keeps its meaning.
        (
            format!(
                "[{}\n\n<\u{540d}\u{524d}>\n\u{540d}\u{540d}. x\n]: [x](gone.md)\n",
                "\u{6f22}".repeat(400)
            ),
            vec![(5, 8)],
        ),
        (
            format!(
                "[t][{} <\u{540d}\u{524d} a='>] [x](gone.md) '>\n",
                "\u{6f22}".repeat(400)
            ),
            vec![(1, 420)],
        ),
        // The marks of a quote are no part of a label.
        (
            format!(
                "> [r]: gone.md\n>\n> [{}]: x.md \"see [r]\"\n",
                vec!["ab"; 220].join("\n> ")
            ),
            vec![],
        ),
        // A line ending is one character of a label, also in two bytes.
        (
            format!(
                "[t][{0}\r\nb]\r\n\r\n[{0}\r\nb]: gone.md\r\n",
                "a".repeat(997)
            ),
            vec![(1, 1)],
        ),
        (
            format!(
                "[t][{0}\r\nb]\r\n\r\n[{0}\r\nb]: gone.md\r\n",
                "a".repeat(998)
            ),
            vec![],
        ),
        (
            format!("[t][{long}\r\nb]\r\n\r\n[{long}\r\nb]: gone.md\r\n"),
            vec![(1, 1)],
        ),
        // No label folds to the characters that hide one.
        ("[\u{101}]\n\n[\u{101}]: gone.md\n".to_owned(), vec![(1, 1)]),
        ("[\u{5d0}]\n\n[\u{5d0}]: gone.md\n".to_owned(), vec![(1, 1)]),
        // Only a normal space is a space.
        ("[a\u{a0}b]\n\n[a b]: gone.md\n".to_owned(), vec![]),
        ("[a b]\n\n[a\u{a0}b]: gone.md\n".to_owned(), vec![]),
        (
            "[t][a\u{a0}B]\n\n[a b]: ok.md\n[A\u{a0}b]: gone.md\n".to_owned(),
            vec![(1, 1)],
        ),
    ] {
        let (_, server) = project(&[("guide.md", &source), ("ok.md", "")], false);
        let value = review(&server, json!({"rootIndex": 0}));
        let warnings = value["projectWarnings"].as_array().unwrap();
        let places: Vec<_> = warnings
            .iter()
            .map(|row| {
                assert_eq!(row["rule"], "missing-local-file", "{row}");
                assert_eq!(row["target"], "gone.md");
                (
                    row["line"].as_u64().unwrap(),
                    row["column"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(places, found, "{source}");
    }
}

#[test]
fn definitions_in_deep_quotes_take_time_by_size_only() {
    let source = format!("{}{}\n[a]\n", ">".repeat(40_000), "[a]: b\n".repeat(40_000));
    let started = std::time::Instant::now();
    assert_eq!(crate::workspace::markdown_targets(&source), ["b"]);
    assert!(started.elapsed().as_secs() < 20);
}

#[test]
fn a_long_label_in_a_destination_is_kept() {
    let long = "\u{e9}".repeat(600);
    for label in [
        long.clone(),
        format!("{long}\\\u{e9}"),
        format!("{long},{{}}$%"),
        format!(",{long},{{}}$%0123456789z\u{e9}"),
        format!("{long}\\\u{e9},$%0123456789z\u{e9}"),
        "a".repeat(1000),
    ] {
        for source in [
            format!("[x](<d[y][{label}].md>)\n"),
            format!("[x](d[y][{label}].md)\n"),
            format!("[x]\n\n[x]:\nd[y][{label}].md\n"),
            format!("[x]\n\n[x]: <d[y][{label}].md>\n"),
        ] {
            let target = format!("d[y][{label}].md");
            assert_eq!(crate::workspace::markdown_targets(&source), [target]);
        }
    }
}

#[test]
fn text_in_long_brackets_that_no_definition_has_is_kept() {
    let long = "\u{e9}".repeat(600);
    for (source, targets) in [
        (
            format!("[t][{long} <https://x.example/\u{e9}.md>]\n"),
            vec!["https://x.example/\u{e9}.md"],
        ),
        (
            format!("[<https://y.example/a.>][{long}]\n"),
            vec!["https://y.example/a."],
        ),
        (
            format!("[{long} <https://x.example/\u{e9}.md>]: see this text\n"),
            vec!["https://x.example/\u{e9}.md"],
        ),
        (
            format!("See [t][{long} <https://x.example/\u{e9}.md>]: c\n"),
            vec!["https://x.example/\u{e9}.md"],
        ),
        (
            format!("a[i][ b\n\n{long}\n\nhttps://x.example/\u{e9}.md\n\nand ].\n"),
            vec!["https://x.example/\u{e9}.md"],
        ),
        (
            format!("a [ b\n>\n> {long}\n>\n> https://x.example/\u{e9}.md\n>\n> and ]: c\n"),
            vec!["https://x.example/\u{e9}.md"],
        ),
        (
            format!("[x][{long}\\\u{e9} <a\u{e9} b=\"](a.md) [y](z.md)\">\n"),
            vec!["a.md", "z.md"],
        ),
    ] {
        assert_eq!(
            crate::workspace::markdown_targets(&source),
            targets,
            "{source}"
        );
    }
}

#[test]
fn entities_in_a_destination_are_decoded_and_kept() {
    let long = "\u{e9}".repeat(600);
    for (written, target) in [
        ("m&#257;.md".to_owned(), "m\u{101}.md".to_owned()),
        (
            "m&#x590;&#x591;&#1426;.md".to_owned(),
            "m\u{590}\u{591}\u{592}.md".to_owned(),
        ),
        (
            format!("d[y][{long}&comma;&#36;\u{e9}&#x25;,0z\u{e9}].md"),
            format!("d[y][{long},$\u{e9}%,0z\u{e9}].md"),
        ),
        (
            format!("d[y][{long}&comma;&dollar;&percnt;&\u{e9}wj;].md"),
            format!("d[y][{long},$%&\u{e9}wj;].md"),
        ),
        // A filler inside an entity is not in the decoded text.
        (
            format!("d[y][{long}\\\u{e9}&#x5d0;b\u{e8}].md"),
            format!("d[y][{long}\\\u{e9}\u{5d0}b\u{e8}].md"),
        ),
        (
            format!("d[y][{long}\\\u{e9}&#48;\\,\u{e9}].md"),
            format!("d[y][{long}\\\u{e9}0,\u{e9}].md"),
        ),
    ] {
        for source in [
            format!("[x]({written})\n"),
            format!("[x]\n\n[x]: {written}\n"),
            // The text in brackets is also the label of a definition.
            match written.split_once("[y]") {
                Some((_, label)) => format!(
                    "[x]({written})\n\n{}: b.md\n",
                    label.strip_suffix(".md").unwrap()
                ),
                None => format!("[x]({written} \"t\")\n"),
            },
        ] {
            assert_eq!(
                crate::workspace::markdown_targets(&source),
                [target.as_str()],
                "{source}"
            );
        }
    }
}

#[test]
fn many_references_neither_hide_a_broken_link_nor_copy_without_bound() {
    let source = format!(
        "{}\n\nSee [guide].\n\n[r]: https://example.com/{}\n[guide]: gone.md\n",
        "[r] ".repeat(100_000),
        "x".repeat(100_000)
    );
    let targets = crate::workspace::markdown_targets(&source);
    assert!(targets.iter().map(String::len).sum::<usize>() < 5 << 20);
    assert!(targets.len() > 2);
    assert_eq!(targets.last().unwrap(), "gone.md");
}

#[test]
fn a_lone_carriage_return_does_not_move_a_link() {
    let source = "one\rtwo\rthree\n\nplain\r\n\r\nx\ry [a](gone.md)\n\n[r]\n\n[r]: lost.md\n";
    let (_, server) = project(&[("guide.md", source)], false);
    let value = review(&server, json!({"rootIndex": 0}));
    let lines: Vec<_> = value["projectWarnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["target"].as_str().unwrap(),
                row["line"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(lines, [("gone.md", 5), ("lost.md", 7)]);
}

#[test]
fn a_linked_image_does_not_give_the_place_of_the_link() {
    let source = "[![logo](docs/logo.md)](docs/logo.md)\n";
    let (_, server) = project(&[("guide.md", source)], false);
    let value = review(&server, json!({"rootIndex": 0}));
    assert_eq!(value["projectWarnings"][0]["column"], 25);
}

#[cfg(target_os = "linux")]
#[test]
fn a_link_in_a_directory_with_an_escaped_name_finds_its_neighbor() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let (root, server) = project(
        &[("e\\xFF/a.md", "[a](ok.md)\n"), ("e\\xFF/ok.md", "")],
        false,
    );
    let directory = root.join(OsStr::from_bytes(b"d\xff"));
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("a.md"), "[a](ok.md)\n").unwrap();
    std::fs::write(directory.join("m.crv"), "[a](ok.md) [b](gone.md)\n").unwrap();
    std::fs::write(directory.join("ok.md"), "").unwrap();
    let value = review(&server, json!({"rootIndex": 0}));
    assert_eq!(list(&value["projectWarnings"], "target"), ["gone.md"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_listed_name_reads_the_file_it_lists() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let (root, server) = project(&[("a\\xFF.md", "[a](spelled.md)\n")], false);
    std::fs::write(root.join(OsStr::from_bytes(b"a\xff.md")), "[a](byte.md)\n").unwrap();
    let value = review(&server, json!({"rootIndex": 0}));
    let found: Vec<_> = value["projectWarnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["path"].as_str().unwrap(),
                row["target"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [("a\\x5CxFF.md", "spelled.md"), ("a\\xFF.md", "byte.md")]
    );
    let workspace = server.workspace.as_ref().unwrap();
    for path in ["\\x2E\\x2E/a.md", "\\x2Fetc.md", "a\\x00.md"] {
        assert!(workspace.read(0, path).is_err(), "{path} is readable");
    }
}
