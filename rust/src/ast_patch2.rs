//! MCP's position-independent patch over the 3.0 JSON tree. The engine's
//! patch API is for full encoded trees; this host patch intentionally omits
//! source positions and parse-stage metadata, as the TypeScript host does.

use serde_json::{Map, Value, json};
use std::collections::HashMap;

const MAX_OPERATIONS: usize = 1_000;
const MAX_BYTES: usize = 1_000_000;
const SOURCE_DERIVED_KEYS: [&str; 13] = [
    "generatedId",
    "number",
    "n",
    "resolvedAlign",
    "resolvedValign",
    "href",
    "src",
    "display",
    "colspan",
    "rowspan",
    "numberPrefix",
    "tooltip",
    "expansion",
];

/// Whether `key` of `fields` describes the source; authored metadata may use
/// the same names.
pub(crate) fn is_source_field(fields: &Map<String, Value>, key: &str) -> bool {
    match key {
        "pos" => fields[key].as_object().is_some_and(|pos| {
            ["startOffset", "startLine"]
                .iter()
                .any(|part| pos.get(*part).is_some_and(Value::is_number))
        }),
        "srcByteLength" | "stages" => {
            fields.get("type").and_then(Value::as_str) == Some("document")
        }
        _ => false,
    }
}

pub(crate) fn without_positions(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(without_positions).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter(|(key, _)| !is_source_field(fields, key))
                .map(|(key, value)| (key.clone(), without_positions(value)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn semantic_equal_with(left: &Value, right: &Value, ignore_ids: bool) -> bool {
    match (left, right) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| semantic_equal_with(x, y, ignore_ids))
        }
        (Value::Object(a), Value::Object(b)) => {
            let kept = |fields: &Map<String, Value>| -> Vec<String> {
                fields
                    .keys()
                    .filter(|key| {
                        !is_source_field(fields, key)
                            && (!ignore_ids || !matches!(key.as_str(), "id" | "generatedId"))
                    })
                    .cloned()
                    .collect()
            };
            let keys_a = kept(a);
            keys_a == kept(b)
                && keys_a
                    .iter()
                    .all(|key| semantic_equal_with(&a[key], &b[key], ignore_ids))
        }
        _ => left == right,
    }
}

pub(crate) fn semantic_equal(left: &Value, right: &Value) -> bool {
    semantic_equal_with(left, right, false)
}

pub(crate) fn same_ast_except_ids(left: &Value, right: &Value) -> bool {
    semantic_equal_with(left, right, true)
        || semantic_equal_with(
            &normalize_joined_text(left),
            &normalize_joined_text(right),
            true,
        )
}

fn contains_id(value: &Value) -> bool {
    let mut pending = vec![value];
    while let Some(node) = pending.pop() {
        match node {
            Value::Array(items) => pending.extend(items),
            Value::Object(fields) => {
                if fields.get("type").and_then(Value::as_str).is_some()
                    && fields.get("id").and_then(Value::as_str).is_some()
                {
                    return true;
                }
                pending.extend(
                    fields
                        .values()
                        .filter(|item| item.is_object() || item.is_array()),
                );
            }
            _ => {}
        }
    }
    false
}

/// A source reparse is authoritative wherever no host-supplied identity would be lost.
pub(crate) fn canonicalize_id_free_subtrees(patched: &mut Value, reparsed: &Value) {
    fn graft(target: &mut Value, source: &Value) -> bool {
        match (target, source) {
            (Value::Array(items), Value::Array(source_items)) => {
                let mut identified = false;
                for (index, child) in items.iter_mut().enumerate() {
                    let Some(source_child) = source_items.get(index) else {
                        identified |= contains_id(child);
                        continue;
                    };
                    let child_has_id = graft(child, source_child);
                    identified |= child_has_id;
                    if !child_has_id && same_ast_except_ids(child, source_child) {
                        *child = source_child.clone();
                    }
                }
                identified
            }
            (Value::Object(fields), Value::Object(source_fields)) => {
                let mut identified = fields.get("type").and_then(Value::as_str).is_some()
                    && fields.get("id").and_then(Value::as_str).is_some();
                for (key, child) in fields.iter_mut() {
                    let Some(source_child) = source_fields.get(key) else {
                        identified |= contains_id(child);
                        continue;
                    };
                    if !child.is_object() && !child.is_array() {
                        continue;
                    }
                    let child_has_id = graft(child, source_child);
                    identified |= child_has_id;
                    if !child_has_id && same_ast_except_ids(child, source_child) {
                        *child = source_child.clone();
                    }
                }
                identified
            }
            (target, _) => contains_id(target),
        }
    }
    graft(patched, reparsed);
}

