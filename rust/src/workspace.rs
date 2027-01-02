use std::sync::Arc;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
};

use atomic_write_file::OpenOptions as AtomicOpenOptions;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    engine2::{IncludeScope, RenderSettings},
    server::{MAX_SOURCE_BYTES, ast_nodes, lint_scoped},
    tree_walk::child_entries,
};

const EXTENSIONS: &[&str] = &[
    "crv", "carve", "md", "markdown", "txt", "html", "htm", "djot",
];
pub(crate) const CARVE_ENGINE_VERSION: &str = carve2::api::VERSION;

#[derive(Debug, Clone)]
struct Root(PathBuf);

#[derive(Debug, Clone)]
pub struct Workspace {
    roots: Vec<Root>,
    allow_write: bool,
    review: ReviewConfiguration,
}

#[derive(Debug, Clone, Default)]
pub struct ReviewConfiguration {
    pub max_depth: Option<usize>,
    pub limit: Option<usize>,
    pub github: bool,
    pub exclude: Vec<String>,
    pub check_links: Option<bool>,
    pub check_anchors: Option<bool>,
}

/// What a workspace review reads and checks.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Scan {
    pub max_depth: usize,
    pub limit: usize,
    pub github: bool,
    pub check_links: bool,
    pub check_anchors: bool,
    /// Also resolves includes, and fails an incomplete scan.
    pub strict: bool,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn include_project_warning(path: &str, line: u64, column: u64, message: String) -> Value {
    json!({"rule":"include-warning","code":"CARVE_PROJECT_INCLUDE_WARNING",
        "severity":"error","suggestion":"Fix the include target or line range before publishing.",
        "message":message,"path":path,"line":line,"column":column})
}

/// A path as text. Bytes that are not UTF-8 are written as `\xFF`, so two names
/// that differ only there stay apart. A name that spells such an escape itself
/// has its backslash written as `\x5C`.
pub(crate) fn relative_string(path: &Path) -> String {
    let mut text = String::new();
    for part in path.components() {
        if !text.is_empty() {
            text.push('/');
        }
        for chunk in part.as_os_str().as_encoded_bytes().utf8_chunks() {
            let mut pieces = chunk.valid().split('\\');
            text.push_str(pieces.next().unwrap_or_default());
            for piece in pieces {
                text.push_str(if spelled_byte(piece).is_some() {
                    "\\x5C"
                } else {
                    "\\"
                });
                text.push_str(piece);
            }
            for byte in chunk.invalid() {
                text.push_str(&format!("\\x{byte:02X}"));
            }
        }
    }
    text
}

/// The byte that text after a backslash spells as `xFF`.
fn spelled_byte(text: &str) -> Option<u8> {
    let digits = text.strip_prefix('x')?.get(..2)?;
    let hex = |digit: u8| matches!(digit, b'0'..=b'9' | b'A'..=b'F');
    digits
        .bytes()
        .all(hex)
        .then(|| u8::from_str_radix(digits, 16).ok())?
}

/// The path that `relative_string` wrote as `text`.
#[cfg(unix)]
pub(crate) fn relative_path(text: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let mut pieces = text.split('\\');
    let mut bytes = pieces.next().unwrap_or_default().as_bytes().to_vec();
    for piece in pieces {
        // No other byte is ever escaped, so none can spell a separator or a dot.
        match spelled_byte(piece).filter(|byte| *byte == b'\\' || !byte.is_ascii()) {
            Some(byte) => {
                bytes.push(byte);
                bytes.extend_from_slice(&piece.as_bytes()[3..]);
            }
            None => {
                bytes.push(b'\\');
                bytes.extend_from_slice(piece.as_bytes());
            }
        }
    }
    std::ffi::OsString::from_vec(bytes).into()
}

#[cfg(not(unix))]
pub(crate) fn relative_path(text: &str) -> PathBuf {
    text.into()
}

/// Why a root-relative path is not a workspace document, or `None` when it is.
///
/// Applied to the path as requested AND as resolved, so a symlink such as
/// `docs/env.md -> ../.env` is refused by the second check.
pub fn document_path_refusal(relative: &Path) -> Option<&'static str> {
    if let Some(refusal) = hidden_path_refusal(relative) {
        return Some(refusal);
    }
    if !supported(relative) {
        return Some("Unsupported document extension.");
    }
    None
}

/// The part of the document policy that also binds a `@code` include of a source file.
pub fn hidden_path_refusal(relative: &Path) -> Option<&'static str> {
    if relative.components().any(|part| {
        let value = part.as_os_str().to_string_lossy();
        value.starts_with('.') || matches!(value.as_ref(), "node_modules" | "vendor" | "target")
    }) {
        return Some(
            "Hidden paths and dependency directories are not readable workspace documents.",
        );
    }
    None
}

fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| EXTENSIONS.contains(&value.to_ascii_lowercase().as_str()))
}

impl Workspace {
    pub fn new(
        roots: &[PathBuf],
        allow_write: bool,
        review: ReviewConfiguration,
    ) -> Result<Self, String> {
        let mut canonical = Vec::new();
        for root in roots {
            let root = fs::canonicalize(root).map_err(|error| {
                format!("Cannot open workspace root {}: {error}", root.display())
            })?;
            if !root.is_dir() {
                return Err("A configured workspace root is not a directory.".into());
            }
            if !canonical.iter().any(|existing: &Root| existing.0 == root) {
                canonical.push(Root(root));
            }
        }
        Ok(Self {
            roots: canonical,
            allow_write,
            review,
        })
    }

    pub fn root_count(&self) -> usize {
        self.roots.len()
    }
    pub fn allow_write(&self) -> bool {
        self.allow_write
    }
    pub fn review_max_depth(&self) -> usize {
        self.review.max_depth.unwrap_or(10)
    }
    pub fn review_limit(&self) -> usize {
        self.review.limit.unwrap_or(500)
    }
    pub fn review_github(&self) -> bool {
        self.review.github
    }
    pub fn check_links(&self) -> bool {
        self.review.check_links.unwrap_or(true)
    }
    pub fn check_anchors(&self) -> bool {
        self.review.check_anchors.unwrap_or(true)
    }

