//! Markdown in a form whose link definitions comrak reads as CommonMark does.
//! comrak loses a definition that a table follows in the same paragraph, limits
//! a label by bytes and takes any Unicode space in a label for a space.

use crate::workspace::markdown_options;
use comrak::nodes::NodeValue;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::RangeInclusive;

/// The characters CommonMark allows in a label, and the bytes comrak allows.
const MAX_LABEL_CHARACTERS: usize = 999;
const MAX_LABEL_BYTES: usize = 1000;

/// Characters that can stand for the ones beyond ASCII in a shortened label. The
/// last one is allowed in every label, but not in every destination.
const FILLERS: &str = ",$%0123456789zjkqvy\u{1}";

/// Replacements by the byte offset where they start, with the offset where they end.
type Edits = BTreeMap<usize, (usize, String)>;

/// A copy of a source with replacements, and the way back to its offsets.
pub(crate) struct Edited<'s> {
    pub text: Cow<'s, str>,
    /// Where each line of the copy starts, as Markdown counts lines.
    starts: Vec<usize>,
    /// Where each replacement stands in the copy, and in the source.
    spans: Vec<[(usize, usize); 2]>,
}

impl<'s> Edited<'s> {
    fn new(source: &'s str, edits: &Edits) -> Self {
        let mut spans = Vec::with_capacity(edits.len());
        let text = if edits.is_empty() {
            Cow::Borrowed(source)
        } else {
            let mut text = String::with_capacity(source.len());
            let mut at = 0;
            for (&start, (end, replacement)) in edits {
                text.push_str(&source[at..start]);
                let from = text.len();
                text.push_str(replacement);
                spans.push([(from, text.len()), (start, *end)]);
                at = *end;
            }
            text.push_str(&source[at..]);
            Cow::Owned(text)
        };
        let starts = line_starts(&text);
        Self {
            text,
            starts,
            spans,
        }
    }

    /// The offset in the copy of a one-based line and byte column.
    fn offset(&self, line: usize, column: usize) -> usize {
        let start = self.starts.get(line.saturating_sub(1)).copied();
        (start.unwrap_or(0) + column.saturating_sub(1)).min(self.text.len())
    }

    /// The offset in the source of a one-based line and byte column of the copy.
    pub fn source_offset(&self, line: usize, column: usize) -> usize {
        let at = self.offset(line, column);
        let next = self.spans.partition_point(|[copy, _]| copy.0 <= at);
        match next.checked_sub(1).map(|index| self.spans[index]) {
            None => at,
            Some([copy, source]) if at < copy.1 => source.0,
            Some([copy, source]) => source.1 + at - copy.1,
        }
    }
}

/// A carriage return alone ends a line too.
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    // The search for one character is much faster than a look at each byte.
    if text.contains('\r') {
        let bytes = text.as_bytes();
        let ends = |at: &usize| {
            bytes[*at] == b'\n' || bytes[*at] == b'\r' && bytes.get(at + 1) != Some(&b'\n')
        };
        starts.extend((0..bytes.len()).filter(ends).map(|at| at + 1));
    } else {
        starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
    }
    starts
}

/// The link definitions of a document.
pub(crate) struct Definitions {
    pub destinations: Vec<String>,
    /// The destination of each normalized label.
    labels: HashMap<String, usize>,
    stand_ins: StandIns,
}

impl Definitions {
    /// The destination that a label in the copy refers to.
    pub fn find(&self, label: &str) -> Option<usize> {
        if label.contains(self.stand_ins.padding) {
            return None;
        }
        let label = self.stand_ins.restore(label);
        (label.chars().count() <= MAX_LABEL_CHARACTERS)
            .then(|| self.labels.get(&normalized(&label)).copied())
            .flatten()
    }

    /// Text of the copy as the source has it.
    pub fn restore<'t>(&self, text: &'t str) -> Cow<'t, str> {
        self.stand_ins.restore(text)
    }
}