/// Writer reparses adjacent text as one node; compare their combined value.
fn normalize_joined_text(value: &Value) -> Value {
    normalize_text(value, true)
}

fn normalize_text(value: &Value, trim_leaf: bool) -> Value {
    match value {
        Value::Array(items) => {
            let mut joined: Vec<Value> = Vec::new();
            for item in items.iter().map(|item| normalize_text(item, false)) {
                if item["type"] == "text" && item["value"] == "" {
                    continue;
                }
                if item["type"] == "text"
                    && joined.last().is_some_and(|last| last["type"] == "text")
                {
                    let previous = joined.last_mut().expect("text predecessor");
                    if let (Some(a), Some(b)) = (previous["value"].as_str(), item["value"].as_str())
                    {
                        previous["value"] = json!(format!("{a}{b}"));
                        continue;
                    }
                }
                joined.push(item);
            }
            if let Some(last) = joined.last_mut().filter(|last| last["type"] == "text") {
                if let Some(text) = last["value"].as_str() {
                    last["value"] = json!(text.trim_end());
                }
                if last["value"] == "" {
                    joined.pop();
                }
            }
            Value::Array(joined)
        }
        Value::Object(fields) => {
            let mut node = Value::Object(
                fields
                    .iter()
                    .map(|(key, item)| (key.clone(), normalize_text(item, true)))
                    .collect(),
            );
            if trim_leaf && node["type"] == "text" {
                if let Some(text) = node["value"].as_str() {
                    node["value"] = json!(text.trim_end());
                }
            }
            node
        }
        _ => value.clone(),
    }
}

/// Refresh parser-derived fields where a patched node still has the same role.
pub(crate) fn restore_derived_fields(patched: &mut Value, reparsed: &Value) {
    let mut pending = vec![(reparsed, String::new())];
    let mut reference_numbers: HashMap<(String, String), Option<Value>> = HashMap::new();
    let mut inline_numbers: Vec<Option<Value>> = Vec::new();
    while let Some((source, path)) = pending.pop() {
        match source {
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    pending.push((child, format!("{path}/{index}")));
                }
            }
            Value::Object(fields) => {
                if fields.get("type").and_then(Value::as_str) == Some("inline_footnote") {
                    inline_numbers.push(fields.get("number").cloned());
                }
                if let (Some(kind @ ("footnote_ref" | "citation")), Some(key)) = (
                    fields.get("type").and_then(Value::as_str),
                    fields.get("key").and_then(Value::as_str),
                ) {
                    reference_numbers.insert(
                        (kind.to_string(), key.to_string()),
                        fields.get("number").cloned(),
                    );
                }
                if let Some(target) = patched.pointer_mut(&path).and_then(Value::as_object_mut) {
                    if fields.get("type").is_some()
                        && target.get("type") == fields.get("type")
                        && target.get("key") == fields.get("key")
                        && (fields.get("key").is_some()
                            || (fields.get("href") == target.get("href")
                                && fields.get("src") == target.get("src")))
                    {
                        if fields.get("type").and_then(Value::as_str) == Some("text") {
                            if let (Some(source), Some(before)) = (
                                fields.get("value").and_then(Value::as_str),
                                target.get("value").and_then(Value::as_str),
                            ) {
                                if before.trim_end() == source {
                                    target.insert("value".into(), json!(source));
                                }
                            }
                        }
                        for key in SOURCE_DERIVED_KEYS {
                            if let Some(value) = fields.get(key) {
                                target.insert(key.into(), value.clone());
                            } else {
                                target.remove(key);
                            }
                        }
                    }
                }
                for (key, child) in fields {
                    if key != "pos" && (child.is_object() || child.is_array()) {
                        pending.push((child, format!("{path}/{}", escaped(key))));
                    }
                }
            }
            _ => {}
        }
    }
    refresh_reference_numbers(patched, &reference_numbers, &inline_numbers);
    refresh_keyed_fields(patched, reparsed);
    refresh_caption_numbers(patched, reparsed);
    reconcile_terminal_text(patched, reparsed);
}