    fn requested(&self, root_index: usize, path: &str) -> Result<(&Root, PathBuf), String> {
        let root = self.roots.get(root_index).ok_or_else(|| {
            format!("Unknown root index {root_index}. Configure a root when starting carve-mcp.")
        })?;
        let relative = relative_path(path);
        if relative.is_absolute()
            || relative.components().any(|part| {
                matches!(
                    part,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err("Workspace path escapes the configured root.".into());
        }
        if let Some(refusal) = document_path_refusal(&relative) {
            return Err(refusal.into());
        }
        Ok((root, root.0.join(relative)))
    }

    fn check_resolved(root: &Root, canonical: &Path) -> Result<(), String> {
        let relative = canonical
            .strip_prefix(&root.0)
            .map_err(|_| "Resolved path escapes the configured workspace root.".to_owned())?;
        match document_path_refusal(relative) {
            Some(refusal) => Err(format!("Resolved path refused: {refusal}")),
            None => Ok(()),
        }
    }

    pub(crate) fn include_scope(
        &self,
        root_index: usize,
        source_path: Option<&str>,
    ) -> Result<IncludeScope, String> {
        let root = self.roots.get(root_index).ok_or_else(|| {
            format!("Unknown root index {root_index}. Configure a root when starting carve-mcp.")
        })?;
        let source_path = source_path
            .map(|value| {
                if value.is_empty() {
                    return Err("sourcePath must not be empty.".to_owned());
                }
                let path = relative_path(value);
                // A name with escaped bytes comes from a listing, not from Windows.
                let path = match path.to_str() {
                    Some(text) if text == value => PathBuf::from(value.replace('\\', "/")),
                    _ => path,
                };
                if path.is_absolute()
                    || path.components().any(|part| {
                        matches!(
                            part,
                            Component::ParentDir | Component::RootDir | Component::Prefix(_)
                        )
                    })
                {
                    return Err("sourcePath must stay inside the configured root.".to_owned());
                }
                Ok(relative_string(&path))
            })
            .transpose()?;
        Ok(IncludeScope::new(root_index, root.0.clone(), source_path))
    }

    /// Whether a readable document exists at `path`, scanned or not.
    pub(crate) fn has_document(&self, root_index: usize, path: &str) -> bool {
        self.requested(root_index, path)
            .is_ok_and(|(root, requested)| {
                fs::canonicalize(requested).is_ok_and(|canonical| {
                    Self::check_resolved(root, &canonical).is_ok() && canonical.is_file()
                })
            })
    }

    pub fn read(&self, root_index: usize, path: &str) -> Result<Value, String> {
        let (root, requested) = self.requested(root_index, path)?;
        let canonical = fs::canonicalize(&requested)
            .map_err(|_| format!("Workspace file not found: {path}"))?;
        Self::check_resolved(root, &canonical)?;
        let metadata = fs::metadata(&canonical).map_err(|error| error.to_string())?;
        if !metadata.is_file() {
            return Err("Path is not a regular file.".into());
        }
        if metadata.len() > MAX_SOURCE_BYTES as u64 {
            return Err(format!("File exceeds the {MAX_SOURCE_BYTES}-byte limit."));
        }
        let bytes = fs::read(canonical).map_err(|error| error.to_string())?;
        if bytes.contains(&0) {
            return Err("Binary files are not supported.".into());
        }
        let content = String::from_utf8(bytes.clone())
            .map_err(|_| format!("Workspace file is not valid UTF-8: {path}"))?;
        Ok(
            json!({"rootIndex": root_index, "path": path, "content": content, "sha256": digest(&bytes), "bytes": bytes.len()}),
        )
    }

    pub fn list(&self, root_index: usize, max_depth: usize, limit: usize) -> Result<Value, String> {
        let root = self.roots.get(root_index).ok_or_else(|| {
            format!("Unknown root index {root_index}. Configure a root when starting carve-mcp.")
        })?;
        if max_depth > 25 {
            return Err("maxDepth must be an integer from 0 to 25.".into());
        }
        if !(1..=2_000).contains(&limit) {
            return Err("limit must be an integer from 1 to 2000.".into());
        }
        let mut files = Vec::new();
        let mut truncated = false;
        fn visit(
            base: &Path,
            directory: &Path,
            depth: usize,
            bounds: (usize, usize),
            files: &mut Vec<String>,
            truncated: &mut bool,
            excluded: &[String],
        ) -> Result<(), String> {
            let mut entries = fs::read_dir(directory)
                .map_err(|error| error.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| error.to_string())?;
            // Byte order of UTF-8 is code point order; the slash places a
            // directory where its files stand in the sorted full paths.
            entries.sort_by_cached_key(|entry| {
                let directory = entry.file_type().is_ok_and(|kind| kind.is_dir());
                let name = relative_string(Path::new(&entry.file_name()));
                if directory { name + "/" } else { name }
            });
            for entry in entries {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let relative = relative_string(
                    entry
                        .path()
                        .strip_prefix(base)
                        .expect("entry remains below root"),
                );
                if excluded
                    .iter()
                    .any(|value| relative == *value || relative.starts_with(&format!("{value}/")))
                {
                    continue;
                }
                let kind = entry.file_type().map_err(|error| error.to_string())?;
                if kind.is_symlink() {
                    continue;
                }
                if kind.is_dir()
                    && depth < bounds.0
                    && !matches!(name.as_str(), "node_modules" | "vendor" | "target")
                {
                    visit(
                        base,
                        &entry.path(),
                        depth + 1,
                        bounds,
                        files,
                        truncated,
                        excluded,
                    )?;
                } else if kind.is_file() && supported(&entry.path()) {
                    if files.len() == bounds.1 {
                        *truncated = true;
                        return Ok(());
                    }
                    files.push(relative_string(
                        entry
                            .path()
                            .strip_prefix(base)
                            .expect("entry remains below root"),
                    ));
                }
                if *truncated {
                    return Ok(());
                }
            }
            Ok(())
        }
        visit(
            &root.0,
            &root.0,
            0,
            (max_depth, limit),
            &mut files,
            &mut truncated,
            &self.review.exclude,
        )?;
        Ok(
            json!({"rootIndex": root_index, "files": files, "truncated": truncated, "maxDepth": max_depth, "limit": limit}),
        )
    }

    pub fn write(
        &self,
        root_index: usize,
        path: &str,
        content: &str,
        expected: Option<&str>,
        dry_run: bool,
    ) -> Result<Value, String> {
        if !self.allow_write {
            return Err(
                "Workspace writes are disabled. Start carve-mcp with --allow-write to enable them."
                    .into(),
            );
        }
        if content.len() > MAX_SOURCE_BYTES {
            return Err(format!(
                "Content exceeds the {MAX_SOURCE_BYTES}-byte limit."
            ));
        }
        let (root, target) = self.requested(root_index, path)?;
        let parent = fs::canonicalize(target.parent().ok_or("Workspace path has no parent.")?)
            .map_err(|_| format!("Workspace directory not found for {path}."))?;
        if !parent.starts_with(&root.0) {
            return Err("Resolved parent escapes the configured workspace root.".into());
        }
        Self::check_resolved(
            root,
            &parent.join(
                target
                    .file_name()
                    .ok_or("Workspace path has no file name.")?,
            ),
        )?;
        if let Ok(canonical) = fs::canonicalize(&target) {
            Self::check_resolved(root, &canonical)?;
        }
        let existing = fs::read(&target).ok();
        let current = existing.as_deref().map(digest);
        if !dry_run && existing.is_some() && expected.is_none() {
            return Err("expectedSha256 is required when overwriting a file.".into());
        }
        if expected.is_some_and(|value| Some(value) != current.as_deref()) {
            return Err("File changed since it was read; expectedSha256 does not match.".into());
        }
        let next = digest(content.as_bytes());
        if !dry_run {
            let mut options = AtomicOpenOptions::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&target).map_err(|error| error.to_string())?;
            file.write_all(content.as_bytes())
                .map_err(|error| error.to_string())?;
            if let Some(before) = current.as_deref() {
                let latest = fs::read(&target).map_err(|error| error.to_string())?;
                if digest(&latest) != before {
                    return Err("File changed during the write; refusing to replace it.".into());
                }
            }
            file.commit().map_err(|error| error.to_string())?;
        }
        Ok(
            json!({"rootIndex": root_index, "path": path, "dryRun": dry_run, "created": existing.is_none(), "currentSha256": current, "sha256": next, "bytes": content.len()}),
        )
    }

    pub(crate) fn review(&self, root_index: usize, scan: Scan) -> Result<Value, String> {
        self.review_with_replacement(root_index, scan, None)
    }

    pub(crate) fn review_with_replacement(
        &self,
        root_index: usize,
        scan: Scan,
        replacement: Option<(&str, &str)>,
    ) -> Result<Value, String> {
        let Scan {
            max_depth,
            limit,
            github,
            check_links,
            check_anchors,
            strict,
        } = scan;
        let listing = self.list(root_index, max_depth, limit)?;
        let paths = listing["files"].as_array().expect("files array");
        let discovered = paths
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let mut sources = BTreeMap::new();
        let mut project_warnings = Vec::new();
        let mut total_bytes = 0usize;
        let mut size_truncated = false;
        for path in paths {
            let path = path.as_str().expect("string path");
            let read = match self.read(root_index, path) {
                Ok(read) => read,
                Err(error) => {
                    project_warnings.push(json!({"rule":"unreadable-document","code":"CARVE_PROJECT_UNREADABLE_DOCUMENT","severity":"warning","suggestion":"Make the file readable UTF-8 text or exclude it from the review.","message":format!("Document could not be reviewed: {error}"),"path":path,"line":1,"column":1}));
                    continue;
                }
            };
            let source = replacement.filter(|(name, _)| *name == path).map_or_else(
                || read["content"].as_str().unwrap_or_default(),
                |(_, value)| value,
            );
            let bytes = source.len();
            if total_bytes + bytes > 25_000_000 {
                size_truncated = true;
                break;
            }
            total_bytes += bytes;
            sources.insert(path.to_owned(), source.to_owned());
        }
        let mut include_dependencies = Vec::new();
        let mut include_adjustments = Vec::new();
        let mut unresolved_include = false;
        let mut suppressed_include_warnings = false;
        let mut expanded_anchors = BTreeMap::<String, BTreeSet<String>>::new();
        let mut include_findings = BTreeSet::new();
        let mut scope = self.include_scope(root_index, None)?;
        scope.allowed = Some(Arc::new(sources.keys().cloned().collect()));
        // Includes see the contents this review read, not a later state on disk.
        let sources = Arc::new(sources);
        scope.replacements = sources.clone();
        if strict {
            for (path, source) in sources.as_ref() {
                if folds_anchors(path) {
                    continue;
                }
                scope.source_path = Some(path.clone());
                let included = match crate::engine2::parse_included(
                    source,
                    &scope,
                    &RenderSettings::default(),
                ) {
                    Ok(included) => included,
                    Err(error) => {
                        project_warnings.push(include_project_warning(
                            path,
                            1,
                            1,
                            format!("Include validation failed: {error}"),
                        ));
                        continue;
                    }
                };
                let encoded = carve2::api::encode_tree_with(&included.tree, {
                    let mut options = carve2::api::EncodeOptions::default();
                    options.positions = false;
                    options
                });
                if let Ok(tree) = crate::server::json_value(&encoded) {
                    let mut ids = BTreeSet::new();
                    collect_anchor_ids(&tree, &mut ids, true);
                    ids.extend(crate::engine2::included_footnote_anchors(&tree, &included)?);
                    expanded_anchors.insert(path.clone(), ids);
                }
                for warning in included.report["warnings"].as_array().into_iter().flatten() {
                    let rule = warning["rule"].as_str().unwrap_or("");
                    let file = warning["file"].as_str().unwrap_or(path);
                    let line = warning["line"].as_u64().unwrap_or(1);
                    let column = warning["column"].as_u64().unwrap_or(1);
                    let message = warning["message"].as_str().unwrap_or("");
                    let new = include_findings.insert(finding_key(path, warning));
                    if matches!(
                        rule,
                        "include-heading-clamp" | "include-id-rename" | "include-footnote-rename"
                    ) {
                        include_adjustments.push(json!({"path":file,"rule":rule,"message":message,"line":line,"column":column}));
                        continue;
                    }
                    if !new {
                        continue;
                    }
                    let message = if matches!(rule, "include-unresolved" | "include-not-found") {
                        format!(
                            "{rule}: {message} Check the path and review scope (depth, limit, exclusions)."
                        )
                    } else {
                        format!("{rule}: {message}")
                    };
                    project_warnings.push(include_project_warning(file, line, column, message));
                }
                let suppressed = included.report["suppressedWarnings"].as_u64().unwrap_or(0);
                if suppressed > 0 {
                    suppressed_include_warnings = true;
                    project_warnings.push(include_project_warning(
                        path,
                        1,
                        1,
                        format!("{suppressed} additional include warnings were suppressed."),
                    ));
                }
                for dependency in included.report["dependencies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let resolved = dependency["resolved"] == true;
                    if !resolved {
                        unresolved_include = true;
                    }
                    include_dependencies.push(
                        json!({"path":path,"dependency":dependency["path"],"resolved":resolved}),
                    );
                }
            }
        }
        let mut files = Vec::new();
        let mut counts = BTreeMap::<String, usize>::new();
        let mut warning_count = 0;
        let platforms = if github {
            vec![crate::server::LintPlatform::Github]
        } else {
            vec![]
        };
        let mut linted = Vec::new();
        for (path, source) in sources.as_ref() {
            if folds_anchors(path) {
                continue;
            }
            let scoped = expanded_anchors.contains_key(path).then(|| {
                let mut scope = scope.clone();
                scope.source_path = Some(path.clone());
                scope
            });
            linted.push((
                path,
                lint_scoped(source, &platforms, scoped.as_ref(), false)?,
            ));
        }
        let mut reporters = BTreeMap::<String, BTreeSet<&str>>::new();
        for (path, warnings) in &linted {
            for warning in warnings {
                reporters
                    .entry(finding_key(path, warning))
                    .or_default()
                    .insert(path);
            }
        }
        let includes = included_documents(&include_dependencies);
        for (path, warnings) in &linted {
            let mut warnings = warnings.clone();
            warnings.retain(|warning| {
                let key = finding_key(path, warning);
                !include_findings.contains(&key)
                    && !listed_deeper(path, warning, &includes, &reporters[&key])
            });
            for warning in &warnings {
                if let Some(rule) = warning["rule"].as_str() {
                    *counts.entry(rule.into()).or_default() += 1;
                }
            }
            warning_count += warnings.len();
            files.push(json!({"path": path, "valid": warnings.is_empty(), "warningCount": warnings.len(), "warnings": warnings}));
        }
        if strict && (listing["truncated"] == true || size_truncated) {
            project_warnings.push(json!({"rule":"incomplete-scan","code":"CARVE_PROJECT_INCOMPLETE_SCAN",
                "severity":"error","suggestion":"Increase the review limit or reduce the workspace scope.",
                "message":"Workspace review stopped at a file or byte limit.","path":"","line":1,"column":1}));
        }
        let mut anchors = BTreeMap::<String, BTreeSet<String>>::new();
        if check_links && check_anchors {
            for (path, source) in sources.as_ref() {
                if !matches!(
                    Path::new(path).extension().and_then(|value| value.to_str()),
                    Some("crv" | "carve" | "md" | "markdown" | "djot")
                ) {
                    continue;
                }
                let mut ids = if let Some(ids) = expanded_anchors.get(path) {
                    ids.clone()
                } else {
                    let value = crate::engine2::parse(source, true)?;
                    let mut ids = BTreeSet::new();
                    collect_anchor_ids(&value, &mut ids, !folds_anchors(path));
                    if !folds_anchors(path) {
                        ids.extend(crate::engine2::source_footnote_anchors(&value, source)?);
                    }
                    ids
                };
                if folds_anchors(path) {
                    ids = ids.into_iter().map(|id| id.to_lowercase()).collect();
                }
                anchors.insert(path.clone(), ids);
            }
        }
        for (path, source) in sources.iter().filter(|_| check_links) {
            for link in document_links(path, source)? {
                let broken = match local_target(path, &link.raw) {
                    LocalTarget::Elsewhere => continue,
                    LocalTarget::Invalid(message) => (
                        "invalid-local-target",
                        "CARVE_PROJECT_INVALID_TARGET",
                        "Fix the local link destination before publishing.",
                        message.to_owned(),
                    ),
                    LocalTarget::Document { path: target, .. } if !discovered.contains(&target) => {
                        if !supported(Path::new(&target)) || self.has_document(root_index, &target)
                        {
                            continue;
                        }
                        (
                            "missing-local-file",
                            "CARVE_PROJECT_MISSING_FILE",
                            "Fix the destination or add the missing document.",
                            format!(
                                "Local link target does not exist in this workspace review: {target}"
                            ),
                        )
                    }
                    LocalTarget::Document {
                        path: target,
                        fragment: Some(fragment),
                    } if check_anchors && !fragment.is_empty() => {
                        let id = if folds_anchors(&target) {
                            fragment.to_lowercase()
                        } else {
                            fragment.clone()
                        };
                        if anchors.get(&target).is_none_or(|ids| ids.contains(&id))
                            || sources
                                .get(&target)
                                .is_some_and(|source| may_be_djot_note(&target, source, &fragment))
                        {
                            continue;
                        }
                        (
                            "broken-local-anchor",
                            "CARVE_PROJECT_BROKEN_ANCHOR",
                            "Update the fragment to match an ID in the destination document.",
                            format!("Local link anchor does not exist in {target}: #{fragment}"),
                        )
                    }
                    LocalTarget::Document { .. } => continue,
                };
                let (rule, code, suggestion, message) = broken;
                project_warnings.push(json!({"rule":rule,"code":code,"severity":"error",
                    "suggestion":suggestion,"message":message,"path":path,"target":link.raw,
                    "line":link.line,"column":link.column}));
            }
        }
        project_warnings.sort_by(|left, right| {
            left["path"]
                .as_str()
                .cmp(&right["path"].as_str())
                .then_with(|| left["line"].as_u64().cmp(&right["line"].as_u64()))
                .then_with(|| left["column"].as_u64().cmp(&right["column"].as_u64()))
        });
        for warning in &project_warnings {
            if let Some(rule) = warning["rule"].as_str() {
                *counts.entry(rule.into()).or_default() += 1;
            }
        }
        let mut automatic_paths = Vec::new();
        let mut loss_paths = Vec::new();
        for (path, source) in sources.as_ref() {
            if !matches!(
                Path::new(path)
                    .extension()
                    .and_then(|value| value.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("crv" | "carve")
            ) {
                continue;
            }
            let formatted = crate::server::format_carve_checked(source)?;
            if formatted.value == *source {
                continue;
            }
            if formatted.total_losses == 0 {
                automatic_paths.push(path.clone());
            } else {
                loss_paths.push(path.clone());
            }
        }
        let mut writer_review = counts.iter().map(|(rule, count)| {
            let project = project_warnings.iter().find(|warning| warning["rule"] == rule.as_str());
            let action = project
                .and_then(|warning| warning["suggestion"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Review the {rule} diagnostics and choose the smallest reader-focused correction."));
            json!({"rule":rule,"code":project.and_then(|warning| warning["code"].as_str()).unwrap_or(rule),"severity":project.and_then(|warning| warning["severity"].as_str()).unwrap_or("warning"),"count":count,"mode":"writer-review","action":action})
        }).collect::<Vec<_>>();
        if !loss_paths.is_empty() {
            writer_review.push(json!({"rule":"format-loss","code":"CARVE_PROJECT_FORMAT_LOSS","severity":"warning","count":loss_paths.len(),"paths":loss_paths,"mode":"writer-review","action":"Inspect formatting losses before accepting canonical output."}));
        }
        writer_review.sort_by(|left, right| {
            let left_rank = if left["severity"] == "error" { 0 } else { 1 };
            let right_rank = if right["severity"] == "error" { 0 } else { 1 };
            left_rank
                .cmp(&right_rank)
                .then_with(|| left["rule"].as_str().cmp(&right["rule"].as_str()))
        });
        for (index, group) in writer_review.iter_mut().enumerate() {
            group["priority"] = json!(index + 1);
        }
        let automatic = if automatic_paths.is_empty() {
            vec![]
        } else {
            vec![
                json!({"kind":"canonical-format","mode":"automatic-format","paths":automatic_paths,"action":"Preview canonical formatting; it requires no writer judgment and reports no losses."}),
            ]
        };
        let errors = project_warnings
            .iter()
            .filter(|warning| warning["severity"] == "error")
            .count();
        let warnings = warning_count
            + project_warnings
                .iter()
                .filter(|warning| warning["severity"] == "warning")
                .count();
        let mut next_actions = Vec::new();
        if warning_count > 0 {
            next_actions.push("Review the reported Carve lint diagnostics, starting with reader-visible problems.".to_owned());
        }
        for warning in &project_warnings {
            if let Some(suggestion) = warning["suggestion"].as_str()
                && !next_actions.iter().any(|value| value == suggestion)
                && next_actions.len() < 5
            {
                next_actions.push(suggestion.to_owned());
            }
        }
        warning_count += project_warnings.len();
        let complete = !listing["truncated"].as_bool().unwrap_or(false)
            && !size_truncated
            && !unresolved_include
            && !suppressed_include_warnings
            && !project_warnings
                .iter()
                .any(|warning| warning["rule"] == "unreadable-document");
        let files_read = paths
            .iter()
            .filter_map(Value::as_str)
            .filter(|path| sources.contains_key(*path))
            .collect::<Vec<_>>();
        Ok(
            json!({"rootIndex":root_index,"valid":warning_count==0,"filesDiscovered":paths.len(),"filesChecked":files.len(),"warningCount":warning_count,"ruleCounts":counts,"summary":{"bySeverity":{"error":errors,"warning":warnings},"nextActions":next_actions},"fixPlan":{"automatic":automatic,"writerReview":writer_review},"files":files,"projectWarnings":project_warnings,"truncated":listing["truncated"].as_bool().unwrap_or(false) || size_truncated,"totalBytes":total_bytes,
                "checks":{"localLint":true,"localLinks":check_links,"anchors":check_links && check_anchors,"includes":strict,"suppressedIncludeWarnings":suppressed_include_warnings,"complete":complete},
                "includeDependencies":include_dependencies,"includeAdjustments":include_adjustments,"filesRead":files_read,
                "scope":{"maxDepth":listing["maxDepth"],"limit":listing["limit"],"excluded":&self.review.exclude},
                "versions":{"engine":format!("{} (Carve 0.2, AST 3.0)", CARVE_ENGINE_VERSION),"mcp":env!("CARGO_PKG_VERSION")}}),
        )
    }
}

/// Carve ids compare exactly (carve#2732). Markdown and Djot targets keep the
/// fold: their anchors follow their own renderer's slug rule, not Carve's.
pub(crate) fn folds_anchors(path: &str) -> bool {
    !Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "crv" | "carve"))
}

fn collect_anchor_ids(value: &Value, ids: &mut BTreeSet<String>, all: bool) {
    if let Some(values) = value.as_array() {
        for child in values {
            collect_anchor_ids(child, ids, all);
        }
        return;
    }
    let Some(record) = value.as_object() else {
        return;
    };
    if all || record.get("type").and_then(Value::as_str) == Some("heading") {
        if let Some(id) = value
            .pointer("/attrs/id")
            .and_then(Value::as_str)
            .or_else(|| {
                (record.get("type").and_then(Value::as_str) == Some("heading"))
                    .then(|| value.get("generatedId").and_then(Value::as_str))
                    .flatten()
            })
        {
            ids.insert(id.to_owned());
        }
    }
    for (_, child) in child_entries(record) {
        collect_anchor_ids(child, ids, all);
    }
}

/// Whether only a Djot renderer can tell if the fragment names a note. Carve reads Djot notes
/// differently, so the source decides: a label that opens no definition may be a reference.
fn may_be_djot_note(path: &str, source: &str, fragment: &str) -> bool {
    let fragment = fragment.to_lowercase();
    let number = fragment
        .strip_prefix("fnref")
        .or_else(|| fragment.strip_prefix("fn"))
        .unwrap_or_default();
    if !path.to_lowercase().ends_with(".djot")
        || !number.starts_with(|digit: char| matches!(digit, '1'..='9'))
        || !number.bytes().all(|byte| byte.is_ascii_digit())
    {
        return false;
    }
    let mut after_blank = true;
    source.split('\n').any(|line| {
        let definition = after_blank
            .then(|| line.trim_start_matches([' ', '\t']).strip_prefix("[^"))
            .flatten()
            .and_then(|label| label.split_once(']'))
            .and_then(|(_, rest)| rest.strip_prefix(':'));
        after_blank = line.trim().is_empty();
        definition.unwrap_or(line).contains("[^")
    })
}

/// The documents each document includes, directly or through another.
fn included_documents(dependencies: &[Value]) -> BTreeMap<&str, BTreeSet<&str>> {
    let mut includes = BTreeMap::<&str, BTreeSet<&str>>::new();
    for row in dependencies {
        if let (Some(path), Some(inner)) = (row["path"].as_str(), row["dependency"].as_str()) {
            includes.entry(path).or_default().insert(inner);
        }
    }
    includes
}

/// Whether a document that `path` includes lists the inherited finding. Two
/// files that include each other settle it by path.
fn listed_deeper(
    path: &str,
    finding: &Value,
    includes: &BTreeMap<&str, BTreeSet<&str>>,
    reporters: &BTreeSet<&str>,
) -> bool {
    let Some(file) = finding.get("file").and_then(Value::as_str) else {
        return false;
    };
    includes.get(path).into_iter().flatten().any(|&inner| {
        let mutual = includes
            .get(inner)
            .is_some_and(|documents| documents.contains(path));
        inner != path && reporters.contains(inner) && (inner == file || !mutual || inner < path)
    })
}

/// Where a finding stands: in its own file, or in the document at `path`.
fn finding_key(path: &str, finding: &Value) -> String {
    let path = finding["file"].as_str().unwrap_or(path);
    format!(
        "{path}\0{}\0{}\0{}",
        finding["line"], finding["column"], finding["rule"]
    )
}

struct DocumentLink {
    raw: String,
    line: usize,
    column: usize,
}

/// The links of a document: from the parsed tree of a Carve or Markdown file, by
/// their spelling in any other format, which this server has no positioned parser for.
fn document_links(path: &str, source: &str) -> Result<Vec<DocumentLink>, String> {
    if is_markdown(path) {
        return Ok(markdown_links(source));
    }
    if folds_anchors(path) {
        return Ok(spelled_links(source));
    }
    let tree = crate::engine2::parse(source, true)?;
    let lines = Lines::new(source);
    Ok(ast_nodes(&tree)
        .into_iter()
        .filter(|(_, node)| node["type"] == "link")
        .filter_map(|(_, node)| {
            let raw = node.get("href")?.as_str()?.to_owned();
            let pos = node.get("pos");
            let number = |key: &str| pos.and_then(|pos| pos.get(key)).and_then(Value::as_u64);
            let start = number("startOffset").unwrap_or(0) as usize;
            let end = number("endOffset").map_or(source.len(), |end| end as usize);
            // A reference link has its destination elsewhere.
            let destination = source
                .get(start..end)
                .filter(|_| !node.contains_key("key"))
                .and_then(|text| Some(start + destination_at(text, &raw)?));
            let (line, column) = destination.map_or_else(
                || {
                    (
                        number("startLine").unwrap_or(1) as usize,
                        number("startColumn").unwrap_or(1) as usize,
                    )
                },
                |at| lines.at(at),
            );
            Some(DocumentLink { raw, line, column })
        })
        .collect())
}

fn spelled_links(source: &str) -> Vec<DocumentLink> {
    let link = Regex::new(r#"!?\[[^\]\n]*\]\(([^)\s]+)(?:\s+[\"'][^\"']*[\"'])?\)"#).unwrap();
    let opaque = opaque_ranges(source);
    let lines = Lines::new(source);
    link.captures_iter(source)
        .filter_map(|capture| Some((capture.get(0)?, capture.get(1)?)))
        .filter(|(whole, _)| {
            !whole.as_str().starts_with('!')
                && !opaque
                    .iter()
                    .any(|(start, end)| whole.start() >= *start && whole.start() < *end)
        })
        .map(|(_, target)| {
            let (line, column) = lines.at(target.start());
            DocumentLink {
                raw: target.as_str().to_owned(),
                line,
                column,
            }
        })
        .collect()
}

/// Where the destination stands in the source of an inline link.
fn destination_at(link: &str, raw: &str) -> Option<usize> {
    let marker = link.find("](")? + 2;
    Some(marker + link[marker..].find(raw)?)
}

fn is_markdown(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "md" | "markdown"))
}

/// How much text the destinations of reference links may take in one file.
const MAX_REFERENCED_BYTES: usize = 4 << 20;

/// The title of a reference that this server resolved. No title of a document
/// has this character after parsing.
const FOUND: &str = "\0";

pub(crate) fn markdown_options() -> comrak::Options<'static> {
    let mut options = comrak::Options::default();
    options.extension.autolink = true;
    options.extension.footnotes = true;
    options.extension.strikethrough = true;
    options.extension.table = true;
    options.extension.tasklist = true;
    options.parse.leave_footnote_definitions = true;
    options
}