/// The definitions, and a copy in which none has its label.
pub(crate) fn read_definitions(source: &str) -> (Definitions, Edited<'_>) {
    let mut stand_ins = StandIns::new(source);
    let long = long_labels(source, &HashSet::new());
    let edited = Edited::new(source, &definition_edits(&long, &mut stand_ins));
    let mut options = markdown_options();
    options.parse.leave_link_reference_definitions = true;
    // The width of an item is lost when it becomes a task.
    options.extension.tasklist = false;
    let arena = comrak::Arena::new();
    let mut found = Vec::new();
    let mut hidden = Edits::new();
    let mut around = Around::default();
    for node in comrak::parse_document(&arena, &edited.text, &options).descendants() {
        let data = node.data.borrow();
        match &data.value {
            NodeValue::LinkReferenceDefinition(definition) => {
                let from = data.sourcepos.start;
                let start = edited.source_offset(from.line, from.column);
                let end = label_end(source, start + 1);
                let containers = around.containers(node);
                let label = end.map(|end| source_label(&source[start + 1..end], containers));
                let label = label.unwrap_or_else(|| definition.label.clone());
                found.push((start, label, definition.url.clone()));
                if let Some(end) = end {
                    let label = stand_ins.hidden(&source[start + 1..end], containers);
                    hidden.insert(start + 1, (end, label));
                }
            }
            NodeValue::Table(_) => {
                let containers = around.containers(node);
                for (start, end, label, url) in
                    definitions_before(node, source, &edited, containers)
                {
                    found.push((start, label, url));
                    let text = stand_ins.hidden(&source[start..end], containers);
                    hidden.insert(start, (end, text));
                }
            }
            _ => {}
        }
    }
    let mut edits = if long.is_empty() {
        Edits::new()
    } else {
        let labels = found.iter().map(|(_, label, _)| label.as_str());
        reference_edits(source, &mut stand_ins, labels)
    };
    for (start, (end, text)) in hidden {
        let inside: Vec<_> = edits.range(start..end).map(|(&at, _)| at).collect();
        for at in inside {
            edits.remove(&at);
        }
        edits.insert(start, (end, text));
    }
    // The first definition of a label wins.
    found.sort_by_key(|(start, ..)| *start);
    let mut definitions = Definitions {
        destinations: Vec::new(),
        labels: HashMap::new(),
        stand_ins,
    };
    for (_, label, url) in found {
        let url = definitions.restore(&url).into_owned();
        let destinations = &mut definitions.destinations;
        definitions
            .labels
            .entry(normalized(&label))
            .or_insert_with(|| {
                destinations.push(url);
                destinations.len() - 1
            });
    }
    // Without replacements in either, both copies are the source.
    let edited = if edits.is_empty() && edited.spans.is_empty() {
        edited
    } else {
        Edited::new(source, &edits)
    };
    (definitions, edited)
}

/// The definitions in the paragraph that the header of a table ends, which
/// comrak takes for text: where each starts and ends, its label and destination.
fn definitions_before(
    table: comrak::Node<'_>,
    source: &str,
    edited: &Edited<'_>,
    containers: &[Container],
) -> Vec<(usize, usize, String, String)> {
    let Some(paragraph) = table.previous_sibling() else {
        return Vec::new();
    };
    let data = paragraph.data.borrow();
    let (first, last) = (data.sourcepos.start, data.sourcepos.end);
    if !matches!(data.value, NodeValue::Paragraph)
        || last.line + 1 != table.data.borrow().sourcepos.start.line
        || !edited.text[edited.offset(first.line, first.column)..].starts_with('[')
    {
        return Vec::new();
    }
    // The paragraph alone. No line after its first can start another block.
    const INDENT: &str = "    ";
    let mut text = String::new();
    let mut columns = Vec::new();
    for line in first.line..=last.line {
        let start = edited.offset(line, 1);
        let end = edited.offset(line + 1, 1);
        let content = &edited.text[start..end];
        let column = if line == first.line {
            first.column
        } else {
            text.push_str(INDENT);
            content_start(content, containers) + 1
        };
        text.push_str(&content[column - 1..]);
        columns.push(column);
    }
    let mut options = comrak::Options::default();
    options.parse.leave_link_reference_definitions = true;
    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, &text, &options);
    let place = |at: comrak::nodes::LineColumn| {
        let indent = if at.line == 1 { 0 } else { INDENT.len() };
        let column = (at.column + columns[at.line - 1]).saturating_sub(indent + 1);
        edited.source_offset(first.line + at.line - 1, column)
    };
    root.children()
        .map_while(|node| {
            let data = node.data.borrow();
            let NodeValue::LinkReferenceDefinition(definition) = &data.value else {
                return None;
            };
            let start = place(data.sourcepos.start);
            let mut end = data.sourcepos.end;
            end.column += 1;
            let label = label_end(source, start + 1)?;
            let label = source_label(&source[start + 1..label], containers);
            Some((start, place(end), label, definition.url.clone()))
        })
        .collect()
}

