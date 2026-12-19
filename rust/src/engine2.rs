//! The Carve 0.2 boundary used by the MCP host. All document operations go
//! through the public API, with the host retaining its own tool wire shapes.

use carve2::api;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

pub(crate) struct Included {
    pub(crate) tree: api::Tree,
    pub(crate) report: Value,
    host: api::Carve,
    options: api::RenderOptions,
}

impl Included {
    pub(crate) fn render(&self, target: &str) -> Result<Value, String> {
        if target == "html" {
            let rendered = self
                .host
                .render_tree_with_diagnostics(&self.tree, &self.options)
                .map_err(|error| error.to_string())?;
            return Ok(
                json!({"html":rendered.html,"diagnostics":rendered.diagnostics,
                "suppressedDiagnostics":rendered.suppressed_diagnostics}),
            );
        }
        let mut common = carve2::export::CommonExportOptions::default();
        common.smart_typography = self.options.smart_typography;
        common.strict_losses = self.options.strict_losses;
        common.profile = self.options.profile;
        let written = match target {
            "markdown" => {
                let mut options = carve2::export::MarkdownExportOptions::default();
                options.common = common.clone();
                self.host.write_to(target, &self.tree, &options)
            }
            "plain" => {
                let mut options = carve2::export::PlainTextExportOptions::default();
                options.common = common.clone();
                self.host.write_to(target, &self.tree, &options)
            }
            "ansi" => {
                let mut options = carve2::export::AnsiExportOptions::default();
                options.common = common;
                self.host.write_to(target, &self.tree, &options)
            }
            _ => return Err(format!("Unknown render target {target}")),
        }
        .map_err(|error| error.to_string())?;
        Ok(json!({"output":written.output,"diagnostics":written.diagnostics}))
    }
}

fn include_resolver(
    root: PathBuf,
    allowed: Option<BTreeSet<String>>,
    replacements: BTreeMap<String, String>,
) -> api::Resolver {
    Arc::new(move |request: &api::Request<'_>| {
        use api::Cause;
        if Path::new(request.path).is_absolute() {
            return Err(Cause::OutsideRoot);
        }
        let base = request
            .from
            .and_then(|from| Path::new(from).parent())
            .unwrap_or(Path::new(""));
        let mut lexical = PathBuf::new();
        for component in base.join(request.path).components() {
            use std::path::Component;
            match component {
                Component::Normal(part) => lexical.push(part),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !lexical.pop() {
                        return Err(Cause::OutsideRoot);
                    }
                }
                _ => return Err(Cause::OutsideRoot),
            }
        }
        let requested = root.join(&lexical);
        let canonical = std::fs::canonicalize(&requested).map_err(|_| Cause::NotFound)?;
        let resolved = canonical
            .strip_prefix(&root)
            .map_err(|_| Cause::OutsideRoot)?;
        let lexical_id = lexical
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let id = resolved
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        if allowed
            .as_ref()
            .is_some_and(|paths| !paths.contains(&lexical_id) || !paths.contains(&id))
        {
            return Err(Cause::OutsideRoot);
        }
        if crate::workspace::hidden_path_refusal(&lexical).is_some()
            || crate::workspace::hidden_path_refusal(resolved).is_some()
        {
            return Err(Cause::OutsideRoot);
        }
        let code = request.options.code.is_some();
        if !code
            && (crate::workspace::document_path_refusal(&lexical).is_some()
                || crate::workspace::document_path_refusal(resolved).is_some())
        {
            return Err(Cause::OutsideRoot);
        }
        if !std::fs::metadata(&canonical).is_ok_and(|metadata| metadata.is_file()) {
            return Err(Cause::Unreadable);
        }
        let bytes = replacements.get(&id).map_or_else(
            || std::fs::read(&canonical).map_err(|_| Cause::Unreadable),
            |content| Ok(content.as_bytes().to_vec()),
        )?;
        Ok(api::IncludeAnswer::new(bytes, id))
    })
}

pub(crate) fn parse_included(
    source: &str,
    root: &Path,
    root_index: usize,
    source_path: Option<&str>,
    extensions: &[&str],
    settings: &Value,
) -> Result<Included, String> {
    parse_included_with(
        source,
        root,
        root_index,
        source_path,
        extensions,
        settings,
        None,
        BTreeMap::new(),
    )
}

