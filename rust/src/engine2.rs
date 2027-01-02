//! The Carve 0.2 boundary used by the MCP host. All document operations go
//! through the public API, with the host retaining its own tool wire shapes.

use crate::failure::ToolFailure;
use carve2::api;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError},
};

/// The most included text one expansion takes (C2-N-065).
const INCLUDE_BYTES: usize = 8_388_608;

/// The most text the includes of one call may keep in memory. One expansion
/// takes at most a quarter of it; the rest is room for texts the engine refuses
/// after reading them, which it does not tell the resolver.
const SNAPSHOT_BYTES: usize = 4 * INCLUDE_BYTES;

/// Why a call has no text for a file.
#[derive(Debug, Clone, Copy)]
enum Refusal {
    Cause(api::Cause),
    /// No expansion takes a text of this size.
    TooLarge,
    /// The snapshot is full.
    NoRoom,
}

/// What the includes of one call read. A call expands its includes more than
/// once; each expansion must see the same files, and the same missing ones.
#[derive(Debug, Default)]
struct Snapshot {
    /// The id and canonical path behind a path, as a code include or not.
    found: HashMap<(PathBuf, bool), Result<(String, PathBuf), api::Cause>>,
    /// Every file opened, by canonical path. None is opened twice.
    files: HashMap<PathBuf, Result<Arc<[u8]>, Refusal>>,
    kept: usize,
    #[cfg(test)]
    opened: usize,
    #[cfg(test)]
    fillers: usize,
    /// The texts handed to the engine, by id.
    texts: HashMap<String, Arc<[u8]>>,
    /// The targets the snapshot had no room for. The engine has no such cause
    /// for a resolver, so it calls these unreadable.
    without_room: BTreeSet<String>,
}

impl Snapshot {
    fn read(&mut self, path: &Path) -> Result<Arc<[u8]>, Refusal> {
        if let Some(known) = self.files.get(path) {
            return known.clone();
        }
        let answer = self.open(path);
        self.files.insert(path.to_owned(), answer.clone());
        answer
    }

    fn open(&mut self, path: &Path) -> Result<Arc<[u8]>, Refusal> {
        #[cfg(test)]
        {
            self.opened += 1;
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(INCLUDE_BYTES as u64 + 1).read_to_end(&mut bytes))
            .map_err(|_| Refusal::Cause(api::Cause::Unreadable))?;
        let cut_off = bytes.len() > INCLUDE_BYTES;
        if !is_text(&bytes, cut_off) {
            return Err(Refusal::Cause(api::Cause::NonText));
        }
        if cut_off {
            return Err(Refusal::TooLarge);
        }
        if self.kept + bytes.len() > SNAPSHOT_BYTES {
            return Err(Refusal::NoRoom);
        }
        self.kept += bytes.len();
        Ok(bytes.into())
    }
}

/// Whether a file is text; one that was cut off may end inside a character.
fn is_text(bytes: &[u8], cut_off: bool) -> bool {
    !bytes.contains(&0)
        && match std::str::from_utf8(bytes) {
            Ok(_) => true,
            Err(error) => cut_off && error.error_len().is_none(),
        }
}

/// The files a call may include, and the document that includes them.
#[derive(Debug, Clone)]
pub(crate) struct IncludeScope {
    pub root_index: usize,
    pub root: PathBuf,
    pub source_path: Option<String>,
    /// The only paths an include may read; every document of the root when absent.
    pub allowed: Option<Arc<BTreeSet<String>>>,
    /// Contents that stand in for files on disk, by path.
    pub replacements: Arc<BTreeMap<String, String>>,
    snapshot: Arc<Mutex<Snapshot>>,
}

impl IncludeScope {
    pub(crate) fn new(root_index: usize, root: PathBuf, source_path: Option<String>) -> Self {
        Self {
            root_index,
            root,
            source_path,
            allowed: None,
            replacements: Arc::default(),
            snapshot: Arc::default(),
        }
    }

    fn config(&self) -> Result<api::Includes, String> {
        self.config_for(true)
    }

    /// Without `causes` the findings of the expansion do not tell a file that is
    /// too large from one that cannot be read.
    fn config_for(&self, causes: bool) -> Result<api::Includes, String> {
        let root = std::fs::canonicalize(&self.root).map_err(|error| error.to_string())?;
        let mut includes = api::Includes::new(include_resolver(root, self.clone(), causes));
        includes.file.clone_from(&self.source_path);
        Ok(includes)
    }

