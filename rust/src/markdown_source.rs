//! Markdown in a form whose link definitions comrak reads as CommonMark does.
//! comrak loses a definition that a table follows in the same paragraph, limits
//! a label by bytes and takes any Unicode space in a label for a space.

use crate::workspace::{Lines, markdown_options};
use comrak::nodes::NodeValue;
use std::collections::{BTreeMap, HashMap};

/// The characters CommonMark allows in a label, and the bytes comrak allows.
const MAX_LABEL_CHARACTERS: usize = 999;
const MAX_LABEL_BYTES: usize = 1000;

/// Characters that stand for the ones beyond ASCII in a shortened label. None
/// has a meaning in Markdown.
const FILLERS: &[u8] = b"\x01\x02\x03\x04\x05\x06\x07\x08\x0e\x0f\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1a\x1b\x1c\x1d\x1e\x1f";

/// Replacements by the byte offset where they start, with the offset where they end.
type Edits = BTreeMap<usize, (usize, String)>;

/// A copy of a source with replacements, and the way back to its offsets.
pub(crate) struct Edited {
    pub text: String,
    lines: Lines,
    /// Where each replacement stands in the copy, and in the source.
    spans: Vec<[(usize, usize); 2]>,
}

impl Edited {
    fn new(source: &str, edits: &Edits) -> Self {
        let mut text = String::with_capacity(source.len());
        let mut spans = Vec::with_capacity(edits.len());
        let mut at = 0;
        for (&start, (end, replacement)) in edits {
            text.push_str(&source[at..start]);
            let from = text.len();
            text.push_str(replacement);
            spans.push([(from, text.len()), (start, *end)]);
            at = *end;
        }
        text.push_str(&source[at..]);
        let lines = Lines::of_markdown(&text);
        Self { text, lines, spans }
    }

    /// The offset in the source of a one-based line and byte column of the copy.
    pub fn source_offset(&self, line: usize, column: usize) -> usize {
        let at = self.lines.offset(line, column);
        let next = self.spans.partition_point(|[copy, _]| copy.0 <= at);
        match next.checked_sub(1).map(|index| self.spans[index]) {
            None => at,
            Some([copy, source]) if at < copy.1 => source.0,
            Some([copy, source]) => source.1 + at - copy.1,
        }
    }
}

/// The link definitions of a document.
#[derive(Default)]
pub(crate) struct Definitions {
    pub destinations: Vec<String>,
    /// The destination of each normalized label.
    labels: HashMap<String, usize>,
}

impl Definitions {
    /// The destination that a label in the copy refers to.
    pub fn find(&self, label: &str) -> Option<usize> {
        (label.chars().count() <= MAX_LABEL_CHARACTERS)
            .then(|| self.labels.get(&normalized(label)).copied())
            .flatten()
    }
}

/// The definitions, and a copy in which none has its label.
pub(crate) fn read_definitions(source: &str) -> (Definitions, Edited) {
    let mut options = markdown_options();
    options.parse.leave_link_reference_definitions = true;
    let (mut edits, shortened) = label_edits(source);
    let mut edited = Edited::new(source, &edits);
    let source_lines = Lines::of_markdown(source);
    let mut separated = false;
    loop {
        let arena = comrak::Arena::new();
        let root = comrak::parse_document(&arena, &edited.text, &options);
        if !separated && separate_tables(root, source, &source_lines, &edited, &mut edits) {
            separated = true;
            edited = Edited::new(source, &edits);
            continue;
        }
        let mut definitions = Definitions::default();
        for node in root.descendants() {
            let node = node.data.borrow();
            let NodeValue::LinkReferenceDefinition(definition) = &node.value else {
                continue;
            };
            let from = node.sourcepos.start;
            let start = edited.source_offset(from.line, from.column) + 1;
            let label = label_end(source, start).map(|end| (end, &source[start..end]));
            let key = label.map_or_else(
                || normalized(&definition.label),
                |(_, label)| normalized(&without_markers(label)),
            );
            definitions.labels.entry(key).or_insert_with(|| {
                definitions.destinations.push(definition.url.clone());
                definitions.destinations.len() - 1
            });
            if let Some((end, label)) = label {
                let hide = |character: char| match character {
                    ' ' | '\t' | '\r' | '\n' => character,
                    _ => '\u{1}',
                };
                edits.insert(start, (end, label.chars().map(hide).collect()));
            }
        }
        for (short, key) in shortened {
            if let Some(&index) = definitions.labels.get(&key) {
                definitions.labels.entry(short).or_insert(index);
            }
        }
        return (definitions, Edited::new(source, &edits));
    }
}