pub(crate) fn parse_included_with(
    source: &str,
    root: &Path,
    root_index: usize,
    source_path: Option<&str>,
    extensions: &[&str],
    settings: &Value,
    allowed: Option<BTreeSet<String>>,
    replacements: BTreeMap<String, String>,
) -> Result<Included, String> {
    let root = std::fs::canonicalize(root).map_err(|error| error.to_string())?;
    let mut includes = api::Includes::new(include_resolver(root.clone(), allowed, replacements));
    includes.file = source_path.map(str::to_string);
    let mut parse_options = api::ParseOptions::default();
    parse_options.includes = Some(includes);
    let mut options = api::RenderOptions::default();
    if let Some(heading_ids) = settings["headingIds"].as_str() {
        options.heading_ids = heading_ids
            .parse()
            .map_err(|error: api::Error| error.to_string())?;
        parse_options.heading_ids = options.heading_ids;
    }
    options.raw_html = settings["rawHtml"].as_bool().unwrap_or(false);
    if let Some(prefix) = settings["idPrefix"].as_str() {
        options.id_prefix = prefix.to_string();
    }
    options.strict_losses = settings["strictLosses"].as_bool().unwrap_or(false);
    options.smart_typography = settings["smartTypography"].as_bool().unwrap_or(true);
    options.mode = if settings["mode"] == "static" {
        api::Mode::Static
    } else {
        api::Mode::Interactive
    };
    let mut host = api::Carve::default();
    for name in extensions {
        host.enable_standard(
            name.parse()
                .map_err(|error: api::Error| error.to_string())?,
            true,
        )
        .map_err(|error| error.to_string())?;
    }
    let parsed = host
        .parse_with_diagnostics(source, &parse_options)
        .map_err(|error| error.to_string())?;
    let warnings: Vec<Value> = parsed
        .diagnostics
        .iter()
        .filter(|entry| entry.code.as_str().starts_with("include"))
        .map(|entry| {
            let text = entry
                .file
                .as_deref()
                .and_then(|file| std::fs::read_to_string(root.join(file)).ok());
            let content = text.as_deref().unwrap_or(source);
            let offset = entry.range.map_or(0, |range| range.start_offset);
            let position = api::position_of(content, offset).ok();
            let mut warning = json!({"rule":entry.code,"message":entry.message,
                "line":position.as_ref().map_or(1, |p| p.line),
                "column":position.as_ref().map_or(1, |p| p.column)});
            if let Some(file) = &entry.file {
                warning["file"] = json!(file);
            }
            warning
        })
        .collect();
    let mut dependencies: Vec<Value> = Vec::new();
    for dependency in api::include_dependencies(&parsed.tree) {
        let path = dependency.file.as_deref().unwrap_or(&dependency.path);
        if !dependencies.iter().any(|seen| seen["path"] == path) {
            dependencies.push(json!({"path":path,"resolved":dependency.file.is_some()}));
        }
    }
    Ok(Included {
        tree: parsed.tree,
        host,
        options,
        report: json!({"rootIndex":root_index,"warnings":warnings,
            "dependencies":dependencies,"suppressedWarnings":parsed.suppressed_diagnostics}),
    })
}

pub(crate) fn call(request: Value) -> Result<Value, String> {
    let response_text = api::json::call(&request.to_string());
    let mut decoder = serde_json::Deserializer::from_str(&response_text);
    decoder.disable_recursion_limit();
    let response: Value = Value::deserialize(&mut decoder)
        .map_err(|error| format!("Carve 0.2 response was invalid: {error}"))?;
    match response.get("ok") {
        Some(value) => Ok(value.clone()),
        None => Err(response["error"]["message"]
            .as_str()
            .unwrap_or("Carve 0.2 call failed")
            .to_string()),
    }
}

pub(crate) fn parse(source: &str, positions: bool) -> Result<Value, String> {
    parse_with_options(source, positions, json!({}))
}

pub(crate) fn parse_with_options(
    source: &str,
    positions: bool,
    options: Value,
) -> Result<Value, String> {
    Ok(call(
        json!({"call":"parse", "source":source, "positions":positions,
        "options":options}),
    )?["tree"]
        .clone())
}

pub(crate) fn format(source: &str, align_tables: bool) -> Result<Value, String> {
    call(json!({"call":"formatWithDiagnostics", "source":source,
        "options":{"alignTables":align_tables}}))
}

