import { childEntries } from './ast-fields.js';
import { renderHtml, type DocumentNode } from './engine.js';

const FOOTNOTE_NODES = new Set(['footnote_ref', 'inline_footnote']);
// The renderer escapes `<` in text, so a match is an element it wrote or raw HTML of the document.
const FOOTNOTE_ANCHOR = /<li id="(fn\d+(?:-\d+)*)"|<a id="(fnref\d+(?:-\d+)*)" href="#fn[^"]*" role="doc-noteref"/g;

function holdsFootnote(value: unknown): boolean {
  if (Array.isArray(value)) return value.some(holdsFootnote);
  if (!value || typeof value !== 'object') return false;
  const node = value as Record<string, unknown>;
  return FOOTNOTE_NODES.has(String(node.type)) || childEntries(node).some(([, child]) => holdsFootnote(child));
}

/** The generated ids of notes and their references, which only the renderer allocates (C2-H-202). */
export function footnoteAnchors(tree: DocumentNode): string[] {
  if (!holdsFootnote(tree)) return [];
  return [...renderHtml(tree, {}).html.matchAll(FOOTNOTE_ANCHOR)].map((match) => (match[1] ?? match[2])!);
}

const DJOT_NOTE_ANCHOR = /^fn(?:ref)?[1-9][0-9]*$/;
const DJOT_NOTE_DEFINITION = /^[ \t]*\[\^[^\]]*\]:/;

/**
 * Whether only a Djot renderer can tell if the fragment names a note. Carve reads Djot notes
 * differently, so the source decides: a label that opens no definition may be a reference.
 */
export function mayBeDjotNote(path: string, source: string, fragment: string): boolean {
  if (!path.toLowerCase().endsWith('.djot') || !DJOT_NOTE_ANCHOR.test(fragment.toLowerCase())) return false;
  let afterBlank = true;
  return source.split('\n').some((line) => {
    const text = afterBlank ? line.replace(DJOT_NOTE_DEFINITION, '') : line;
    afterBlank = line.trim() === '';
    return text.includes('[^');
  });
}
