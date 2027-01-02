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

const DJOT_NOTE_DEFINITION = /^[ \t]*\[\^[^\]\n]*\]:(?:\s|$)/gm;

/**
 * Whether a Djot document may refer to a note. Carve reads Djot notes differently, so the
 * tree only tells that a mark is no literal text, and the source that it is no inline note.
 */
export function mayReferToDjotNote(tree: unknown, source: string): boolean {
  return holdsFootnote(tree) && source.replace(DJOT_NOTE_DEFINITION, '').includes('[^');
}