/// Replacements that make comrak accept the labels of definitions that CommonMark
/// accepts, and no others. Not each of these labels has a definition.
fn definition_edits(long: &[LongLabel], stand_ins: &mut StandIns) -> Edits {
    long.iter()
        .filter(|label| label.defines)
        .filter_map(|label| stand_ins.fit(label))
        .collect()
}

/// The same for the labels of references. A label without a definition is not
/// shortened, since its text can have links of its own.
fn reference_edits<'a>(
    source: &str,
    stand_ins: &mut StandIns,
    defined: impl Iterator<Item = &'a str>,
) -> Edits {
    let defined = defined.map(label_key).collect();
    let mut edits = Edits::new();
    for label in long_labels(source, &defined) {
        let (length, characters) = label_size(label.text);
        let long = characters > MAX_LABEL_CHARACTERS;
        if long || defined.contains(&label_key(label.text)) {
            edits.extend(stand_ins.fit(&label));
        } else if let Some(before) = label.before.filter(|_| length > MAX_LABEL_BYTES) {
            // comrak would take the brackets before it for a label.
            edits.insert(before, (before, stand_ins.padding.to_string()));
        }
    }
    edits
}

/// A text in brackets that can be a label, and is long enough for the limits.
struct LongLabel<'t> {
    start: usize,
    text: &'t str,
    /// Whether a colon follows, as in a definition.
    defines: bool,
    /// Where the text of the brackets right before it starts, if these are not
    /// the label of a link.
    before: Option<usize>,
}

fn long_labels<'t>(source: &'t str, defined: &HashSet<String>) -> Vec<LongLabel<'t>> {
    let bytes = source.as_bytes();
    let mut labels = Vec::new();
    let mut at = 0;
    let mut after_text = false;
    // The last brackets, and whether they are the label of a link.
    let mut last = (0, 0, false);
    while let Some(&byte) = bytes.get(at) {
        let follows_text = std::mem::replace(&mut after_text, byte == b']');
        if byte != b'[' {
            at += escaped_length(bytes, at);
            continue;
        }
        let start = at + 1;
        let stop = bracket_after(source, start);
        let text = &source[start..stop];
        let before = (follows_text && last.1 + 1 == at && !last.2).then_some(last.0);
        // Empty brackets are no label, but make one of the brackets before them.
        let before = before.filter(|&text| !source[text..last.1].trim().is_empty());
        // Brackets with others inside can also have this label.
        let labels_link =
            follows_text && !last.2 && !defined.is_empty() && defined.contains(&label_key(text));
        last = (start, stop, labels_link);
        at = stop;
        let defines = bytes.get(stop + 1) == Some(&b':');
        // comrak has no limit for a label that is also the text of its link.
        let label = bytes.get(stop) == Some(&b']') && (follows_text || defines);
        if label && stop - start >= MAX_LABEL_BYTES && !has_blank_line(text) {
            labels.push(LongLabel {
                start,
                text,
                defines,
                before,
            });
        }
    }
    labels
}

/// A label for comparison when its containers are not known yet.
fn label_key(label: &str) -> String {
    normalized(&label_lines(label).concat())
}

/// Whether a line of a label is blank, which ends the paragraph.
fn has_blank_line(label: &str) -> bool {
    let mut lines = label_lines(label).into_iter().skip(1);
    lines.any(|line| !line.is_empty() && line.trim_end_matches(['\r', '\n']).is_empty())
}