fn refresh_caption_numbers(patched: &mut Value, reparsed: &Value) {
    let mut numbers = Vec::new();
    let mut pending = vec![reparsed];
    while let Some(node) = pending.pop() {
        match node {
            Value::Array(items) => pending.extend(items),
            Value::Object(fields) => {
                if fields.get("type").and_then(Value::as_str) == Some("caption_number") {
                    numbers.push(fields.get("n").cloned());
                }
                pending.extend(
                    fields
                        .values()
                        .filter(|value| value.is_object() || value.is_array()),
                );
            }
            _ => {}
        }
    }
    if caption_count(patched) != numbers.len() {
        return;
    }
    let mut pending = vec![patched];
    let mut index = 0;
    while let Some(node) = pending.pop() {
        match node {
            Value::Array(items) => pending.extend(items.iter_mut()),
            Value::Object(fields) => {
                if fields.get("type").and_then(Value::as_str) == Some("caption_number") {
                    if let Some(number) = numbers[index].as_ref() {
                        fields.insert("n".into(), number.clone());
                    } else {
                        fields.remove("n");
                    }
                    index += 1;
                }
                pending.extend(
                    fields
                        .values_mut()
                        .filter(|value| value.is_object() || value.is_array()),
                );
            }
            _ => {}
        }
    }
}

fn caption_count(value: &Value) -> usize {
    let mut count = 0;
    let mut pending = vec![value];
    while let Some(node) = pending.pop() {
        match node {
            Value::Array(items) => pending.extend(items),
            Value::Object(fields) => {
                count += usize::from(
                    fields.get("type").and_then(Value::as_str) == Some("caption_number"),
                );
                pending.extend(
                    fields
                        .values()
                        .filter(|value| value.is_object() || value.is_array()),
                );
            }
            _ => {}
        }
    }
    count
}

fn reconcile_terminal_text(patched: &mut Value, reparsed: &Value) {
    match (patched, reparsed) {
        (Value::Array(target), Value::Array(source)) => {
            if let (Some(last), Some(source_last)) = (target.last(), source.last()) {
                if last["type"] == "text" && source_last["type"] == "text" {
                    let start = target
                        .iter()
                        .rposition(|node| node["type"] != "text")
                        .map_or(0, |index| index + 1);
                    let joined: String = target[start..]
                        .iter()
                        .filter_map(|node| node["value"].as_str())
                        .collect();
                    if let Some(expected) = source_last["value"].as_str()
                        && joined.trim_end() == expected
                        && expected.trim_end() == expected
                        && let Some(value) =
                            target.last_mut().and_then(|node| node.get_mut("value"))
                        && let Some(text) = value.as_str()
                    {
                        *value = json!(text.trim_end());
                    }
                }
            }
            for (child, source_child) in target.iter_mut().zip(source) {
                reconcile_terminal_text(child, source_child);
            }
        }
        (Value::Object(target), Value::Object(source)) => {
            for (key, child) in target {
                if let Some(source_child) = source.get(key) {
                    reconcile_terminal_text(child, source_child);
                }
            }
        }
        _ => {}
    }
}