    fn snapshot(&self) -> MutexGuard<'_, Snapshot> {
        self.snapshot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn kept_bytes(&self) -> usize {
        self.snapshot().kept
    }

    #[cfg(test)]
    pub(crate) fn opened_files(&self) -> usize {
        self.snapshot().opened
    }

    #[cfg(test)]
    pub(crate) fn fillers(&self) -> usize {
        self.snapshot().fillers
    }

    /// The text an include of this call read from `file`.
    fn text(&self, file: &str) -> String {
        if let Some(content) = self.replacements.get(file) {
            return content.clone();
        }
        self.snapshot()
            .texts
            .get(file)
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .unwrap_or_default()
    }
}

/// The id of the path below the root that `path` in the file `from` leads to.
fn include_target(from: Option<&str>, path: &str) -> Option<String> {
    let mut base = from
        .map(crate::workspace::relative_path)
        .unwrap_or_default();
    base.pop();
    let joined = crate::workspace::rooted_normalize(&base.join(path))?;
    Some(crate::workspace::relative_string(&joined))
}

/// The texts that diagnostics count their ranges in: the source of the call,
/// or an included file.
struct Texts<'a> {
    source: Positions,
    scope: Option<&'a IncludeScope>,
    files: HashMap<String, Positions>,
}

/// Byte, UTF-16 and line positions in one text, built once so that a lookup scans nothing.
struct Positions {
    /// The UTF-16 units and code points before each byte; `None` inside a character.
    before: Vec<Option<(u32, u32)>>,
    line_starts: Vec<usize>,
    bom: bool,
}

impl Positions {
    fn new(text: &str) -> Self {
        let mut before = vec![None; text.len() + 1];
        let mut line_starts = vec![0];
        let (mut units, mut points) = (0, 0);
        for (at, character) in text.char_indices() {
            before[at] = Some((units, points));
            units += character.len_utf16() as u32;
            points += 1;
            if character == '\n' {
                line_starts.push(at + 1);
            }
        }
        before[text.len()] = Some((units, points));
        Self {
            before,
            line_starts,
            bom: text.starts_with('\u{feff}'),
        }
    }

    fn units(&self, byte: usize) -> u32 {
        self.before[byte.min(self.before.len() - 1)].map_or(0, |(units, _)| units)
    }

    /// The line and code point column of a byte offset, 1 and 1 where it is no offset of the text.
    fn line_column(&self, byte: usize) -> (usize, u32) {
        let Some((_, points)) = self.before.get(byte).copied().flatten() else {
            return (1, 1);
        };
        let line = self.line_starts.partition_point(|start| *start <= byte);
        // C2-T-019: a leading BOM takes no column.
        let start = match line {
            1 if self.bom && byte > 0 => 1,
            _ => self.before[self.line_starts[line - 1]].map_or(0, |(_, points)| points),
        };
        (line, points - start + 1)
    }
}

impl<'a> Texts<'a> {
    fn new(source: &'a str, scope: Option<&'a IncludeScope>) -> Self {
        Self {
            source: Positions::new(source),
            scope,
            files: HashMap::new(),
        }
    }

    fn get(&mut self, file: Option<&str>) -> &Positions {
        let (Some(file), Some(scope)) = (file, self.scope) else {
            return &self.source;
        };
        self.files
            .entry(file.to_owned())
            .or_insert_with(|| Positions::new(&scope.text(file)))
    }
}

/// The render options of a call and the extensions it enables.
#[derive(Default)]
pub(crate) struct RenderSettings {
    pub options: api::RenderOptions,
    pub extensions: Vec<&'static str>,
    pub citation_mode: api::extensions::CitationMode,
}

impl RenderSettings {
    fn host(&self) -> Result<api::Carve, String> {
        let mut host = api::Carve::default();
        for name in &self.extensions {
            host.enable_standard(
                name.parse()
                    .map_err(|error: api::Error| error.to_string())?,
                api::StandardOptions::new()
                    .with_renderer(true)
                    .with_citation_mode(self.citation_mode),
            )
            .map_err(|error| error.to_string())?;
        }
        Ok(host)
    }

    fn parse_options(&self) -> api::ParseOptions {
        let mut options = api::ParseOptions::default();
        options.heading_ids = self.options.heading_ids;
        options.profile = self.options.profile;
        options
    }
}

pub(crate) struct Included {
    pub(crate) tree: api::Tree,
    pub(crate) report: Value,
}