/// Characters that the source does not have, also not after decoding its
/// entities, and what they stand for.
struct StandIns {
    /// Starts each hidden label.
    hidden: char,
    /// Makes a label longer than comrak allows.
    padding: char,
    /// The characters of the source that could be stand-ins.
    used: HashSet<char>,
    candidates: std::iter::Flatten<std::array::IntoIter<RangeInclusive<char>, 3>>,
    /// The character that starts what a shortened label replaced.
    starts: HashMap<(char, Vec<char>), char>,
    /// The filler for the later characters, and all the characters replaced.
    replaced: HashMap<char, (char, Vec<char>)>,
}

impl StandIns {
    fn new(source: &str) -> Self {
        // Two bytes each: a label of 999 characters has one byte to spare. No named
        // entity stands for one, and the first range has no case, so that folding
        // cannot make a label of the source equal to a hidden one.
        let candidates = [
            '\u{590}'..='\u{7ff}',
            '\u{460}'..='\u{58f}',
            '\u{250}'..='\u{2c5}',
        ];
        // The scan of an ASCII source would find nothing.
        let characters = if source.is_ascii() { "" } else { source };
        let used = characters
            .chars()
            .chain(numeric_entities(source))
            .filter(|c| ('\u{250}'..='\u{7ff}').contains(c))
            .collect();
        let mut stand_ins = Self {
            hidden: '\u{1}',
            padding: '\u{1}',
            used,
            candidates: candidates.into_iter().flatten(),
            starts: HashMap::new(),
            replaced: HashMap::new(),
        };
        stand_ins.hidden = stand_ins.next_unused().unwrap_or('\u{1}');
        stand_ins.padding = stand_ins.next_unused().unwrap_or('\u{1}');
        stand_ins
    }

    fn next_unused(&mut self) -> Option<char> {
        self.candidates.find(|c| !self.used.contains(c))
    }

    /// Text that is no label of the document, with the same lines and what the
    /// containers take of them.
    fn hidden(&self, text: &str, containers: &[Container]) -> String {
        let mut next = self.hidden;
        let mut hidden = String::with_capacity(text.len() + 1);
        for (taken, line) in lines_in(text, containers) {
            hidden.push_str(taken);
            hidden.extend(line.chars().map(|character| match character {
                ' ' | '\t' | '\r' | '\n' => character,
                _ => std::mem::replace(&mut next, '\u{1}'),
            }));
        }
        hidden
    }

    /// The replacement for a label that comrak and CommonMark limit differently.
    fn fit(&mut self, label: &LongLabel) -> Option<(usize, (usize, String))> {
        let (length, characters) = label_size(label.text);
        let long = characters > MAX_LABEL_CHARACTERS;
        if long && length <= MAX_LABEL_BYTES {
            Some((label.start, (label.start, self.padding.to_string())))
        } else if !long && length > MAX_LABEL_BYTES {
            let short = self.shorten(label.text)?;
            Some((label.start, (label.start + label.text.len(), short)))
        } else {
            None
        }
    }

    /// The label with one byte for each character and one byte more. `None` once
    /// no character is left, which takes more labels than a file has room for.
    fn shorten(&mut self, label: &str) -> Option<String> {
        let filler = filler_for(label)?;
        let from = label.find(|c: char| !c.is_ascii())?;
        // The filler itself is replaced too, so that the label may have it.
        let replaced: Vec<_> = label[from..]
            .chars()
            .filter(|c| !c.is_ascii() || *c == filler)
            .collect();
        let key = (filler, replaced);
        let first = match self.starts.get(&key) {
            Some(first) => *first,
            None => {
                let first = self.next_unused()?;
                self.replaced.insert(first, key.clone());
                self.starts.insert(key, first);
                first
            }
        };
        let mut next = first;
        let short = label.chars().map(|character| {
            if character.is_ascii() {
                character
            } else {
                std::mem::replace(&mut next, filler)
            }
        });
        Some(short.collect())
    }