fn refresh_keyed_fields(patched: &mut Value, reparsed: &Value) {
    let mut resolved = HashMap::new();
    let mut source_nodes = vec![reparsed];
    while let Some(node) = source_nodes.pop() {
        match node {
            Value::Array(items) => source_nodes.extend(items),
            Value::Object(fields) => {
                if let (Some(kind), Some(key)) = (
                    fields.get("type").and_then(Value::as_str),
                    fields.get("key").and_then(Value::as_str),
                ) {
                    resolved.insert((kind.to_string(), key.to_string()), fields);
                }
                source_nodes.extend(
                    fields
                        .values()
                        .filter(|value| value.is_object() || value.is_array()),
                );
            }
            _ => {}
        }
    }
    let mut target_nodes = vec![patched];
    while let Some(node) = target_nodes.pop() {
        match node {
            Value::Array(items) => target_nodes.extend(items.iter_mut()),
            Value::Object(fields) => {
                if let (Some(kind), Some(key)) = (
                    fields.get("type").and_then(Value::as_str),
                    fields.get("key").and_then(Value::as_str),
                ) && let Some(source) = resolved.get(&(kind.to_string(), key.to_string()))
                {
                    for field in SOURCE_DERIVED_KEYS {
                        if let Some(value) = source.get(field) {
                            fields.insert(field.into(), value.clone());
                        } else {
                            fields.remove(field);
                        }
                    }
                }
                target_nodes.extend(
                    fields
                        .values_mut()
                        .filter(|value| value.is_object() || value.is_array()),
                );
            }
            _ => {}
        }
    }
}

fn refresh_reference_numbers(
    patched: &mut Value,
    numbers: &HashMap<(String, String), Option<Value>>,
    inline_numbers: &[Option<Value>],
) {
    let mut pending = vec![patched];
    let mut inline_index = 0;
    while let Some(node) = pending.pop() {
        match node {
            Value::Array(items) => pending.extend(items.iter_mut()),
            Value::Object(fields) => {
                if fields.get("type").and_then(Value::as_str) == Some("inline_footnote") {
                    if let Some(number) = inline_numbers.get(inline_index).and_then(Option::as_ref)
                    {
                        fields.insert("number".into(), number.clone());
                    } else {
                        fields.remove("number");
                    }
                    inline_index += 1;
                }
                let identity = fields
                    .get("type")
                    .and_then(Value::as_str)
                    .zip(fields.get("key").and_then(Value::as_str));
                if let Some((kind, key)) = identity {
                    if let Some(number) = numbers.get(&(kind.to_string(), key.to_string())) {
                        if let Some(number) = number {
                            fields.insert("number".into(), number.clone());
                        } else {
                            fields.remove("number");
                        }
                    }
                }
                pending.extend(
                    fields
                        .values_mut()
                        .filter(|value| value.is_object() || value.is_array()),
                );
            }
            _ => {}
        }
    }
}