pub(crate) fn render(source: &str, options: Value) -> Result<Value, String> {
    call(json!({"call":"renderWithDiagnostics", "source":source, "options":options}))
}

pub(crate) fn write(tree: Value, target: &str, options: Value) -> Result<Value, String> {
    call(json!({"call":"writeWithDiagnostics", "tree":tree,
        "target":target, "options":options}))
}

pub(crate) fn render_source(source: &str, target: &str) -> Result<Value, String> {
    if target == "html" {
        render(source, json!({})).map(|result| render_result(&result, "html", None))
    } else {
        let tree = parse(source, false)?;
        write(tree, target, json!({})).map(|result| render_result(&result, "output", None))
    }
}

pub(crate) fn lint(source: &str, platforms: &[&str]) -> Result<Value, String> {
    call(json!({"call":"lint", "source":source, "options":{"platforms":platforms}}))
}

fn utf16_at(source: &str, byte: usize) -> usize {
    source
        .get(..byte.min(source.len()))
        .unwrap_or("")
        .encode_utf16()
        .count()
}

fn include_sites(
    source: &str,
    root: &Path,
    source_path: Option<&str>,
) -> BTreeMap<String, Vec<Value>> {
    let Ok(included) = parse_included(source, root, 0, source_path, &[], &json!({})) else {
        return BTreeMap::new();
    };
    let mut encode = api::EncodeOptions::default();
    encode.positions = true;
    let encoded = api::encode_tree_with(&included.tree, encode);
    let Ok(tree) = crate::server::json_value(&encoded) else {
        return BTreeMap::new();
    };
    let mut chains = BTreeMap::new();
    fn walk(
        value: &Value,
        root: &Path,
        source: &str,
        source_path: Option<&str>,
        chain: &[Value],
        chains: &mut BTreeMap<String, Vec<Value>>,
    ) {
        if let Some(items) = value.as_array() {
            for item in items {
                walk(item, root, source, source_path, chain, chains);
            }
            return;
        }
        let Some(record) = value.as_object() else {
            return;
        };
        let mut next_chain = chain.to_vec();
        if record.get("type").and_then(Value::as_str) == Some("include") {
            if let Some(target) = record.get("file").and_then(Value::as_str) {
                let parent = value
                    .pointer("/pos/file")
                    .and_then(Value::as_str)
                    .or(source_path);
                let text = parent.and_then(|path| std::fs::read_to_string(root.join(path)).ok());
                let content = text.as_deref().unwrap_or(source);
                let start = value
                    .pointer("/pos/startOffset")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let end = value
                    .pointer("/pos/endOffset")
                    .and_then(Value::as_u64)
                    .unwrap_or(start as u64) as usize;
                let mut site = json!({"line":value.pointer("/pos/startLine").and_then(Value::as_u64).unwrap_or(1),
                    "column":value.pointer("/pos/startColumn").and_then(Value::as_u64).unwrap_or(1),
                    "start":utf16_at(content,start),"end":utf16_at(content,end)});
                if let Some(parent) = parent {
                    site["file"] = json!(parent);
                }
                next_chain.push(site);
                chains
                    .entry(target.to_string())
                    .or_insert_with(|| next_chain.clone());
            }
        }
        for field in crate::server::AST_CHILD_FIELDS {
            if let Some(children) = record.get(field) {
                if field == "slots" {
                    if let Some(slots) = children.as_object() {
                        for children in slots.values() {
                            walk(children, root, source, source_path, &next_chain, chains);
                        }
                    }
                } else {
                    walk(children, root, source, source_path, &next_chain, chains);
                }
            }
        }
    }
    walk(&tree, root, source, source_path, &[], &mut chains);
    chains
}

// A `rules` value, read from a plain string only: serde's derived enum form
// would also take `{"off": null}`, which the schema and the TypeScript server refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, rmcp::schemars::JsonSchema)]
#[schemars(rename_all = "lowercase")]
pub(crate) enum RuleSwitch {
    On,
    Off,
}

impl<'de> Deserialize<'de> for RuleSwitch {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match String::deserialize(deserializer)?.as_str() {
            "on" => Ok(Self::On),
            "off" => Ok(Self::Off),
            other => Err(serde::de::Error::invalid_value(
                serde::de::Unexpected::Str(other),
                &"\"on\" or \"off\"",
            )),
        }
    }
}