fn render_failure(error: &api::Error, maximum: Option<usize>) -> ToolFailure {
    let (api::Error::Render { diagnostics, .. } | api::Error::Export { diagnostics, .. }) = error
    else {
        return error.to_string().into();
    };
    strict_failure(error.to_string(), &json!(diagnostics), maximum)
}

/// Names every loss, denied destinations too, or the reason would be hidden.
fn strict_failure(message: String, diagnostics: &Value, maximum: Option<usize>) -> ToolFailure {
    let result = json!({"diagnostics": diagnostics});
    let report = LossReport {
        maximum,
        hide_denied: false,
    };
    let mut report = render_result(&result, "", report);
    ToolFailure::refusal(
        "strict-losses",
        message,
        json!({"losses":report["losses"].take(),"totalLosses":report["totalLosses"],
            "truncated":report["truncated"]}),
    )
}

fn export(
    host: &api::Carve,
    tree: &api::Tree,
    target: &str,
    settings: &api::RenderOptions,
    maximum: Option<usize>,
) -> Result<Value, ToolFailure> {
    let mut common = carve2::export::CommonExportOptions::default();
    common.smart_typography = settings.smart_typography;
    common.strict_losses = settings.strict_losses;
    common.profile = settings.profile;
    common.max_losses = usize::MAX;
    let written = match target {
        "markdown" => {
            let mut options = carve2::export::MarkdownExportOptions::default();
            options.common = common;
            options.heading_shift = Some(settings.heading_shift);
            host.write_to(target, tree, &options)
        }
        "plain" => {
            let mut options = carve2::export::PlainTextExportOptions::default();
            options.common = common;
            host.write_to(target, tree, &options)
        }
        "ansi" => {
            let mut options = carve2::export::AnsiExportOptions::default();
            options.common = common;
            host.write_to(target, tree, &options)
        }
        _ => return Err(format!("Unknown render target {target}").into()),
    }
    .map_err(|error| render_failure(&error, maximum))?;
    Ok(json!({"output":written.output,"diagnostics":written.diagnostics}))
}

/// Renders a document, with its includes expanded where a scope is given.
/// Returns the engine result and the include report.
pub(crate) fn render_document(
    source: &str,
    target: &str,
    settings: &RenderSettings,
    scope: Option<&IncludeScope>,
    maximum: Option<usize>,
) -> Result<(Value, Option<Value>), ToolFailure> {
    let host = settings.host()?;
    let mut options = settings.options.clone();
    // The report counts every loss, so the engine must not leave any out.
    options.max_losses = usize::MAX;
    let included = scope
        .map(|scope| parse_included(source, scope, settings))
        .transpose()?;
    if target != "html" {
        let tree = match &included {
            Some(included) => included.tree.clone(),
            None => host
                .parse(source, &settings.parse_options())
                .map_err(|error| error.to_string())?,
        };
        let written = export(&host, &tree, target, &options, maximum)?;
        return Ok((written, included.map(|included| included.report)));
    }
    // Rendered from source, not from the included tree: only then does the
    // engine say where a loss is.
    // The report has the causes, and the findings of this expansion are dropped.
    options.includes = scope.map(|scope| scope.config_for(false)).transpose()?;
    let mut rendered = host
        .render_with_diagnostics(source, &options)
        .map_err(|error| render_failure(&error, maximum))?;
    if let Some(included) = &included {
        rendered
            .diagnostics
            .retain(|entry| entry.channel.as_str() != "parse");
        add_include_paths(&mut rendered.diagnostics, &included.tree)?;
    }
    let refused = |entry: &&api::Entry| {
        entry.channel.as_str() == "render-loss" && entry.severity.as_str() == "error"
    };
    if options.strict_losses && rendered.diagnostics.iter().any(|entry| refused(&entry)) {
        return Err(strict_failure(
            "The render lost content and strictLosses is on; no output was produced.".into(),
            &json!(rendered.diagnostics),
            maximum,
        ));
    }
    Ok((
        json!({"html":rendered.html,"diagnostics":rendered.diagnostics}),
        included.map(|included| included.report),
    ))
}