    fn restore<'t>(&self, text: &'t str) -> Cow<'t, str> {
        let stands = |c: char| c == self.padding || self.replaced.contains_key(&c);
        if !text.contains(stands) {
            return Cow::Borrowed(text);
        }
        let mut restored = String::with_capacity(text.len());
        let mut filler = self.padding;
        let mut rest = [].iter();
        for character in text.chars() {
            if let Some((next, replaced)) = self.replaced.get(&character) {
                filler = *next;
                rest = replaced.iter();
                restored.extend(rest.next());
            } else if character != self.padding {
                let original = (character == filler).then(|| rest.next()).flatten();
                restored.push(*original.unwrap_or(&character));
            }
        }
        Cow::Owned(restored)
    }
}

/// A character that changes no syntax where it stands for the ones beyond ASCII
/// in a label, and that decoding neither adds to the label nor takes from it.
fn filler_for(label: &str) -> Option<char> {
    let beyond_ascii = |c: char| !c.is_ascii();
    // A backslash would escape punctuation, but not the character it replaces.
    let escapes = label
        .split('\\')
        .skip(1)
        .any(|rest| rest.starts_with(beyond_ascii));
    // What can be an entity, and whether a filler would follow.
    let entities: Vec<_> = label
        .split('&')
        .skip(1)
        .map(|rest| {
            let end = rest.find(|c: char| c != '#' && !c.is_ascii_alphanumeric());
            let (entity, rest) = rest.split_at(end.unwrap_or(rest.len()));
            (entity, rest.starts_with(beyond_ascii))
        })
        .collect();
    let extends = |numeric: bool| {
        let mut entities = entities.iter();
        entities.any(|(entity, followed)| *followed && entity.starts_with('#') == numeric)
    };
    // Both can also be part of a tag, and a digit can start a list.
    let tags = label.contains('<');
    let digits = !tags && !label.contains(['\r', '\n']) && !extends(true);
    let letters = !tags && !extends(false);
    let named = [("comma", ','), ("dollar", '$'), ("percnt", '%')];
    let named = named.iter().filter(|(name, _)| {
        let mut entities = entities.iter();
        entities.any(|(entity, _)| entity == name)
    });
    let decoded: HashSet<_> = numeric_entities(label)
        .chain(named.map(|(_, character)| *character))
        .collect();
    FILLERS.chars().find(|filler| match filler {
        '\u{1}' => true,
        _ if decoded.contains(filler) => false,
        _ if entities.iter().any(|(entity, _)| entity.contains(*filler)) => false,
        '0'..='9' => digits,
        'a'..='z' => letters,
        _ => !escapes,
    })
}

/// The characters that the numeric entities of a text can stand for.
fn numeric_entities(text: &str) -> impl Iterator<Item = char> {
    text.split('&').skip(1).filter_map(|rest| {
        let rest = rest.strip_prefix('#')?;
        let (digits, radix) = match rest.strip_prefix(['x', 'X']) {
            Some(digits) => (digits, 16),
            None => (rest, 10),
        };
        let end = digits.find(|c: char| !c.is_digit(radix));
        let number = u32::from_str_radix(&digits[..end.unwrap_or(digits.len())], radix);
        char::from_u32(number.ok()?)
    })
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

/// The lines of a label whose containers are not known yet, without what those
/// may take.
fn label_lines(label: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = label;
    while let Some(end) = rest.find(['\r', '\n']) {
        let length = if rest[end..].starts_with("\r\n") {
            2
        } else {
            1
        };
        let (line, next) = rest.split_at(end + length);
        lines.push(line);
        rest = next.trim_start_matches([' ', '\t', '>']);
    }
    lines.push(rest);
    lines
}

/// The bytes and characters of such a label. comrak reads every line ending as
/// one character.
fn label_size(label: &str) -> (usize, usize) {
    label_lines(label).iter().fold((0, 0), |size, line| {
        let crlf = usize::from(line.ends_with("\r\n"));
        (
            size.0 + line.len() - crlf,
            size.1 + line.chars().count() - crlf,
        )
    })
}

/// A block that takes the start of each of its lines.
enum Container {
    Quote,
    /// Takes this many columns of indentation.
    Indented(usize),
}

/// The containers around the last block asked for. Blocks next to each other
/// have the same ones, and reading them takes as long as they are deep.
#[derive(Default)]
struct Around<'a> {
    parent: Option<comrak::Node<'a>>,
    containers: Vec<Container>,
}