fn escaped(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

pub(crate) fn diff(before: &Value, after: &Value) -> Result<Vec<Value>, String> {
    fn walk(left: &Value, right: &Value, path: &str, operations: &mut Vec<Value>) {
        if semantic_equal(left, right) {
            return;
        }
        match (left, right) {
            (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
                for (index, (x, y)) in a.iter().zip(b).enumerate() {
                    walk(x, y, &format!("{path}/{index}"), operations);
                }
            }
            (Value::Object(a), Value::Object(b)) => {
                for key in a.keys().filter(|key| {
                    !is_source_field(a, key) && (!b.contains_key(*key) || is_source_field(b, key))
                }) {
                    operations
                        .push(json!({"op":"remove", "path":format!("{path}/{}",escaped(key))}));
                }
                for (key, value) in b.iter().filter(|(key, _)| !is_source_field(b, key)) {
                    let at = format!("{path}/{}", escaped(key));
                    match a.get(key) {
                        Some(previous) => walk(previous, value, &at, operations),
                        None => operations.push(json!({"op":"add", "path":at,
                            "value":without_positions(value)})),
                    }
                }
            }
            _ => operations.push(json!({"op":"replace", "path":path,
                "value":without_positions(right)})),
        }
    }
    let mut operations = Vec::new();
    walk(before, after, "", &mut operations);
    operations.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    check(&operations)?;
    Ok(operations)
}

fn check(operations: &[Value]) -> Result<(), String> {
    if operations.len() > MAX_OPERATIONS {
        return Err(format!(
            "Patch has {} operations; the limit is {MAX_OPERATIONS}.",
            operations.len()
        ));
    }
    let bytes = serde_json::to_vec(operations)
        .map_err(|e| e.to_string())?
        .len();
    if bytes > MAX_BYTES {
        return Err(format!(
            "Patch operations is {bytes} bytes; the limit is {MAX_BYTES} bytes."
        ));
    }
    Ok(())
}

pub(crate) fn apply(base: &Value, operations: &[Value]) -> Result<Value, String> {
    check(operations)?;
    let mut root = base.clone();
    for operation in operations {
        let entry = operation
            .as_object()
            .ok_or("patch operation must be an object")?;
        if entry
            .keys()
            .any(|key| !matches!(key.as_str(), "op" | "path" | "value"))
        {
            return Err("patch operation has an unknown property".into());
        }
        let kind = entry
            .get("op")
            .and_then(Value::as_str)
            .ok_or("patch operation requires a string op")?;
        let path = entry
            .get("path")
            .and_then(Value::as_str)
            .ok_or("patch operation requires a string path")?;
        let value = entry.get("value");
        if matches!(kind, "add" | "replace") && value.is_none() {
            return Err("patch add and replace require a value".into());
        }
        if kind == "remove" && value.is_some() {
            return Err("patch remove must not carry a value".into());
        }
        if !matches!(kind, "add" | "replace" | "remove") {
            return Err("unknown patch operation".into());
        }
        let Some(parts) = path.strip_prefix('/').map(|text| {
            text.split('/')
                .map(|part| part.replace("~1", "/").replace("~0", "~"))
                .collect::<Vec<_>>()
        }) else {
            if path.is_empty() {
                if kind == "remove" {
                    return Err("patch cannot remove the document".into());
                }
                root = value.cloned().expect("value checked above");
                continue;
            }
            return Err(format!("patch path {path:?} is not a JSON pointer"));
        };
        let (last, parents) = parts.split_last().ok_or("patch path is empty")?;
        let mut parent = &mut root;
        for part in parents {
            parent = match parent {
                Value::Object(map) => map.get_mut(part),
                Value::Array(array) => part
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| array.get_mut(index)),
                _ => None,
            }
            .ok_or_else(|| format!("patch path {path} does not exist"))?;
        }
        match parent {
            Value::Array(array) => {
                let index = if last == "-" && kind == "add" {
                    Some(array.len())
                } else if last == "0"
                    || (!last.starts_with('0') && last.bytes().all(|byte| byte.is_ascii_digit()))
                {
                    last.parse::<usize>().ok()
                } else {
                    None
                };
                let index = index
                    .filter(|index| {
                        *index <= array.len() && (kind == "add" || *index < array.len())
                    })
                    .ok_or_else(|| format!("patch path {path} is out of range"))?;
                match kind {
                    "add" => array.insert(index, value.cloned().unwrap()),
                    "remove" => {
                        array.remove(index);
                    }
                    _ => array[index] = value.cloned().unwrap(),
                }
            }
            Value::Object(map) => {
                if kind != "add" && !map.contains_key(last) {
                    return Err(format!("patch path {path} does not exist"));
                }
                if kind == "remove" {
                    map.remove(last);
                } else {
                    map.insert(last.clone(), value.cloned().unwrap());
                }
            }
            _ => return Err(format!("patch path {path} does not exist")),
        }
    }
    Ok(without_positions(&root))
}

pub(crate) fn fingerprint(value: &Value) -> String {
    let bytes = without_positions(value).to_string();
    let hash = bytes
        .as_bytes()
        .iter()
        .fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        });
    format!("fnv1a64:{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_ignores_source_metadata_and_changes_nested_content() {
        let before = json!({"type":"document","astVersion":"2.0","srcByteLength":1,
            "children":[{"type":"paragraph","children":[{"type":"text","value":"a", "pos":{"startOffset":0}}]}]});
        let after = json!({"type":"document","astVersion":"2.0","srcByteLength":2,
            "children":[{"type":"paragraph","children":[{"type":"text","value":"b", "pos":{"startOffset":1}}]}]});
        let operations = diff(&before, &after).unwrap();
        assert_eq!(
            operations,
            vec![json!({"op":"replace","path":"/children/0/children/0/value","value":"b"})]
        );
        assert_eq!(
            apply(&before, &operations).unwrap()["children"][0]["children"][0]["value"],
            "b"
        );
    }
}
