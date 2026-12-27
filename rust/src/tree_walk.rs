//! The node-bearing positions of the Carve tree, shared by every walk, so a
//! selector, a link check and an anchor index reach the same nodes.

use serde_json::{Map, Value};

/// The fields that hold nodes directly, in reading order. `slots` holds a
/// named map whose values are lists of nodes.
const FIELDS: [&str; 13] = [
    "title",
    "base",
    "annotation",
    "prefix",
    "children",
    "suffix",
    "short",
    "longDescription",
    "pairs",
    "columns",
    "caption",
    "fallback",
    "slots",
];

pub(crate) fn pointer(path: &str, part: &str) -> String {
    format!("{path}/{}", part.replace('~', "~0").replace('/', "~1"))
}

/// Every node-bearing value of `record`, with its pointer below the record.
pub(crate) fn child_entries(record: &Map<String, Value>) -> Vec<(String, &Value)> {
    let mut entries = Vec::new();
    for field in FIELDS {
        let Some(value) = record.get(field) else {
            continue;
        };
        match value.as_object() {
            Some(slots) if field == "slots" => {
                for (name, nodes) in slots {
                    entries.push((pointer("/slots", name), nodes));
                }
            }
            _ => entries.push((format!("/{field}"), value)),
        }
    }
    if let Some(metadata) = record.get("metadata").and_then(Value::as_object) {
        metadata_entries(metadata, &mut entries);
    }
    if let Some(children) = record
        .get("locator")
        .and_then(|locator| locator.get("children"))
    {
        entries.push(("/locator/children".to_owned(), children));
    }
    entries
}

fn metadata_entries<'a>(metadata: &'a Map<String, Value>, entries: &mut Vec<(String, &'a Value)>) {
    for (part, holder) in [
        ("/metadata", Some(metadata)),
        (
            "/metadata/bibliography",
            metadata.get("bibliography").and_then(Value::as_object),
        ),
    ] {
        for field in ["title", "subtitle", "containerTitle", "abstract"] {
            if let Some(nodes) = holder.and_then(|holder| holder.get(field)) {
                entries.push((format!("{part}/{field}"), nodes));
            }
        }
    }
    for field in ["headers", "footers"] {
        for (index, item) in metadata
            .get(field)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            if let Some(nodes) = item.get("children") {
                entries.push((format!("/metadata/{field}/{index}/children"), nodes));
            }
        }
    }
    for (name, value) in metadata
        .get("fields")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        metadata_value(value, pointer("/metadata/fields", name), entries);
    }
}

fn metadata_value<'a>(value: &'a Value, path: String, entries: &mut Vec<(String, &'a Value)>) {
    let Some(inner) = value.get("value") else {
        return;
    };
    let path = format!("{path}/value");
    match value.get("kind").and_then(Value::as_str) {
        Some("inlines" | "blocks") => entries.push((path, inner)),
        Some("list") => {
            for (index, item) in inner.as_array().into_iter().flatten().enumerate() {
                metadata_value(item, format!("{path}/{index}"), entries);
            }
        }
        Some("map") => {
            for (name, item) in inner.as_object().into_iter().flatten() {
                metadata_value(item, pointer(&path, name), entries);
            }
        }
        _ => {}
    }
}
