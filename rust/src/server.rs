#[cfg(test)]
use carve::extensions::SemanticSpan;
#[cfg(test)]
use carve::{
    AsciiHeadingIds, Autolink, CheckedRenderOptions, HtmlImportOptions, Mode, Options, RenderLoss,
    RenderTarget as CarveRenderTarget, SmartTypographyMode, Wikilinks, lint_carve, migrate_djot,
    migrate_html, with_render_loss_report,
};
use regex::Regex;
use rmcp::{
    RoleServer, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{
        CallToolResult, CompleteRequestParams, CompleteResult, CompletionInfo, ContentBlock,
        ErrorData, GetPromptRequestParams, GetPromptResponse, GetPromptResult, Implementation,
        ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult,
        PaginatedRequestParams, Prompt, PromptMessage, ReadResourceRequestParams,
        ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ResourceTemplate,
        Role, ServerCapabilities, ServerInfo,
    },
    schemars,
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    blocks::{BlockScope, get_blocks, sha256_text},
    resources,
    splice::{EditFailure, ReplaceRequest, replace_source},
    workspace::{CARVE_ENGINE_VERSION, Workspace},
};

pub(crate) const MAX_SOURCE_BYTES: usize = 1_000_000;
const MAX_AST_PATCH_OPERATIONS: usize = 1_000;
pub(crate) const MAX_AST_SELECTOR_MATCHES: usize = 100;
const MAX_SEMANTIC_EDIT_STEPS: usize = 100;
// The node-bearing fields of the Carve 2.0 tree, in reading order.
// `slots` holds a named map whose values are lists of nodes.
pub(crate) const AST_CHILD_FIELDS: [&str; 13] = [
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

#[cfg(test)]
fn ast_patch_path(operation: &carve::AstPatchOperation) -> &str {
    match operation {
        carve::AstPatchOperation::Add { path, .. }
        | carve::AstPatchOperation::Replace { path, .. }
        | carve::AstPatchOperation::Remove { path } => path,
    }
}

fn pointer(path: &str, part: &str) -> String {
    format!("{path}/{}", part.replace('~', "~0").replace('/', "~1"))
}

fn node_text(value: &Value) -> String {
    fn append(output: &mut String, value: &str) {
        let remaining = 121usize.saturating_sub(output.chars().count());
        output.extend(value.chars().take(remaining));
    }
    fn visit(value: &Value, output: &mut String) {
        if output.chars().count() >= 121 {
            return;
        }
        if let Some(values) = value.as_array() {
            for (index, child) in values.iter().enumerate() {
                if index > 0 {
                    append(output, " ");
                }
                visit(child, output);
            }
            return;
        }
        let Some(record) = value.as_object() else {
            return;
        };
        if record.get("type").and_then(Value::as_str) == Some("text")
            && let Some(value) = record.get("value").and_then(Value::as_str)
        {
            append(output, value);
        }
        for field in AST_CHILD_FIELDS {
            if let Some(child) = record.get(field) {
                if field == "slots" {
                    if let Some(slots) = child.as_object() {
                        for values in slots.values() {
                            visit(values, output);
                        }
                    }
                } else {
                    visit(child, output);
                }
            }
        }
    }
    let mut output = String::new();
    visit(value, &mut output);
    output
}

fn human_text(value: &str, maximum: usize) -> String {
    let mut output = String::new();
    let mut pending_space = false;
    for character in value.chars() {
        if character.is_whitespace() || character.is_control() || character == '\u{feff}' {
            pending_space = !output.is_empty();
            continue;
        }
        if pending_space {
            output.push(' ');
            pending_space = false;
        }
        output.push(character);
    }
    output.chars().take(maximum).collect()
}

fn node_identity(record: &serde_json::Map<String, Value>) -> Option<&str> {
    match record.get("type").and_then(Value::as_str) {
        Some("heading") => record
            .get("attrs")
            .and_then(Value::as_object)
            .and_then(|attrs| attrs.get("id"))
            .and_then(Value::as_str)
            .or_else(|| record.get("generatedId").and_then(Value::as_str)),
        Some("footnote") => record.get("key").and_then(Value::as_str),
        _ => None,
    }
}

fn attribute_id(record: &serde_json::Map<String, Value>) -> Option<&str> {
    record
        .get("attrs")
        .and_then(Value::as_object)
        .and_then(|attrs| attrs.get("id"))
        .and_then(Value::as_str)
        .or_else(|| {
            (record.get("type").and_then(Value::as_str) == Some("heading"))
                .then(|| record.get("generatedId").and_then(Value::as_str))
                .flatten()
        })
}

pub(crate) fn ast_nodes(value: &Value) -> Vec<(String, &serde_json::Map<String, Value>)> {
    fn visit<'a>(
        value: &'a Value,
        path: String,
        nodes: &mut Vec<(String, &'a serde_json::Map<String, Value>)>,
    ) {
        if let Some(values) = value.as_array() {
            for (index, child) in values.iter().enumerate() {
                visit(child, pointer(&path, &index.to_string()), nodes);
            }
            return;
        }
        let Some(record) = value.as_object() else {
            return;
        };
        if record.get("type").and_then(Value::as_str).is_some() {
            nodes.push((path.clone(), record));
        }
        for key in AST_CHILD_FIELDS {
            if let Some(child) = record.get(key) {
                if key == "slots" {
                    if let Some(slots) = child.as_object() {
                        for (name, values) in slots {
                            visit(values, pointer(&pointer(&path, key), name), nodes);
                        }
                    }
                } else {
                    visit(child, pointer(&path, key), nodes);
                }
            }
        }
    }
    let mut nodes = Vec::new();
    visit(value, String::new(), &mut nodes);
    nodes
}

pub(crate) fn selector_matches(
    path: &str,
    node: &serde_json::Map<String, Value>,
    selector: &AstSelectorInput,
) -> bool {
    match selector.kind {
        AstSelectorKind::AstPath => path == selector.value,
        AstSelectorKind::Id => attribute_id(node) == Some(selector.value.as_str()),
        AstSelectorKind::HeadingId => {
            node.get("type").and_then(Value::as_str) == Some("heading")
                && node_identity(node) == Some(selector.value.as_str())
        }
        AstSelectorKind::FootnoteLabel => {
            node.get("type").and_then(Value::as_str) == Some("footnote")
                && node_identity(node) == Some(selector.value.as_str())
        }
        AstSelectorKind::NodeType => {
            node.get("type").and_then(Value::as_str) == Some(selector.value.as_str())
        }
    }
}

pub(crate) fn ast_identity(node: &serde_json::Map<String, Value>) -> Option<String> {
    node_identity(node)
        .or_else(|| attribute_id(node))
        .map(|value| human_text(value, 80))
        .filter(|value| !value.is_empty())
}

fn ast_match(path: String, node: &serde_json::Map<String, Value>) -> Value {
    let full_preview = human_text(&node_text(&Value::Object(node.clone())), 121);
    let identity = node_identity(node)
        .or_else(|| attribute_id(node))
        .map(|value| human_text(value, 80))
        .filter(|value| !value.is_empty());
    serde_json::to_value(AstSelectorMatchOutputSchema {
        path,
        r#type: node
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        identity,
        preview: full_preview.chars().take(120).collect(),
        preview_truncated: full_preview.chars().count() > 120,
    })
    .expect("AST match output is serializable")
}

fn apply_semantic_ast_edit(
    ast: &mut Value,
    path: &str,
    edit: &SemanticAstEditInput,
) -> Result<(), String> {
    let selected_type = ast
        .pointer(path)
        .and_then(Value::as_object)
        .and_then(|node| node.get("type"))
        .and_then(Value::as_str)
        .ok_or("Selected AST node no longer exists.")?
        .to_string();
    match edit.kind {
        SemanticAstEditKind::ReplaceText
            if !matches!(selected_type.as_str(), "heading" | "paragraph") =>
        {
            return Err("replace-text supports heading and paragraph nodes.".into());
        }
        SemanticAstEditKind::RenameHeadingId if selected_type != "heading" => {
            return Err("rename-heading-id requires a heading node.".into());
        }
        _ => {}
    }
    if matches!(edit.kind, SemanticAstEditKind::RenameHeadingId) {
        let id = edit.id.as_deref().ok_or("rename-heading-id requires id.")?;
        if id.is_empty() || id.chars().count() > 256 {
            return Err("Heading ID must contain 1 to 256 characters.".into());
        }
        if human_text(id, 257) != id {
            return Err("Heading ID must not contain control characters or surrounding or repeated whitespace.".into());
        }
    }

    if matches!(
        edit.kind,
        SemanticAstEditKind::ReplaceText | SemanticAstEditKind::RenameHeadingId
    ) {
        let node = ast
            .pointer_mut(path)
            .and_then(Value::as_object_mut)
            .ok_or("Selected AST node no longer exists.")?;
        match edit.kind {
            SemanticAstEditKind::ReplaceText => {
                let text = edit.text.as_deref().ok_or("replace-text requires text.")?;
                if text.len() > MAX_SOURCE_BYTES {
                    return Err(format!(
                        "Replacement text exceeds the {MAX_SOURCE_BYTES}-byte limit."
                    ));
                }
                if text
                    .chars()
                    .any(|character| matches!(character, '\r' | '\n' | '\u{2028}' | '\u{2029}'))
                {
                    return Err(
                        "replace-text accepts one text block and must not contain line breaks."
                            .into(),
                    );
                }
                let old_id = node_identity(node).map(str::to_string);
                let unchanged = node
                    .get("children")
                    .map(|children| node_text(children) == text)
                    .unwrap_or(false);
                node.insert(
                    "children".into(),
                    Value::Array(vec![json!({"type": "text", "value": text})]),
                );
                if selected_type == "heading" && !unchanged {
                    if let Some(id) = old_id {
                        node.entry("attrs").or_insert_with(|| json!({}))["id"] = json!(id);
                    }
                }
            }
            SemanticAstEditKind::RenameHeadingId => {
                let attrs = node
                    .entry("attrs")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or("Heading attrs must be an object.")?;
                attrs.insert("id".into(), Value::String(edit.id.clone().unwrap()));
            }
            _ => unreachable!(),
        }
        return Ok(());
    }

    let (parent_path, raw_index) = path.rsplit_once('/').ok_or_else(|| {
        format!(
            "{} requires a node contained in an AST array.",
            edit.kind.name()
        )
    })?;
    if !(raw_index == "0"
        || (!raw_index.starts_with('0') && raw_index.bytes().all(|byte| byte.is_ascii_digit())))
    {
        return Err(format!(
            "{} requires a node contained in an AST array.",
            edit.kind.name()
        ));
    }
    let index = raw_index.parse::<usize>().map_err(|_| {
        format!(
            "{} requires a node contained in an AST array.",
            edit.kind.name()
        )
    })?;
    if !ast
        .pointer(parent_path)
        .and_then(Value::as_array)
        .is_some_and(|values| index < values.len())
    {
        return Err(format!(
            "{} requires a node contained in an AST array.",
            edit.kind.name()
        ));
    }
    if matches!(
        edit.kind,
        SemanticAstEditKind::ReplaceNode
            | SemanticAstEditKind::InsertBefore
            | SemanticAstEditKind::InsertAfter
    ) {
        let node = edit.node.as_ref().ok_or_else(|| {
            format!(
                "{} requires node.",
                if matches!(edit.kind, SemanticAstEditKind::ReplaceNode) {
                    "replace-node"
                } else {
                    edit.kind.name()
                }
            )
        })?;
        let bytes = serde_json::to_vec(node)
            .map_err(|error| error.to_string())?
            .len();
        if bytes > MAX_SOURCE_BYTES {
            return Err(format!(
                "{} node is {bytes} bytes; the limit is {MAX_SOURCE_BYTES} bytes.",
                if matches!(edit.kind, SemanticAstEditKind::ReplaceNode) {
                    "Replacement"
                } else {
                    "Inserted"
                }
            ));
        }
    }
    let parent = ast
        .pointer_mut(parent_path)
        .and_then(Value::as_array_mut)
        .expect("validated AST array location");
    match edit.kind {
        SemanticAstEditKind::DeleteNode => {
            parent.remove(index);
        }
        SemanticAstEditKind::ReplaceNode => {
            parent[index] = edit.node.clone().ok_or("replace-node requires node.")?;
        }
        SemanticAstEditKind::InsertBefore | SemanticAstEditKind::InsertAfter => {
            let node = edit
                .node
                .clone()
                .ok_or_else(|| format!("{} requires node.", edit.kind.name()))?;
            let offset = usize::from(matches!(edit.kind, SemanticAstEditKind::InsertAfter));
            parent.insert(index + offset, node);
        }
        _ => unreachable!(),
    }
    Ok(())
}

impl SemanticAstEditKind {
    fn name(self) -> &'static str {
        match self {
            Self::ReplaceText => "replace-text",
            Self::RenameHeadingId => "rename-heading-id",
            Self::DeleteNode => "delete-node",
            Self::ReplaceNode => "replace-node",
            Self::InsertBefore => "insert-before",
            Self::InsertAfter => "insert-after",
        }
    }
}

fn validate_semantic_edit_shape(edit: &SemanticAstEditInput) -> Result<(), String> {
    let mut unexpected = Vec::new();
    if edit.text.is_some() && !matches!(edit.kind, SemanticAstEditKind::ReplaceText) {
        unexpected.push("text");
    }
    if edit.id.is_some() && !matches!(edit.kind, SemanticAstEditKind::RenameHeadingId) {
        unexpected.push("id");
    }
    if edit.node.is_some()
        && !matches!(
            edit.kind,
            SemanticAstEditKind::ReplaceNode
                | SemanticAstEditKind::InsertBefore
                | SemanticAstEditKind::InsertAfter
        )
    {
        unexpected.push("node");
    }
    if unexpected.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} does not accept {}.",
            edit.kind.name(),
            unexpected.join(", ")
        ))
    }
}

fn semantic_edit_notices(
    node: &serde_json::Map<String, Value>,
    edit: &SemanticAstEditInput,
) -> Vec<String> {
    if !matches!(edit.kind, SemanticAstEditKind::ReplaceText) {
        return Vec::new();
    }
    let node_type = node.get("type").and_then(Value::as_str).unwrap_or("node");
    let formatting = format!("replace-text replaces inline formatting inside the {node_type}.");
    node_identity(node)
        .map(|identity| human_text(identity, 80))
        .filter(|identity| !identity.is_empty())
        .map(|identity| {
            vec![
                format!("Preserved heading ID “{identity}”."),
                formatting.clone(),
            ]
        })
        .unwrap_or_else(|| vec![formatting])
}

fn semantic_edit_is_structural(edit: &SemanticAstEditInput) -> bool {
    !matches!(
        edit.kind,
        SemanticAstEditKind::ReplaceText | SemanticAstEditKind::RenameHeadingId
    )
}

fn ast_paths_overlap(left: &str, right: &str) -> bool {
    left == right
        || left.is_empty()
        || right.is_empty()
        || left
            .strip_prefix(right)
            .is_some_and(|suffix| suffix.starts_with('/'))
        || right
            .strip_prefix(left)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn compare_structural_paths(left: &str, right: &str) -> std::cmp::Ordering {
    let left_parts = left.split('/').collect::<Vec<_>>();
    let right_parts = right.split('/').collect::<Vec<_>>();
    right_parts.len().cmp(&left_parts.len()).then_with(|| {
        let left_parent = left.rsplit_once('/').map(|value| value.0).unwrap_or("");
        let right_parent = right.rsplit_once('/').map(|value| value.0).unwrap_or("");
        if left_parent == right_parent {
            let left_index = left_parts
                .last()
                .and_then(|value| value.parse::<usize>().ok());
            let right_index = right_parts
                .last()
                .and_then(|value| value.parse::<usize>().ok());
            right_index.cmp(&left_index)
        } else {
            right.cmp(left)
        }
    })
}

fn heading_id_counts(ast: &Value) -> std::collections::BTreeMap<String, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for (_, node) in ast_nodes(ast) {
        if node.get("type").and_then(Value::as_str) != Some("heading") {
            continue;
        }
        let Some(id) = node_identity(node).filter(|id| !id.is_empty()) else {
            continue;
        };
        *counts.entry(id.to_owned()).or_insert(0) += 1;
    }
    counts
}

fn validate_no_new_heading_id_collisions(before: &Value, after: &Value) -> Result<(), String> {
    let before_counts = heading_id_counts(before);
    for (id, count) in heading_id_counts(after) {
        if count > 1 && count > before_counts.get(&id).copied().unwrap_or(0) {
            return Err(format!(
                "Heading ID “{}” is already in use.",
                human_text(&id, 80)
            ));
        }
    }
    Ok(())
}

fn semantic_ast(value: &Value, strip_metadata: bool) -> Value {
    match value {
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| semantic_ast(value, strip_metadata))
                .collect(),
        ),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .filter(|(key, _)| {
                    !strip_metadata || (key.as_str() != "pos" && key.as_str() != "srcByteLength")
                })
                .map(|(key, value)| {
                    (
                        key.clone(),
                        semantic_ast(value, strip_metadata && key != "keyValues"),
                    )
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

#[cfg(test)]
fn explain_ast_operations(
    ast: &Value,
    operations: &[carve::AstPatchOperation],
) -> Vec<PatchChangeOutputSchema> {
    let mut nodes = ast_nodes(ast);
    nodes.sort_by_key(|right| std::cmp::Reverse(right.0.len()));
    operations
        .iter()
        .map(|operation| {
            let path = ast_patch_path(operation);
            let ancestors = nodes.iter().filter(|(node_path, _)| {
                node_path.is_empty()
                    || path == node_path
                    || path
                        .strip_prefix(node_path)
                        .is_some_and(|suffix| suffix.starts_with('/'))
            });
            let owner = ancestors
                .clone()
                .find(|(_, node)| node_identity(node).is_some())
                .or_else(|| {
                    ancestors
                        .clone()
                        .find(|(_, node)| node.get("type").and_then(Value::as_str) != Some("text"))
                })
                .or_else(|| ancestors.into_iter().next());
            let (owner_type, identity) = owner
                .map(|(_, node)| {
                    (
                        node.get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("document"),
                        node_identity(node),
                    )
                })
                .unwrap_or(("document", None));
            let identity = identity
                .map(|identity| human_text(identity, 80))
                .filter(|identity| !identity.is_empty());
            let target = identity
                .map(|identity| format!("{owner_type} “{identity}”"))
                .unwrap_or_else(|| owner_type.into());
            let field = path
                .rsplit('/')
                .next()
                .filter(|value| !value.is_empty())
                .unwrap_or("document")
                .replace("~1", "/")
                .replace("~0", "~");
            let (mut kind, verb) = match operation {
                carve::AstPatchOperation::Add { .. } => (PatchChangeKind::Add, "Added"),
                carve::AstPatchOperation::Remove { .. } => (PatchChangeKind::Remove, "Removed"),
                carve::AstPatchOperation::Replace { .. } => (PatchChangeKind::Replace, "Changed"),
            };
            let mut summary = if field == "value" && owner.is_some() {
                format!("Changed text in {target}.")
            } else {
                format!("{verb} {field} on {target}.")
            };
            if let carve::AstPatchOperation::Replace { value, .. } = operation
                && let Ok(after_value) = crate::server::json_value(value)
                && let (Some(before), Some(after)) = (
                    value_at_pointer(ast, path).and_then(Value::as_array),
                    after_value.as_array(),
                )
                && before.len() != after.len()
                && (is_subsequence(before, after) || is_subsequence(after, before))
            {
                let count = before.len().abs_diff(after.len());
                let noun = if count == 1 { "item" } else { "items" };
                if after.len() > before.len() {
                    kind = PatchChangeKind::Add;
                    summary = format!("Added {count} {noun} in {target}.");
                } else {
                    kind = PatchChangeKind::Remove;
                    summary = format!("Removed {count} {noun} in {target}.");
                }
            }
            PatchChangeOutputSchema {
                kind,
                path: path.into(),
                target,
                summary,
                extra: std::collections::BTreeMap::new(),
            }
        })
        .collect()
}

#[cfg(test)]
fn value_at_pointer<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return Some(value);
    }
    value.pointer(path)
}

#[cfg(test)]
fn is_subsequence(shorter: &[Value], longer: &[Value]) -> bool {
    if shorter.len() > longer.len() {
        return false;
    }
    let mut index = 0;
    for value in longer {
        if index < shorter.len() && semantic_ast_equal(&shorter[index], value) {
            index += 1;
        }
    }
    index == shorter.len()
}

fn semantic_ast_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| semantic_ast_equal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            let relevant = |key: &&String| key.as_str() != "pos" && key.as_str() != "srcByteLength";
            left.keys().filter(relevant).count() == right.keys().filter(relevant).count()
                && left
                    .iter()
                    .filter(|(key, _)| relevant(key))
                    .all(|(key, value)| {
                        right
                            .get(key)
                            .is_some_and(|other| semantic_ast_equal(value, other))
                    })
        }
        _ => left == right,
    }
}