fn include_resolver(root: PathBuf, scope: IncludeScope, causes: bool) -> api::Resolver {
    Arc::new(move |request: &api::Request<'_>| {
        use api::Cause;
        if Path::new(request.path).is_absolute() {
            return Err(Cause::OutsideRoot);
        }
        let code = request.options.code.is_some();
        let mut snapshot = scope.snapshot();
        let mut base = request
            .from
            .map(crate::workspace::relative_path)
            .unwrap_or_default();
        base.pop();
        let lexical = crate::workspace::rooted_normalize(&base.join(request.path))
            .ok_or(Cause::OutsideRoot)?;
        let key = (lexical, code);
        let (id, canonical) = match snapshot.found.get(&key) {
            Some(answer) => answer.clone(),
            None => {
                let answer = find_include(&root, &key.0, code, &scope);
                snapshot.found.insert(key.clone(), answer.clone());
                answer
            }
        }?;
        if let Some(text) = scope.replacements.get(&id) {
            return Ok(api::IncludeAnswer::new(text.clone().into_bytes(), id));
        }
        match snapshot.read(&canonical) {
            Ok(bytes) => {
                snapshot.texts.insert(id.clone(), bytes.clone());
                Ok(api::IncludeAnswer::new(bytes.to_vec(), id))
            }
            Err(Refusal::Cause(cause)) => Err(cause),
            Err(Refusal::TooLarge) if !causes => Err(Cause::Unreadable),
            // Filler for the engine to refuse by its size.
            Err(Refusal::TooLarge) => {
                #[cfg(test)]
                {
                    snapshot.fillers += 1;
                }
                Ok(api::IncludeAnswer::new(vec![b' '; INCLUDE_BYTES + 1], id))
            }
            // The engine reports the cycle before it looks at the text.
            Err(Refusal::NoRoom) if scope.source_path.as_ref() == Some(&id) => {
                Ok(api::IncludeAnswer::new(Vec::new(), id))
            }
            Err(Refusal::NoRoom) => {
                let target = crate::workspace::relative_string(&key.0);
                snapshot.without_room.insert(target);
                Err(Cause::Unreadable)
            }
        }
    })
}

/// The id and the canonical path of the file a path leads to.
fn find_include(
    root: &Path,
    lexical: &Path,
    code: bool,
    scope: &IncludeScope,
) -> Result<(String, PathBuf), api::Cause> {
    use api::Cause;
    // Refused before the file is looked up, so the answer does not say whether it exists.
    let refused = |path: &Path| {
        crate::workspace::hidden_path_refusal(path).is_some()
            || (!code && crate::workspace::document_path_refusal(path).is_some())
    };
    if refused(lexical) {
        return Err(Cause::OutsideRoot);
    }
    let requested = root.join(lexical);
    let canonical = std::fs::canonicalize(&requested).map_err(|_| Cause::NotFound)?;
    let resolved = canonical
        .strip_prefix(root)
        .map_err(|_| Cause::OutsideRoot)?;
    let lexical_id = crate::workspace::relative_string(lexical);
    let id = crate::workspace::relative_string(resolved);
    if scope
        .allowed
        .as_ref()
        .is_some_and(|paths| !paths.contains(&lexical_id) || !paths.contains(&id))
    {
        return Err(Cause::OutsideRoot);
    }
    if refused(resolved) {
        return Err(Cause::OutsideRoot);
    }
    if !std::fs::metadata(&canonical).is_ok_and(|metadata| metadata.is_file()) {
        return Err(Cause::Unreadable);
    }
    Ok((id, canonical))
}

pub(crate) fn parse_included(
    source: &str,
    scope: &IncludeScope,
    settings: &RenderSettings,
) -> Result<Included, String> {
    let mut options = settings.parse_options();
    options.includes = Some(scope.config()?);
    let mut parsed = settings
        .host()?
        .parse_with_diagnostics(source, &options)
        .map_err(|error| error.to_string())?;
    name_size_refusals(&mut parsed.diagnostics, &parsed.tree, scope)?;
    let mut texts = Texts::new(source, Some(scope));
    let warnings: Vec<Value> = parsed
        .diagnostics
        .iter()
        .filter(|entry| is_include_finding(entry))
        .map(|entry| {
            let offset = entry.range.map_or(0, |range| range.start_offset);
            let (line, column) = texts.get(entry.file.as_deref()).line_column(offset);
            let mut warning = json!({"rule":entry.code,"message":entry.message,
                "line":line,"column":column});
            if let Some(file) = &entry.file {
                warning["file"] = json!(file);
            }
            warning
        })
        .collect();
    Ok(Included {
        report: json!({"rootIndex":scope.root_index,"warnings":warnings,
            "dependencies":dependencies(&parsed.tree, scope),
            "suppressedWarnings":parsed.suppressed_diagnostics}),
        tree: parsed.tree,
    })
}