impl From<RuleSwitch> for api::RuleSetting {
    fn from(switch: RuleSwitch) -> Self {
        match switch {
            RuleSwitch::On => api::RuleSetting::On,
            RuleSwitch::Off => api::RuleSetting::Off,
        }
    }
}

#[derive(Deserialize)]
struct CatalogRule {
    id: String,
    #[serde(default)]
    channel: Option<String>,
    status: String,
    #[serde(default)]
    default: Option<String>,
}

#[derive(Deserialize)]
struct Catalog {
    rules: Vec<CatalogRule>,
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../resources/lint-rules.json"))
            .expect("bundled lint rules are valid JSON")
    })
}

/// The bundled catalog's on/off defaults, so lint agrees with the
/// `carve://lint-rules` resources even where the engine's own defaults differ.
fn catalog_rule_settings() -> &'static HashMap<String, api::RuleSetting> {
    static SETTINGS: OnceLock<HashMap<String, api::RuleSetting>> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        catalog()
            .rules
            .iter()
            .filter_map(|rule| {
                let setting = match rule.default.as_deref()? {
                    "on" => api::RuleSetting::On,
                    "off" => api::RuleSetting::Off,
                    _ => return None,
                };
                Some((rule.id.clone(), setting))
            })
            .collect()
    })
}

/// Ids the `rules` input accepts: current lint-channel rules, as the
/// TypeScript server accepts, so both refuse parse and render-loss ids alike.
fn is_switchable_rule(id: &str) -> bool {
    catalog().rules.iter().any(|rule| {
        rule.id == id
            && rule.channel.as_deref() == Some("lint")
            && matches!(rule.status.as_str(), "kept" | "new" | "renamed")
    })
}

fn lint_rule_settings(
    rules: &BTreeMap<String, RuleSwitch>,
) -> Result<HashMap<String, api::RuleSetting>, String> {
    if let Some(unknown) = rules.keys().find(|id| !is_switchable_rule(id)) {
        let shown: String = unknown.chars().take(100).collect();
        return Err(format!(
            "Unknown lint rule in rules: {}. Completing carve://lint-rules/{{ruleName}} lists the rule ids.",
            serde_json::to_string(&shown).unwrap_or_default()
        ));
    }
    let mut settings = catalog_rule_settings().clone();
    settings.extend(
        rules
            .iter()
            .map(|(id, switch)| (id.clone(), (*switch).into())),
    );
    Ok(settings)
}