impl<'a> Around<'a> {
    fn containers(&mut self, node: comrak::Node<'a>) -> &[Container] {
        let parent = node.parent();
        let same = match (parent, self.parent) {
            (Some(parent), Some(last)) => parent.same_node(last),
            _ => false,
        };
        if !same {
            self.containers = containers(node);
            self.parent = parent;
        }
        &self.containers
    }
}

fn containers(node: comrak::Node<'_>) -> Vec<Container> {
    let mut containers: Vec<_> = node
        .ancestors()
        .filter_map(|node| match &node.data.borrow().value {
            NodeValue::BlockQuote => Some(Container::Quote),
            NodeValue::Item(item) => Some(Container::Indented(item.marker_offset + item.padding)),
            NodeValue::FootnoteDefinition(_) => Some(Container::Indented(4)),
            _ => None,
        })
        .collect();
    containers.reverse();
    containers
}

/// Where the text of a line starts that continues a paragraph. A line may leave
/// out the markers of the inner containers.
fn content_start(line: &str, containers: &[Container]) -> usize {
    let bytes = line.as_bytes();
    // The next tab stop, or the column after a space.
    let after = |at: usize, column: usize| match bytes.get(at) {
        Some(b' ') => Some(column + 1),
        Some(b'\t') => Some((column / 4 + 1) * 4),
        _ => None,
    };
    let text_from = |mut at: usize, mut column: usize| {
        while let Some(next) = after(at, column) {
            (at, column) = (at + 1, next);
        }
        (at, column)
    };
    let (mut at, mut column) = (0, 0);
    for container in containers {
        let (text, text_column) = text_from(at, column);
        let columns = match container {
            Container::Quote if text_column - column < 4 && bytes.get(text) == Some(&b'>') => {
                (at, column) = (text + 1, text_column + 1);
                1
            }
            Container::Indented(width) if text_column - column >= *width => *width,
            _ => break,
        };
        // A tab may reach past the container.
        let end = column + columns;
        while let Some(next) = after(at, column).filter(|_| column < end) {
            if next > end {
                column = end;
            } else {
                (at, column) = (at + 1, next);
            }
        }
    }
    text_from(at, column).0
}

/// The lines of a text in a paragraph, each after what the containers take of it.
fn lines_in<'t>(
    text: &'t str,
    containers: &[Container],
) -> impl Iterator<Item = (&'t str, &'t str)> {
    let lines = text.split_inclusive(['\r', '\n']).enumerate();
    lines.map(move |(index, line)| {
        let first = index == 0;
        line.split_at(if first {
            0
        } else {
            content_start(line, containers)
        })
    })
}

/// A label without what the containers take of its later lines.
fn source_label(label: &str, containers: &[Container]) -> String {
    lines_in(label, containers).map(|(_, line)| line).collect()
}

/// A label as CommonMark compares it: only spaces, tabs and line endings are
/// whitespace in it.
fn normalized(label: &str) -> String {
    let words = label.split([' ', '\t', '\r', '\n']);
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    let mut label = words.join(" ");
    if label.is_ascii() {
        label.make_ascii_lowercase();
        return label;
    }
    caseless::default_case_fold_str(&label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_a_source_only_to_replace_text() {
        for (source, copied) in [
            ("Text with a [link](a.md).\r\rMore text, é.\n", false),
            ("[r]: a.md\n\n[r]\n", true),
        ] {
            let (_, edited) = read_definitions(source);
            assert_eq!(matches!(edited.text, Cow::Owned(_)), copied, "{source:?}");
        }
    }

    #[test]
    fn finds_line_starts_and_numeric_entities() {
        assert_eq!(line_starts("a\n\nb\n"), [0, 2, 3, 5]);
        assert_eq!(line_starts("a\r\nb\rc\n\r"), [0, 3, 5, 7, 8]);
        let entities = numeric_entities("&#1424;&&#x591;&amp;#65; &#&#66 # &#zz;");
        assert_eq!(entities.collect::<String>(), "\u{590}\u{591}B");
    }
}