/// The place of an include directive in a tree.
#[derive(Clone)]
struct Directive {
    path: String,
    /// The file it names, as written.
    target: String,
    file: Option<String>,
    range: api::ByteRange,
    included_by: Vec<api::IncludedBy>,
    expanded: bool,
}

impl Directive {
    /// Whether `chain` leads here. The top-level document may be unnamed.
    fn is_reached_by(&self, chain: &[api::IncludedBy]) -> bool {
        self.included_by.len() == chain.len()
            && self.included_by.iter().zip(chain).all(|(own, other)| {
                own.range == other.range
                    && (own.file == other.file || own.file.is_none() || other.file.is_none())
            })
    }
}

fn directives(tree: &Value) -> Vec<Directive> {
    let mut found: Vec<Directive> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    for (path, node) in crate::server::ast_nodes(tree) {
        while open
            .last()
            .is_some_and(|&outer| !path.starts_with(&format!("{}/", found[outer].path)))
        {
            open.pop();
        }
        let Some(pos) = node.get("pos").filter(|_| node["type"] == "include") else {
            continue;
        };
        let offset = |key: &str| pos[key].as_u64().unwrap_or(0) as usize;
        let included_by = open
            .iter()
            .map(|&outer| api::IncludedBy::new(found[outer].file.clone(), found[outer].range))
            .collect();
        open.push(found.len());
        found.push(Directive {
            path,
            target: node["path"].as_str().unwrap_or("").to_owned(),
            file: pos["file"].as_str().map(str::to_owned),
            range: api::ByteRange::new(offset("startOffset"), offset("endOffset")),
            included_by,
            expanded: node.contains_key("children"),
        });
    }
    found
}

/// Gives include findings the tree path of the directive they are about. A
/// file included twice has the same directive twice. The inclusion chain tells
/// them apart, but the engine gives every loss the first chain; losses come in
/// the tree order of the unexpanded directives instead.
fn add_include_paths(entries: &mut [api::Entry], tree: &api::Tree) -> Result<(), String> {
    let wants_path = |entry: &api::Entry| is_include_finding(entry) && entry.path.is_none();
    if !entries.iter().any(wants_path) {
        return Ok(());
    }
    let tree =
        crate::server::json_value(&api::encode_tree(tree)).map_err(|error| error.to_string())?;
    let mut places = HashMap::<_, Vec<Directive>>::new();
    let mut unexpanded = HashMap::<_, VecDeque<Directive>>::new();
    for directive in directives(&tree) {
        let key = (directive.file.clone(), directive.range.start_offset);
        if !directive.expanded {
            unexpanded
                .entry(key.clone())
                .or_default()
                .push_back(directive.clone());
        }
        places.entry(key).or_default().push(directive);
    }
    for entry in entries.iter_mut().filter(|entry| wants_path(entry)) {
        let Some(range) = entry.range else { continue };
        let key = (entry.file.clone(), range.start_offset);
        let directive = if entry.channel.as_str() == "render-loss" {
            unexpanded.get_mut(&key).and_then(VecDeque::pop_front)
        } else {
            places
                .get(&key)
                .into_iter()
                .flatten()
                .find(|directive| directive.is_reached_by(&entry.included_by))
                .cloned()
        };
        if let Some(directive) = directive {
            entry.path = Some(directive.path);
            entry.included_by = directive.included_by;
        }
    }
    Ok(())
}

/// Reports the includes the snapshot had no room for as refused by size.
fn name_size_refusals(
    entries: &mut [api::Entry],
    tree: &api::Tree,
    scope: &IncludeScope,
) -> Result<(), String> {
    let snapshot = scope.snapshot();
    if snapshot.without_room.is_empty() {
        return Ok(());
    }
    let tree =
        crate::server::json_value(&api::encode_tree(tree)).map_err(|error| error.to_string())?;
    let refused: BTreeSet<_> = directives(&tree)
        .into_iter()
        .filter(|directive| {
            let from = directive.file.as_deref().or(scope.source_path.as_deref());
            include_target(from, &directive.target)
                .is_some_and(|target| snapshot.without_room.contains(&target))
        })
        .map(|directive| (directive.file, directive.range.start_offset))
        .collect();
    for entry in entries {
        let start = entry.range.map_or(0, |range| range.start_offset);
        if entry.code.as_str() != "include-unreadable"
            || !refused.contains(&(entry.file.clone(), start))
        {
            continue;
        }
        if let Some(message) = entry.message.strip_suffix("the file cannot be read.") {
            entry.message = format!(
                "{message}the included texts reach the size cap of {SNAPSHOT_BYTES} bytes."
            );
            entry.code = "include-budget".into();
        }
    }
    Ok(())
}

