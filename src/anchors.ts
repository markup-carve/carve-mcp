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

/**
 * The note ids a Djot renderer writes. Unlike Carve it numbers references in
 * unused notes too, repeats the id of a reference and has no inline note.
 */
export function djotFootnoteAnchors(tree: unknown): string[] {
  const body: string[] = [];
  const notes: Array<{ key: string; references: string[] }> = [];
  const walk = (value: unknown, references: string[]): void => {
    if (Array.isArray(value)) { for (const child of value) walk(child, references); return; }
    if (!value || typeof value !== 'object') return;
    const node = value as Record<string, unknown>;
    if (node.type === 'footnote_ref') references.push(String(node.key));
    let inside = references;
    if (node.type === 'footnote') notes.push({ key: String(node.key), references: inside = [] });
    for (const [, child] of childEntries(node)) walk(child, inside);
  };
  walk(tree, body);
  if (body.length === 0) return [];
  const numbers = new Map<string, number>();
  for (const key of [...body, ...notes.flatMap(({ references }) => references)]) {
    if (!numbers.has(key)) numbers.set(key, numbers.size + 1);
  }
  const written = notes.filter(({ key }) => numbers.has(key)).flatMap(({ references }) => references);
  return [...[...numbers.values()].map((number) => `fn${number}`), ...[...body, ...written].map((key) => `fnref${numbers.get(key)}`)];
}