/// Ends the paragraph before each table that may start with a definition.
/// Returns whether there is one.
fn separate_tables(
    root: comrak::Node<'_>,
    source: &str,
    lines: &Lines,
    edited: &Edited,
    edits: &mut Edits,
) -> bool {
    let mut any = false;
    for node in root.descendants() {
        let table = node.data.borrow();
        let (NodeValue::Table(_), Some(previous)) = (&table.value, node.previous_sibling()) else {
            continue;
        };
        let previous = previous.data.borrow();
        let (first, last) = (previous.sourcepos.start, previous.sourcepos.end);
        let row = table.sourcepos.start;
        if !matches!(previous.value, NodeValue::Paragraph) || last.line + 1 != row.line {
            continue;
        }
        let start = edited.source_offset(first.line, first.column);
        if source.as_bytes().get(start) != Some(&b'[') {
            continue;
        }
        let line = lines.at(edited.source_offset(row.line, row.column)).0;
        let start = lines.offset(line, 1);
        // Brackets on both sides of the line are not those of a label.
        if let Some((&label, _)) = edits
            .range(..start)
            .next_back()
            .filter(|(_, e)| e.0 > start)
        {
            edits.remove(&label);
        }
        // A line feed would join a carriage return before it.
        edits.insert(start, (start, "\r".to_owned()));
        any = true;
    }
    any
}

/// Replacements that make comrak accept the labels CommonMark accepts, and no
/// others. The second value has the normalized label for each shortened one.
fn label_edits(source: &str) -> (Edits, Vec<(String, String)>) {
    let bytes = source.as_bytes();
    let mut edits = Edits::new();
    let mut shortened = HashMap::<String, usize>::new();
    let mut pairs = Vec::new();
    let mut at = 0;
    let mut after_text = false;
    while let Some(&byte) = bytes.get(at) {
        let follows_text = std::mem::replace(&mut after_text, byte == b']');
        if byte != b'[' {
            at += escaped_length(bytes, at);
            continue;
        }
        let start = at + 1;
        let stop = bracket_after(source, start);
        at = stop;
        // comrak has no limit for a label that is also the text of its link.
        let labels =
            bytes.get(stop) == Some(&b']') && (follows_text || bytes.get(stop + 1) == Some(&b':'));
        if !labels || stop - start < MAX_LABEL_BYTES {
            continue;
        }
        let label = without_markers(&source[start..stop]);
        let long = label.chars().count() > MAX_LABEL_CHARACTERS;
        if long && label.len() <= MAX_LABEL_BYTES {
            edits.insert(start, (start, "\u{1}".to_owned()));
        } else if !long && label.len() > MAX_LABEL_BYTES {
            let key = normalized(&label);
            // Number zero spells a hidden label.
            let next = shortened.len() + 1;
            let number = *shortened.entry(key.clone()).or_insert(next);
            if let Some(short) = numbered(&source[start..stop], number) {
                if number == next {
                    pairs.push((normalized(&without_markers(&short)), key));
                }
                edits.insert(start, (stop, short));
            }
        }
    }
    (edits, pairs)
}

/// The label with one byte for each character. The ones that replace a longer
/// character spell the number, so that different labels stay apart.
fn numbered(label: &str, mut number: usize) -> Option<String> {
    let short = label
        .chars()
        .map(|character| {
            if character.is_ascii() {
                return character;
            }
            let filler = FILLERS[number % FILLERS.len()];
            number /= FILLERS.len();
            char::from(filler)
        })
        .collect();
    (number == 0).then_some(short)
}

/// Where the label that starts at an offset ends.
fn label_end(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    if bytes.get(start.checked_sub(1)?) != Some(&b'[') {
        return None;
    }
    let stop = bracket_after(source, start);
    (bytes.get(stop) == Some(&b']')).then_some(stop)
}

/// The next bracket without a backslash, or the end.
fn bracket_after(source: &str, mut at: usize) -> usize {
    let bytes = source.as_bytes();
    while bytes.get(at).is_some_and(|byte| !b"[]".contains(byte)) {
        at += escaped_length(bytes, at);
    }
    at
}

fn escaped_length(bytes: &[u8], at: usize) -> usize {
    let escapes = bytes[at] == b'\\' && bytes.get(at + 1).is_some_and(u8::is_ascii_punctuation);
    1 + usize::from(escapes)
}

/// A label without the indentation and block quote markers of its later lines.
fn without_markers(label: &str) -> String {
    let mut text = String::with_capacity(label.len());
    for (index, line) in label.split_inclusive(['\r', '\n']).enumerate() {
        let markers: &[char] = if index == 0 { &[] } else { &[' ', '\t', '>'] };
        text.push_str(line.trim_start_matches(markers));
    }
    text
}

/// A label as CommonMark compares it: only spaces, tabs and line endings are
/// whitespace in it.
fn normalized(label: &str) -> String {
    let words = label.split([' ', '\t', '\r', '\n']);
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    caseless::default_case_fold_str(&words.join(" "))
}