fn is_include_finding(entry: &api::Entry) -> bool {
    entry.code.as_str().starts_with("include")
}

/// One row per file an include names, `resolved` when any directive read it.
fn dependencies(tree: &api::Tree, scope: &IncludeScope) -> Vec<Value> {
    let mut rows: Vec<Value> = Vec::new();
    for dependency in api::include_dependencies(tree) {
        let read = dependency.file.is_some();
        let Some(path) = dependency.file.or_else(|| {
            let from = dependency.from.as_deref().or(scope.source_path.as_deref());
            include_target(from, &dependency.path)
        }) else {
            continue;
        };
        match rows.iter_mut().find(|row| row["path"] == path) {
            Some(row) if read => row["resolved"] = json!(true),
            Some(_) => {}
            None => rows.push(json!({"path":path,"resolved":read})),
        }
    }
    rows
}

pub(crate) fn call(request: Value) -> Result<Value, String> {
    call_or_error(&request)?.map_err(|error| error_message(&error))
}

fn error_message(error: &Value) -> String {
    let message = error["message"].as_str();
    message.unwrap_or("Carve 0.2 call failed").to_string()
}

/// The reply of an engine call, or the engine's own error object.
fn call_or_error(request: &Value) -> Result<Result<Value, Value>, String> {
    let response_text = api::json::call(&request.to_string());
    let mut decoder = serde_json::Deserializer::from_str(&response_text);
    decoder.disable_recursion_limit();
    let mut response: Value = Value::deserialize(&mut decoder)
        .map_err(|error| format!("Carve 0.2 response was invalid: {error}"))?;
    Ok(match response.get_mut("ok") {
        Some(value) => Ok(value.take()),
        None => Err(response["error"].take()),
    })
}

pub(crate) fn parse(source: &str, positions: bool) -> Result<Value, String> {
    let mut reply = call(json!({"call":"parse", "source":source, "positions":positions}))?;
    Ok(reply["tree"].take())
}

fn holds_note(tree: &Value) -> bool {
    crate::server::ast_nodes(tree).iter().any(|(_, node)| {
        matches!(
            node.get("type").and_then(Value::as_str),
            Some("footnote_ref" | "inline_footnote")
        )
    })
}

/// Whether a Djot document may refer to a note. Carve reads Djot notes differently, so the
/// tree only tells that a mark is no literal text, and the source that it is no inline note.
pub(crate) fn may_refer_to_djot_note(tree: &Value, source: &str) -> bool {
    static DEFINITION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?m)^[ \t]*\[\^[^\]\n]*\]:(?:\s|$)")
            .expect("the definition pattern is valid")
    });
    holds_note(tree) && DEFINITION.replace_all(source, "").contains("[^")
}

/// The generated ids of notes and their references, which only the renderer
/// allocates (C2-H-202). `tree` is the JSON value of the document that
/// `render` writes as HTML; it is rendered only where it holds a note.
fn footnote_anchors(
    tree: &Value,
    render: impl FnOnce(&api::RenderOptions) -> Result<String, api::Error>,
) -> Result<Vec<String>, String> {
    // The renderer escapes `<` in text, so a match is an element it wrote or raw HTML of the document.
    static ANCHOR: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r##"<li id="(fn[0-9]+(?:-[0-9]+)*)"|<a id="(fnref[0-9]+(?:-[0-9]+)*)" href="#fn[^"]*" role="doc-noteref""##,
        )
        .expect("the anchor pattern is valid")
    });
    if !holds_note(tree) {
        return Ok(Vec::new());
    }
    let html = render(&api::RenderOptions::default()).map_err(|error| error.to_string())?;
    Ok(ANCHOR
        .captures_iter(&html)
        .filter_map(|found| found.get(1).or_else(|| found.get(2)))
        .map(|id| id.as_str().to_owned())
        .collect())
}

pub(crate) fn included_footnote_anchors(
    tree: &Value,
    included: &Included,
) -> Result<Vec<String>, String> {
    footnote_anchors(tree, |options| api::render_tree(&included.tree, options))
}