/// Whether a reference is the box of a task, which comrak reads as a link when
/// its label has a definition.
fn is_task_box(link: comrak::Node<'_>, source: &str) -> bool {
    use comrak::nodes::NodeValue;
    let first_in = |node: comrak::Node<'_>, kind: fn(&NodeValue) -> bool| {
        node.previous_sibling().is_none()
            && node
                .parent()
                .is_some_and(|parent| kind(&parent.data.borrow().value))
    };
    ["[x]", "[X]"].iter().any(|spelling| {
        source
            .strip_prefix(spelling)
            .is_some_and(|rest| rest.starts_with([' ', '\t', '\r', '\n']))
    }) && first_in(link, |value| matches!(value, NodeValue::Paragraph))
        && link
            .parent()
            .is_some_and(|text| first_in(text, |value| matches!(value, NodeValue::Item(_))))
}

/// The links of a GFM document, reference links with the destination of their
/// definition. An inline link stands at its destination, any other where it opens.
/// comrak drops references past 100 KB of destinations; it asks for the ones it
/// has no definition for instead.
fn markdown_links(source: &str) -> Vec<DocumentLink> {
    use comrak::{arena_tree::NodeEdge, nodes::NodeValue};
    let lines = Lines::new(source);
    let (definitions, edited) = crate::markdown_source::read_definitions(source);
    let definitions = Arc::new(definitions);
    let known = definitions.clone();
    let mut options = markdown_options();
    options.parse.broken_link_callback = Some(Arc::new(
        move |link: comrak::options::BrokenLinkReference| {
            let index = known.find(link.original)?;
            Some(comrak::ResolvedReference::new(&index.to_string(), FOUND))
        },
    ));
    let arena = comrak::Arena::new();
    let mut links = Vec::new();
    let mut images = 0;
    let mut referenced = 0;
    let mut reported = BTreeSet::new();
    for edge in comrak::parse_document(&arena, &edited.text, &options).traverse() {
        let node = match edge {
            NodeEdge::Start(node) => node,
            NodeEdge::End(node) => {
                images -= usize::from(matches!(node.data.borrow().value, NodeValue::Image(_)));
                continue;
            }
        };
        let data = node.data.borrow();
        let link = match &data.value {
            // The text of an image holds no links.
            NodeValue::Image(_) => {
                images += 1;
                continue;
            }
            NodeValue::Link(link) if images == 0 => link,
            _ => continue,
        };
        let (first, last) = (data.sourcepos.start, data.sourcepos.end);
        let start = edited.source_offset(first.line, first.column);
        let (raw, at) = if link.reference.is_some() {
            let index = Some(&link.url).filter(|_| link.title == FOUND);
            let Some(index) = index.and_then(|url| url.parse::<usize>().ok()) else {
                continue;
            };
            let raw = &definitions.destinations[index];
            if is_task_box(node, &source[start..]) {
                continue;
            }
            referenced += raw.len();
            // Past the limit a definition is still reported once.
            if !reported.insert(index) && referenced > MAX_REFERENCED_BYTES {
                continue;
            }
            (raw.clone(), start)
        } else {
            let raw = definitions.restore(&link.url).into_owned();
            let end = edited.source_offset(last.line, last.column + 1);
            // The destination of an image in the text comes first.
            let text = node.last_child().map_or(start, |child| {
                let last = child.data.borrow().sourcepos.end;
                edited.source_offset(last.line, last.column + 1)
            });
            let destination = source
                .get(text..end)
                .and_then(|rest| Some(text + destination_at(rest, &raw)?));
            (raw, destination.unwrap_or(start))
        };
        let (line, column) = lines.at(at);
        links.push(DocumentLink { raw, line, column });
    }
    links
}