pub(crate) fn lint_warnings(
    source: &str,
    platforms: &[&str],
    scope: Option<(&Path, Option<&str>)>,
    upgrade: bool,
    rules: &BTreeMap<String, RuleSwitch>,
) -> Result<Vec<Value>, String> {
    let mut options = api::LintOptions::default();
    options.upgrade = upgrade;
    options.rules = lint_rule_settings(rules)?;
    options.platforms = platforms
        .iter()
        .map(|platform| {
            platform
                .parse()
                .map_err(|error: api::Error| error.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let root = if let Some((root, source_path)) = scope {
        let root = std::fs::canonicalize(root).map_err(|error| error.to_string())?;
        let mut includes =
            api::Includes::new(include_resolver(root.clone(), None, BTreeMap::new()));
        includes.file = source_path.map(str::to_string);
        options.includes = Some(includes);
        Some(root)
    } else {
        None
    };
    let entries = api::lint(source, &options).map_err(|error| error.to_string())?;
    let chains = root
        .as_ref()
        .map(|root| include_sites(source, root, scope.and_then(|(_, path)| path)))
        .unwrap_or_default();
    Ok(entries
        .diagnostics
        .iter()
        .map(|entry| {
            let text = match (&root, &entry.file) {
                (Some(root), Some(file)) => std::fs::read_to_string(root.join(file)).ok(),
                _ => None,
            };
            let content = text.as_deref().unwrap_or(source);
            let start = entry.range.map_or(0, |range| range.start_offset);
            let end = entry.range.map_or(0, |range| range.end_offset);
            let position = api::position_of(content, start).ok();
            let mut warning = json!({
                "rule":entry.code,"message":entry.message,"severity":entry.severity,
                "channel":entry.channel,"start":utf16_at(content,start),"end":utf16_at(content,end),
                "line":position.as_ref().map_or(1, |p| p.line),
                "column":position.as_ref().map_or(1, |p| p.column),
                "resourceUri":format!("carve://lint-rules/{}",entry.code),
            });
            if let Some(path) = &entry.path {
                warning["path"] = json!(path);
            }
            if let Some(file) = &entry.file {
                warning["file"] = json!(file);
                if let Some(chain) = chains.get(file) {
                    warning["includedBy"] = json!(chain);
                }
            }
            warning
        })
        .collect())
}

pub(crate) fn import(source: &str, from: &str) -> Result<Value, String> {
    call(json!({"call":"importDocument", "source":source, "from":from}))
}

pub(crate) fn migration(source: &str, from: &str) -> Result<Value, String> {
    let result = import(source, from)?;
    let diagnostics = result["diagnostics"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let diagnostics: Vec<Value> = diagnostics
        .iter()
        .map(|entry| {
            let severity = if entry["severity"] == "hint" {
                "info"
            } else {
                entry["severity"].as_str().unwrap_or("warning")
            };
            let mut row = json!({"code":entry["code"],"message":entry["message"],
            "severity":severity});
            if let Some(path) = entry["path"].as_str() {
                row["path"] = json!(path);
            }
            if from != "html" {
                if let Some(start) = entry.pointer("/range/startOffset").and_then(Value::as_u64) {
                    if let Ok(pos) = api::position_of(source, start as usize) {
                        row["line"] = json!(pos.line);
                        row["column"] = json!(pos.column);
                    }
                }
            }
            row
        })
        .collect();
    Ok(json!({"value":result["source"],"report":{"schemaVersion":3,
        "sourceFormat":from,"diagnostics":diagnostics}}))
}

pub(crate) fn render_result(result: &Value, field: &str, max_losses: Option<usize>) -> Value {
    let diagnostics = result["diagnostics"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let losses: Vec<_> = diagnostics
        .into_iter()
        .filter(|entry| entry["channel"] == "render-loss")
        .collect();
    let total = losses.len();
    let maximum = max_losses.unwrap_or(total);
    let reported: Vec<_> = losses.into_iter().take(maximum).collect();
    json!({"value": result[field], "losses": reported,
        "totalLosses": total, "truncated": total > maximum ||
        result["suppressedDiagnostics"].as_u64().unwrap_or(0) > 0,
        "diagnostics": result["diagnostics"]})
}

fn validated_tree(value: &Value, label: &str) -> Result<(), String> {
    let encoded = value.to_string();
    if crate::server::ast_json_deeper_than(&encoded, crate::server::MAX_WRITER_DEPTH) {
        return Err(crate::server::writer_depth_error());
    }
    let bytes = encoded.len();
    if bytes > 1_000_000 {
        return Err(format!(
            "{label} is {bytes} bytes; the limit is 1000000 bytes."
        ));
    }
    api::decode_tree(&encoded, &api::TreeReadOptions::default())
        .map_err(|error| error.to_string())?;
    Ok(())
}

pub(crate) fn create_patch(before: &Value, after: &Value) -> Result<Value, String> {
    validated_tree(before, "Before AST")?;
    validated_tree(after, "After AST")?;
    let operations = crate::ast_patch2::diff(before, after)?;
    let mut nodes = crate::server::ast_nodes(before);
    nodes.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
    let changes: Vec<Value> = operations
        .iter()
        .map(|operation| {
            let path = operation["path"].as_str().unwrap_or("");
            let owner = nodes
                .iter()
                .filter(|(node_path, _)| {
                    node_path.is_empty()
                        || path == node_path
                        || path.starts_with(&format!("{node_path}/"))
                })
                .find(|(_, node)| crate::server::ast_identity(node).is_some())
                .or_else(|| {
                    nodes
                        .iter()
                        .filter(|(node_path, _)| {
                            node_path.is_empty()
                                || path == node_path
                                || path.starts_with(&format!("{node_path}/"))
                        })
                        .find(|(_, node)| node["type"] != "text")
                });
            let kind = operation["op"].as_str().unwrap_or("replace");
            let field = path
                .rsplit('/')
                .next()
                .filter(|field| !field.is_empty())
                .unwrap_or("document")
                .replace("~1", "/")
                .replace("~0", "~");
            let target = owner
                .map(|(_, node)| {
                    let kind = node["type"].as_str().unwrap_or("document");
                    crate::server::ast_identity(node)
                        .map_or_else(|| kind.to_string(), |id| format!("{kind} “{id}”"))
                })
                .unwrap_or_else(|| "document".into());
            let verb = match kind {
                "add" => "Added",
                "remove" => "Removed",
                _ => "Changed",
            };
            let summary = if field == "value" && owner.is_some() {
                format!("Changed text in {target}.")
            } else {
                format!("{verb} {field} on {target}.")
            };
            json!({"kind":kind, "path":path, "target":target, "summary":summary})
        })
        .collect();
    let output = json!({"operations":operations,"operationCount":operations.len(),
        "changeCount":changes.len(),"changes":changes});
    if output.to_string().len() > 1_000_000 {
        return Err(format!(
            "AST patch result is {} bytes; the limit is 1000000 bytes.",
            output.to_string().len()
        ));
    }
    Ok(output)
}

pub(crate) fn reversible_patch(before: &Value, after: &Value) -> Result<Value, String> {
    let forward = create_patch(before, after)?;
    let inverse = create_patch(after, before)?;
    Ok(
        json!({"version":1,"forward":forward["operations"],"inverse":inverse["operations"],
        "beforeFingerprint":crate::ast_patch2::fingerprint(before),
        "afterFingerprint":crate::ast_patch2::fingerprint(after),
        "changes":forward["changes"]}),
    )
}

fn identity_paths(tree: &Value) -> Vec<(String, String)> {
    let mut ids = Vec::new();
    let mut pending = vec![(tree, String::new())];
    while let Some((value, path)) = pending.pop() {
        match value {
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    pending.push((child, format!("{path}/{index}")));
                }
            }
            Value::Object(fields) => {
                if fields.get("type").and_then(Value::as_str).is_some() {
                    if let Some(id) = fields.get("id").and_then(Value::as_str) {
                        ids.push((path.clone(), id.to_string()));
                    }
                }
                for (key, child) in fields {
                    if key != "pos" && (child.is_object() || child.is_array()) {
                        pending.push((
                            child,
                            format!("{path}/{}", key.replace('~', "~0").replace('/', "~1")),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    ids
}

pub(crate) fn apply_patch(ast: &Value, operations: &[Value]) -> Result<Value, String> {
    validated_tree(ast, "AST")?;
    let mut patched = crate::ast_patch2::apply(ast, operations)?;
    validated_tree(&patched, "Patched AST")?;
    let ids = identity_paths(&patched);
    let written = call(json!({"call":"writeWithDiagnostics", "tree":&patched,
        "target":"carve", "options":{}}))?;
    let source = written["output"]
        .as_str()
        .ok_or("Carve writer returned no source")?;
    let mut reparsed = crate::ast_patch2::without_positions(&parse(source, false)?);
    let changed = !ids.is_empty()
        && (!crate::ast_patch2::same_ast_except_ids(&patched, &reparsed)
            || ids.iter().any(
                |(path, _)| match (patched.pointer(path), reparsed.pointer(path)) {
                    (Some(before), Some(after)) => {
                        !crate::ast_patch2::same_ast_except_ids(before, after)
                    }
                    _ => true,
                },
            ));
    if !changed {
        for (path, id) in ids {
            if let Some(output) = reparsed.pointer_mut(&path).and_then(Value::as_object_mut) {
                output.insert("id".into(), json!(id));
            }
        }
    } else {
        crate::ast_patch2::canonicalize_id_free_subtrees(&mut patched, &reparsed);
        crate::ast_patch2::restore_derived_fields(&mut patched, &reparsed);
    }
    Ok(json!({"ast":if changed { patched } else { reparsed }, "source":source}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_parse_and_render_use_the_public_boundary() {
        let tree = parse("= Title\n", true).unwrap();
        assert_eq!(tree["astVersion"], "3.0");
        assert_eq!(tree["children"][0]["type"], "heading");
        assert_eq!(
            render("= Title\n", json!({})).unwrap()["html"],
            "<section id=\"Title\">\n  <h1>Title</h1>\n</section>"
        );
    }

    #[test]
    fn patch_keeps_core_ids_on_nested_node_kinds() {
        let mut ast = parse(
            "= Title\n\nBody text.\n\n- item\n\n|= Head |= Qty |\n| Cell | 2 |\n",
            false,
        )
        .expect("parse fixture");
        let paths = [
            ("/children/0", "heading-1"),
            ("/children/1", "paragraph-1"),
            ("/children/1/children/0", "text-1"),
            ("/children/2/children/0", "item-1"),
            ("/children/3/children/0/children/0/children/0", "cell-1"),
        ];
        for (path, id) in paths {
            ast.pointer_mut(path).expect("fixture node")["id"] = json!(id);
        }
        let result = apply_patch(&ast, &[
            json!({"op":"replace","path":"/children/1/children/0/value","value":"Changed text."}),
            json!({"op":"replace","path":"/children/1/children/0/id","value":"text-2"}),
        ]).expect("patch fixture");
        for (path, id) in paths {
            let expected = if id == "text-1" { "text-2" } else { id };
            assert_eq!(
                result["ast"].pointer(&format!("{path}/id")),
                Some(&json!(expected))
            );
            assert_eq!(ast.pointer(&format!("{path}/id")), Some(&json!(id)));
        }
        assert!(
            result["source"]
                .as_str()
                .expect("source")
                .contains("Changed text.")
        );
    }

    #[test]
    fn patch_keeps_ids_when_adjacent_text_merges_on_write() {
        let mut ast = parse("= Before\n", false).expect("parse fixture");
        ast["children"][0]["id"] = json!("heading-1");
        ast["children"][0]["children"][0]["id"] = json!("original");
        let result = apply_patch(
            &ast,
            &[json!({"op":"add", "path":"/children/0/children/1",
            "value":{"type":"text", "value":"After", "id":"added"}})],
        )
        .expect("patch fixture");
        assert_eq!(result["source"], "= BeforeAfter\n");
        assert_eq!(result["ast"]["children"][0]["generatedId"], "BeforeAfter");
        assert_eq!(result["ast"]["children"][0]["id"], "heading-1");
        assert_eq!(
            result["ast"]["children"][0]["children"][0]["id"],
            "original"
        );
        assert_eq!(result["ast"]["children"][0]["children"][1]["id"], "added");
    }

    #[test]
    fn patch_does_not_move_id_to_sibling_when_empty_node_drops() {
        let mut ast = parse("= Before\n", false).expect("parse fixture");
        ast["children"][0]["children"][0]["id"] = json!("original");
        let result = apply_patch(
            &ast,
            &[
                json!({"op":"replace", "path":"/children/0/children/0/value", "value":""}),
                json!({"op":"add", "path":"/children/0/children/1",
                "value":{"type":"text", "value":"After"}}),
            ],
        )
        .expect("patch fixture");
        assert_eq!(result["source"], "= After\n");
        assert_eq!(result["ast"]["children"][0]["generatedId"], "After");
        assert_eq!(
            result["ast"]["children"][0]["children"][0]["id"],
            "original"
        );
        assert!(
            result["ast"]["children"][0]["children"][1]
                .get("id")
                .is_none()
        );
    }

    #[test]
    fn patch_returns_canonical_reparse_without_ids() {
        let ast = parse("Body\n", false).expect("parse fixture");
        let result = apply_patch(
            &ast,
            &[json!({"op":"add", "path":"/children/0/children/1",
                "value":{"type":"text", "value":"After"}})],
        )
        .expect("patch fixture");
        assert_eq!(result["source"], "BodyAfter\n");
        assert_eq!(
            result["ast"]["children"][0]["children"]
                .as_array()
                .expect("text nodes")
                .len(),
            1
        );
        assert_eq!(
            result["ast"]["children"][0]["children"][0]["value"],
            "BodyAfter"
        );
    }

    #[test]
    fn patch_refreshes_reference_numbers_with_ids() {
        let mut ast =
            parse("[^a]: A\n\n[^b]: B\n\nFirst [^a] and [^b].\n", false).expect("parse fixture");
        ast["id"] = json!("host-root");
        let mut children = ast["children"][2]["children"]
            .as_array()
            .expect("references")
            .clone();
        children.swap(1, 3);
        let result = apply_patch(
            &ast,
            &[json!({"op":"replace", "path":"/children/2/children",
            "value":children})],
        )
        .expect("patch fixture");
        let refs = &result["ast"]["children"][2]["children"];
        assert_eq!(result["ast"]["id"], "host-root");
        assert_eq!(refs[1]["number"], 1);
        assert_eq!(refs[3]["number"], 2);
    }
}

#[cfg(test)]
#[path = "engine2_patch_identity_test.rs"]
mod identity_test;