pub(crate) fn source_footnote_anchors(tree: &Value, source: &str) -> Result<Vec<String>, String> {
    footnote_anchors(tree, |options| api::render(source, options))
}

pub(crate) fn format(source: &str, align_tables: bool) -> Result<Value, String> {
    call(json!({"call":"formatWithDiagnostics", "source":source,
        "options":{"alignTables":align_tables}}))
}

/// Losses one refused write names; the TypeScript server uses the same number.
const MAX_NAMED_WRITE_LOSSES: usize = 3;

/// Writes a tree as Carve source, and names the first losses where the source cannot hold all of it.
pub(crate) fn write_source(tree: &Value) -> Result<String, String> {
    let request = json!({"call":"write", "tree":tree, "target":"carve", "options":{}});
    let refused = match call_or_error(&request)? {
        Ok(mut reply) => {
            return match reply["output"].take() {
                Value::String(source) => Ok(source),
                _ => Err("Carve writer returned no source".into()),
            };
        }
        Err(error) => error,
    };
    let losses: Vec<String> = refused["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["channel"] == "render-loss")
        .map(|entry| {
            let path = entry["path"].as_str().filter(|path| !path.is_empty());
            let code = entry["code"].as_str().unwrap_or_default();
            format!("{code} at {}", path.unwrap_or("/"))
        })
        .collect();
    if losses.is_empty() {
        return Err(error_message(&refused));
    }
    let more = losses.len().saturating_sub(MAX_NAMED_WRITE_LOSSES);
    let mut named = losses[..losses.len() - more].join(", ");
    if more > 0 {
        named.push_str(&format!(", {more} more"));
    }
    Err(format!(
        "Carve source cannot hold this document without a loss: {named}."
    ))
}

pub(crate) fn render_source(source: &str, target: &str) -> Result<Value, ToolFailure> {
    let (result, _) = render_document(source, target, &RenderSettings::default(), None, None)?;
    let field = if target == "html" { "html" } else { "output" };
    Ok(render_result(&result, field, LossReport::default()))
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
    scope: Option<&IncludeScope>,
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
    options.includes = scope.map(IncludeScope::config).transpose()?;
    let mut entries = api::lint(source, &options)
        .map_err(|error| error.to_string())?
        .diagnostics;
    if options.includes.is_some() {
        let mut parse_options = api::ParseOptions::default();
        parse_options.includes.clone_from(&options.includes);
        let parsed = api::Carve::default()
            .parse_with_diagnostics(source, &parse_options)
            .map_err(|error| error.to_string())?;
        add_include_findings(&mut entries, parsed.diagnostics);
        add_include_paths(&mut entries, &parsed.tree)?;
        if let Some(scope) = scope {
            name_size_refusals(&mut entries, &parsed.tree, scope)?;
        }
    }
    if options.includes.is_none() && entries.iter().any(is_include_finding) {
        let tree =
            api::parse(source, &api::ParseOptions::default()).map_err(|error| error.to_string())?;
        add_include_paths(&mut entries, &tree)?;
    }
    let mut texts = Texts::new(source, scope);
    Ok(entries
        .iter()
        .map(|entry| lint_row(entry, scope, &mut texts))
        .collect())
}

/// The parse stage reports some include findings that lint does not.
fn add_include_findings(entries: &mut Vec<api::Entry>, parsed: Vec<api::Entry>) {
    for finding in parsed.into_iter().filter(is_include_finding) {
        if !entries.iter().any(|entry| {
            entry.code == finding.code && entry.file == finding.file && entry.range == finding.range
        }) {
            entries.push(finding);
        }
    }
}

fn located(text: &Positions, range: Option<api::ByteRange>) -> Value {
    let (start, end) = range.map_or((0, 0), |range| (range.start_offset, range.end_offset));
    let (line, column) = text.line_column(start);
    json!({"start":text.units(start),"end":text.units(end),"line":line,"column":column})
}

fn lint_row(entry: &api::Entry, scope: Option<&IncludeScope>, texts: &mut Texts<'_>) -> Value {
    let mut row = located(texts.get(entry.file.as_deref()), entry.range);
    row["rule"] = json!(entry.code);
    row["message"] = json!(entry.message);
    row["severity"] = json!(entry.severity);
    row["channel"] = json!(entry.channel);
    row["resourceUri"] = json!(format!("carve://lint-rules/{}", entry.code));
    if let Some(path) = &entry.path {
        row["path"] = json!(path);
    }
    if let Some(file) = &entry.file {
        row["file"] = json!(file);
    }
    if !entry.included_by.is_empty() {
        row["includedBy"] = entry
            .included_by
            .iter()
            .map(|site| {
                let mut row = located(texts.get(site.file.as_deref()), Some(site.range));
                let file = site.file.as_ref();
                if let Some(file) = file.or(scope.and_then(|scope| scope.source_path.as_ref())) {
                    row["file"] = json!(file);
                }
                row
            })
            .collect();
    }
    row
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
    let positions = Positions::new(source);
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
                    let (line, column) = positions.line_column(start as usize);
                    row["line"] = json!(line);
                    row["column"] = json!(column);
                }
            }
            row
        })
        .collect();
    Ok(json!({"value":result["source"],"report":{"schemaVersion":3,
        "sourceFormat":from,"diagnostics":diagnostics}}))
}