#[cfg(test)]
pub(crate) fn markdown_targets(source: &str) -> Vec<String> {
    let links = markdown_links(source);
    links.into_iter().map(|link| link.raw).collect()
}

/// Line and UTF-16 column by byte offset, without a new scan per lookup.
struct Lines {
    starts: Vec<usize>,
    /// UTF-16 units before each byte.
    units: Vec<u32>,
}

impl Lines {
    fn new(source: &str) -> Self {
        let mut starts = vec![0];
        let mut units = Vec::with_capacity(source.len() + 1);
        let mut unit = 0;
        for (at, character) in source.char_indices() {
            units.extend(std::iter::repeat_n(unit, character.len_utf8()));
            unit += character.len_utf16() as u32;
            if character == '\n' {
                starts.push(at + 1);
            }
        }
        units.push(unit);
        Self { starts, units }
    }

    fn at(&self, offset: usize) -> (usize, usize) {
        let line = self.starts.partition_point(|start| *start <= offset);
        let column = self.units[offset] - self.units[self.starts[line - 1]] + 1;
        (line, column as usize)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LocalTarget {
    /// Not a relative link to another document.
    Elsewhere,
    Invalid(&'static str),
    Document {
        path: String,
        fragment: Option<String>,
    },
}

/// The document below the root that a link destination names. The query does
/// not name a file, so it is dropped before the path is decoded.
pub(crate) fn local_target(from: &str, raw: &str) -> LocalTarget {
    let scheme = raw.split_once(':').is_some_and(|(name, _)| {
        name.starts_with(|first: char| first.is_ascii_alphabetic())
            && name
                .chars()
                .all(|part| part.is_ascii_alphanumeric() || "+.-".contains(part))
    });
    if scheme || raw.starts_with('/') {
        return LocalTarget::Elsewhere;
    }
    let (path, fragment) = raw
        .split_once('#')
        .map_or((raw, None), |(path, fragment)| (path, Some(fragment)));
    let path = path.split('?').next().unwrap_or_default();
    if path.is_empty() {
        return LocalTarget::Elsewhere;
    }
    let fragment = fragment.map(percent_decode);
    let (Some(path), Some(fragment)) = (
        percent_decode(path),
        fragment.map_or(Some(None), |id| id.map(Some)),
    ) else {
        return LocalTarget::Invalid("The local link has malformed percent escapes.");
    };
    if path.is_empty() {
        return LocalTarget::Elsewhere;
    }
    let mut parent = relative_path(from);
    parent.pop();
    let absolute = path.starts_with('/');
    match rooted_normalize(&parent.join(path)).filter(|_| !absolute) {
        Some(path) => LocalTarget::Document {
            path: relative_string(&path),
            fragment,
        },
        None => LocalTarget::Invalid("The local link escapes the workspace root."),
    }
}

/// `None` for a malformed escape or escapes that are not UTF-8.
pub(crate) fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let digits = text.get(index + 1..index + 3)?;
            if !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
                return None;
            }
            decoded.push(u8::from_str_radix(digits, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn opaque_ranges(source: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut offset = 0;
    let mut fence = None;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let marker = if trimmed.starts_with("```") {
            Some('`')
        } else if trimmed.starts_with("~~~") {
            Some('~')
        } else {
            None
        };
        if fence.is_some() || marker.is_some() {
            ranges.push((offset, offset + line.len()));
        }
        if let Some(marker) = marker {
            if fence.is_none() {
                fence = Some(marker);
            } else if fence == Some(marker) {
                fence = None;
            }
        }
        offset += line.len();
    }
    for found in Regex::new(r"`+[^`\n]*`+").unwrap().find_iter(source) {
        ranges.push((found.start(), found.end()));
    }
    ranges
}

pub(crate) fn rooted_normalize(path: &Path) -> Option<PathBuf> {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => result.push(value),
            Component::CurDir => {}
            Component::ParentDir => {
                if !result.pop() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scan(check: bool) -> Scan {
        Scan {
            max_depth: 10,
            limit: 500,
            github: false,
            check_links: check,
            check_anchors: check,
            strict: false,
        }
    }

    // The test-only 0.1 crate shares the package name, so select the runtime version.
    #[test]
    fn reported_engine_version_matches_the_locked_engine() {
        let lock = include_str!("../Cargo.lock");
        let block = lock
            .split("[[package]]")
            .find(|block| {
                block.contains("\nname = \"carve-lang\"\n")
                    && block.contains(&format!("\nversion = \"{CARVE_ENGINE_VERSION}\"\n"))
            })
            .expect("Cargo.lock has the runtime carve-lang package");
        assert!(block.contains(&format!("\nversion = \"{CARVE_ENGINE_VERSION}\"\n")));
        assert!(
            block
                .contains("\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n")
        );
        let manifest = include_str!("../Cargo.toml");
        let line = manifest
            .lines()
            .find(|line| line.starts_with("carve2 = "))
            .expect("Cargo.toml declares the Carve 0.2 engine");
        assert!(line.contains(&format!("version = \"={CARVE_ENGINE_VERSION}\"")));
    }

    fn temporary_root() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("carve-mcp-test-{}-{stamp}", std::process::id()));
        fs::create_dir(&root).unwrap();
        root
    }

    #[test]
    fn lists_reviews_previews_and_guards_writes() {
        let root = temporary_root();
        fs::create_dir(root.join("docs")).unwrap();
        fs::write(
            root.join("index.crv"),
            "# Home\n\n[bad](docs/missing.crv)\n[binary](notes.txt)\n:::",
        )
        .unwrap();
        fs::write(root.join("docs/guide.crv"), "# Guide").unwrap();
        fs::write(root.join("notes.txt"), [0, 1]).unwrap();
        let workspace = Workspace::new(
            std::slice::from_ref(&root),
            true,
            ReviewConfiguration::default(),
        )
        .unwrap();
        assert_eq!(
            workspace.list(0, 10, 500).unwrap()["files"],
            json!(["docs/guide.crv", "index.crv", "notes.txt"])
        );
        let review = workspace.review(0, scan(true)).unwrap();
        assert_eq!(review["filesChecked"], 2);
        assert_eq!(review["projectWarnings"][0]["rule"], "missing-local-file");
        assert_eq!(review["projectWarnings"][1]["rule"], "unreadable-document");
        let lint_only = workspace.review(0, scan(false)).unwrap();
        assert!(
            lint_only["files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|file| file["warningCount"].as_u64().unwrap() > 0)
        );
        assert!(
            !lint_only["projectWarnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning["rule"] == "missing-local-file")
        );
        let read = workspace.read(0, "index.crv").unwrap();
        let hash = read["sha256"].as_str().unwrap();
        assert_eq!(
            workspace
                .write(0, "index.crv", "# Changed", Some(hash), true)
                .unwrap()["dryRun"],
            true
        );
        workspace
            .write(0, "index.crv", "# Changed", Some(hash), false)
            .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("index.crv")).unwrap(),
            "# Changed"
        );
        workspace.write(0, "new.crv", "# New", None, false).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(root.join("new.crv"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        assert!(
            workspace
                .write(0, "../outside.crv", "x", None, false)
                .is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }

    // The heading-id walk is keyed by field name, so a field it does not name
    // hides every heading under it and the anchor check calls a live link
    // broken. The caption puts the quote's heading under `figure.target`.
    #[test]
    fn finds_heading_anchors_in_every_ast_field() {
        let root = temporary_root();
        fs::write(
            root.join("guide.crv"),
            "= Top\n\n{#summary}\nSummary text.\n\n- = In A List\n\n::: note\n= In A Note\n:::\n\n> = In A Quote\n\n^ Caption\n",
        )
        .unwrap();
        fs::write(
            root.join("index.crv"),
"[top](guide.crv#Top)\n[paragraph](guide.crv#summary)\n[list](guide.crv#In-A-List)\n[note](guide.crv#In-A-Note)\n[quote](guide.crv#In-A-Quote)\n[gone](guide.crv#not-a-heading)\n[case](guide.crv#top)\n",
        )
        .unwrap();
        let workspace = Workspace::new(
            std::slice::from_ref(&root),
            false,
            ReviewConfiguration::default(),
        )
        .unwrap();
        let review = workspace.review(0, scan(true)).unwrap();
        let broken: Vec<&str> = review["projectWarnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|warning| warning["rule"] == "broken-local-anchor")
            .map(|warning| warning["target"].as_str().unwrap())
            .collect();
        assert_eq!(broken, vec!["guide.crv#not-a-heading", "guide.crv#top"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolves_links_to_footnotes_by_the_rendered_ids() {
        let root = temporary_root();
        fs::write(
            root.join("book.crv"),
            "Cost[^a] and[^a] more ^[inline].\n\n= fn1\n\n[^a]: Includes tax.\n\n[^unused]: Never.\n",
        )
        .unwrap();
        let links: Vec<String> = ["fn1", "fn1-2", "fnref1", "fnref1-2", "fn2", "fn3", "a"]
            .iter()
            .map(|id| format!("[x](book.crv#{id})"))
            .collect();
        fs::write(root.join("guide.djot"), "Text[^a].\n\n[^a]: Note.\n").unwrap();
        fs::write(root.join("guide.md"), "Text ^[inline].\n").unwrap();
        fs::write(
            root.join("index.crv"),
            links.join("\n") + "\n[x](guide.md#fn1)\n[x](guide.djot#fn1)\n[x](guide.djot#fnref1)",
        )
        .unwrap();
        let workspace = Workspace::new(
            std::slice::from_ref(&root),
            false,
            ReviewConfiguration::default(),
        )
        .unwrap();
        for strict in [false, true] {
            let review = workspace
                .review(
                    0,
                    Scan {
                        strict,
                        ..scan(true)
                    },
                )
                .unwrap();
            let broken: Vec<&str> = review["projectWarnings"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|warning| warning["rule"] == "broken-local-anchor")
                .map(|warning| warning["target"].as_str().unwrap())
                .collect();
            assert_eq!(broken, vec!["book.crv#fn3", "book.crv#a", "guide.md#fn1"]);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn leaves_links_to_numbered_djot_notes_to_the_djot_renderer() {
        for (name, source, unknown) in [
            ("reference", "Text[^a].\n\n[^a]: Note.\n", true),
            (
                "reference after superscript",
                "Area in m^2^[^a].\n\n[^a]: Units.\n",
                true,
            ),
            ("reference without definition", "Text[^a].\n", true),
            ("reference in a definition", "[^a]: See[^b].\n", true),
            ("label inside a paragraph", "Text\n[^a]: more.\n", true),
            ("no note", "Text.\n", false),
            ("inline note of Carve", "Text ^[inline].\n", false),
            (
                "unused definition",
                "Text.\n\n[^a]:\n  Note.\n\n[^b]: Note.\n",
                false,
            ),
        ] {
            let root = temporary_root();
            fs::write(root.join("guide.djot"), source).unwrap();
            let links =
                ["fn1", "fnref7", "fn1-2", "fn0", "note"].map(|id| format!("[x](guide.djot#{id})"));
            fs::write(root.join("index.crv"), links.join("\n")).unwrap();
            let workspace = Workspace::new(
                std::slice::from_ref(&root),
                false,
                ReviewConfiguration::default(),
            )
            .unwrap();
            for strict in [false, true] {
                let review = workspace
                    .review(
                        0,
                        Scan {
                            strict,
                            ..scan(true)
                        },
                    )
                    .unwrap();
                let broken: Vec<&str> = review["projectWarnings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|warning| warning["rule"] == "broken-local-anchor")
                    .map(|warning| warning["target"].as_str().unwrap())
                    .collect();
                let mut expected = vec!["guide.djot#fn1", "guide.djot#fnref7"];
                if unknown {
                    expected.clear();
                }
                expected.extend(["guide.djot#fn1-2", "guide.djot#fn0", "guide.djot#note"]);
                assert_eq!(broken, expected, "{name}, strict: {strict}");
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn keeps_the_anchor_fold_for_markdown_targets_only() {
        let root = temporary_root();
        fs::write(root.join("guide.md"), "# Getting Started\n").unwrap();
        fs::write(root.join("guide.crv"), "# Getting Started\n").unwrap();
        fs::write(
            root.join("index.crv"),
            "[md](guide.md#getting-started)\n[carve](guide.crv#getting-started)\n",
        )
        .unwrap();
        let workspace = Workspace::new(
            std::slice::from_ref(&root),
            false,
            ReviewConfiguration::default(),
        )
        .unwrap();
        let review = workspace.review(0, scan(true)).unwrap();
        let broken: Vec<&str> = review["projectWarnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|warning| warning["rule"] == "broken-local-anchor")
            .map(|warning| warning["target"].as_str().unwrap())
            .collect();
        assert_eq!(broken, vec!["guide.crv#getting-started"]);
        fs::remove_dir_all(root).unwrap();
    }
}
