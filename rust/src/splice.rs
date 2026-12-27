use serde_json::{Value, json};

use crate::blocks::{
    BlockScope, SourceOffsets, node_range, own_range, positioned_ast, sha256_text,
    validate_selector,
};
use crate::engine2::IncludeScope;
use crate::failure::ToolFailure;
use crate::server::{
    AstSelectorInput, MAX_SOURCE_BYTES, ast_identity, ast_nodes, lint_scoped, selector_matches,
    utf16_offset,
};

pub(crate) struct Replacement {
    pub output: Value,
    pub result: String,
}

fn fnv1a64(bytes: &[u8]) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("fnv1a64:{hash:016x}")
}

fn splice_patch(source: &str, start: usize, end: usize, replacement: &str, code: &str) -> Value {
    json!({
        "version": 1,
        "sourceFingerprint": fnv1a64(source.as_bytes()),
        "sourceBytes": source.len(),
        "edits": [{"start": start, "end": end, "replacement": replacement, "kind": "refactor", "code": code}],
        "unresolved": [],
    })
}

fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn sort_findings(findings: &mut [Value]) {
    findings.sort_by(|left, right| {
        number(left, "start")
            .cmp(&number(right, "start"))
            .then_with(|| {
                left["rule"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(right["rule"].as_str().unwrap_or_default())
            })
    });
}

/// Findings outside the edited range must survive at their shifted UTF-16
/// offsets; findings inside it are compared by rule only.
fn compare_findings(
    before: Vec<Value>,
    after: Vec<Value>,
    start: u64,
    old_end: u64,
    new_end: u64,
) -> (Vec<Value>, Vec<Value>) {
    let slot = |finding: &Value, end: u64, shift: i64| {
        let rule = finding["rule"].as_str().unwrap_or_default();
        let (from, to) = (number(finding, "start"), number(finding, "end"));
        // An included file keeps its own offsets, whatever moved in this one.
        if let Some(file) = finding.get("file").and_then(Value::as_str) {
            format!("file:{file}:{rule}:{from}:{to}")
        } else if to <= start {
            format!("out:{rule}:{from}:{to}")
        } else if from >= end {
            format!("out:{rule}:{}:{}", from as i64 + shift, to as i64 + shift)
        } else {
            format!("in:{rule}")
        }
    };
    let delta = new_end as i64 - old_end as i64;
    let mut pending: Vec<(String, Value)> = before
        .into_iter()
        .map(|finding| (slot(&finding, old_end, delta), finding))
        .collect();
    let mut introduced = Vec::new();
    for finding in after {
        let key = slot(&finding, new_end, 0);
        if let Some(index) = pending.iter().position(|(candidate, _)| *candidate == key) {
            pending.remove(index);
        } else {
            introduced.push(finding);
        }
    }
    let mut resolved = pending
        .into_iter()
        .map(|(_, finding)| finding)
        .collect::<Vec<_>>();
    sort_findings(&mut introduced);
    sort_findings(&mut resolved);
    (introduced, resolved)
}

struct Located {
    path: String,
    facts: String,
    kind: String,
    start: u64,
    end: u64,
    line: u64,
}

/// The node's own scalar properties and attributes (list tightness, heading
/// level, ids, ...), so a node that keeps its type and range but changes
/// meaning is still caught.
fn facts(node: &serde_json::Map<String, Value>) -> String {
    let mut entries = node
        .iter()
        .filter(|(key, value)| {
            *key == "attrs" || (*key != "pos" && !value.is_object() && !value.is_array())
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.0.cmp(right.0));
    serde_json::to_string(&entries).unwrap_or_default()
}

fn positioned(ast: &Value) -> Vec<Located> {
    ast_nodes(ast)
        .into_iter()
        .filter_map(|(path, node)| {
            let kind = node.get("type").and_then(Value::as_str)?;
            let pos = node.get("pos")?;
            Some(Located {
                path,
                facts: facts(node),
                kind: kind.to_owned(),
                start: pos.get("startOffset")?.as_u64()?,
                end: pos.get("endOffset")?.as_u64()?,
                line: number(pos, "startLine"),
            })
        })
        .collect()
}

/// Every node outside the replaced range must parse again as the same type at
/// the same place, and every ancestor must still span the range. An ancestor
/// that ended with the range may lose the replacement's trailing whitespace.
/// Untouched text only has to stay inside some text node, because adjacent
/// text merges into one node.
fn check_surroundings(
    before: &Value,
    after: &Value,
    target: &str,
    range: (u64, u64),
    delta: i64,
    trailing_space: i64,
) -> Result<(), ToolFailure> {
    let (start, end) = range;
    let after = positioned(after);
    let found = after
        .iter()
        .map(|node| format!("{}:{}:{}:{}", node.kind, node.start, node.end, node.facts))
        .collect::<std::collections::HashSet<_>>();
    let mut texts = after
        .iter()
        .filter(|node| node.kind == "text")
        .map(|node| (node.start as i64, node.end as i64))
        .collect::<Vec<_>>();
    texts.sort_unstable();
    let text_covers = |from: i64, to: i64| {
        let index = texts.partition_point(|(start, _)| *start <= from);
        index > 0 && texts[index - 1].1 >= to
    };
    let mut ends = std::collections::HashMap::<String, Vec<i64>>::new();
    for node in &after {
        ends.entry(format!("{}:{}:{}", node.kind, node.start, node.facts))
            .or_default()
            .push(node.end as i64);
    }
    for node in positioned(before) {
        let ancestor = target.starts_with(&format!("{}/", node.path));
        let outside = node.end <= start || node.start >= end;
        if (!ancestor && !outside) || (node.kind == "text" && !outside) {
            continue;
        }
        let shift = if node.start >= end { delta } else { 0 };
        let highest = node.end as i64 + delta;
        let lowest = if node.end == end {
            highest - trailing_space
        } else {
            highest
        };
        let present = if node.kind == "text" {
            text_covers(node.start as i64 + shift, node.end as i64 + shift)
        } else if ancestor {
            ends.get(&format!("{}:{}:{}", node.kind, node.start, node.facts))
                .is_some_and(|candidates| {
                    candidates.iter().any(|to| *to >= lowest && *to <= highest)
                })
        } else {
            found.contains(&format!(
                "{}:{}:{}:{}",
                node.kind,
                node.start as i64 + shift,
                node.end as i64 + shift,
                node.facts
            ))
        };
        if !present {
            return Err(ToolFailure::refusal(
                "surroundings-changed",
                format!(
                    "The replacement changes how the rest of the document parses: the {} on line {} would not survive.",
                    node.kind, node.line
                ),
                json!({"nodeType": node.kind, "line": node.line}),
            ));
        }
    }
    Ok(())
}

pub(crate) struct ReplaceRequest<'a> {
    pub selector: &'a AstSelectorInput,
    pub text: &'a str,
    pub scope: BlockScope,
    pub expected_sha256: Option<&'a str>,
    pub sha256: &'a str,
    pub include_source: bool,
    /// Resolves the includes of the source, as a lint of the file would.
    pub includes: Option<&'a IncludeScope>,
}

fn items(value: Option<&Value>) -> &[Value] {
    value
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// The alignment and header state of every table cell, by its start. A cell
/// without its own alignment takes that of its column (C2-A-089).
fn cell_states(ast: &Value) -> std::collections::BTreeMap<u64, Value> {
    let mut states = std::collections::BTreeMap::new();
    for (_, table) in ast_nodes(ast) {
        if table.get("type").and_then(Value::as_str) != Some("table") {
            continue;
        }
        let columns = items(table.get("columns"));
        for row in items(table.get("children"))
            .iter()
            .flat_map(|group| items(group.get("children")))
        {
            for (index, cell) in items(row.get("children")).iter().enumerate() {
                let Some(start) = cell.pointer("/pos/startOffset").and_then(Value::as_u64) else {
                    continue;
                };
                let effective = |own: &str, resolved: &str| {
                    cell.get(own)
                        .or_else(|| columns.get(index)?.get(resolved))
                        .cloned()
                };
                states.insert(
                    start,
                    json!([
                        cell["header"],
                        effective("align", "resolvedAlign"),
                        effective("valign", "resolvedValign")
                    ]),
                );
            }
        }
    }
    states
}

/// Columns have no source position, so `check_surroundings` cannot see a cell
/// that realigns the other cells of its column.
fn check_cells(
    before: &Value,
    after: &Value,
    (start, end): (u64, u64),
    delta: i64,
) -> Result<(), ToolFailure> {
    let after = cell_states(after);
    for (at, state) in cell_states(before) {
        if at == start || (at > start && at < end) {
            continue;
        }
        let shifted = at as i64 + if at >= end { delta } else { 0 };
        if after
            .get(&(shifted as u64))
            .is_some_and(|other| *other != state)
        {
            return Err(ToolFailure::refusal(
                "surroundings-changed",
                "The replacement changes how the rest of the document parses: it realigns a whole table column.",
                json!({"nodeType": "table"}),
            ));
        }
    }
    Ok(())
}

pub(crate) fn replace_source(
    source: &str,
    request: ReplaceRequest<'_>,
) -> Result<Replacement, ToolFailure> {
    let text = request.text;
    if text.len() > MAX_SOURCE_BYTES {
        return Err(format!("Replacement text exceeds the {MAX_SOURCE_BYTES}-byte limit.").into());
    }
    if request
        .expected_sha256
        .is_some_and(|expected| expected != request.sha256)
    {
        return Err(ToolFailure::refusal(
            "stale-source",
            "The source changed since it was read; expectedSha256 does not match.",
            json!({"sha256": request.sha256}),
        ));
    }
    let ast = positioned_ast(source)?;
    validate_selector(request.selector)?;
    let selected = ast_nodes(&ast)
        .into_iter()
        .filter(|(path, node)| selector_matches(path, node, request.selector))
        .collect::<Vec<_>>();
    if selected.is_empty() {
        return Err("Selector did not match any AST node.".to_owned().into());
    }
    if selected.len() > 1 {
        return Err(format!(
            "Selector matched {} AST nodes; refine it before editing.",
            selected.len()
        )
        .into());
    }
    let (path, node) = &selected[0];
    let range = node_range(&ast, path, node, request.scope, source)?;
    let offsets = SourceOffsets::new(source);
    let start = offsets.byte(range.start)?;
    let end = offsets.byte(range.end)?;
    let original = &source[start..end];
    if original == text {
        return Err(
            "The replacement equals the selected source; nothing would change."
                .to_owned()
                .into(),
        );
    }
    let result = format!("{}{text}{}", &source[..start], &source[end..]);
    if result.len() > MAX_SOURCE_BYTES {
        return Err(format!(
            "Source is {} bytes; the limit is {MAX_SOURCE_BYTES} bytes.",
            result.len()
        )
        .into());
    }

    let kind = node.get("type").and_then(Value::as_str).unwrap_or_default();
    let after = positioned_ast(&result)?;
    let replaced = if path.is_empty() {
        Some(&after)
    } else {
        after.pointer(path)
    };
    let replaced_type = replaced
        .and_then(|value| value.get("type"))
        .and_then(Value::as_str);
    let replaced_start = replaced
        .and_then(Value::as_object)
        .and_then(|node| own_range(node, &result))
        .map(|range| range.start);
    if replaced_type != Some(kind) || replaced_start != Some(range.start) {
        let actual = if replaced_start == Some(range.start) {
            replaced_type.map_or(Value::Null, |value| json!(value))
        } else {
            Value::Null
        };
        return Err(ToolFailure::refusal(
            "node-kind-changed",
            format!("The replacement no longer parses as the selected {kind}."),
            json!({"expected": kind, "actual": actual}),
        ));
    }
    let delta = text.len() as i64 - (range.end - range.start) as i64;
    let trailing_space = text.len() - text.trim_end_matches([' ', '\t', '\r', '\n']).len();
    check_surroundings(
        &ast,
        &after,
        path,
        (range.start, range.end),
        delta,
        trailing_space as i64,
    )?;
    check_cells(&ast, &after, (range.start, range.end), delta)?;

    let unit_start = utf16_offset(source, start) as u64;
    let (introduced, resolved) = compare_findings(
        lint_scoped(source, &[], request.includes, false)?,
        lint_scoped(&result, &[], request.includes, false)?,
        unit_start,
        utf16_offset(source, end) as u64,
        unit_start + text.encode_utf16().count() as u64,
    );
    if !introduced.is_empty() {
        let listed = introduced
            .iter()
            .map(|finding| {
                let file = finding.get("file").and_then(Value::as_str);
                format!(
                    "{} ({}line {})",
                    finding["rule"].as_str().unwrap_or_default(),
                    file.map_or_else(String::new, |file| format!("{file} ")),
                    number(finding, "line")
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(ToolFailure::refusal(
            "new-lint-findings",
            format!("The replacement introduces lint findings: {listed}."),
            json!({"introduced": introduced}),
        ));
    }

    let mut matched = json!({"path": path, "type": kind});
    if let Some(identity) = ast_identity(node) {
        matched["identity"] = json!(identity);
    }
    let mut output = json!({
        "match": matched,
        "sha256": request.sha256,
        "resultSha256": sha256_text(&result),
        "start": start,
        "end": end,
        "patch": splice_patch(source, start, end, text, "replace-source"),
        "undoPatch": splice_patch(&result, start, start + text.len(), original, "revert-replace-source"),
        "lint": {"introduced": [], "resolved": resolved},
    });
    if request.include_source {
        output["source"] = json!(result);
    }
    let bytes = serde_json::to_vec(&output)
        .map_err(|error| error.to_string())?
        .len();
    if bytes > MAX_SOURCE_BYTES {
        return Err(format!(
            "Source replacement is {bytes} bytes; the limit is {MAX_SOURCE_BYTES} bytes."
        )
        .into());
    }
    Ok(Replacement { output, result })
}