#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct LintOutputSchema {
    valid: bool,
    warning_count: i64,
    warnings: Vec<Value>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct DiagnosticFixOutputSchema {
    valid: bool,
    warning_count: i64,
    warnings: Vec<Value>,
    fixes: Vec<Value>,
    applied_fix_ids: Vec<String>,
    value: String,
    remaining_warning_count: i64,
    remaining_valid: bool,
    patch: SourcePatchOutputSchema,
    undo_patch: SourcePatchOutputSchema,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct RenderOutputSchema {
    value: String,
    losses: Vec<Value>,
    total_losses: i64,
    truncated: bool,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct CompatibilityOutputSchema {
    receipt_version: i64,
    source: CompatibilitySourceSchema,
    versions: CompatibilityVersionsSchema,
    compatible: bool,
    target_count: i64,
    summary: CompatibilitySummarySchema,
    targets: Vec<Value>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct CompatibilitySourceSchema {
    format: String,
    sha256: String,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct CompatibilityVersionsSchema {
    engine: String,
    mcp: String,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct CompatibilitySummarySchema {
    compatible: i64,
    warning: i64,
    lossy: i64,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ParseOutputSchema {
    r#type: String,
    children: Vec<Value>,
    src_byte_length: i64,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct AstPatchCreateOutputSchema {
    operations: Vec<Value>,
    operation_count: i64,
    changes: Vec<PatchChangeOutputSchema>,
    change_count: i64,
}
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum PatchChangeKind {
    Add,
    Remove,
    Replace,
}
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
struct PatchChangeOutputSchema {
    kind: PatchChangeKind,
    path: String,
    target: String,
    summary: String,
    #[serde(flatten)]
    extra: std::collections::BTreeMap<String, Value>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct AstPatchApplyOutputSchema {
    ast: Value,
    source: String,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ReversibleAstPatchOutputSchema {
    version: i64,
    forward: Vec<Value>,
    inverse: Vec<Value>,
    before_fingerprint: String,
    after_fingerprint: String,
    changes: Vec<PatchChangeOutputSchema>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct AstSelectionOutputSchema {
    selector: AstSelectorInput,
    match_count: i64,
    matches: Vec<AstSelectorMatchOutputSchema>,
    truncated: bool,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct AstSelectorMatchOutputSchema {
    path: String,
    r#type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity: Option<String>,
    preview: String,
    #[serde(rename = "previewTruncated")]
    preview_truncated: bool,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SemanticAstEditPlanOutputSchema {
    selector: AstSelectorInput,
    edit: SemanticAstEditSummaryOutputSchema,
    r#match: AstSelectorMatchOutputSchema,
    notices: Vec<String>,
    edit_count: i64,
    steps: Vec<SemanticAstEditStepOutputSchema>,
    reversible_patch: ReversibleAstPatchOutputSchema,
    source_patch: SourcePatchOutputSchema,
    sha256: Option<String>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct SemanticAstEditSummaryOutputSchema {
    kind: SemanticAstEditKind,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct SemanticAstEditStepOutputSchema {
    selector: AstSelectorInput,
    edit: SemanticAstEditSummaryOutputSchema,
    r#match: AstSelectorMatchOutputSchema,
    notices: Vec<String>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ReversibleAstPatchApplyOutputSchema {
    direction: String,
    ast: Option<Value>,
    source: String,
    source_patch: SourcePatchOutputSchema,
    sha256: Option<String>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SourceReplaceMatchOutputSchema {
    path: String,
    r#type: String,
    identity: Option<String>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct LintChangeOutputSchema {
    introduced: Vec<Value>,
    resolved: Vec<Value>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SourceReplaceOutputSchema {
    r#match: SourceReplaceMatchOutputSchema,
    sha256: String,
    result_sha256: String,
    start: i64,
    end: i64,
    patch: SourcePatchOutputSchema,
    undo_patch: SourcePatchOutputSchema,
    lint: LintChangeOutputSchema,
    source: Option<String>,
    write: Option<Value>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct BlockOutputSchema {
    sha256: String,
    source_bytes: i64,
    match_count: i64,
    blocks: Vec<Value>,
    truncated: bool,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct MigrateOutputSchema {
    value: String,
    report: MigrationReportOutputSchema,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct MigrationReportOutputSchema {
    schema_version: i64,
    source_format: String,
    mode: Option<String>,
    adapter: Option<String>,
    diagnostics: Vec<MigrationDiagnosticOutputSchema>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
struct MigrationDiagnosticOutputSchema {
    code: String,
    message: String,
    severity: String,
    fidelity: Option<String>,
    confidence: Option<String>,
    path: Option<String>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ReadOutputSchema {
    root_index: i64,
    path: String,
    content: String,
    sha256: String,
    bytes: i64,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListOutputSchema {
    root_index: i64,
    files: Vec<String>,
    truncated: bool,
    max_depth: i64,
    limit: i64,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct WorkspaceInfoOutputSchema {
    roots: Vec<Value>,
    allow_write: bool,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct WriteOutputSchema {
    root_index: i64,
    path: String,
    dry_run: bool,
    created: bool,
    current_sha256: Option<String>,
    sha256: String,
    bytes: i64,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct EditOutputSchema {
    root_index: i64,
    path: String,
    expected_sha256: String,
    changed: bool,
    proposed_content: String,
    unified_diff: String,
    diff_truncated: bool,
    patch: Option<SourcePatchOutputSchema>,
    losses: Vec<Value>,
    total_losses: i64,
    truncated: bool,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SourcePatchOutputSchema {
    version: i64,
    source_fingerprint: String,
    source_bytes: i64,
    edits: Vec<SourceEditOutputSchema>,
    unresolved: Vec<SourceSuggestionOutputSchema>,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SourceEditOutputSchema {
    start: i64,
    end: i64,
    replacement: String,
    kind: SourceEditKindOutputSchema,
    code: String,
}
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum SourceEditKindOutputSchema {
    Formatting,
    SyntaxMigration,
    QuickFix,
    Refactor,
}

fn source_patch(source: &str, replacement: &str) -> SourcePatchOutputSchema {
    source_patch_with_kind(
        source,
        replacement,
        SourceEditKindOutputSchema::Formatting,
        "canonical-format",
    )
}

fn source_patch_with_kind(
    source: &str,
    replacement: &str,
    kind: SourceEditKindOutputSchema,
    code: &str,
) -> SourcePatchOutputSchema {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in source.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let before = source.as_bytes();
    let after = replacement.as_bytes();
    let mut start = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    while start > 0 && (!source.is_char_boundary(start) || !replacement.is_char_boundary(start)) {
        start -= 1;
    }
    let (mut old_end, mut new_end) = (before.len(), after.len());
    while old_end > start && new_end > start && before[old_end - 1] == after[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    while !source.is_char_boundary(old_end) || !replacement.is_char_boundary(new_end) {
        old_end += 1;
        new_end += 1;
    }
    let edits = if source == replacement {
        Vec::new()
    } else {
        vec![SourceEditOutputSchema {
            start: start as i64,
            end: old_end as i64,
            replacement: replacement[start..new_end].into(),
            kind,
            code: code.into(),
        }]
    };
    SourcePatchOutputSchema {
        version: 1,
        source_fingerprint: format!("fnv1a64:{hash:016x}"),
        source_bytes: source.len() as i64,
        edits,
        unresolved: Vec::new(),
    }
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SourceSuggestionOutputSchema {
    start: i64,
    end: i64,
    replacement: String,
    kind: SourceEditKindOutputSchema,
    code: String,
    message: String,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct BatchEditOutputSchema {
    root_index: i64,
    files_discovered: i64,
    files_prepared: i64,
    files_changed: i64,
    error_count: i64,
    items: Vec<Value>,
    truncated: bool,
    total_bytes: i64,
}
#[allow(dead_code)]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ReviewOutputSchema {
    root_index: i64,
    valid: bool,
    files_discovered: i64,
    files_checked: i64,
    warning_count: i64,
    rule_counts: std::collections::BTreeMap<String, i64>,
    summary: Value,
    fix_plan: Value,
    files: Vec<Value>,
    project_warnings: Vec<Value>,
    truncated: bool,
    total_bytes: i64,
    checks: Value,
    include_dependencies: Vec<Value>,
    files_read: Vec<String>,
    scope: Value,
    versions: Value,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct WorkspacePathInput {
    root_index: usize,
    path: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct WorkspaceListInput {
    root_index: usize,
    #[serde(default = "default_max_depth")]
    max_depth: usize,
    #[serde(default = "default_file_limit")]
    limit: usize,
}
fn default_max_depth() -> usize {
    10
}
fn default_file_limit() -> usize {
    500
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkspaceReviewInput {
    root_index: usize,
    #[serde(default)]
    max_depth: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    platforms: Option<Vec<LintPlatform>>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReferenceGraphInput {
    root_index: usize,
    #[serde(default)]
    #[schemars(range(max = 25))]
    max_depth: Option<usize>,
    #[serde(default)]
    #[schemars(range(min = 1, max = 2000))]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct WorkspaceBatchEditInput {
    root_index: usize,
    #[serde(default)]
    #[schemars(length(max = 100))]
    paths: Option<Vec<String>>,
    #[serde(default = "default_max_depth")]
    #[schemars(range(max = 25))]
    max_depth: usize,
    #[serde(default = "default_batch_limit")]
    #[schemars(range(min = 1, max = 100))]
    limit: usize,
    #[serde(default = "default_diff_bytes")]
    #[schemars(range(min = 1000, max = 200000))]
    max_diff_bytes: usize,
    #[serde(default)]
    include_content: bool,
}

fn default_batch_limit() -> usize {
    100
}
fn default_diff_bytes() -> usize {
    100_000
}

fn diff_path(path: &str) -> String {
    path.chars()
        .map(|value| if !value.is_control() { value } else { '?' })
        .collect()
}

fn unified_diff(path: &str, before: &str, after: &str, maximum_bytes: usize) -> (String, bool) {
    if before == after {
        return (String::new(), false);
    }
    let diff = similar::TextDiff::from_lines(before, after);
    let value = diff
        .unified_diff()
        .context_radius(3)
        .header(
            &format!("a/{}", diff_path(path)),
            &format!("b/{}", diff_path(path)),
        )
        .to_string();
    if value.len() <= maximum_bytes {
        return (value, false);
    }
    let mut end = maximum_bytes.min(value.len());
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{}\n... diff truncated ...\n", &value[..end]), true)
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct WorkspaceWriteInput {
    root_index: usize,
    path: String,
    content: String,
    #[serde(default)]
    expected_sha256: Option<String>,
    #[serde(default = "default_true")]
    dry_run: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct FormatInput {
    #[schemars(description = "Document source (maximum 1000000 UTF-8 bytes)")]
    source: String,
    #[serde(default)]
    #[schemars(description = "Pad table cells so columns align.")]
    align_tables: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ParseInput {
    #[schemars(description = "Document source (maximum 1000000 UTF-8 bytes)")]
    source: String,
    #[serde(default = "default_true")]
    #[schemars(description = "Include source positions.")]
    positions: bool,
    #[serde(default)]
    #[schemars(
        range(min = 0, max = 9007199254740991_u64),
        description = "Configured root for includes; omitted, they stay literal."
    )]
    include_root_index: Option<usize>,
    #[serde(default)]
    #[schemars(length(min = 1), description = "Document path inside that root.")]
    source_path: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct AstPatchCreateInput {
    #[schemars(description = "PART 12 AST before the edit (maximum 1000000 JSON bytes)")]
    before: Value,
    #[schemars(description = "PART 12 AST after the edit (maximum 1000000 JSON bytes)")]
    after: Value,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct AstPatchApplyInput {
    #[schemars(description = "PART 12 base AST (maximum 1000000 JSON bytes)")]
    ast: Value,
    #[schemars(
        length(max = 1000),
        description = "Structured patch operations (maximum 1000 operations and 1000000 JSON bytes)"
    )]
    operations: Vec<Value>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReversibleAstPatchInput {
    version: u8,
    #[schemars(length(max = 1000))]
    forward: Vec<Value>,
    #[schemars(length(max = 1000))]
    inverse: Vec<Value>,
    before_fingerprint: String,
    after_fingerprint: String,
    #[serde(default)]
    changes: Option<Vec<PatchChangeOutputSchema>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum AstSelectorKind {
    Id,
    HeadingId,
    FootnoteLabel,
    NodeType,
    AstPath,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum SemanticAstEditKind {
    ReplaceText,
    RenameHeadingId,
    DeleteNode,
    ReplaceNode,
    InsertBefore,
    InsertAfter,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SemanticAstEditInput {
    kind: SemanticAstEditKind,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    node: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SemanticAstEditStepInput {
    selector: AstSelectorInput,
    edit: SemanticAstEditInput,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AstSelectorInput {
    pub(crate) kind: AstSelectorKind,
    #[schemars(length(min = 1, max = 4096))]
    pub(crate) value: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct AstSelectInput {
    #[schemars(description = "PART 12 AST (maximum 1000000 JSON bytes)")]
    ast: Value,
    selector: AstSelectorInput,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SemanticAstEditPlanInput {
    #[serde(default)]
    #[schemars(description = "Document source (maximum 1000000 UTF-8 bytes)")]
    source: Option<String>,
    #[serde(default)]
    #[schemars(
        range(min = 0, max = 9007199254740991_u64),
        description = "Workspace root holding path; use instead of source."
    )]
    root_index: Option<usize>,
    #[serde(default)]
    #[schemars(length(min = 1), description = ".crv or .carve file inside that root.")]
    path: Option<String>,
    selector: AstSelectorInput,
    edit: SemanticAstEditInput,
    #[serde(default)]
    #[schemars(
        length(max = 99),
        default,
        description = "Additional atomic edits resolved against the original source (maximum 100 total steps)."
    )]
    then: Vec<SemanticAstEditStepInput>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ReversibleAstPatchApplyInput {
    #[serde(default)]
    #[schemars(description = "Document source (maximum 1000000 UTF-8 bytes)")]
    source: Option<String>,
    #[serde(default)]
    #[schemars(
        range(min = 0, max = 9007199254740991_u64),
        description = "Workspace root holding path; use instead of source."
    )]
    root_index: Option<usize>,
    #[serde(default)]
    #[schemars(length(min = 1), description = ".crv or .carve file inside that root.")]
    path: Option<String>,
    #[schemars(
        description = "Version 1 reversible AST patch (maximum 1000000 JSON bytes and 1000 operations per direction)"
    )]
    patch: ReversibleAstPatchInput,
    #[serde(default)]
    #[schemars(default, description = "Apply inverse operations to undo the patch.")]
    inverse: bool,
    #[serde(default)]
    #[schemars(default, description = "Also return the patched AST.")]
    include_ast: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetBlockInput {
    #[serde(default)]
    #[schemars(description = "Document source (maximum 1000000 UTF-8 bytes)")]
    source: Option<String>,
    #[serde(default)]
    #[schemars(
        range(min = 0, max = 9007199254740991_u64),
        description = "Workspace root holding path; use instead of source."
    )]
    root_index: Option<usize>,
    #[serde(default)]
    #[schemars(length(min = 1), description = ".crv or .carve file inside that root.")]
    path: Option<String>,
    selector: AstSelectorInput,
    #[serde(default = "default_block_scope")]
    #[schemars(
        default = "default_block_scope",
        description = "section: a heading through its content, up to the next heading of the same or higher level."
    )]
    scope: BlockScope,
    #[serde(default)]
    #[schemars(default)]
    include_ast: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplaceSourceInput {
    #[serde(default)]
    #[schemars(description = "Document source (maximum 1000000 UTF-8 bytes)")]
    source: Option<String>,
    #[serde(default)]
    #[schemars(
        range(min = 0, max = 9007199254740991_u64),
        description = "Workspace root holding path; use instead of source."
    )]
    root_index: Option<usize>,
    #[serde(default)]
    #[schemars(length(min = 1), description = ".crv or .carve file inside that root.")]
    path: Option<String>,
    selector: AstSelectorInput,
    #[serde(default = "default_block_scope")]
    #[schemars(
        default = "default_block_scope",
        description = "section: a heading through its content, up to the next heading of the same or higher level."
    )]
    scope: BlockScope,
    #[schemars(description = "Carve source that replaces the selected range.")]
    text: String,
    #[serde(default)]
    #[schemars(description = "Source sha256 from carve_get_block; a mismatch refuses the edit.")]
    expected_sha256: Option<String>,
    #[serde(default)]
    #[schemars(default, description = "Also return the whole edited source.")]
    include_source: bool,
    #[serde(default = "default_true")]
    #[schemars(
        default = "default_true",
        description = "With a path, false writes the result through the hash-guarded write."
    )]
    dry_run: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReviewedEditInput {
    root_index: usize,
    path: String,
    selector: AstSelectorInput,
    #[serde(default = "default_block_scope")]
    scope: BlockScope,
    text: String,
    #[serde(default)]
    expected_sha256: Option<String>,
    #[serde(default = "default_true")]
    dry_run: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct UndoReviewedEditInput {
    receipt: String,
}

fn default_block_scope() -> BlockScope {
    BlockScope::Node
}

/// Fields the document tools accept: inline `source`, or a workspace file.
struct DocumentRequest<'a> {
    source: Option<&'a str>,
    root_index: Option<usize>,
    path: Option<&'a str>,
}

struct DocumentSource {
    source: String,
    sha256: String,
    from_file: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct LintInput {
    #[schemars(description = "Document source (maximum 1000000 UTF-8 bytes)")]
    source: String,
    #[serde(default)]
    #[schemars(default = "empty_platforms")]
    platforms: Vec<LintPlatform>,
    #[serde(default)]
    upgrade: bool,
    #[serde(default)]
    #[schemars(
        range(min = 0, max = 9007199254740991_u64),
        description = "Configured root for includes; omitted, they stay literal."
    )]
    include_root_index: Option<usize>,
    #[serde(default)]
    #[schemars(length(min = 1), description = "Document path inside that root.")]
    source_path: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct DiagnosticFixInput {
    #[schemars(description = "Document source (maximum 1000000 UTF-8 bytes)")]
    source: String,
    #[serde(default)]
    #[schemars(default = "empty_platforms")]
    platforms: Vec<LintPlatform>,
    #[serde(default)]
    #[schemars(default, length(max = 100))]
    apply_fix_ids: Vec<String>,
    #[serde(default)]
    upgrade: bool,
}

fn empty_platforms() -> Vec<LintPlatform> {
    Vec::new()
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LintPlatform {
    Github,
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum RenderTarget {
    Html,
    Markdown,
    Plain,
    Ansi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum CompatibilityTarget {
    Html,
    Markdown,
    Plain,
    Ansi,
    Github,
    Wordpress,
    Pdf,
}

fn default_compatibility_targets() -> Vec<CompatibilityTarget> {
    vec![
        CompatibilityTarget::Html,
        CompatibilityTarget::Markdown,
        CompatibilityTarget::Github,
        CompatibilityTarget::Wordpress,
        CompatibilityTarget::Pdf,
    ]
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CompatibilityInput {
    #[schemars(description = "Document source (maximum 1000000 UTF-8 bytes)")]
    source: String,
    #[serde(default = "default_compatibility_targets")]
    #[schemars(default = "default_compatibility_targets", length(min = 1, max = 7))]
    targets: Vec<CompatibilityTarget>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum RenderPreset {
    #[default]
    Default,
    Portable,
    StaticHtml,
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum AsciiMode {
    Off,
    Fold,
    Strict,
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum TypographyMode {
    Glyph,
    Source,
}

/// carve-js's `SmartTypographyOption`: a mode, a boolean, or per-family switches.
#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum TypographySetting {
    Mode(TypographyMode),
    Enabled(bool),
    Families(TypographyFamilies),
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct TypographyFamilies {
    #[serde(default = "default_true")]
    quotes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum ExtensionName {
    Tabs,
    Autolink,
    SemanticSpans,
    Wikilinks,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum SourceFormat {
    Html,
    Markdown,
    Gfm,
    Djot,
    Bbcode,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct RenderInput {
    #[schemars(description = "Document source (maximum 1000000 UTF-8 bytes)")]
    source: String,
    target: RenderTarget,
    #[serde(default)]
    #[schemars(
        range(min = 0, max = 9007199254740991_u64),
        description = "Configured root for includes; omitted, they stay literal."
    )]
    include_root_index: Option<usize>,
    #[serde(default)]
    #[schemars(length(min = 1), description = "Document path inside that root.")]
    source_path: Option<String>,
    #[serde(default)]
    #[schemars(
        default = "default_render_preset",
        description = "portable lowercases IDs and transliterates where possible; static-html is HTML-only."
    )]
    preset: RenderPreset,
    #[serde(default)]
    heading_ids: Option<String>,
    #[serde(default)]
    #[schemars(
        default,
        description = "Fail instead of returning output when a raw-format node would be dropped."
    )]
    strict_losses: bool,
    #[serde(default)]
    #[schemars(
        range(min = 0, max = 10000),
        description = "Maximum detailed losses to return."
    )]
    max_render_losses: Option<usize>,
    #[serde(default)]
    #[schemars(description = "Typographic quotes and dashes.")]
    smart_typography: Option<bool>,
    #[serde(default)]
    #[schemars(
        default = "empty_extensions",
        length(max = 4),
        description = "Opt-in extensions."
    )]
    extensions: Vec<ExtensionName>,
    #[serde(default)]
    #[schemars(
        default,
        description = "Pass trusted raw HTML through on HTML output. Disabled by default."
    )]
    allow_raw_html: bool,
    #[serde(default = "default_true")]
    #[schemars(
        default = "default_true",
        description = "Report blocked authored URL schemes as render losses. A dangerous scheme is always blanked; this server never emits one."
    )]
    sanitize_urls: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct MigrateInput {
    #[schemars(description = "Document source (maximum 1000000 UTF-8 bytes)")]
    source: String,
    format: SourceFormat,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpgradeInput {
    source: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MarkdownDialect {
    #[serde(default)]
    highlight: bool,
    #[serde(default)]
    superscript: bool,
    #[serde(default)]
    math: bool,
    #[serde(default)]
    inline_footnotes: bool,
    // On by default, as in carve-lang 0.1.9 and carve-js 0.1.11 Markdown import.
    #[serde(default = "default_true")]
    abbreviations: bool,
    #[serde(default)]
    fenced_divs: bool,
    #[serde(default)]
    attributes: bool,
}

fn default_true() -> bool {
    true
}

impl Default for MarkdownDialect {
    fn default() -> Self {
        Self {
            highlight: false,
            superscript: false,
            math: false,
            inline_footnotes: false,
            abbreviations: true,
            fenced_divs: false,
            attributes: false,
        }
    }
}

fn default_render_preset() -> RenderPreset {
    RenderPreset::Default
}

fn empty_extensions() -> Vec<ExtensionName> {
    Vec::new()
}

fn writer_prompts() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    vec![
        (
            "review-document",
            "Review a Carve document",
            "Review a Carve document for clear, correct, human-focused writing.",
            "Review the supplied Carve document. Run carve_lint first. Explain issues in plain language, distinguish safe formatting from changes that require author judgment, preserve the author's voice, and do not write without showing the proposed result first.",
        ),
        (
            "convert-markdown",
            "Convert Markdown safely",
            "Convert Markdown to Carve while explaining fidelity warnings.",
            "Convert the supplied Markdown with carve_migrate. Explain fidelity diagnostics in plain language, preserve meaning and structure, then lint the converted Carve. Do not hide dropped or degraded content.",
        ),
        (
            "prepare-for-github",
            "Prepare writing for GitHub",
            "Check a Carve document for GitHub-specific publishing surprises.",
            "Prepare the supplied Carve document for GitHub. Lint with the github platform enabled, explain anything GitHub may relink or render unexpectedly, and show proposed changes before applying them.",
        ),
        (
            "explain-warnings",
            "Explain Carve warnings",
            "Turn Carve diagnostics into concise, actionable writing guidance.",
            "Explain the supplied Carve warnings for a human writer. Use each carve://lint-rules/{ruleName} resource when useful. Say what readers would experience, identify safe fixes, and present ambiguous choices without silently choosing one.",
        ),
        (
            "preview-document",
            "Preview a Carve document",
            "Render and assess a document without changing its source.",
            "Preview the supplied Carve document in the requested target. Report rendering losses and important accessibility or readability concerns. Do not modify the source.",
        ),
        (
            "review-workspace",
            "Review a documentation folder",
            "Review an authorized documentation workspace as a bounded project.",
            "Review the authorized documentation workspace with carve_review_workspace. Prioritize problems that affect readers, group repeated diagnostics, call out broken local links and anchors, and propose a small ordered change set. Do not write files without previewing and receiving approval.",
        ),
    ]
}

#[cfg(test)]
fn migration_json(result: carve::MigrationResult) -> Value {
    let diagnostics = result
        .report
        .diagnostics
        .into_iter()
        .map(|item| {
            let mut diagnostic = json!({
                "code": item.code, "message": item.message,
                "severity": item.severity.as_str(),
                "fidelity": item.fidelity.as_str(),
                "confidence": item.confidence.as_str(),
            });
            if let Some(path) = item.path {
                diagnostic["path"] = json!(path);
            }
            diagnostic
        })
        .collect::<Vec<_>>();
    let mut report = json!({
        "schemaVersion": result.report.schema_version,
        "sourceFormat": result.report.source_format.as_str(),
        "diagnostics": diagnostics,
    });
    if let Some(mode) = result.report.mode {
        report["mode"] = json!(mode.as_str());
    }
    if let Some(adapter) = result.report.adapter {
        report["adapter"] = json!(adapter.as_str());
    }
    json!({
        "value": result.value,
        "report": report,
    })
}

#[cfg(test)]
fn migrate_markdown_dialect(
    source: &str,
    dialect: Option<&MarkdownDialect>,
) -> Result<carve::MigrationResult, String> {
    migrate_markdown_dialect_with(source, dialect, carve::try_migrate_markdown)
}

// The import is injected so a test can stand in for a refusal no known input reaches.
#[cfg(test)]
fn migrate_markdown_dialect_with<E: std::fmt::Display>(
    source: &str,
    dialect: Option<&MarkdownDialect>,
    import: impl Fn(&str) -> Result<carve::MigrationResult, E>,
) -> Result<carve::MigrationResult, String> {
    let refused = |error: E| {
        format!("Markdown migration failed: the Carve writer refused the imported tree ({error}).")
    };
    let default = MarkdownDialect::default();
    let dialect = dialect.unwrap_or(&default);
    let mut value = source.to_owned();
    let mut replacements: Vec<String> = Vec::new();
    let mut token_prefix = "CARVEMCPDIALECTTOKEN".to_owned();
    while source.contains(&token_prefix) {
        token_prefix.push('_');
    }
    let mut protect = |pattern: &str, replacement: &dyn Fn(&regex::Captures<'_>) -> String| {
        value = Regex::new(pattern)
            .unwrap()
            .replace_all(&value, |caps: &regex::Captures<'_>| {
                let token = format!("{token_prefix}{}X", replacements.len());
                replacements.push(replacement(caps));
                token
            })
            .into_owned();
    };
    // Dialect extensions are prose syntax. Keep literal code opaque while the
    // standard Markdown migration and extension rewrites run.
    protect(r"(?ms)^(```+|~~~+)[^\n]*\n.*?^(?:```+|~~~+)[ \t]*$", &|c| {
        c[0].to_owned()
    });
    protect(r"`+[^`\n]*`+", &|c| c[0].to_owned());
    if dialect.highlight {
        protect(r"==([^=\n]+)==", &|c| format!("={}=", &c[1]));
    }
    if dialect.superscript {
        protect(r"\^([^\^\n]+)\^", &|c| format!("{{^{0}^}}", &c[1]));
    }
    if dialect.math {
        protect(r"\$([^$\n]+)\$", &|c| format!("$`{}`", &c[1]));
    }
    if dialect.inline_footnotes {
        protect(r"\^\[([^\]\n]+)\]", &|c| format!("^[{}]", &c[1]));
    } else {
        protect(r"\^\[([^\]\n]+)\]", &|c| format!("\\^[{}]", &c[1]));
    }
    if dialect.abbreviations {
        protect(r"(?m)^\*\[([^\]]+)\]:(.*)$", &|c| c[0].to_owned());
    } else {
        protect(r"(?m)^\*\[([^\]]+)\]:(.*)$", &|c| format!("\\{}", &c[0]));
    }
    if dialect.fenced_divs {
        protect(r"(?m)^:::(.*)$", &|c| c[0].to_owned());
    } else {
        protect(r"(?m)^:::(.*)$", &|c| format!("\\{}", &c[0]));
    }
    if dialect.attributes {
        protect(r"(\[[^\]\n]+\])\{([^{}\n]+)\}", &|c| c[0].to_owned());
    } else {
        protect(r"(\[[^\]\n]+\])\{([^{}\n]+)\}", &|c| {
            format!("{}\\{{{}}}", &c[1], &c[2])
        });
    }
    let mut result = import(&value).map_err(refused)?;
    let dialect_enabled = dialect.highlight
        || dialect.superscript
        || dialect.math
        || dialect.inline_footnotes
        || dialect.fenced_divs
        || dialect.attributes;
    if dialect_enabled {
        // The importer cannot vouch for dialect constructs; carve-js reports
        // this same single row from its native dialect option.
        result.report.diagnostics = vec![carve::MigrationDiagnostic {
            code: "fidelity-unverified".to_owned(),
            message: "Markdown construct assessment is incomplete.".to_owned(),
            severity: carve::HtmlImportSeverity::Warning,
            fidelity: carve::MigrationFidelity::Dropped,
            confidence: carve::MigrationConfidence::Fallback,
            path: None,
        }];
    } else if !replacements.is_empty() {
        // With no dialect on, every rewrite is an escape or a protected span that
        // Markdown reads the same way, so assess the input as carve-js does.
        result.report = import(source).map_err(refused)?.report;
    }
    for (index, replacement) in replacements.into_iter().enumerate() {
        result.value = result
            .value
            .replace(&format!("{token_prefix}{index}X"), &replacement);
    }
    let trailing_linefeeds = source[source.trim_end_matches(['\r', '\n']).len()..]
        .bytes()
        .filter(|&byte| byte == b'\n')
        .count();
    if trailing_linefeeds == 0 && result.value.ends_with('\n') {
        result.value.pop();
    }
    Ok(result)
}

pub(crate) fn utf16_offset(source: &str, byte: usize) -> usize {
    let mut boundary = byte.min(source.len());
    while !source.is_char_boundary(boundary) {
        boundary -= 1;
    }
    source[..boundary].encode_utf16().count()
}

fn byte_offset_from_utf16(source: &str, offset: usize) -> usize {
    let mut units = 0;
    for (byte, character) in source.char_indices() {
        if units >= offset {
            return byte;
        }
        units += character.len_utf16();
    }
    source.len()
}

pub(crate) fn lint_values(source: &str, platforms: &[LintPlatform]) -> Vec<Value> {
    lint_values_with(source, platforms, false)
}

fn lint_values_with(source: &str, platforms: &[LintPlatform], upgrade: bool) -> Vec<Value> {
    let names: Vec<&str> = platforms
        .iter()
        .map(|platform| match platform {
            LintPlatform::Github => "github",
        })
        .collect();
    crate::engine2::lint_warnings(source, &names, None, upgrade)
        .expect("the host supplies only valid lint options")
}

/// Largest `carve_parse` result returned, in JSON bytes.
pub const MAX_PARSE_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// Parse JSON the engine produced, without serde_json's recursion limit of
/// 128: a 31-level nested list already nests deeper than that. The parser
/// bounds the depth, and `serde_stacker` grows the stack for what it allows.
pub fn json_value(text: &str) -> Result<Value, serde_json::Error> {
    use serde::Deserialize;
    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();
    let value = Value::deserialize(serde_stacker::Deserializer::new(&mut deserializer))?;
    deserializer.end()?;
    Ok(value)
}

#[derive(Debug, Clone)]
pub struct CarveServer {
    tools: ToolRouter<Self>,
    workspace: Option<Workspace>,
}

/// Deepest tree the Carve writer is handed, counted in typed AST nodes.
///
/// The writer's cost grows steeply with nesting (a 230-level loose list took
/// over 20 s per call), so depth is refused up front. The TypeScript server
/// enforces the same bound.
pub const MAX_WRITER_DEPTH: usize = 256;

/// Stack for each runtime worker. Tool handlers run the engine on the worker,
/// and an unoptimized build recurses deeply enough to overflow the 2 MiB default.
pub const WORKER_STACK_BYTES: usize = 64 * 1024 * 1024;

/// Whether interchange-AST JSON nests typed nodes deeper than `limit`.
///
/// A byte scan, not a `Value`: serde_json's recursion limit and the stack are
/// both smaller than the trees this has to measure.
pub fn ast_json_deeper_than(json: &str, limit: usize) -> bool {
    let bytes = json.as_bytes();
    // 0 = array, 1 = object, 2 = object carrying a `type` key.
    let mut stack: Vec<u8> = Vec::new();
    let mut typed = 0usize;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'{' => stack.push(1),
            b'[' => stack.push(0),
            b'}' | b']' => {
                if stack.pop() == Some(2) {
                    typed -= 1;
                }
            }
            b'"' => {
                let start = index + 1;
                index += 1;
                while index < bytes.len() && bytes[index] != b'"' {
                    index += if bytes[index] == b'\\' { 2 } else { 1 };
                }
                let end = index.min(bytes.len());
                let mut next = index + 1;
                while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                    next += 1;
                }
                if next < bytes.len()
                    && bytes[next] == b':'
                    && &bytes[start..end] == b"type"
                    && stack.last() == Some(&1)
                {
                    *stack.last_mut().expect("checked above") = 2;
                    typed += 1;
                    if typed > limit {
                        return true;
                    }
                }
            }
            _ => {}
        }
        index += 1;
    }
    false
}

pub(crate) fn writer_depth_error() -> String {
    format!(
        "Document nests deeper than {MAX_WRITER_DEPTH} AST levels; the Carve writer limit is {MAX_WRITER_DEPTH}."
    )
}

/// Canonical Carve 0.2 formatting with the server's writer-depth guard.
pub(crate) struct FormatResult {
    pub(crate) value: String,
    pub(crate) losses: Vec<Value>,
    pub(crate) total_losses: usize,
    pub(crate) truncated: bool,
}

pub fn format_carve_checked(source: &str) -> Result<FormatResult, String> {
    format_carve_checked_with(source, false)
}

fn format_carve_checked_with(source: &str, align_tables: bool) -> Result<FormatResult, String> {
    let tree = crate::engine2::parse(source, false)?;
    if ast_json_deeper_than(&tree.to_string(), MAX_WRITER_DEPTH) {
        return Err(writer_depth_error());
    }
    let result = crate::engine2::format(source, align_tables)?;
    let output = crate::engine2::render_result(&result, "source", None);
    Ok(FormatResult {
        value: output["value"].as_str().unwrap_or_default().to_string(),
        losses: output["losses"].as_array().cloned().unwrap_or_default(),
        total_losses: output["totalLosses"].as_u64().unwrap_or(0) as usize,
        truncated: output["truncated"].as_bool().unwrap_or(false),
    })
}

#[cfg(test)]
fn render_carve_checked(document: &carve::Document) -> Result<String, String> {
    let json = carve::try_to_json(document).map_err(|error| error.to_string())?;
    if ast_json_deeper_than(&json, MAX_WRITER_DEPTH) {
        return Err(writer_depth_error());
    }
    carve::render_carve(document).map_err(|error| error.to_string())
}

/// The engine resolver behind the same document policy `carve_read_file` applies.
///
/// The policy is checked on the path as written and on the canonical target,
/// and only a regular file is read: reading a FIFO would pin the worker. What
/// the engine resolver refuses anyway (missing, outside the root, absolute) is
/// left to it so its denial classes stay intact.
#[cfg(test)]
struct PolicyResolver {
    root: std::path::PathBuf,
    inner: carve::FileSystemResolver,
    source_files: Option<SourceFilePolicy>,
}

/// Source files (any extension) the resolver may hand out for `@code` includes.
///
/// The resolver cannot see the directive's mode, so it admits a non-document
/// file, records it in `admitted`, and the expansion is re-run with `denied`
/// naming every such file the engine spliced as Carve instead.
#[derive(Default)]
#[cfg(test)]
struct SourceFilePolicy {
    denied: std::collections::HashSet<String>,
    admitted: std::cell::RefCell<std::collections::HashSet<String>>,
}

/// Re-runs allowed before a document's source-file includes all fall back to the plain document policy.
#[cfg(test)]
const MAX_SOURCE_FILE_PASSES: usize = 4;

#[cfg(test)]
impl PolicyResolver {
    fn new(root: &std::path::Path) -> std::io::Result<Self> {
        Ok(Self {
            root: std::fs::canonicalize(root)?,
            inner: carve::FileSystemResolver::new(root)?,
            source_files: None,
        })
    }

    /// The resolver for `source`: the document policy, admitting a file of any
    /// extension only as a `@code` block. A source file the document also
    /// splices as Carve is refused in both modes, since the resolver cannot
    /// tell the two directives apart.
    fn admitting_code(
        root: &std::path::Path,
        source: &str,
        options: &Options<'_>,
        source_path: Option<&str>,
    ) -> std::io::Result<Self> {
        let mut denied = std::collections::HashSet::new();
        let parse_options = Options {
            positions: true,
            extensions: options.extensions.clone(),
            ..Options::default()
        };
        for pass in 0..=MAX_SOURCE_FILE_PASSES {
            let mut resolver = Self::new(root)?;
            if pass < MAX_SOURCE_FILE_PASSES {
                resolver.source_files = Some(SourceFilePolicy {
                    denied: denied.clone(),
                    ..SourceFilePolicy::default()
                });
            } else {
                return Ok(resolver);
            }
            let mut include_options = carve::IncludeOptions::new()
                .with_resolver(&resolver)
                .collecting_included();
            if let Some(source_path) = source_path {
                include_options = include_options.with_source_path(source_path);
            }
            let expanded = carve::expand_includes(
                carve::parse_with_options(source, &parse_options),
                source,
                &include_options,
            );
            let admitted = resolver
                .source_files
                .as_ref()
                .map(|policy| policy.admitted.borrow().clone())
                .unwrap_or_default();
            let spliced = expanded
                .included
                .iter()
                .filter_map(|entry| match entry {
                    carve::includes::AcceptedInclude::Carve { file, .. }
                        if admitted.contains(file) =>
                    {
                        Some(file.clone())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            drop(include_options);
            if spliced.is_empty() {
                return Ok(resolver);
            }
            denied.extend(spliced);
        }
        unreachable!("the last pass admits no source file")
    }

    fn lexical(
        &self,
        include_path: &str,
        ctx: &carve::IncludeContext<'_>,
    ) -> Option<std::path::PathBuf> {
        let base = match ctx.stack.last() {
            Some(parent) => self.root.join(parent).parent()?.to_path_buf(),
            None => self.root.clone(),
        };
        let mut normalized = std::path::PathBuf::new();
        for component in base.join(include_path).components() {
            match component {
                std::path::Component::ParentDir => {
                    normalized.pop();
                }
                std::path::Component::CurDir => {}
                other => normalized.push(other.as_os_str()),
            }
        }
        Some(normalized)
    }
}

#[cfg(test)]
impl carve::IncludeResolver for PolicyResolver {
    fn resolve(
        &self,
        include_path: &str,
        ctx: &carve::IncludeContext<'_>,
    ) -> Result<carve::IncludeResolved, carve::IncludeDenial> {
        if std::path::Path::new(include_path).is_absolute() {
            return self.inner.resolve(include_path, ctx);
        }
        let Some(requested) = self.lexical(include_path, ctx) else {
            return self.inner.resolve(include_path, ctx);
        };
        let Ok(real) = std::fs::canonicalize(&requested) else {
            return self.inner.resolve(include_path, ctx);
        };
        let (Ok(lexical), Ok(canonical)) = (
            requested.strip_prefix(&self.root),
            real.strip_prefix(&self.root),
        ) else {
            return self.inner.resolve(include_path, ctx);
        };
        if crate::workspace::hidden_path_refusal(lexical).is_some()
            || crate::workspace::hidden_path_refusal(canonical).is_some()
            || !std::fs::metadata(&real).is_ok_and(|metadata| metadata.is_file())
        {
            return Err(carve::IncludeDenial::Denied);
        }
        let source_file = crate::workspace::document_path_refusal(lexical).is_some()
            || crate::workspace::document_path_refusal(canonical).is_some();
        if !source_file {
            return self.inner.resolve(include_path, ctx);
        }
        let Some(policy) = &self.source_files else {
            return Err(carve::IncludeDenial::Denied);
        };
        let real = real.to_string_lossy().into_owned();
        if policy.denied.contains(&real) {
            return Err(carve::IncludeDenial::Denied);
        }
        let resolved = self.inner.resolve(include_path, ctx)?;
        if let Some(id) = &resolved.id {
            if policy.denied.contains(id) {
                return Err(carve::IncludeDenial::Denied);
            }
            policy.admitted.borrow_mut().insert(id.clone());
        }
        policy.admitted.borrow_mut().insert(real);
        Ok(resolved)
    }

    fn unresolved_id(&self, include_path: &str, ctx: &carve::IncludeContext<'_>) -> Option<String> {
        self.inner.unresolved_id(include_path, ctx)
    }
}

/// UTF-16 span of the directive token at a 1-based line and codepoint column.
///
/// The engines disagree on the unit of an include site's offsets, so both
/// servers derive them from the position and the file text instead.
#[cfg(test)]
fn directive_span(text: &str, line: usize, column: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let mut index = 0;
    for _ in 1..line {
        match bytes[index..]
            .iter()
            .position(|&b| b == b'\n' || b == b'\r')
        {
            Some(next) => {
                index += next + 1;
                if bytes[index - 1] == b'\r' && bytes.get(index) == Some(&b'\n') {
                    index += 1;
                }
            }
            None => {
                index = text.len();
                break;
            }
        }
    }
    for character in text[index..].chars().take(column.saturating_sub(1)) {
        index += character.len_utf8();
    }
    let end = if text[index..].starts_with("{{") {
        text[index + 2..]
            .find("}}")
            .map_or(index, |close| index + 2 + close + 2)
    } else {
        index
    };
    (utf16_offset(text, index), utf16_offset(text, end))
}

/// Lint `source` and the content its includes pull in, under the policy the render tools use.
///
/// Mirrors carve-js `lintIncludes`: a finding inside an included file carries
/// that file's root-relative `file` and the directive chain that reached it,
/// with positions in that file.
#[cfg(test)]
fn lint_values_with_includes(
    workspace: Option<&Workspace>,
    root_index: Option<usize>,
    source_path: Option<&str>,
    source: &str,
    platforms: &[LintPlatform],
) -> Result<Vec<Value>, String> {
    let Some(root_index) = root_index else {
        if source_path.is_some() {
            return Err(
                "sourcePath requires includeRootIndex; without a root, includes stay literal."
                    .into(),
            );
        }
        return Ok(lint_values(source, platforms));
    };
    let workspace = workspace.ok_or(
        "Include expansion needs a configured workspace root. Start carve-mcp with --root.",
    )?;
    let (root, source_path) = workspace.include_scope(root_index, source_path)?;
    let options = Options::default();
    let resolver = PolicyResolver::admitting_code(&root, source, &options, source_path.as_deref())
        .map_err(|_| "The configured workspace root cannot be used for includes.".to_owned())?;
    let mut include_options = carve::IncludeOptions::new()
        .with_resolver(&resolver)
        .collecting_included();
    if let Some(source_path) = &source_path {
        include_options = include_options.with_source_path(source_path.clone());
    }
    let parse_options = Options {
        positions: true,
        ..Options::default()
    };
    let expanded = carve::expand_includes(
        carve::parse_with_options(source, &parse_options),
        source,
        &include_options,
    );
    // CSV/TSV checks on a `@code` include come from the engine's own include lint.
    let mut delimited = carve::lint::lint_carve_with_options(
        source,
        &Options::default().with_lint_includes(include_options.clone()),
    )
    .into_iter()
    .filter(|finding| finding.rule.starts_with("delimited-table-"))
    .collect::<Vec<_>>();

    let canonical_root = resolver.root.clone();
    let contained = |value: &str| -> Option<String> {
        let path = std::path::Path::new(value);
        if !path.is_absolute() {
            return Some(value.to_owned());
        }
        path.strip_prefix(&canonical_root)
            .ok()
            .and_then(|relative| {
                if relative.as_os_str().is_empty() {
                    None
                } else {
                    Some(relative.to_string_lossy().replace('\\', "/"))
                }
            })
    };
    let texts: std::cell::RefCell<std::collections::HashMap<String, Option<String>>> =
        Default::default();
    let text_of = |id: Option<&str>| -> Option<String> {
        let Some(id) = id.filter(|id| std::path::Path::new(id).is_absolute()) else {
            return Some(source.to_owned());
        };
        contained(id)?;
        texts
            .borrow_mut()
            .entry(id.to_owned())
            .or_insert_with(|| std::fs::read_to_string(id).ok())
            .clone()
    };
    let sites = |chain: &[carve::includes::IncludeSite]| -> Value {
        Value::Array(
            chain
                .iter()
                .map(|site| {
                    let file = Some(site.file.as_str()).filter(|file| !file.is_empty());
                    let (start, end) = text_of(file).map_or((0, 0), |text| {
                        directive_span(&text, site.line, site.column)
                    });
                    let mut value = json!({"line": site.line, "column": site.column, "start": start, "end": end});
                    if let Some(path) = file.and_then(&contained) {
                        value["file"] = Value::String(path);
                    }
                    value
                })
                .collect(),
        )
    };

    let mut warnings = lint_values(source, platforms);
    let mut found = Vec::new();
    for entry in &expanded.included {
        match entry {
            carve::includes::AcceptedInclude::Carve {
                file,
                included_by,
                source: content,
                first_line,
                selected_lines,
            } => {
                let text = text_of(Some(file));
                for mut finding in lint_values(content, platforms) {
                    let line = finding["line"].as_u64().unwrap_or(1) as usize + first_line;
                    if selected_lines.is_some_and(|(start, end)| line < start || line > end) {
                        continue;
                    }
                    let column = finding["column"].as_u64().unwrap_or(1) as usize;
                    let length = finding["end"].as_u64().unwrap_or(0)
                        - finding["start"].as_u64().unwrap_or(0);
                    let start = text.as_deref().map_or(0, |text| {
                        let (start, _) = directive_span(text, line, column);
                        start
                    });
                    finding["line"] = json!(line);
                    finding["start"] = json!(start);
                    finding["end"] = json!(start as u64 + length);
                    if let Some(path) = contained(file) {
                        finding["file"] = Value::String(path);
                    }
                    finding["includedBy"] = sites(included_by);
                    found.push(finding);
                }
            }
            carve::includes::AcceptedInclude::Code {
                file, included_by, ..
            } => {
                let text = text_of(Some(file));
                let (matching, rest): (Vec<_>, Vec<_>) =
                    delimited.into_iter().partition(|finding| {
                        finding.file.as_deref() == Some(file.as_str())
                            && &finding.included_by == included_by
                    });
                delimited = rest;
                for finding in matching {
                    let (start, end) = text.as_deref().map_or((0, 0), |text| {
                        (
                            directive_span(text, finding.line, 1).0,
                            directive_span(text, finding.line + 1, 1).0,
                        )
                    });
                    let mut value = json!({
                        "line": finding.line, "column": finding.column, "rule": finding.rule,
                        "message": finding.message, "start": start, "end": end,
                        "resourceUri": format!("carve://lint-rules/{}", finding.rule),
                    });
                    if let Some(path) = contained(file) {
                        value["file"] = Value::String(path);
                    }
                    value["includedBy"] = sites(included_by);
                    found.push(value);
                }
            }
        }
    }
    for warning in &expanded.warnings {
        if matches!(
            warning.rule.as_str(),
            "include-id-rename" | "include-footnote-rename" | "include-heading-clamp"
        ) {
            continue;
        }
        let nested = !warning.included_by.is_empty();
        let file = warning.file.as_deref().filter(|_| nested);
        let (start, end) = text_of(file).map_or((0, 0), |text| {
            directive_span(&text, warning.line, warning.column)
        });
        let mut value = json!({
            "line": warning.line, "column": warning.column, "rule": warning.rule,
            "message": warning.message, "start": start, "end": end,
            "resourceUri": format!("carve://lint-rules/{}", warning.rule),
        });
        if nested {
            if let Some(path) = file.and_then(&contained) {
                value["file"] = Value::String(path);
            }
            value["includedBy"] = sites(&warning.included_by);
        }
        found.push(value);
    }
    let mut seen = std::collections::HashSet::new();
    found.retain(|finding| {
        finding.get("includedBy").is_none()
            || seen.insert((
                finding.get("file").cloned(),
                finding["line"].clone(),
                finding["column"].clone(),
                finding["rule"].clone(),
            ))
    });
    warnings.extend(found);
    Ok(warnings)
}

/// Rewrite every `pos.file` to its root-relative path, dropping one outside the root.
#[cfg(test)]
fn relativize_positions(value: &mut Value, root: &std::path::Path) {
    let mut pending = vec![value];
    while let Some(item) = pending.pop() {
        match item {
            Value::Array(items) => pending.extend(items.iter_mut()),
            Value::Object(fields) => {
                if let Some(Value::Object(pos)) = fields.get_mut("pos")
                    && let Some(Value::String(file)) = pos.get("file")
                {
                    let path = std::path::Path::new(file);
                    let relative = if path.is_absolute() {
                        path.strip_prefix(root)
                            .ok()
                            .filter(|relative| !relative.as_os_str().is_empty())
                            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                    } else {
                        Some(file.clone())
                    };
                    match relative {
                        Some(relative) => {
                            pos.insert("file".into(), Value::String(relative));
                        }
                        None => {
                            pos.remove("file");
                        }
                    }
                }
                pending.extend(
                    fields
                        .iter_mut()
                        .filter(|(key, _)| key.as_str() != "pos")
                        .map(|(_, child)| child),
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
fn prepare_includes(
    workspace: Option<&Workspace>,
    root_index: Option<usize>,
    source_path: Option<&str>,
    source: &str,
    options: &Options<'_>,
    target: CarveRenderTarget,
) -> Result<Option<(carve::PreparedWithIncludes, std::path::PathBuf)>, String> {
    let Some(root_index) = root_index else {
        if source_path.is_some() {
            return Err(
                "sourcePath requires includeRootIndex; without a root, includes stay literal."
                    .into(),
            );
        }
        return Ok(None);
    };
    let workspace = workspace.ok_or(
        "Include expansion needs a configured workspace root. Start carve-mcp with --root.",
    )?;
    let (root, source_path) = workspace.include_scope(root_index, source_path)?;
    let resolver =
        PolicyResolver::admitting_code(&root, source, options, source_path.as_deref())
            .map_err(|_| "The configured workspace root cannot be used for includes.".to_owned())?;
    let mut include_options = carve::IncludeOptions::new().with_resolver(&resolver);
    if let Some(source_path) = source_path {
        include_options = include_options.with_source_path(source_path);
    }
    let prepared = carve::prepare_doc_with_includes(
        source,
        options,
        &include_options,
        options.mode,
        matches!(target, CarveRenderTarget::Html),
    )
    .map_err(|error| error.to_string())?;
    Ok(Some((prepared, root)))
}

#[cfg(test)]
fn include_report(
    prepared: &carve::PreparedWithIncludes,
    root: &std::path::Path,
    root_index: usize,
) -> Value {
    let contained = |value: &str| {
        let path = std::path::Path::new(value);
        if !path.is_absolute() {
            return Some(value.to_owned());
        }
        path.strip_prefix(root).ok().and_then(|relative| {
            if relative.as_os_str().is_empty() {
                None
            } else {
                Some(relative.to_string_lossy().replace('\\', "/"))
            }
        })
    };
    json!({
        "rootIndex": root_index,
        "warnings": prepared.warnings.iter().map(|warning| {
            let mut value = json!({
                "rule": warning.rule, "message": warning.message,
                "line": warning.line, "column": warning.column,
            });
            if let Some(file) = warning.file.as_deref().and_then(&contained) {
                value["file"] = Value::String(file);
            }
            value
        }).collect::<Vec<_>>(),
        "dependencies": prepared.dependencies.iter().filter_map(|dependency| contained(&dependency.id).map(|path| json!({
            "path": path, "resolved": dependency.resolved,
        }))).collect::<Vec<_>>(),
        "suppressedWarnings": prepared.suppressed_warnings,
    })
}

#[derive(Debug, Clone, Copy, Default)]
pub enum ToolProfile {
    Review,
    Convert,
    Structure,
    Workspace,
    #[default]
    All,
}

impl ToolProfile {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "review" => Ok(Self::Review),
            "convert" => Ok(Self::Convert),
            "structure" => Ok(Self::Structure),
            "workspace" => Ok(Self::Workspace),
            "all" => Ok(Self::All),
            _ => Err(
                "Tool profile must be one of: review, convert, structure, workspace, all.".into(),
            ),
        }
    }

    fn enables(self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Review => matches!(
                name,
                "carve_lint"
                    | "carve_diagnose_and_fix"
                    | "carve_format"
                    | "carve_render"
                    | "carve_check_targets"
            ),
            Self::Convert => matches!(
                name,
                "carve_lint"
                    | "carve_render"
                    | "carve_check_targets"
                    | "carve_migrate"
                    | "carve_upgrade"
            ),
            Self::Structure => matches!(
                name,
                "carve_lint"
                    | "carve_parse"
                    | "carve_create_ast_patch"
                    | "carve_apply_ast_patch"
                    | "carve_select_ast_nodes"
                    | "carve_get_block"
                    | "carve_replace_source"
                    | "carve_plan_ast_edit"
                    | "carve_create_reversible_ast_patch"
                    | "carve_apply_reversible_ast_patch"
            ),
            Self::Workspace => matches!(
                name,
                "carve_workspace_info"
                    | "carve_read_file"
                    | "carve_list_files"
                    | "carve_review_workspace"
                    | "carve_reviewed_edit"
                    | "carve_undo_reviewed_edit"
                    | "carve_reference_graph"
                    | "carve_prepare_edit"
                    | "carve_prepare_workspace_edits"
                    | "carve_write_file"
                    | "carve_get_block"
                    | "carve_replace_source"
                    | "carve_lint"
                    | "carve_diagnose_and_fix"
                    | "carve_format"
                    | "carve_render"
                    | "carve_check_targets"
            ),
        }
    }
}

impl CarveServer {
    pub fn new() -> Self {
        Self::with_workspace(None)
    }

    pub fn with_workspace(workspace: Option<Workspace>) -> Self {
        Self::with_workspace_and_profile(workspace, ToolProfile::All)
    }

    pub fn with_workspace_and_profile(workspace: Option<Workspace>, profile: ToolProfile) -> Self {
        let mut tools = Self::tool_router();
        let registered = tools
            .list_all()
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect::<Vec<_>>();
        for name in registered {
            if !profile.enables(&name) {
                tools.remove_route(&name);
            }
        }
        if workspace.is_none() {
            for name in ["carve_render", "carve_parse", "carve_lint"] {
                if let Some(route) = tools.map.get_mut(name)
                    && let Some(Value::Object(properties)) =
                        std::sync::Arc::make_mut(&mut route.attr.input_schema).get_mut("properties")
                {
                    properties.remove("includeRootIndex");
                    properties.remove("sourcePath");
                }
            }
            for name in [
                "carve_get_block",
                "carve_replace_source",
                "carve_plan_ast_edit",
                "carve_apply_reversible_ast_patch",
            ] {
                if let Some(route) = tools.map.get_mut(name) {
                    let schema = std::sync::Arc::make_mut(&mut route.attr.input_schema);
                    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
                        properties.remove("rootIndex");
                        properties.remove("path");
                    }
                    let required = schema
                        .entry("required")
                        .or_insert_with(|| Value::Array(Vec::new()));
                    if let Value::Array(required) = required {
                        required.insert(0, json!("source"));
                    }
                }
            }
            for name in [
                "carve_workspace_info",
                "carve_read_file",
                "carve_list_files",
                "carve_review_workspace",
                "carve_reviewed_edit",
                "carve_undo_reviewed_edit",
                "carve_reference_graph",
                "carve_prepare_edit",
                "carve_prepare_workspace_edits",
                "carve_write_file",
            ] {
                tools.remove_route(name);
            }
        } else if !workspace.as_ref().is_some_and(Workspace::allow_write) {
            tools.remove_route("carve_write_file");
            tools.remove_route("carve_undo_reviewed_edit");
        }
        // Only a server that may write offers dryRun and the destructive annotation.
        if workspace.as_ref().is_some_and(Workspace::allow_write) {
            if let Some(route) = tools.map.get_mut("carve_replace_source") {
                route.attr.annotations = Some(
                    rmcp::model::ToolAnnotations::new()
                        .read_only(false)
                        .destructive(true)
                        .idempotent(false)
                        .open_world(false),
                );
            }
        } else {
            if let Some(route) = tools.map.get_mut("carve_reviewed_edit") {
                route.attr.annotations = Some(
                    rmcp::model::ToolAnnotations::new()
                        .read_only(true)
                        .destructive(false)
                        .idempotent(true)
                        .open_world(false),
                );
                if let Some(Value::Object(properties)) =
                    std::sync::Arc::make_mut(&mut route.attr.input_schema).get_mut("properties")
                {
                    properties.remove("dryRun");
                }
            }
            if let Some(route) = tools.map.get_mut("carve_replace_source")
                && let Some(Value::Object(properties)) =
                    std::sync::Arc::make_mut(&mut route.attr.input_schema).get_mut("properties")
            {
                properties.remove("dryRun");
            }
        }
        Self { tools, workspace }
    }

    fn document_source(&self, request: DocumentRequest<'_>) -> Result<DocumentSource, String> {
        let named = request.root_index.is_some() || request.path.is_some();
        if let Some(source) = request.source {
            if named {
                return Err("Pass either source or rootIndex and path, not both.".into());
            }
            return Ok(DocumentSource {
                source: source.to_owned(),
                sha256: sha256_text(source),
                from_file: false,
            });
        }
        let (Some(workspace), Some(root_index), Some(path)) =
            (self.workspace.as_ref(), request.root_index, request.path)
        else {
            return Err("Pass source, or rootIndex and path.".into());
        };
        let lower = path.to_lowercase();
        if !lower.ends_with(".crv") && !lower.ends_with(".carve") {
            return Err("Workspace document tools require a .crv or .carve file.".into());
        }
        let file = workspace.read(root_index, path)?;
        let source = file["content"].as_str().unwrap_or_default().to_owned();
        let sha256 = file["sha256"].as_str().unwrap_or_default().to_owned();
        if sha256_text(&source) != sha256 {
            return Err("Workspace file did not decode to its exact bytes.".into());
        }
        Ok(DocumentSource {
            source,
            sha256,
            from_file: true,
        })
    }

    fn checked(source: &str) -> Result<(), String> {
        let bytes = source.len();
        if bytes > MAX_SOURCE_BYTES {
            Err(format!(
                "Source is {bytes} bytes; the limit is {MAX_SOURCE_BYTES} bytes."
            ))
        } else {
            Ok(())
        }
    }

    fn output(value: Value) -> CallToolResult {
        let summary = value
            .get("warningCount")
            .and_then(Value::as_u64)
            .map(|count| {
                if count == 0 {
                    "No issues found.".into()
                } else {
                    format!("Found {count} issue{}.", if count == 1 { "" } else { "s" })
                }
            })
            .or_else(|| {
                value
                    .get("filesPrepared")
                    .and_then(Value::as_u64)
                    .map(|count| {
                        let changed = value
                            .get("filesChanged")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        format!(
                            "Prepared {count} file preview{}; {changed} would change.",
                            if count == 1 { "" } else { "s" }
                        )
                    })
            })
            .or_else(|| {
                value.get("files").and_then(Value::as_array).map(|files| {
                    format!(
                        "Found {} document file{}.",
                        files.len(),
                        if files.len() == 1 { "" } else { "s" }
                    )
                })
            })
            .or_else(|| {
                value
                    .get("proposedContent")
                    .and_then(Value::as_str)
                    .map(|_| {
                        if value["changed"].as_bool().unwrap_or(false) {
                            format!(
                                "Formatting would change {}.",
                                value["path"].as_str().unwrap_or("the file")
                            )
                        } else {
                            format!(
                                "{} is already canonical.",
                                value["path"].as_str().unwrap_or("The file")
                            )
                        }
                    })
            })
            .or_else(|| {
                value
                    .get("content")
                    .and_then(Value::as_str)
                    .map(|_| format!("Read {}.", value["path"].as_str().unwrap_or("the file")))
            })
            .or_else(|| {
                value.get("dryRun").and_then(Value::as_bool).map(|dry_run| {
                    if dry_run {
                        format!(
                            "Previewed the write to {}; no file changed.",
                            value["path"].as_str().unwrap_or("the file")
                        )
                    } else {
                        format!("Wrote {}.", value["path"].as_str().unwrap_or("the file"))
                    }
                })
            })
            .or_else(|| {
                (value.get("type").and_then(Value::as_str) == Some("document"))
                    .then(|| "Parsed the document successfully.".into())
            })
            .or_else(|| {
                (value.get("undoPatch").is_some()
                    && value.get("lint").is_some()
                    && value.get("match").is_some())
                .then(|| {
                    let kind = value["match"]["type"].as_str().unwrap_or_default();
                    if value.get("write").is_some() {
                        format!("Replaced the {kind} source and wrote the file.")
                    } else {
                        format!("Prepared a byte-exact replacement for the {kind} source; no file was changed.")
                    }
                })
            })
            .or_else(|| {
                value.get("blocks").and_then(Value::as_array)?;
                value.get("matchCount").and_then(Value::as_u64).map(|count| format!("Found {count} matching block{}.", if count == 1 { "" } else { "s" }))
            })
            .or_else(|| {
                value.get("matchCount").and_then(Value::as_u64).map(|count| format!("Found {count} matching AST node{}.", if count == 1 { "" } else { "s" }))
            })
            .or_else(|| {
                (value.get("sourcePatch").is_some()
                    && value.get("match").is_some()
                    && value.get("edit").is_some())
                .then(|| {
                    if let Some(count) = value.get("editCount").and_then(Value::as_u64)
                        && count > 1
                    {
                        return format!(
                            "Planned {count} atomic semantic edits; no file was changed."
                        );
                    }
                    let kind = value["edit"]["kind"].as_str().unwrap_or("semantic edit");
                    format!("Planned {kind} for one matching AST node; no file was changed.")
                })
            })
            .or_else(|| {
                value
                    .get("operationCount")
                    .and_then(Value::as_u64)
                    .map(|count| {
                        format!(
                            "Created {count} AST patch operation{}.",
                            if count == 1 { "" } else { "s" }
                        )
                    })
            })
            .or_else(|| {
                value.get("forward").and_then(Value::as_array).and_then(|forward| {
                    value.get("inverse").and_then(Value::as_array).map(|inverse| {
                        format!("Created a reversible AST patch with {} forward and {} inverse operations.", forward.len(), inverse.len())
                    })
                })
            })
            .or_else(|| {
                (value.get("sourcePatch").is_some() && value.get("direction").is_some()).then(|| {
                    if value.get("direction").and_then(Value::as_str) == Some("inverse") {
                        "Reverted the AST patch and prepared a stale-guarded source edit.".into()
                    } else {
                        "Applied the AST patch and prepared a stale-guarded source edit.".into()
                    }
                })
            })
            .or_else(|| {
                (value.get("ast").is_some()
                    && value.get("source").and_then(Value::as_str).is_some())
                .then(|| "Applied the AST patch and produced canonical Carve source.".into())
            })
            .or_else(|| {
                value
                    .get("value")
                    .and_then(Value::as_str)
                    .map(|_| "Produced the requested output.".into())
            })
            .unwrap_or_else(|| "Completed successfully.".into());
        let mut result = CallToolResult::structured(value);
        result.content = vec![ContentBlock::text(summary)];
        result
    }

    fn error(message: impl Into<String>) -> CallToolResult {
        CallToolResult::error(vec![ContentBlock::text(
            serde_json::to_string_pretty(&json!({"error": message.into()}))
                .expect("JSON values always serialize"),
        )])
    }

    /// `format` and `pos` are OMITTED when absent, not sent as null. The
    /// published render-loss schema types `format` as a string and forbids it
    /// outright on `destination-denied` and `ruby-flattened` (`"format": false`),
    /// and types `pos` as an object, so a null on either fails validation for a
    /// consumer that checks the wire against it (carve-mcp#76).
    #[cfg(test)]
    fn loss(loss: RenderLoss) -> Value {
        let mut row = json!({
            "code": loss.code, "target": loss.target.as_str(),
            "nodeType": loss.node_type.as_str(), "message": loss.message,
        });
        let fields = row.as_object_mut().expect("loss row is an object");
        if let Some(format) = loss.format {
            fields.insert("format".to_string(), json!(format));
        }
        if let Some(attribute) = loss.attribute {
            fields.insert("attribute".to_string(), json!(attribute));
        }
        if let Some(style) = loss.style {
            fields.insert("style".to_string(), json!(style));
        }
        if let Some(delim) = loss.delim {
            fields.insert("delim".to_string(), json!(delim.to_string()));
        }
        if let Some(emitted_delim) = loss.emitted_delim {
            fields.insert("emittedDelim".to_string(), json!(emitted_delim.to_string()));
        }
        if let Some(colspan) = loss.colspan {
            fields.insert("colspan".to_string(), json!(colspan));
        }
        if let Some(rowspan) = loss.rowspan {
            fields.insert("rowspan".to_string(), json!(rowspan));
        }
        if let Some(pos) = loss.pos {
            fields.insert(
                "pos".to_string(),
                json!({
                    "startLine": pos.start_line, "endLine": pos.end_line,
                    "startColumn": pos.start_column, "endColumn": pos.end_column,
                    "startOffset": pos.start_offset, "endOffset": pos.end_offset,
                }),
            );
        }
        row
    }

    #[cfg(test)]
    const DENIED: &'static str = "destination-denied";

    /// `sanitizeUrls: false` leaves the denial in place and only asks not to
    /// hear about it, so the denied rows are dropped from the report and from
    /// the totals (carve-mcp#78).
    #[cfg(test)]
    fn reported_losses(
        losses: Vec<RenderLoss>,
        total_losses: usize,
        truncated: bool,
        totals_by_code: &std::collections::BTreeMap<&'static str, usize>,
        sanitize_urls: bool,
    ) -> (Vec<RenderLoss>, usize, bool) {
        if sanitize_urls {
            return (losses, total_losses, truncated);
        }
        let total = total_losses - totals_by_code.get(Self::DENIED).copied().unwrap_or(0);
        let reported: Vec<RenderLoss> = losses
            .into_iter()
            .filter(|loss| loss.code != Self::DENIED)
            .collect();
        let truncated = reported.len() < total;
        (reported, total, truncated)
    }

    #[cfg(test)]
    fn render_result(result: carve::RenderResult<String>) -> CallToolResult {
        Self::output(json!({
            "value": result.value,
            "losses": result.losses.into_iter().map(Self::loss).collect::<Vec<_>>(),
            "totalLosses": result.total_losses,
            "truncated": result.truncated,
        }))
    }
}

impl Default for CarveServer {
    fn default() -> Self {
        Self::new()
    }
}

#[tool_router]
impl CarveServer {
    #[tool(name = "carve_workspace_info", title = "List configured Carve workspace roots", description = "List root indexes and whether writes are enabled. Paths are intentionally not exposed.", output_schema = rmcp::handler::server::tool::schema_for_type::<WorkspaceInfoOutputSchema>(), annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false))]
    fn workspace_info(&self) -> CallToolResult {
        let Some(workspace) = &self.workspace else {
            return Self::error("No workspace roots are configured.");
        };
        Self::output(
            json!({"roots": (0..workspace.root_count()).map(|root_index| json!({"rootIndex":root_index})).collect::<Vec<_>>(), "allowWrite":workspace.allow_write()}),
        )
    }

    #[tool(name = "carve_read_file", title = "Read Carve workspace file", description = "Read a UTF-8 text file inside an explicitly configured workspace root.", output_schema = rmcp::handler::server::tool::schema_for_type::<ReadOutputSchema>(), annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false))]
    fn read_file(&self, Parameters(input): Parameters<WorkspacePathInput>) -> CallToolResult {
        match self
            .workspace
            .as_ref()
            .ok_or_else(|| "No workspace roots are configured.".to_owned())
            .and_then(|workspace| workspace.read(input.root_index, &input.path))
        {
            Ok(value) => Self::output(value),
            Err(error) => Self::error(error),
        }
    }

    #[tool(name = "carve_list_files", title = "List Carve workspace files", description = "List supported document files inside an explicitly configured root, with bounded recursion and no host paths.", output_schema = rmcp::handler::server::tool::schema_for_type::<ListOutputSchema>(), annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false))]
    fn list_files(&self, Parameters(input): Parameters<WorkspaceListInput>) -> CallToolResult {
        match self
            .workspace
            .as_ref()
            .ok_or_else(|| "No workspace roots are configured.".to_owned())
            .and_then(|workspace| workspace.list(input.root_index, input.max_depth, input.limit))
        {
            Ok(value) => Self::output(value),
            Err(error) => Self::error(error),
        }
    }

    #[tool(name = "carve_review_workspace", title = "Review Carve workspace", description = "Lint Carve files and validate explicit local document links and anchors across a bounded workspace scan.", output_schema = rmcp::handler::server::tool::schema_for_type::<ReviewOutputSchema>(), annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false))]
    fn review_workspace(
        &self,
        Parameters(input): Parameters<WorkspaceReviewInput>,
    ) -> CallToolResult {
        match self
            .workspace
            .as_ref()
            .ok_or_else(|| "No workspace roots are configured.".to_owned())
            .and_then(|workspace| {
                workspace.review(
                    input.root_index,
                    input
                        .max_depth
                        .unwrap_or_else(|| workspace.review_max_depth()),
                    input.limit.unwrap_or_else(|| workspace.review_limit()),
                    input.platforms.as_ref().map_or_else(
                        || workspace.review_github(),
                        |platforms| {
                            platforms
                                .iter()
                                .any(|platform| matches!(platform, LintPlatform::Github))
                        },
                    ),
                    workspace.check_links(),
                    workspace.check_anchors(),
                )
            }) {
            Ok(value) => Self::output(value),
            Err(error) => Self::error(error),
        }
    }

    #[tool(
        name = "carve_reference_graph",
        title = "Build Carve reference graph",
        description = "Index headings, footnotes, abbreviations, links, and images across bounded Carve workspace files; report resolved edges, broken references, and orphaned definitions.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    fn reference_graph(
        &self,
        Parameters(input): Parameters<ReferenceGraphInput>,
    ) -> CallToolResult {
        let Some(workspace) = self.workspace.as_ref() else {
            return Self::error("No workspace roots are configured.");
        };
        match crate::reference_graph::build(
            workspace,
            input.root_index,
            input
                .max_depth
                .unwrap_or_else(|| workspace.review_max_depth()),
            input.limit.unwrap_or_else(|| workspace.review_limit()),
        ) {
            Ok(value) => Self::output(value),
            Err(error) => Self::error(error),
        }
    }

    #[tool(
        name = "carve_reviewed_edit",
        title = "Preview or apply a reviewed block edit",
        description = "Replace one selected Carve block, check the proposed result against local lint and workspace references and includes, then return exact forward and undo patches. A write requires the source hash and a complete project scan.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    fn reviewed_edit(&self, Parameters(input): Parameters<ReviewedEditInput>) -> CallToolResult {
        let Some(workspace) = self.workspace.as_ref() else {
            return Self::error("No workspace roots are configured.");
        };
        if !input.path.to_ascii_lowercase().ends_with(".crv")
            && !input.path.to_ascii_lowercase().ends_with(".carve")
        {
            return Self::error("Workspace document tools require a .crv or .carve file.");
        }
        if !input.dry_run && !workspace.allow_write() {
            return Self::error("Workspace writes are disabled.");
        }
        if !input.dry_run && input.expected_sha256.is_none() {
            return Self::error("expectedSha256 is required when dryRun is false.");
        }
        let read = match workspace.read(input.root_index, &input.path) {
            Ok(read) => read,
            Err(error) => return Self::error(error),
        };
        let source = read["content"].as_str().unwrap_or("");
        let sha = read["sha256"].as_str().unwrap_or("");
        let replacement = match replace_source(
            source,
            ReplaceRequest {
                selector: &input.selector,
                text: &input.text,
                scope: input.scope,
                expected_sha256: input.expected_sha256.as_deref(),
                sha256: sha,
                include_source: false,
            },
        ) {
            Ok(value) => value,
            Err(EditFailure::Error(error)) => return Self::error(error),
            Err(EditFailure::Refusal(message, details)) => {
                return Self::error(format!("{message}: {details}"));
            }
        };
        let (path, project, before, _after) = match crate::reviewed_edit::project(
            workspace,
            input.root_index,
            &input.path,
            &replacement.result,
        ) {
            Ok(value) => value,
            Err(error) => return Self::error(error),
        };
        let mut output = replacement.output;
        output["project"] = project;
        if !input.dry_run {
            let written = match workspace.write(
                input.root_index,
                &path,
                &replacement.result,
                Some(sha),
                false,
            ) {
                Ok(value) => value,
                Err(error) => return Self::error(error),
            };
            output["undoReceipt"] = json!(crate::reviewed_edit::receipt(
                input.root_index,
                &path,
                written["sha256"].as_str().unwrap_or(""),
                sha,
                &output["undoPatch"],
                &before
            ));
            output["write"] = written;
        }
        Self::output(output)
    }

    #[tool(
        name = "carve_undo_reviewed_edit",
        title = "Undo a reviewed block edit",
        description = "Restore exact source bytes from a signed receipt while the edited file hash still matches.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    fn undo_reviewed_edit(
        &self,
        Parameters(input): Parameters<UndoReviewedEditInput>,
    ) -> CallToolResult {
        let Some(workspace) = self.workspace.as_ref() else {
            return Self::error("No workspace roots are configured.");
        };
        match crate::reviewed_edit::undo(workspace, &input.receipt) {
            Ok(value) => Self::output(value),
            Err(error) => Self::error(error),
        }
    }

    #[tool(name = "carve_prepare_edit", title = "Preview canonical Carve formatting", description = "Read and canonically format a Carve workspace file without writing. A lossless result includes a stale-guarded patch with UTF-8 byte ranges; a lossy writer-review result has patch: null.", output_schema = rmcp::handler::server::tool::schema_for_type::<EditOutputSchema>(), annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false))]
    fn prepare_edit(&self, Parameters(input): Parameters<WorkspacePathInput>) -> CallToolResult {
        if !input.path.to_ascii_lowercase().ends_with(".crv")
            && !input.path.to_ascii_lowercase().ends_with(".carve")
        {
            return Self::error("Edit previews require a .crv or .carve file.");
        }
        let read = match self
            .workspace
            .as_ref()
            .ok_or_else(|| "No workspace roots are configured.".to_owned())
            .and_then(|workspace| workspace.read(input.root_index, &input.path))
        {
            Ok(value) => value,
            Err(error) => return Self::error(error),
        };
        let source = read["content"].as_str().unwrap();
        match format_carve_checked(source) {
            Ok(result) => {
                let (diff, diff_truncated) =
                    unified_diff(&input.path, source, &result.value, 100_000);
                let patch = if result.total_losses == 0 {
                    Some(source_patch(source, &result.value))
                } else {
                    None
                };
                Self::output(
                    json!({"rootIndex":input.root_index,"path":input.path,"expectedSha256":read["sha256"],"changed":result.value != source,"proposedContent":result.value,"unifiedDiff":diff,"diffTruncated":diff_truncated,"patch":patch,"losses":result.losses,"totalLosses":result.total_losses,"truncated":result.truncated}),
                )
            }
            Err(error) => Self::error(error.to_string()),
        }
    }

    #[tool(name = "carve_prepare_workspace_edits", title = "Preview canonical formatting across a workspace", description = "Prepare bounded formatting proposals and unified diffs without writing. Lossless items include stale-guarded UTF-8 byte patches; lossy writer-review items have patch: null.", output_schema = rmcp::handler::server::tool::schema_for_type::<BatchEditOutputSchema>(), annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false))]
    fn prepare_workspace_edits(
        &self,
        Parameters(input): Parameters<WorkspaceBatchEditInput>,
    ) -> CallToolResult {
        let Some(workspace) = self.workspace.as_ref() else {
            return Self::error("No workspace roots are configured.");
        };
        if input.max_depth > 25 || !(1..=100).contains(&input.limit) {
            return Self::error("maxDepth must be at most 25 and limit must be between 1 and 100.");
        }
        if !(1_000..=200_000).contains(&input.max_diff_bytes) {
            return Self::error("maxDiffBytes must be between 1000 and 200000.");
        }
        if input.paths.as_ref().is_some_and(|paths| paths.len() > 100) {
            return Self::error("Batch previews support at most 100 files.");
        }
        let (paths, files_discovered, list_truncated) = if let Some(paths) = input.paths {
            let paths = paths
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            if paths.len() > 100 {
                return Self::error("Batch previews support at most 100 files.");
            }
            if paths.iter().any(|path| {
                !matches!(
                    std::path::Path::new(path)
                        .extension()
                        .and_then(|value| value.to_str())
                        .map(str::to_ascii_lowercase)
                        .as_deref(),
                    Some("crv" | "carve")
                )
            }) {
                return Self::error(
                    "Explicit batch preview paths must use .crv or .carve extensions.",
                );
            }
            let count = paths.len();
            (paths, count, false)
        } else {
            let listing = match workspace.list(input.root_index, input.max_depth, input.limit) {
                Ok(value) => value,
                Err(error) => return Self::error(error),
            };
            let paths = listing["files"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let count = paths.len();
            (
                paths,
                count,
                listing["truncated"].as_bool().unwrap_or(false),
            )
        };
        let maximum_diff_bytes = input.max_diff_bytes;
        let mut items = Vec::new();
        let mut total_bytes = 0usize;
        let mut size_truncated = false;
        for path in paths.into_iter().filter(|path| {
            matches!(
                std::path::Path::new(path)
                    .extension()
                    .and_then(|value| value.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("crv" | "carve")
            )
        }) {
            let read = match workspace.read(input.root_index, &path) {
                Ok(value) => value,
                Err(error) => {
                    items.push(json!({"path":path,"status":"error","message":error}));
                    continue;
                }
            };
            let bytes = read["bytes"].as_u64().unwrap() as usize;
            if total_bytes + bytes > 25_000_000 {
                size_truncated = true;
                break;
            }
            total_bytes += bytes;
            let source = read["content"].as_str().unwrap();
            match format_carve_checked(source) {
                Ok(result) => {
                    let changed = result.value != source;
                    let (diff, diff_truncated) =
                        unified_diff(&path, source, &result.value, maximum_diff_bytes);
                    let patch = if result.total_losses == 0 {
                        Some(source_patch(source, &result.value))
                    } else {
                        None
                    };
                    let mut item = json!({"path":path,"status":"ready","expectedSha256":read["sha256"],"changed":changed,"mode":if result.total_losses == 0 { "automatic-format" } else { "writer-review" },"unifiedDiff":diff,"diffTruncated":diff_truncated,"patch":patch,"losses":result.losses,"totalLosses":result.total_losses,"lossesTruncated":result.truncated});
                    if changed && input.include_content {
                        item["proposedContent"] = Value::String(result.value);
                    }
                    items.push(item);
                }
                Err(error) => {
                    items.push(json!({"path":path,"status":"error","message":error.to_string()}))
                }
            }
        }
        let files_prepared = items
            .iter()
            .filter(|item| item["status"] == "ready")
            .count();
        let files_changed = items
            .iter()
            .filter(|item| item["status"] == "ready" && item["changed"] == true)
            .count();
        let error_count = items
            .iter()
            .filter(|item| item["status"] == "error")
            .count();
        Self::output(
            json!({"rootIndex":input.root_index,"filesDiscovered":files_discovered,"filesPrepared":files_prepared,"filesChanged":files_changed,"errorCount":error_count,"items":items,"truncated":list_truncated || size_truncated,"totalBytes":total_bytes}),
        )
    }

    #[tool(name = "carve_write_file", title = "Write Carve workspace file", description = "Dry-run by default; atomically write UTF-8 text only when dryRun is false. Overwrites require the hash returned by carve_read_file.", output_schema = rmcp::handler::server::tool::schema_for_type::<WriteOutputSchema>(), annotations(read_only_hint = false, destructive_hint = true, open_world_hint = false))]
    fn write_file(&self, Parameters(input): Parameters<WorkspaceWriteInput>) -> CallToolResult {
        match self
            .workspace
            .as_ref()
            .ok_or_else(|| "No workspace roots are configured.".to_owned())
            .and_then(|workspace| {
                workspace.write(
                    input.root_index,
                    &input.path,
                    &input.content,
                    input.expected_sha256.as_deref(),
                    input.dry_run,
                )
            }) {
            Ok(value) => Self::output(value),
            Err(error) => Self::error(error),
        }
    }

    #[tool(
        name = "carve_lint",
        title = "Lint Carve",
        description = "Check Carve source for author-facing problems and silent degradation.", output_schema = rmcp::handler::server::tool::schema_for_type::<LintOutputSchema>(),
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    fn lint(&self, Parameters(input): Parameters<LintInput>) -> CallToolResult {
        if let Err(error) = Self::checked(&input.source) {
            return Self::error(error);
        }
        let platforms: Vec<&str> = input
            .platforms
            .iter()
            .map(|platform| match platform {
                LintPlatform::Github => "github",
            })
            .collect();
        let (root, path) = if let Some(index) = input.include_root_index {
            let Some(workspace) = self.workspace.as_ref() else {
                return Self::error(
                    "Include expansion needs a configured workspace root. Start carve-mcp with --root.",
                );
            };
            match workspace.include_scope(index, input.source_path.as_deref()) {
                Ok((root, path)) => (Some(root), path),
                Err(error) => return Self::error(error),
            }
        } else {
            if input.source_path.is_some() {
                return Self::error(
                    "sourcePath requires includeRootIndex; without a root, includes stay literal.",
                );
            }
            (None, None)
        };
        let scope = root.as_deref().map(|root| (root, path.as_deref()));
        match crate::engine2::lint_warnings(&input.source, &platforms, scope, input.upgrade) {
            Ok(warnings) => Self::output(json!({"valid":warnings.is_empty(),
                "warningCount":warnings.len(),"warnings":warnings})),
            Err(error) => Self::error(error),
        }
    }

    #[tool(
        name = "carve_diagnose_and_fix",
        title = "Diagnose and fix Carve",
        description = "Diagnose Carve source, propose bounded fixes, and optionally apply selected safe fix IDs with forward and undo patches. Writer-review fixes are never applied automatically.", output_schema = rmcp::handler::server::tool::schema_for_type::<DiagnosticFixOutputSchema>(),
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    fn diagnose_and_fix(
        &self,
        Parameters(input): Parameters<DiagnosticFixInput>,
    ) -> CallToolResult {
        if let Err(error) = Self::checked(&input.source) {
            return Self::error(error);
        }
        if input.apply_fix_ids.len() > 100 {
            return Self::error("applyFixIds must contain at most 100 items.");
        }
        let warnings = lint_values_with(&input.source, &input.platforms, input.upgrade);
        let unclosed_count = warnings
            .iter()
            .filter(|warning| warning["rule"] == "unclosed-container-fence")
            .count();
        let mut fixes = Vec::new();
        let mut automatic =
            std::collections::BTreeMap::<String, (usize, usize, String, String)>::new();
        for (index, warning) in warnings.iter().enumerate() {
            let rule = warning["rule"].as_str().unwrap_or_default();
            let start_utf16 = warning["start"].as_u64().unwrap_or(0) as usize;
            let end_utf16 = warning["end"].as_u64().unwrap_or(0) as usize;
            let id = format!("{rule}:{start_utf16}:{end_utf16}:{index}");
            let edit = if rule == "bidi-control-in-source" {
                Some((
                    byte_offset_from_utf16(&input.source, start_utf16),
                    byte_offset_from_utf16(&input.source, end_utf16),
                    String::new(),
                    rule.to_owned(),
                ))
            } else if rule == "unclosed-container-fence" && unclosed_count == 1 {
                let marker = input.source[byte_offset_from_utf16(&input.source, start_utf16)..]
                    .chars()
                    .take_while(|character| *character == ':')
                    .collect::<String>();
                let prefix = if input.source.ends_with('\n') {
                    ""
                } else {
                    "\n"
                };
                (!marker.is_empty()).then(|| {
                    (
                        input.source.len(),
                        input.source.len(),
                        format!("{prefix}{marker}\n"),
                        rule.to_owned(),
                    )
                })
            } else {
                None
            };
            if let Some(edit) = edit.as_ref() {
                automatic.insert(id.clone(), edit.clone());
            }
            fixes.push(json!({"id":id,"rule":rule,"message":warning["message"],"applicability":if edit.is_some(){"automatic"}else{"writer-review"},"edit":edit.map(|(start,end,replacement,code)|json!({"start":start,"end":end,"replacement":replacement,"kind":"quick-fix","code":code}))}));
        }
        let requested = input
            .apply_fix_ids
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        for id in &input.apply_fix_ids {
            if !fixes.iter().any(|fix| fix["id"] == *id) {
                return Self::error(format!("Unknown fix id: {id}"));
            }
            if !automatic.contains_key(id) {
                return Self::error(format!(
                    "Fix {id} requires writer review and cannot be applied automatically."
                ));
            }
        }
        let applied_fix_ids = fixes
            .iter()
            .filter_map(|fix| fix["id"].as_str())
            .filter(|id| requested.contains(*id))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut selected = applied_fix_ids
            .iter()
            .filter_map(|id| automatic.get(id).cloned())
            .collect::<Vec<_>>();
        selected.sort_by(|left, right| right.0.cmp(&left.0).then(right.1.cmp(&left.1)));
        for pair in selected.windows(2) {
            if pair[1].1 > pair[0].0 {
                return Self::error("Selected quick fixes overlap.");
            }
        }
        let mut value = input.source.clone();
        for (start, end, replacement, _) in &selected {
            value.replace_range(*start..*end, replacement);
        }
        let remaining = lint_values_with(&value, &input.platforms, input.upgrade);
        if !selected.is_empty() && remaining.len() > warnings.len() {
            return Self::error("Selected quick fixes made diagnostics worse; refusing the patch.");
        }
        let patch = source_patch_with_kind(
            &input.source,
            &value,
            SourceEditKindOutputSchema::QuickFix,
            "diagnostic-fixes",
        );
        let undo_patch = source_patch_with_kind(
            &value,
            &input.source,
            SourceEditKindOutputSchema::QuickFix,
            "undo-diagnostic-fixes",
        );
        Self::output(
            json!({"valid":warnings.is_empty(),"warningCount":warnings.len(),"warnings":warnings,"fixes":fixes,"appliedFixIds":applied_fix_ids,"value":value,"remainingWarningCount":remaining.len(),"remainingValid":remaining.is_empty(),"patch":patch,"undoPatch":undo_patch}),
        )
    }

    #[tool(
        name = "carve_format",
        title = "Format Carve",
        description = "Format Carve source canonically and report any lossy raw-format nodes.", output_schema = rmcp::handler::server::tool::schema_for_type::<RenderOutputSchema>(),
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    fn format(&self, Parameters(input): Parameters<FormatInput>) -> CallToolResult {
        if let Err(error) = Self::checked(&input.source) {
            return Self::error(error);
        }
        let tree = match crate::engine2::parse(&input.source, false) {
            Ok(tree) => tree,
            Err(error) => return Self::error(error),
        };
        if ast_json_deeper_than(&tree.to_string(), MAX_WRITER_DEPTH) {
            return Self::error(writer_depth_error());
        }
        match crate::engine2::format(&input.source, input.align_tables) {
            Ok(result) => Self::output(crate::engine2::render_result(&result, "source", None)),
            Err(error) => Self::error(error),
        }
    }

    #[tool(
        name = "carve_render",
        title = "Render Carve",
        description = "Render Carve to HTML, Markdown, plain text, or ANSI terminal text, with loss reporting.", output_schema = rmcp::handler::server::tool::schema_for_type::<RenderOutputSchema>(),
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    fn render(&self, Parameters(input): Parameters<RenderInput>) -> CallToolResult {
        if let Err(error) = Self::checked(&input.source) {
            return Self::error(error);
        }
        let target = match input.target {
            RenderTarget::Html => "html",
            RenderTarget::Markdown => "markdown",
            RenderTarget::Plain => "plain",
            RenderTarget::Ansi => "ansi",
        };
        if input.preset == RenderPreset::StaticHtml && target != "html" {
            return Self::error("The static-html preset is only valid for the HTML target.");
        }
        let mut options =
            json!({"strictLosses":input.strict_losses,"rawHtml":input.allow_raw_html});
        if let Some(heading_ids) = input.heading_ids.as_deref() {
            options["headingIds"] = json!(heading_ids);
        } else if input.preset == RenderPreset::Portable {
            options["headingIds"] = json!("ascii-lower");
        }
        if input.preset == RenderPreset::StaticHtml {
            options["mode"] = json!("static");
        }
        if let Some(typography) = input.smart_typography {
            options["smartTypography"] = json!(typography);
        }
        let names: Vec<&str> = input
            .extensions
            .iter()
            .map(|extension| match extension {
                ExtensionName::Tabs => "carve.tabs",
                ExtensionName::Autolink => "carve.autolink",
                ExtensionName::SemanticSpans => "carve.semanticSpan",
                ExtensionName::Wikilinks => "carve.wiki",
            })
            .collect();
        options["extensions"] = json!(names);
        options["renderers"] = json!(
            names
                .iter()
                .map(|name| ((*name).to_string(), "standard"))
                .collect::<std::collections::BTreeMap<_, _>>()
        );
        let result = if let Some(index) = input.include_root_index {
            let Some(workspace) = self.workspace.as_ref() else {
                return Self::error(
                    "Include expansion needs a configured workspace root. Start carve-mcp with --root.",
                );
            };
            let (root, path) = match workspace.include_scope(index, input.source_path.as_deref()) {
                Ok(scope) => scope,
                Err(error) => return Self::error(error),
            };
            crate::engine2::parse_included(
                &input.source,
                &root,
                index,
                path.as_deref(),
                &names,
                &options,
            )
            .and_then(|included| {
                included
                    .render(target)
                    .map(|result| (result, Some(included.report)))
            })
        } else {
            if input.source_path.is_some() {
                return Self::error(
                    "sourcePath requires includeRootIndex; without a root, includes stay literal.",
                );
            }
            let result = if target == "html" {
                crate::engine2::render(&input.source, options.clone())
            } else {
                crate::engine2::parse_with_options(&input.source, false, json!({"extensions":names}))
                    .and_then(|tree| crate::engine2::write(tree, target,
                        json!({"strictLosses":input.strict_losses,
                            "smartTypography":options["smartTypography"].as_bool().unwrap_or(true)})))
            };
            result.map(|result| (result, None))
        };
        match result {
            Ok((result, report)) => {
                let field = if target == "html" { "html" } else { "output" };
                let mut output =
                    crate::engine2::render_result(&result, field, input.max_render_losses);
                if !input.sanitize_urls {
                    if let Some(losses) = output["losses"].as_array_mut() {
                        losses.retain(|loss| loss["code"] != "destination-denied");
                        output["totalLosses"] = json!(losses.len());
                    }
                }
                if let Some(report) = report {
                    output["includes"] = report;
                }
                Self::output(output)
            }
            Err(error) => Self::error(error),
        }
    }

    #[tool(
        name = "carve_check_targets",
        title = "Check Carve publishing targets",
        description = "Compare one Carve document across HTML, Markdown, plain text, ANSI, GitHub, WordPress, and PDF-stage profiles, returning target-specific warnings, losses, and fallbacks.", output_schema = rmcp::handler::server::tool::schema_for_type::<CompatibilityOutputSchema>(),
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    fn check_targets(&self, Parameters(input): Parameters<CompatibilityInput>) -> CallToolResult {
        if let Err(error) = Self::checked(&input.source) {
            return Self::error(error);
        }
        if input.targets.is_empty() || input.targets.len() > 7 {
            return Self::error("targets must contain between 1 and 7 items.");
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut results = Vec::new();
        for target in input.targets {
            let (name, render_target, platforms, note) = match target {
                CompatibilityTarget::Html => ("html", "html", vec![], "Generic sanitized HTML."),
                CompatibilityTarget::Markdown => {
                    ("markdown", "markdown", vec![], "Portable Markdown output.")
                }
                CompatibilityTarget::Plain => ("plain", "plain", vec![], "Plain-text projection."),
                CompatibilityTarget::Ansi => {
                    ("ansi", "ansi", vec![], "Terminal-oriented ANSI text.")
                }
                CompatibilityTarget::Github => (
                    "github",
                    "markdown",
                    vec!["github"],
                    "Markdown plus GitHub relinking diagnostics.",
                ),
                CompatibilityTarget::Wordpress => (
                    "wordpress",
                    "html",
                    vec![],
                    "Sanitized HTML suitable for the WordPress integration; host extensions remain host-dependent.",
                ),
                CompatibilityTarget::Pdf => (
                    "pdf",
                    "html",
                    vec![],
                    "HTML-stage compatibility for a print/PDF pipeline; pagination and fonts remain renderer-dependent.",
                ),
            };
            if !seen.insert(name) {
                continue;
            }
            let warnings =
                match crate::engine2::lint_warnings(&input.source, &platforms, None, false) {
                    Ok(warnings) => warnings,
                    Err(error) => return Self::error(error),
                };
            let rendered = match crate::engine2::render_source(&input.source, render_target) {
                Ok(rendered) => rendered,
                Err(error) => return Self::error(error),
            };
            let losses = rendered["losses"].clone();
            let loss_count = rendered["totalLosses"].as_u64().unwrap_or(0);
            let status = if loss_count > 0 {
                "lossy"
            } else if !warnings.is_empty() {
                "warning"
            } else {
                "compatible"
            };
            let mut suggestions = Vec::new();
            if loss_count > 0 {
                suggestions.push(
                    "Inspect the reported render losses and choose a target-specific fallback.",
                );
            }
            if !warnings.is_empty() {
                suggestions.push(if name == "github" {
                    "Resolve the target-specific lint warnings before publishing."
                } else {
                    "Resolve the general lint warnings before publishing."
                });
            }
            results.push(json!({"target":name,"renderTarget":render_target,"status":status,
                "note":note,"assessmentScope":{"renderLosses":"Only events in the engine render-loss channel.",
                    "finalArtifact":if name == "pdf" { "Not assessed: HTML stage only." } else { "Host behavior is not assessed." }},
                "warningCount":warnings.len(),"warnings":warnings,"lossCount":loss_count,"losses":losses,
                "lossesTruncated":rendered["truncated"],"suggestions":suggestions}));
        }
        let count = |status| {
            results
                .iter()
                .filter(|result| result["status"] == status)
                .count()
        };
        Self::output(
            json!({"receiptVersion":2,"source":{"format":"carve","sha256":sha256_text(&input.source)},
            "versions":{"engine":format!("{} (Carve 0.2, AST 2.0)", carve2::api::VERSION),
                "mcp":env!("CARGO_PKG_VERSION")},
            "compatible":results.iter().all(|result| result["status"] == "compatible"),
            "targetCount":results.len(),
            "summary":{"compatible":count("compatible"),"warning":count("warning"),
                "lossy":count("lossy"),"unavailable":count("unavailable")},
            "targets":results}),
        )
    }

    #[tool(
        name = "carve_parse",
        title = "Parse Carve",
        description = "Parse and resolve Carve into its position-aware interchange AST.", output_schema = rmcp::handler::server::tool::schema_for_type::<ParseOutputSchema>(),
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    fn parse(&self, Parameters(input): Parameters<ParseInput>) -> CallToolResult {
        if let Err(error) = Self::checked(&input.source) {
            return Self::error(error);
        }
        let (mut value, report) = if let Some(index) = input.include_root_index {
            let Some(workspace) = self.workspace.as_ref() else {
                return Self::error(
                    "Include expansion needs a configured workspace root. Start carve-mcp with --root.",
                );
            };
            let (root, path) = match workspace.include_scope(index, input.source_path.as_deref()) {
                Ok(scope) => scope,
                Err(error) => return Self::error(error),
            };
            let included = match crate::engine2::parse_included(
                &input.source,
                &root,
                index,
                path.as_deref(),
                &[],
                &json!({}),
            ) {
                Ok(included) => included,
                Err(error) => return Self::error(error),
            };
            let encoded = carve2::api::encode_tree_with(&included.tree, {
                let mut options = carve2::api::EncodeOptions::default();
                options.positions = input.positions;
                options
            });
            let tree = match json_value(&encoded) {
                Ok(value) => value,
                Err(error) => return Self::error(format!("AST serialization failed: {error}")),
            };
            (tree, Some(included.report))
        } else {
            if input.source_path.is_some() {
                return Self::error(
                    "sourcePath requires includeRootIndex; without a root, includes stay literal.",
                );
            }
            match crate::engine2::parse(&input.source, input.positions) {
                Ok(tree) => (tree, None),
                Err(error) => return Self::error(error),
            }
        };
        if let Some(report) = report {
            value["includes"] = report;
        }
        let bytes = value.to_string().len();
        if bytes > MAX_PARSE_OUTPUT_BYTES {
            return Self::error(format!(
                "carve_parse result is {bytes} bytes; the limit is {MAX_PARSE_OUTPUT_BYTES} bytes. Pass positions: false or parse a smaller document."
            ));
        }
        Self::output(value)
    }

    #[tool(
        name = "carve_create_ast_patch",
        title = "Create structured AST patch",
        description = "Compare two PART 12 Carve ASTs and return position-independent add, replace, and remove operations.", output_schema = rmcp::handler::server::tool::schema_for_type::<AstPatchCreateOutputSchema>(),
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    fn create_ast_patch(
        &self,
        Parameters(input): Parameters<AstPatchCreateInput>,
    ) -> CallToolResult {
        match crate::engine2::create_patch(&input.before, &input.after) {
            Ok(value) => Self::output(value),
            Err(error) => Self::error(error),
        }
    }

    #[tool(
        name = "carve_apply_ast_patch",
        title = "Apply structured AST patch",
        description = "Validate and apply structured operations to a PART 12 Carve AST, returning the patched AST and canonical Carve source.", output_schema = rmcp::handler::server::tool::schema_for_type::<AstPatchApplyOutputSchema>(),
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    fn apply_ast_patch(&self, Parameters(input): Parameters<AstPatchApplyInput>) -> CallToolResult {
        match crate::engine2::apply_patch(&input.ast, &input.operations) {
            Ok(value) => Self::output(value),
            Err(error) => Self::error(error),
        }
    }

    #[tool(
        name = "carve_select_ast_nodes",
        title = "Find AST nodes by semantic selector",
        description = "Resolve an element ID on any node, a heading ID, footnote label, node type, or current AST path to reviewable PART 12 AST paths without silently choosing among multiple matches.", output_schema = rmcp::handler::server::tool::schema_for_type::<AstSelectionOutputSchema>(),
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    fn select_ast_nodes(&self, Parameters(input): Parameters<AstSelectInput>) -> CallToolResult {
        if input.selector.value.is_empty() {
            return Self::error("Selector value must not be empty.");
        }
        let selector_maximum = if matches!(input.selector.kind, AstSelectorKind::AstPath) {
            4096
        } else {
            256
        };
        if input.selector.value.chars().count() > selector_maximum {
            return Self::error(format!(
                "Selector value may contain at most {selector_maximum} characters."
            ));
        }
        let ast_json = match serde_json::to_string(&input.ast) {
            Ok(value) if value.len() <= MAX_SOURCE_BYTES => value,
            Ok(value) => {
                return Self::error(format!(
                    "AST is {} bytes; the limit is {MAX_SOURCE_BYTES} bytes.",
                    value.len()
                ));
            }
            Err(error) => return Self::error(format!("AST must be JSON-serializable: {error}")),
        };
        if let Err(error) = carve2::api::decode_tree(&ast_json) {
            return Self::error(error.to_string());
        }
        let selected = ast_nodes(&input.ast)
            .into_iter()
            .filter(|(path, node)| selector_matches(path, node, &input.selector))
            .collect::<Vec<_>>();
        let match_count = selected.len();
        let matches = selected
            .into_iter()
            .take(MAX_AST_SELECTOR_MATCHES)
            .map(|(path, node)| {
                let full_preview = human_text(&node_text(&Value::Object(node.clone())), 121);
                let preview_truncated = full_preview.chars().count() > 120;
                let preview = full_preview.chars().take(120).collect();
                AstSelectorMatchOutputSchema {
                    path,
                    r#type: node
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .into(),
                    identity: node_identity(node)
                        .or_else(|| attribute_id(node))
                        .map(|value| human_text(value, 80))
                        .filter(|value| !value.is_empty()),
                    preview,
                    preview_truncated,
                }
            })
            .collect::<Vec<_>>();
        let value = json!({"selector": input.selector, "matchCount": match_count, "matches": matches, "truncated": match_count > MAX_AST_SELECTOR_MATCHES});
        match serde_json::to_vec(&value) {
            Ok(bytes) if bytes.len() <= MAX_SOURCE_BYTES => Self::output(value),
            Ok(bytes) => Self::error(format!(
                "AST selector result is {} bytes; the limit is {MAX_SOURCE_BYTES} bytes.",
                bytes.len()
            )),
            Err(error) => Self::error(format!("AST selector result serialization failed: {error}")),
        }
    }

    #[tool(
        name = "carve_get_block",
        title = "Get Carve source blocks",
        description = "Return the exact source text of the nodes a selector matches, or a heading's section, with UTF-8 byte offsets and the source sha256. No AST unless includeAst.", output_schema = rmcp::handler::server::tool::schema_for_type::<BlockOutputSchema>(),
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    fn get_block(&self, Parameters(input): Parameters<GetBlockInput>) -> CallToolResult {
        let document = match self.document_source(DocumentRequest {
            source: input.source.as_deref(),
            root_index: input.root_index,
            path: input.path.as_deref(),
        }) {
            Ok(document) => document,
            Err(error) => return Self::error(error),
        };
        if let Err(error) = Self::checked(&document.source) {
            return Self::error(error);
        }
        match get_blocks(
            &document.source,
            &input.selector,
            input.scope,
            input.include_ast,
            Some(&document.sha256),
        ) {
            Ok(value) => Self::output(value),
            Err(error) => Self::error(error),
        }
    }

    #[tool(
        name = "carve_replace_source",
        title = "Replace Carve source of one node",
        description = "Splice Carve text over the exact source bytes of one selected node or heading section, leaving every other byte untouched. Refuses if the node kind changes, the rest of the document parses differently, or new lint findings appear. Returns forward and undo patches.", output_schema = rmcp::handler::server::tool::schema_for_type::<SourceReplaceOutputSchema>(),
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    fn replace_source(&self, Parameters(input): Parameters<ReplaceSourceInput>) -> CallToolResult {
        let document = match self.document_source(DocumentRequest {
            source: input.source.as_deref(),
            root_index: input.root_index,
            path: input.path.as_deref(),
        }) {
            Ok(document) => document,
            Err(error) => return Self::error(error),
        };
        let write = !input.dry_run;
        if write && !document.from_file {
            return Self::error("dryRun: false requires rootIndex and path.");
        }
        if write && input.expected_sha256.is_none() {
            return Self::error("expectedSha256 is required when dryRun is false.");
        }
        if let Err(error) = Self::checked(&document.source) {
            return Self::error(error);
        }
        let replacement = match replace_source(
            &document.source,
            ReplaceRequest {
                selector: &input.selector,
                text: &input.text,
                scope: input.scope,
                expected_sha256: input.expected_sha256.as_deref(),
                sha256: &document.sha256,
                include_source: input.include_source,
            },
        ) {
            Ok(replacement) => replacement,
            Err(EditFailure::Error(error)) => return Self::error(error),
            Err(EditFailure::Refusal(message, details)) => {
                let mut value = json!({"error": message});
                if let (Some(target), Value::Object(details)) = (value.as_object_mut(), details) {
                    target.extend(details);
                }
                return CallToolResult::error(vec![ContentBlock::text(
                    serde_json::to_string_pretty(&value).expect("JSON values always serialize"),
                )]);
            }
        };
        let mut output = replacement.output;
        if write {
            let written = self.workspace.as_ref().map_or_else(
                || Err("No workspace roots are configured.".to_owned()),
                |workspace| {
                    workspace.write(
                        input.root_index.unwrap_or_default(),
                        input.path.as_deref().unwrap_or_default(),
                        &replacement.result,
                        Some(&document.sha256),
                        false,
                    )
                },
            );
            match written {
                Ok(value) => output["write"] = value,
                Err(error) => return Self::error(error),
            }
        }
        Self::output(output)
    }

    #[tool(
        name = "carve_plan_ast_edit",
        title = "Plan a semantic AST edit",
        description = "Plan one or more atomic semantic AST edits and return a human-readable, reversible, stale-guarded source patch without writing the document.", output_schema = rmcp::handler::server::tool::schema_for_type::<SemanticAstEditPlanOutputSchema>(),
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    fn plan_ast_edit(
        &self,
        Parameters(input): Parameters<SemanticAstEditPlanInput>,
    ) -> CallToolResult {
        let document = match self.document_source(DocumentRequest {
            source: input.source.as_deref(),
            root_index: input.root_index,
            path: input.path.as_deref(),
        }) {
            Ok(document) => document,
            Err(error) => return Self::error(error),
        };
        let source = document.source.as_str();
        if let Err(error) = Self::checked(source) {
            return Self::error(error);
        }
        if input.then.len() > MAX_SEMANTIC_EDIT_STEPS - 1 {
            return Self::error(format!(
                "Semantic edit plan may contain at most {MAX_SEMANTIC_EDIT_STEPS} steps."
            ));
        }
        let before = match crate::engine2::parse(source, false) {
            Ok(value) => value,
            Err(error) => return Self::error(error),
        };
        let requests = std::iter::once(SemanticAstEditStepInput {
            selector: input.selector.clone(),
            edit: input.edit.clone(),
        })
        .chain(input.then.iter().cloned())
        .collect::<Vec<_>>();
        match serde_json::to_vec(&requests) {
            Ok(bytes) if bytes.len() <= MAX_SOURCE_BYTES => {}
            Ok(bytes) => {
                return Self::error(format!(
                    "Semantic edit steps is {} bytes; the limit is {MAX_SOURCE_BYTES} bytes.",
                    bytes.len()
                ));
            }
            Err(error) => {
                return Self::error(format!("Semantic edit steps serialization failed: {error}"));
            }
        }
        let mut resolved = Vec::with_capacity(requests.len());
        for (index, request) in requests.into_iter().enumerate() {
            if let Err(error) = validate_semantic_edit_shape(&request.edit) {
                return Self::error(error);
            }
            if request.selector.value.is_empty() {
                return Self::error("Selector value must not be empty.");
            }
            let selector_maximum = if matches!(request.selector.kind, AstSelectorKind::AstPath) {
                4096
            } else {
                256
            };
            if request.selector.value.chars().count() > selector_maximum {
                return Self::error(format!(
                    "Selector value may contain at most {selector_maximum} characters."
                ));
            }
            let matches = ast_nodes(&before)
                .into_iter()
                .filter(|(path, node)| selector_matches(path, node, &request.selector))
                .map(|(path, node)| (path, node.clone()))
                .collect::<Vec<_>>();
            let label = if input.then.is_empty() {
                "Semantic selector".into()
            } else {
                format!("Semantic edit step {}", index + 1)
            };
            if matches.is_empty() {
                return Self::error(format!("{label} did not match any AST node."));
            }
            if matches.len() > 1 {
                return Self::error(format!(
                    "{label} matched {} AST nodes; refine it before editing.",
                    matches.len()
                ));
            }
            let (path, node) = matches.into_iter().next().unwrap();
            resolved.push((request.selector, request.edit, path, node));
        }
        for left in 0..resolved.len() {
            for right in left + 1..resolved.len() {
                if ast_paths_overlap(&resolved[left].2, &resolved[right].2) {
                    return Self::error(format!(
                        "Semantic edit steps {} and {} target overlapping AST nodes.",
                        left + 1,
                        right + 1
                    ));
                }
            }
        }
        let mut after = before.clone();
        let mut order = (0..resolved.len()).collect::<Vec<_>>();
        order.sort_by(|left, right| {
            let left_structural = semantic_edit_is_structural(&resolved[*left].1);
            let right_structural = semantic_edit_is_structural(&resolved[*right].1);
            match (left_structural, right_structural) {
                (false, true) => std::cmp::Ordering::Less,
                (true, false) => std::cmp::Ordering::Greater,
                (false, false) => left.cmp(right),
                (true, true) => compare_structural_paths(&resolved[*left].2, &resolved[*right].2),
            }
        });
        for index in order {
            if let Err(error) =
                apply_semantic_ast_edit(&mut after, &resolved[index].2, &resolved[index].1)
            {
                return Self::error(error);
            }
        }
        if let Err(error) = validate_no_new_heading_id_collisions(&before, &after) {
            return Self::error(error);
        }
        if semantic_ast_equal(&before, &after) {
            return Self::error("The requested semantic edit would not change the document.");
        }
        for (_, _, _, matched_node) in resolved.iter().filter(|(_, edit, _, node)| {
            matches!(edit.kind, SemanticAstEditKind::DeleteNode)
                && node.get("type").and_then(Value::as_str) == Some("footnote")
        }) {
            let label = node_identity(matched_node);
            let referenced = ast_nodes(&after).into_iter().any(|(_, node)| {
                node.get("type").and_then(Value::as_str) == Some("footnote_ref")
                    && node.get("key").and_then(Value::as_str) == label
            });
            if referenced {
                return Self::error(format!(
                    "Cannot delete footnote “{}” while references remain.",
                    human_text(label.unwrap_or(""), 80)
                ));
            }
        }
        let semantic_after = semantic_ast(&after, true);
        if semantic_after.to_string().len() > MAX_SOURCE_BYTES {
            return Self::error(format!(
                "Edited AST is {} bytes; the limit is {MAX_SOURCE_BYTES} bytes.",
                semantic_after.to_string().len()
            ));
        }
        let written = match crate::engine2::write(semantic_after, "carve", json!({})) {
            Ok(value) => value,
            Err(error) => return Self::error(error),
        };
        let rendered = match written["output"].as_str() {
            Some(value) => value.to_string(),
            None => return Self::error("Carve writer returned no source"),
        };
        let canonical_after = match crate::engine2::parse(&rendered, false) {
            Ok(value) => value,
            Err(error) => return Self::error(error),
        };
        let patch = match crate::engine2::reversible_patch(&before, &canonical_after) {
            Ok(value) => value,
            Err(error) => return Self::error(error),
        };
        if patch["forward"].as_array().is_none_or(Vec::is_empty) {
            return Self::error("The requested semantic edit would not change the document.");
        }
        let forward = patch["forward"].as_array().unwrap();
        let applied = match crate::engine2::apply_patch(&before, forward) {
            Ok(value) => value,
            Err(error) => return Self::error(error),
        };
        if applied["source"] != rendered {
            return Self::error("Semantic edit source did not match its AST patch.");
        }
        let inverse = patch["inverse"].as_array().unwrap();
        if let Err(error) = crate::engine2::apply_patch(&canonical_after, inverse) {
            return Self::error(format!("Semantic edit source is not reversible: {error}"));
        }
        let steps = resolved
            .iter()
            .map(|(selector, edit, path, node)| {
                json!({
                    "selector": selector,
                    "edit": {"kind": edit.kind},
                    "match": ast_match(path.clone(), node),
                    "notices": semantic_edit_notices(node, edit),
                })
            })
            .collect::<Vec<_>>();
        let mut notices = Vec::new();
        for notice in steps
            .iter()
            .filter_map(|step| step.get("notices").and_then(Value::as_array))
            .flatten()
            .filter_map(Value::as_str)
        {
            if !notices.iter().any(|existing| existing == notice) {
                notices.push(notice.to_owned());
            }
        }
        let match_value = steps[0]["match"].clone();
        let reversible_patch = patch;
        let value = json!({
            "selector": input.selector,
            "edit": {"kind": input.edit.kind},
            "match": match_value,
            "notices": notices,
            "editCount": steps.len(),
            "steps": steps,
            "reversiblePatch": reversible_patch,
            "sourcePatch": source_patch_with_kind(
                source,
                &rendered,
                SourceEditKindOutputSchema::Refactor,
                "semantic-ast-edit",
            ),
        });
        let mut value = value;
        if document.from_file {
            value["sha256"] = json!(document.sha256);
        }
        match serde_json::to_vec(&value) {
            Ok(bytes) if bytes.len() <= MAX_SOURCE_BYTES => Self::output(value),
            Ok(bytes) => Self::error(format!(
                "Semantic edit plan is {} bytes; the limit is {MAX_SOURCE_BYTES} bytes.",
                bytes.len()
            )),
            Err(error) => Self::error(format!("Semantic edit plan serialization failed: {error}")),
        }
    }

    #[tool(
        name = "carve_create_reversible_ast_patch",
        title = "Create reversible AST patch",
        description = "Compare two PART 12 ASTs and return forward and inverse operations with semantic stale-edit fingerprints.", output_schema = rmcp::handler::server::tool::schema_for_type::<ReversibleAstPatchOutputSchema>(),
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    fn create_reversible_ast_patch(
        &self,
        Parameters(input): Parameters<AstPatchCreateInput>,
    ) -> CallToolResult {
        match crate::engine2::reversible_patch(&input.before, &input.after) {
            Ok(value) => Self::output(value),
            Err(error) => Self::error(error),
        }
    }

    #[tool(
        name = "carve_apply_reversible_ast_patch",
        title = "Preview reversible AST patch as source edits",
        description = "Verify a reversible AST patch against source, apply or undo it, and return a minimal stale-guarded UTF-8 source edit without writing files.", output_schema = rmcp::handler::server::tool::schema_for_type::<ReversibleAstPatchApplyOutputSchema>(),
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    fn apply_reversible_ast_patch(
        &self,
        Parameters(input): Parameters<ReversibleAstPatchApplyInput>,
    ) -> CallToolResult {
        let document = match self.document_source(DocumentRequest {
            source: input.source.as_deref(),
            root_index: input.root_index,
            path: input.path.as_deref(),
        }) {
            Ok(value) => value,
            Err(error) => return Self::error(error),
        };
        let source = document.source.as_str();
        if let Err(error) = Self::checked(source) {
            return Self::error(error);
        }
        if input.patch.version != 1 {
            return Self::error("Unsupported reversible patch version.");
        }
        for operations in [&input.patch.forward, &input.patch.inverse] {
            if operations.len() > MAX_AST_PATCH_OPERATIONS {
                return Self::error(format!(
                    "Patch has {} operations; the limit is {MAX_AST_PATCH_OPERATIONS}.",
                    operations.len()
                ));
            }
        }
        let patch_bytes = serde_json::to_vec(&input.patch)
            .map(|bytes| bytes.len())
            .unwrap_or(MAX_SOURCE_BYTES + 1);
        if patch_bytes > MAX_SOURCE_BYTES {
            return Self::error(format!(
                "Reversible patch is {patch_bytes} bytes; the limit is {MAX_SOURCE_BYTES} bytes."
            ));
        }
        let fingerprint_valid = |value: &str| {
            value.len() == 24
                && value.starts_with("fnv1a64:")
                && value[8..]
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        };
        if !fingerprint_valid(&input.patch.before_fingerprint)
            || !fingerprint_valid(&input.patch.after_fingerprint)
        {
            return Self::error("Reversible patch requires valid before and after fingerprints.");
        }
        let ast = match crate::engine2::parse(source, false) {
            Ok(ast) => ast,
            Err(error) => return Self::error(error),
        };
        let expected = if input.inverse {
            &input.patch.after_fingerprint
        } else {
            &input.patch.before_fingerprint
        };
        if crate::ast_patch2::fingerprint(&ast) != *expected {
            return Self::error("patch precondition does not match the document");
        }
        let operations = if input.inverse {
            &input.patch.inverse
        } else {
            &input.patch.forward
        };
        let applied = match crate::engine2::apply_patch(&ast, operations) {
            Ok(value) => value,
            Err(error) => return Self::error(error),
        };
        let after = &applied["ast"];
        let expected_result = if input.inverse {
            &input.patch.before_fingerprint
        } else {
            &input.patch.after_fingerprint
        };
        if crate::ast_patch2::fingerprint(after) != *expected_result {
            return Self::error("patch postcondition does not match the document");
        }
        let reverse = if input.inverse {
            &input.patch.forward
        } else {
            &input.patch.inverse
        };
        match crate::engine2::apply_patch(after, reverse) {
            Ok(restored) if crate::ast_patch2::fingerprint(&restored["ast"]) == *expected => {}
            Ok(_) => return Self::error("patch reverse direction does not restore the document"),
            Err(error) => return Self::error(error),
        }
        let output_source = applied["source"].as_str().unwrap_or_default();
        let direction = if input.inverse { "inverse" } else { "forward" };
        let code = if input.inverse {
            "revert-structured-ast-patch"
        } else {
            "apply-structured-ast-patch"
        };
        let source_patch = source_patch_with_kind(
            source,
            output_source,
            SourceEditKindOutputSchema::Refactor,
            code,
        );
        let mut value =
            json!({"direction":direction,"source":output_source,"sourcePatch":source_patch});
        if input.include_ast {
            value["ast"] = after.clone();
        }
        if document.from_file {
            value["sha256"] = json!(document.sha256);
        }
        Self::output(value)
    }

    #[tool(
        name = "carve_migrate",
        title = "Migrate to Carve",
        description = "Migrate HTML, Markdown, Djot, or BBCode source to Carve with version 2 fidelity diagnostics.", output_schema = rmcp::handler::server::tool::schema_for_type::<MigrateOutputSchema>(),
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    fn migrate(&self, Parameters(input): Parameters<MigrateInput>) -> CallToolResult {
        if let Err(error) = Self::checked(&input.source) {
            return Self::error(error);
        }
        let from = match input.format {
            SourceFormat::Html => "html",
            SourceFormat::Markdown => "markdown",
            SourceFormat::Gfm => "gfm",
            SourceFormat::Djot => "djot",
            SourceFormat::Bbcode => {
                return Self::error(
                    "BBCode import is outside the Carve 0.2 specification (C2-T-003) and is unavailable in the Rust engine.",
                );
            }
        };
        match crate::engine2::migration(&input.source, from) {
            Ok(result) => Self::output(result),
            Err(error) => Self::error(error),
        }
    }

    #[tool(
        name = "carve_upgrade",
        title = "Upgrade Carve 0.1 to 0.2",
        description = "Rewrite Carve 0.1 source as 0.2. writable is false when a person must review records.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    fn upgrade(&self, Parameters(input): Parameters<UpgradeInput>) -> CallToolResult {
        if let Err(error) = Self::checked(&input.source) {
            return Self::error(error);
        }
        match crate::upgrade::upgrade(&input.source) {
            Ok(value) => Self::output(value),
            Err(error) => Self::error(error),
        }
    }
}

#[tool_handler(router = self.tools)]
impl ServerHandler for CarveServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_completions()
                .enable_prompts()
                .build(),
        )
            .with_server_info(Implementation::new("carve-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Parse, lint, format, render, and migrate Carve documents, with authoring and rule guidance.",
            )
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult::with_all_items(
            writer_prompts()
                .into_iter()
                .map(|(name, title, description, _)| {
                    Prompt::new(name, Some(description), None).with_title(title)
                })
                .collect(),
        ))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        let (_, _, description, text) = writer_prompts()
            .into_iter()
            .find(|(name, _, _, _)| *name == request.name)
            .ok_or_else(|| {
                ErrorData::invalid_params(format!("Unknown Carve prompt: {}", request.name), None)
            })?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(description)
                .into(),
        )
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(vec![
            Resource::new("carve://guide", "carve-authoring-guide")
                .with_title("Carve authoring quick start")
                .with_description("Concise, human-facing guidance for common Carve writing tasks.")
                .with_mime_type("text/markdown"),
            Resource::new("carve://rules", "carve-rule-index")
                .with_title("Normative Carve rule index")
                .with_description("The Carve 0.2 clause documents and the clause lookup resource.")
                .with_mime_type("text/markdown"),
            Resource::new("carve://spec", "carve-spec-index")
                .with_title("Carve 0.2 specification")
                .with_description("Index of the vendored Carve 0.2 specification documents.")
                .with_mime_type("text/markdown"),
            Resource::new("carve://upgrade-map", "carve-upgrade-map")
                .with_title("Carve 0.1 to 0.2 upgrade map")
                .with_description("Every source and tree change between Carve 0.1 and 0.2.")
                .with_mime_type("text/markdown"),
        ]))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult::with_all_items(vec![
            ResourceTemplate::new("carve://rules/{ruleId}", "carve-rule")
                .with_title("Carve rule")
                .with_description("One normative Carve 0.2 clause selected by its C2-* ID.")
                .with_mime_type("text/markdown"),
            ResourceTemplate::new("carve://spec/{document}", "carve-spec")
                .with_title("Carve 0.2 specification document")
                .with_description("One document of the Carve 0.2 specification, such as syntax-blocks or UPGRADING.")
                .with_mime_type("text/markdown"),
            ResourceTemplate::new("carve://upgrade-map/{entryId}", "carve-upgrade-entry")
                .with_title("Carve upgrade map entry")
                .with_description("The 0.1 and 0.2 spelling of one upgrade map entry.")
                .with_mime_type("text/markdown"),
            ResourceTemplate::new("carve://lint-rules/{ruleName}", "carve-lint-rule")
                .with_title("Carve lint diagnostic")
                .with_description(
                    "An author-facing explanation selected by the stable diagnostic name returned by carve_lint.",
                )
                .with_mime_type("text/markdown"),
        ]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let text = match request.uri.as_str() {
            "carve://guide" | "carve://rules" | "carve://spec" | "carve://upgrade-map" => {
                resources::read(&request.uri)
            }
            uri if uri.starts_with("carve://rules/")
                || uri.starts_with("carve://spec/")
                || uri.starts_with("carve://upgrade-map/")
                || uri.starts_with("carve://lint-rules/") =>
            {
                resources::read(uri)
            }
            _ => None,
        };
        let text = text.ok_or_else(|| {
            let message = if let Some(value) = request.uri.strip_prefix("carve://rules/") {
                format!(
                    "Unknown Carve rule ID: {}",
                    value.chars().take(100).collect::<String>()
                )
            } else if let Some(value) = request.uri.strip_prefix("carve://lint-rules/") {
                format!(
                    "Unknown Carve lint rule: {}",
                    value.chars().take(100).collect::<String>()
                )
            } else if let Some(value) = request.uri.strip_prefix("carve://spec/") {
                format!(
                    "Unknown Carve specification document: {}",
                    value.chars().take(100).collect::<String>()
                )
            } else if let Some(value) = request.uri.strip_prefix("carve://upgrade-map/") {
                format!(
                    "Unknown Carve upgrade entry: {}",
                    value.chars().take(100).collect::<String>()
                )
            } else {
                format!("Resource not found: {}", request.uri)
            };
            ErrorData::invalid_params(message, None)
        })?;
        Ok(ReadResourceResult::new(vec![ResourceContents::text(text, request.uri)]).into())
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, ErrorData> {
        let value = request.argument.value;
        let values = match (
            request.r#ref.as_resource_uri(),
            request.argument.name.as_str(),
        ) {
            (Some("carve://rules/{ruleId}"), "ruleId") => resources::rule_ids()
                .into_iter()
                .filter(|id| id.starts_with(&value.to_uppercase()))
                .map(str::to_owned)
                .take(CompletionInfo::MAX_VALUES)
                .collect(),
            (Some("carve://spec/{document}"), "document") => resources::spec_document_names()
                .filter(|name| name.starts_with(&value))
                .map(str::to_owned)
                .take(CompletionInfo::MAX_VALUES)
                .collect(),
            (Some("carve://upgrade-map/{entryId}"), "entryId") => resources::upgrade_entry_ids()
                .filter(|id| id.starts_with(&value.to_uppercase()))
                .map(str::to_owned)
                .take(CompletionInfo::MAX_VALUES)
                .collect(),
            (Some("carve://lint-rules/{ruleName}"), "ruleName") => resources::lint_rule_names()
                .filter(|name| name.starts_with(&value.to_lowercase()))
                .map(str::to_owned)
                .take(CompletionInfo::MAX_VALUES)
                .collect(),
            _ => Vec::new(),
        };
        Ok(CompleteResult::new(
            CompletionInfo::with_all_values(values)
                .expect("completion results are limited to the protocol maximum"),
        ))
    }
}

#[cfg(test)]
mod tests {

    fn migrate_markdown_dialect_ok(
        source: &str,
        dialect: Option<&MarkdownDialect>,
    ) -> carve::MigrationResult {
        migrate_markdown_dialect(source, dialect).expect("the writer accepts the import")
    }

    #[test]
    fn markdown_deeper_than_the_writer_ceiling_is_an_error_not_a_panic() {
        // A large stack: an unoptimized build recurses deeper per level than the ceiling allows for.
        let result = std::thread::Builder::new()
            .stack_size(256 * 1024 * 1024)
            .spawn(|| migrate_markdown_dialect(&format!("{} x\n", ">".repeat(1000)), None))
            .unwrap()
            .join()
            .unwrap();
        assert!(result.unwrap_err().contains("deeper than its ceiling"));
    }

    #[test]
    fn a_refused_markdown_tree_is_an_error_not_a_panic() {
        let result = migrate_markdown_dialect_with("text", None, |_| {
            Err::<carve::MigrationResult, _>("cannot spell code")
        });
        assert_eq!(
            result.unwrap_err(),
            "Markdown migration failed: the Carve writer refused the imported tree (cannot spell code)."
        );
    }
    use super::*;

    #[test]
    fn unsupported_strict_workspace_review_is_rejected() {
        assert!(
            serde_json::from_value::<WorkspaceReviewInput>(json!({
                "rootIndex": 0,
                "strict": true
            }))
            .is_err()
        );
    }
    use carve::Profile;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// An explicitly set `LinkPolicy::default()` removed the element and never
    /// reached the render-loss collector, where the implicit default blanks the
    /// destination and reports it. The two look identical from the policy, so
    /// this pins the behavior rather than the spelling (carve-mcp#76).
    #[test]
    fn a_denied_destination_is_blanked_and_reported() {
        let options = Options::default()
            .with_raw_html(false)
            .with_positions(true)
            .with_profile(Profile::full());
        let report = with_render_loss_report(
            CarveRenderTarget::Html,
            CheckedRenderOptions::default(),
            || carve::try_to_html_with_options("[x](javascript:alert(1))\n", &options),
        )
        .unwrap();

        assert_eq!(report.value.unwrap(), "<p><a href=\"\">x</a></p>");
        assert_eq!(report.total_losses, 1);
        assert_eq!(report.losses[0].code, "destination-denied");
    }

    /// The published render-loss schema types `format` as a string and forbids
    /// it on this code outright, and types `pos` as an object, so a null on
    /// either fails a consumer validating the wire (carve-mcp#76).
    #[test]
    fn a_loss_row_omits_the_fields_it_does_not_carry() {
        let options = Options::default()
            .with_positions(true)
            .with_profile(Profile::full());
        let report = with_render_loss_report(
            CarveRenderTarget::Html,
            CheckedRenderOptions::default(),
            || carve::try_to_html_with_options("[x](javascript:alert(1))\n", &options),
        )
        .unwrap();
        let row = CarveServer::loss(report.losses.into_iter().next().unwrap());
        let fields = row.as_object().unwrap();

        assert!(
            !fields.contains_key("format"),
            "format is null or present: {row}"
        );
        assert!(fields.contains_key("pos"));
        assert!(
            fields.values().all(|value| !value.is_null()),
            "a null reached the wire: {row}"
        );
    }

    fn include_test_root() -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "carve-mcp-include-test-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        root
    }

    fn call<T: serde::de::DeserializeOwned>(input: Value) -> Parameters<T> {
        Parameters(serde_json::from_value(input).unwrap())
    }

    fn structured(result: &CallToolResult) -> Value {
        result.structured_content.clone().unwrap_or(Value::Null)
    }

    fn policy_root() -> (std::path::PathBuf, CarveServer, Workspace) {
        let root = include_test_root();
        for (path, content) in [
            (".env", "SECRET=env\n"),
            (".git/config", "SECRET=git\n"),
            ("node_modules/pkg/README.md", "SECRET=module\n"),
            ("vendor/lib/notes.md", "SECRET=vendor\n"),
            ("target/out.txt", "SECRET=target\n"),
            ("settings.json", "{\"SECRET\":\"json\"}\n"),
            ("parts/child.crv", "# Child\n"),
            ("shared/glossary.crv", "Glossary text.\n"),
            ("chapters/one.crv", "{{ ../shared/glossary.crv }}\n"),
        ] {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, content).unwrap();
        }
        std::fs::create_dir_all(root.join("docs")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../.env", root.join("docs/env.md")).unwrap();
        let workspace = Workspace::new(
            std::slice::from_ref(&root),
            true,
            crate::workspace::ReviewConfiguration::default(),
        )
        .unwrap();
        let server = CarveServer::with_workspace(Some(workspace.clone()));
        (root, server, workspace)
    }

    #[test]
    fn includes_follow_the_workspace_document_policy() {
        let (root, server, workspace) = policy_root();
        let mut paths = vec![
            ".env",
            ".git/config",
            "node_modules/pkg/README.md",
            "vendor/lib/notes.md",
            "target/out.txt",
            "settings.json",
        ];
        if cfg!(unix) {
            paths.push("docs/env.md");
        }
        for path in paths {
            let source = format!("{{{{ {path} }}}}\n");
            let rendered = server.render(call(
                json!({"source": source, "target": "plain", "includeRootIndex": 0}),
            ));
            let value = structured(&rendered);
            assert!(!value.to_string().contains("SECRET"), "{path}: {value}");
            assert!(
                value["includes"]["dependencies"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|dependency| dependency["resolved"] == json!(false)),
                "{path}: {value}"
            );
            let parsed = server.parse(call(json!({"source": source, "includeRootIndex": 0})));
            assert!(
                !structured(&parsed).to_string().contains("SECRET"),
                "{path}"
            );
            assert!(workspace.read(0, path).is_err(), "{path} is readable");
        }
        let rendered = server.render(call(
            json!({"source": "{{ chapters/one.crv }}\n", "target": "plain", "includeRootIndex": 0}),
        ));
        assert!(
            structured(&rendered)["value"]
                .as_str()
                .unwrap()
                .contains("Glossary text.")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn code_include_root() -> (std::path::PathBuf, CarveServer) {
        let root = include_test_root();
        for (path, content) in [
            (
                "src/server.js",
                "const hidden = 1;\n// #region start\nexport const shown = 2;\n// #endregion\n",
            ),
            ("node_modules/pkg/index.js", "SECRET=module\n"),
            (".env", "SECRET=env\n"),
            ("parts/child.crv", "\u{1F600} See [x][missing].\n"),
            ("parts/mixed.crv", "{{ ../src/server.js }}\n"),
        ] {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, content).unwrap();
        }
        let workspace = Workspace::new(
            std::slice::from_ref(&root),
            false,
            crate::workspace::ReviewConfiguration::default(),
        )
        .unwrap();
        (root, CarveServer::with_workspace(Some(workspace)))
    }

    fn rendered_value(server: &CarveServer, source: &str, target: &str) -> String {
        let rendered = server.render(call(
            json!({"source": source, "target": target, "includeRootIndex": 0}),
        ));
        structured(&rendered)["value"].as_str().unwrap().to_owned()
    }

    #[test]
    fn code_includes_admit_source_files_and_text_includes_do_not() {
        let (root, server) = code_include_root();
        let html = rendered_value(
            &server,
            "{{ src/server.js @region:start @code:js }}\n",
            "html",
        );
        assert!(
            html.contains("<code class=\"language-js\">export const shown = 2;"),
            "{html}"
        );
        assert!(!html.contains("hidden"), "{html}");
        let text = rendered_value(&server, "{{ src/server.js }}\n", "plain");
        assert!(text.contains("{{ src/server.js }}"), "{text}");
        let both = rendered_value(
            &server,
            "{{ src/server.js @code:js }}\n\n{{ src/server.js }}\n",
            "plain",
        );
        // C2-N-012 resolves each include with that directive's own options.
        assert!(both.contains("shown"), "{both}");
        let nested = rendered_value(&server, "{{ parts/mixed.crv }}\n", "plain");
        assert!(nested.contains("{{ ../src/server.js }}"), "{nested}");
        for path in [".env", "node_modules/pkg/index.js"] {
            let value = rendered_value(&server, &format!("{{{{ {path} @code }}}}\n"), "plain");
            assert!(!value.contains("SECRET"), "{path}: {value}");
        }
        let parsed = server.parse(call(json!({
            "source": "{{ src/server.js @region:start @code:js }}\n", "includeRootIndex": 0,
        })));
        assert!(
            structured(&parsed)
                .to_string()
                .contains("export const shown = 2;")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lint_reports_findings_inside_included_files() {
        let (root, server) = code_include_root();
        let linted = server.lint(call(json!({
            "source": "{{ parts/child.crv }}\n\n{{ absent.crv }}\n",
            "includeRootIndex": 0, "sourcePath": "index.crv",
        })));
        let value = structured(&linted);
        let warnings = value["warnings"].as_array().unwrap();
        let child = warnings
            .iter()
            .find(|warning| warning["rule"] == "unresolved-reference-link")
            .unwrap_or_else(|| panic!("{value}"));
        assert_eq!(child["file"], "parts/child.crv");
        assert_eq!(child["line"], 1);
        assert_eq!(child["start"], 7);
        assert_eq!(child["end"], 19);
        assert_eq!(
            child["includedBy"],
            json!([{"file": "index.crv", "line": 1, "column": 1, "start": 0, "end": 21}])
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning["rule"] == "include-not-found"
                    && warning.get("file").is_none())
        );
        assert!(
            !value
                .to_string()
                .contains(&root.to_string_lossy().into_owned())
        );
        let literal = server.lint(call(json!({"source": "{{ parts/child.crv }}\n"})));
        assert_eq!(
            structured(&literal)["warnings"][0]["rule"],
            "include-no-resolver"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_new_file_under_a_symlinked_hidden_directory_is_refused() {
        let (root, _, workspace) = policy_root();
        std::os::unix::fs::symlink("../.git", root.join("docs/hidden")).unwrap();
        let refused = workspace
            .write(0, "docs/hidden/new.md", "x", None, true)
            .unwrap_err();
        assert!(refused.contains("Hidden paths"), "{refused}");
        assert!(workspace.write(0, "docs/new.md", "x", None, true).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn smart_typography_takes_the_carve_js_option_shape() {
        let server = CarveServer::new();
        let render = |setting: Value| {
            structured(&server.render(call(json!({
                "source": "\"Wait...\" -- it's fine", "target": "plain",
                "smartTypography": setting,
            }))))["value"]
                .clone()
        };
        assert_eq!(render(json!(true)), json!("“Wait…” – it’s fine\n"));
        assert_eq!(render(json!(false)), json!("\"Wait...\" -- it's fine\n"));
        for refused in [json!("source"), json!({"quotes": false})] {
            assert!(
                serde_json::from_value::<RenderInput>(json!({
                    "source": "x", "target": "plain", "smartTypography": refused
                }))
                .is_err()
            );
        }
    }

    #[test]
    fn an_include_naming_a_fifo_is_refused_instead_of_blocking() {
        let (root, server, _) = policy_root();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(root.join("pipe.crv"))
                .status()
                .unwrap()
                .success()
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rendered = server.render(call(
                json!({"source": "{{ pipe.crv }}\n", "target": "plain", "includeRootIndex": 0}),
            ));
            sender.send(structured(&rendered)).unwrap();
        });
        let value = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("include expansion blocked on a FIFO");
        assert_eq!(
            value["includes"]["dependencies"][0]["resolved"],
            json!(false)
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parse_reports_included_positions_relative_to_the_root() {
        let (root, server, _) = policy_root();
        let parsed = structured(&server.parse(call(
            json!({"source": "{{ parts/child.crv }}\n", "includeRootIndex": 0}),
        )));
        let text = parsed.to_string();
        let canonical = std::fs::canonicalize(&root).unwrap();
        assert!(!text.contains(canonical.to_str().unwrap()), "{text}");
        assert!(!text.contains(root.to_str().unwrap()), "{text}");
        assert!(text.contains("\"file\":\"parts/child.crv\""), "{text}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_write_directory_names_the_path_not_the_host() {
        let (root, _, workspace) = policy_root();
        let error = workspace
            .write(0, "nope/doc.crv", "x", None, true)
            .unwrap_err();
        assert!(!error.contains(root.to_str().unwrap()), "{error}");
        assert!(error.contains("nope/doc.crv"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    fn loose_list(levels: usize) -> String {
        (0..levels)
            .map(|index| format!("{}- x\n", " ".repeat(index * 2)))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn deep_quote_ast() -> Value {
        let mut node = json!({"type": "paragraph", "children": [{"type": "text", "value": "x"}]});
        for _ in 0..MAX_WRITER_DEPTH {
            node = json!({"type": "block_quote", "children": [node]});
        }
        node
    }

    fn on_worker_stack<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .stack_size(WORKER_STACK_BYTES)
            .spawn(work)
            .unwrap()
            .join()
            .expect("the tool overflowed the worker stack")
    }

    #[test]
    fn the_writer_refuses_a_tree_past_the_depth_limit_quickly() {
        on_worker_stack(|| {
            let server = CarveServer::new();
            let started = std::time::Instant::now();
            let formatted = server.format(call(json!({"source": loose_list(140)})));
            // The 0.2 parser caps source nesting before the writer ceiling.
            assert_ne!(formatted.is_error, Some(true));
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            let formatted = server.format(call(json!({"source": loose_list(40)})));
            assert_ne!(formatted.is_error, Some(true));

            let ast = structured(&server.parse(call(json!({"source": "Para.\n"}))));
            let patched = server.apply_ast_patch(call(json!({"ast": ast, "operations": [{"op": "replace", "path": "/children/0", "value": deep_quote_ast()}]})));
            assert_eq!(patched.is_error, Some(true));
            assert!(
                format!("{patched:?}").contains("nesting exceeds 200"),
                "{patched:?}"
            );
        });
    }

    #[test]
    fn align_tables_formats_tables_and_preserves_the_canonical_default() {
        let server = CarveServer::new();
        let source = "| a | bb |\n| ccc | d |\n";
        let aligned = server.format(call(json!({"source": source, "alignTables": true})));
        assert_ne!(aligned.is_error, Some(true));
        assert_eq!(
            structured(&aligned),
            json!({"value": "| a   | bb |\n| ccc | d  |\n", "losses": [], "totalLosses": 0, "truncated": false, "diagnostics":[]})
        );
        let canonical = server.format(call(json!({"source": source, "alignTables": false})));
        assert_eq!(structured(&canonical)["value"], json!(source));
    }

    #[test]
    fn align_tables_counts_non_breaking_space_escape_width() {
        let server = CarveServer::new();
        let source = "| a\\ b | x |\n| ccc | `y|z` |\n";
        let aligned = server.format(call(json!({"source": source, "alignTables": true})));
        assert_ne!(aligned.is_error, Some(true));
        assert_eq!(
            structured(&aligned)["value"],
            json!("| a\\ b | x     |\n| ccc  | `y|z` |\n")
        );
    }

    #[test]
    fn the_depth_scan_counts_typed_nodes_only() {
        assert!(!ast_json_deeper_than(
            r#"{"type":"doc","children":[{"type":"p","attrs":{"k":"{"}}]}"#,
            2
        ));
        assert!(ast_json_deeper_than(
            r#"{"type":"doc","children":[{"type":"p","children":[{"type":"t"}]}]}"#,
            2
        ));
        assert!(!ast_json_deeper_than(
            r#"{"type":"a\"type\":","pos":{"file":"x"}}"#,
            1
        ));
    }

    #[test]
    fn a_worker_sized_stack_renders_the_audited_nesting() {
        let source = loose_list(230);
        let result = on_worker_stack(move || {
            CarveServer::new().render(call(json!({"source": source, "target": "html"})))
        });
        assert_ne!(result.is_error, Some(true));
    }

    #[test]
    fn default_html_keeps_structure_and_still_reports_a_denied_destination() {
        let server = CarveServer::new();
        let render = |source: &str| {
            structured(&server.render(call(json!({"source": source, "target": "html"}))))
        };
        assert_eq!(
            render("[](https://example.com)\n")["value"],
            json!("<p><a href=\"https://example.com\"></a></p>")
        );
        let quoted = render("Text[^1]\n\n> [^1]: Note.\n");
        assert!(
            quoted["value"].as_str().unwrap().contains("<blockquote>"),
            "{quoted}"
        );
        assert_eq!(quoted["totalLosses"], json!(0));
        let denied = render("[x](javascript:alert(1))\n");
        assert_eq!(denied["value"], json!("<p><a href=\"\">x</a></p>"));
        assert_eq!(denied["losses"][0]["code"], json!("destination-denied"));
        let targets = structured(&server.check_targets(call(
            json!({"source": "[](https://example.com)\n", "targets": ["html"]}),
        )));
        assert_eq!(
            targets["targets"][0]["status"],
            json!("compatible"),
            "{targets}"
        );
    }

    #[test]
    fn parse_reads_back_a_tree_deeper_than_serde_json_allows() {
        let source = (0..40)
            .map(|index| format!("{}- x\n", " ".repeat(index * 2)))
            .collect::<String>();
        let server = CarveServer::new();
        let parsed = server.parse(call(json!({"source": source})));
        assert_ne!(parsed.is_error, Some(true), "{parsed:?}");
        assert_eq!(structured(&parsed)["type"], json!("document"));
        let targets = server.check_targets(call(json!({"source": source, "targets": ["html"]})));
        assert_ne!(targets.is_error, Some(true), "{targets:?}");
    }

    #[test]
    fn parse_omits_positions_on_request_and_caps_its_output() {
        let server = CarveServer::new();
        let without =
            structured(&server.parse(call(json!({"source": "Hi *x*\n", "positions": false}))));
        assert!(!without.to_string().contains("\"pos\""), "{without}");
        let with = structured(&server.parse(call(json!({"source": "Hi *x*\n"}))));
        assert!(with.to_string().contains("\"pos\""));

        let paragraph = "Some *strong* and /em/ text with a [link](https://x.org) here.\n\n";
        let source = paragraph.repeat(900_000 / paragraph.len());
        let refused = server.parse(call(json!({"source": source})));
        assert_eq!(refused.is_error, Some(true));
        assert!(
            format!("{refused:?}")
                .contains(&format!("the limit is {MAX_PARSE_OUTPUT_BYTES} bytes")),
            "{refused:?}"
        );
        let fits = server.parse(call(json!({"source": source, "positions": false})));
        assert_ne!(fits.is_error, Some(true));
    }

    #[test]
    fn rust_tools_expand_only_under_an_authorized_root() {
        let root = include_test_root();
        std::fs::write(root.join("book.crv"), "{{ chapter.crv }}").unwrap();
        std::fs::write(root.join("chapter.crv"), "Included text.").unwrap();
        let workspace = Workspace::new(
            std::slice::from_ref(&root),
            false,
            crate::workspace::ReviewConfiguration::default(),
        )
        .unwrap();
        let options = Options::default().with_positions(true);
        let (prepared, canonical_root) = prepare_includes(
            Some(&workspace),
            Some(0),
            Some("book.crv"),
            "{{ chapter.crv }}",
            &options,
            CarveRenderTarget::Html,
        )
        .unwrap()
        .unwrap();
        let html = carve::render_html_with_options(&prepared.doc, &options).unwrap();
        assert!(html.contains("Included text."));
        assert_eq!(
            include_report(&prepared, &canonical_root, 0)["dependencies"],
            json!([{"path":"chapter.crv","resolved":true}])
        );
        let (missing, _) = prepare_includes(
            Some(&workspace),
            Some(0),
            Some("book.crv"),
            "Intro.\nText {{ absent.crv }}\n",
            &options,
            CarveRenderTarget::Html,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            include_report(&missing, &canonical_root, 0)["warnings"][0],
            json!({
                "rule": "include-unresolved",
                "message": "Include \"absent.crv\" could not be resolved.",
                "line": 2,
                "column": 6,
                "file": "book.crv",
            })
        );

        let without_root = CarveServer::new();
        let properties = without_root.tools.get("carve_render").unwrap().input_schema["properties"]
            .as_object()
            .unwrap();
        assert!(!properties.contains_key("includeRootIndex"));
        let with_root = CarveServer::with_workspace(Some(workspace));
        let properties = with_root.tools.get("carve_render").unwrap().input_schema["properties"]
            .as_object()
            .unwrap();
        assert!(properties.contains_key("includeRootIndex"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_rewritten_dialect_construct_is_not_reported_as_literal_text() {
        let diagnostic = |source, dialect: Option<&MarkdownDialect>| {
            let report = migrate_markdown_dialect_ok(source, dialect).report;
            let first = &report.diagnostics[0];
            (
                first.code.clone(),
                first.fidelity.as_str().to_owned(),
                first.confidence.as_str().to_owned(),
            )
        };
        // The dialect pass swaps each construct for an opaque token, and a
        // document of plain tokens looks to the importer like literal text it
        // can certify as preserved. The report has to describe what came in.
        let highlight = MarkdownDialect {
            highlight: true,
            ..Default::default()
        };
        assert_eq!(
            diagnostic("==marked==", Some(&highlight)),
            (
                "fidelity-unverified".to_owned(),
                "dropped".to_owned(),
                "fallback".to_owned()
            )
        );
        // With no dialect on, the escaped `^[` reads as Markdown text, so the
        // input itself is assessed, as carve-js 0.1.13 does.
        assert_eq!(
            diagnostic("^[note]", None),
            (
                "markdown-paragraph".to_owned(),
                "preserved".to_owned(),
                "exact".to_owned()
            )
        );
        assert_eq!(
            diagnostic("Text", None),
            (
                "literal-text-verified".to_owned(),
                "preserved".to_owned(),
                "exact".to_owned()
            )
        );
    }

    #[test]
    fn abbreviation_definitions_import_by_default() {
        let source = "*[HTML]: Hyper Text\n\nHTML";
        assert!(
            migrate_markdown_dialect_ok(source, None)
                .value
                .starts_with("*[HTML]:")
        );
        let off = MarkdownDialect {
            abbreviations: false,
            ..Default::default()
        };
        assert!(
            migrate_markdown_dialect_ok(source, Some(&off))
                .value
                .starts_with("\\*[HTML]:")
        );
    }

    #[test]
    fn markdown_dialect_is_explicit() {
        assert_eq!(
            migrate_markdown_dialect_ok("==marked==", None).value,
            "==marked=="
        );
        assert_eq!(
            migrate_markdown_dialect_ok(
                "==marked==",
                Some(&MarkdownDialect {
                    highlight: true,
                    ..Default::default()
                })
            )
            .value,
            "=marked="
        );
        assert_eq!(
            migrate_markdown_dialect_ok("^[note]", None).value,
            "\\^[note]"
        );
        assert_eq!(
            migrate_markdown_dialect_ok(
                "^[note]",
                Some(&MarkdownDialect {
                    inline_footnotes: true,
                    ..Default::default()
                })
            )
            .value,
            "^[note]"
        );
    }

    #[test]
    fn markdown_migration_keeps_input_final_newline() {
        for (source, expected) in [
            ("a\n", "a\n"),
            ("# H\n", "# H\n"),
            ("- a\n- b\n", "- a\n- b\n"),
            ("a\n\n", "a\n"),
            ("a\n\n\n", "a\n"),
            ("a\r\n\r\n", "a\n"),
            ("\n\n", "\n"),
            (
                "| A | B |\n| --- | --- |\n| a | b |\n",
                "|= A |= B |\n| a | b |\n",
            ),
        ] {
            assert_eq!(migrate_markdown_dialect_ok(source, None).value, expected);
        }
        assert_eq!(migrate_markdown_dialect_ok("a", None).value, "a");
    }

    #[test]
    fn lint_reports_migration_notices_only_with_upgrade() {
        let rules = |upgrade| {
            lint_values_with("a\n\n---\n", &[], upgrade)
                .iter()
                .map(|warning| warning["rule"].as_str().unwrap_or_default().to_owned())
                .collect::<Vec<_>>()
        };
        assert!(rules(false).is_empty());
        assert_eq!(rules(true), ["thematic-break-spelling"]);
    }

    #[test]
    fn lint_offsets_use_utf16() {
        assert_eq!(utf16_offset("😀x", 1), 0);
        let warnings = lint_values("😀 @person", &[LintPlatform::Github]);
        assert_eq!(warnings[0]["start"], 3);
        assert_eq!(warnings[0]["end"], 10);
    }

    #[test]
    fn github_tokens_inside_fences_are_ignored() {
        assert!(lint_values("```\n@person #12\n```", &[LintPlatform::Github]).is_empty());
    }

    #[test]
    fn an_unclosed_container_is_reported() {
        let warnings = lint_values("é\n:::", &[]);
        assert_eq!(warnings[0]["rule"], "unclosed-container-fence");
        assert_eq!(warnings[0]["start"], 2);
    }

    #[test]
    fn an_unclosed_container_is_not_hidden_by_another_warning() {
        let warnings = lint_values("@person\n:::", &[LintPlatform::Github]);
        assert_eq!(warnings.len(), 2);
        assert_eq!(warnings[1]["rule"], "unclosed-container-fence");
    }

    #[test]
    fn dialect_placeholder_cannot_collide_with_source_text() {
        let source = "CARVEMCPDIALECTTOKEN0X ==marked==";
        assert_eq!(
            migrate_markdown_dialect_ok(
                source,
                Some(&MarkdownDialect {
                    highlight: true,
                    ..Default::default()
                })
            )
            .value,
            "CARVEMCPDIALECTTOKEN0X =marked="
        );
    }

    #[test]
    fn unified_diffs_have_context_and_preserve_missing_newlines() {
        let (value, truncated) =
            unified_diff("docs/übersicht.crv", "a   \nkeep", "a\nkeep", 10_000);
        assert!(!truncated);
        assert!(value.starts_with("--- a/docs/übersicht.crv\n+++ b/docs/übersicht.crv\n"));
        assert!(value.contains("-a   \n+a\n keep\n\\ No newline at end of file\n"));
    }

    #[test]
    fn a_referenced_footnote_cannot_be_deleted() {
        let plan = |source: &str| {
            let input = serde_json::from_value(json!({
                "source": source,
                "selector": {"kind": "footnote-label", "value": "a"},
                "edit": {"kind": "delete-node"},
            }))
            .unwrap();
            serde_json::to_string(
                &CarveServer::with_workspace_and_profile(None, ToolProfile::All)
                    .plan_ast_edit(Parameters(input)),
            )
            .unwrap()
        };
        // The guard compares the footnote's label against `footnote_ref.label`,
        // which the wire spelled `id` before carve-lang 0.1.7.
        assert!(plan("Text[^a]\n\n[^a]: Note\n").contains("while references remain"));
        assert!(!plan("[^a]: Note\n").contains("while references remain"));
    }

    #[test]
    fn a_footnote_reference_carries_its_label_on_the_wire() {
        let json = carve::to_json(&carve::parse("Text[^a]\n\n[^a]: Note\n"));
        let reference = json
            .split("\"type\":\"footnote_ref\"")
            .nth(1)
            .expect("the document has a footnote reference");
        assert!(reference.starts_with(",\"label\":\"a\""), "{reference}");
    }

    #[test]
    fn tool_profiles_keep_only_their_capabilities() {
        let names = |profile| {
            CarveServer::with_workspace_and_profile(None, profile)
                .tools
                .list_all()
                .into_iter()
                .map(|tool| tool.name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(ToolProfile::Convert).len(), 5);
        assert!(names(ToolProfile::Structure).contains(&"carve_plan_ast_edit".into()));
        assert!(names(ToolProfile::Structure).contains(&"carve_get_block".into()));
        assert!(names(ToolProfile::Structure).contains(&"carve_replace_source".into()));
        assert_eq!(names(ToolProfile::All).len(), 16);
    }
}