/// Losses listed when the call names no maximum; the total counts all of them.
const DEFAULT_RENDER_LOSSES: usize = 100;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct LossReport {
    pub maximum: Option<usize>,
    /// Leaves out denied destinations, which are blanked either way.
    pub hide_denied: bool,
}

pub(crate) fn render_result(result: &Value, field: &str, report: LossReport) -> Value {
    let empty = Vec::new();
    let diagnostics = result["diagnostics"].as_array().unwrap_or(&empty);
    let is_loss = |entry: &Value| entry["channel"] == "render-loss";
    let losses: Vec<_> = diagnostics
        .iter()
        .filter(|entry| {
            is_loss(entry) && !(report.hide_denied && entry["code"] == "destination-denied")
        })
        .collect();
    let maximum = report.maximum.unwrap_or(DEFAULT_RENDER_LOSSES);
    let mut room = maximum.max(DEFAULT_RENDER_LOSSES);
    let kept: Vec<_> = diagnostics
        .iter()
        .filter(|entry| {
            let keep = !is_loss(entry) || room > 0;
            room -= usize::from(is_loss(entry) && keep);
            keep
        })
        .collect();
    json!({"value": result[field], "losses": losses.iter().take(maximum).collect::<Vec<_>>(),
        "totalLosses": losses.len(),
        "truncated": losses.len() > maximum,
        "diagnostics": kept})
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

pub(crate) fn reversible_patch(before: &Value, after: &Value) -> Result<Value, ToolFailure> {
    let forward = create_patch(before, after)?;
    let inverse = create_patch(after, before)?;
    let operations = |patch: &Value| patch["operations"].as_array().cloned().unwrap_or_default();
    let (before_fingerprint, after_fingerprint) = (
        crate::ast_patch2::fingerprint(before),
        crate::ast_patch2::fingerprint(after),
    );
    let applied = apply_patch(before, &operations(&forward))?;
    verify_reversal(
        applied["source"].as_str().unwrap_or_default(),
        &operations(&inverse),
        &after_fingerprint,
        &before_fingerprint,
    )?;
    Ok(
        json!({"version":1,"forward":forward["operations"],"inverse":inverse["operations"],
        "beforeFingerprint":before_fingerprint,"afterFingerprint":after_fingerprint,
        "changes":forward["changes"]}),
    )
}

/// Checks that `inverse` undoes a patch from the source it produced alone: a
/// host-only node id, for one, is lost there.
pub(crate) fn verify_reversal(
    source: &str,
    inverse: &[Value],
    fingerprint: &str,
    restored_fingerprint: &str,
) -> Result<(), ToolFailure> {
    let restores = || -> Result<bool, String> {
        let fresh = parse(source, false)?;
        if crate::ast_patch2::fingerprint(&fresh) != fingerprint {
            return Ok(false);
        }
        let restored = apply_patch(&fresh, inverse)?;
        let restored = parse(restored["source"].as_str().unwrap_or_default(), false)?;
        Ok(crate::ast_patch2::fingerprint(&restored) == restored_fingerprint)
    };
    if restores().unwrap_or(false) {
        return Ok(());
    }
    Err(ToolFailure::refusal(
        "not-reversible",
        "The patch cannot be reversed: its result holds node ids or structure that Carve source does not keep.",
        Value::Null,
    ))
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
    let source = write_source(&patched)?;
    let mut reparsed = crate::ast_patch2::without_positions(&parse(&source, false)?);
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
            render_source("= Title\n", "html").unwrap()["value"],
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
