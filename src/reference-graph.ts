import { dirname, extname, posix } from 'node:path';
import { footnoteAnchors } from './anchors.js';
import { childEntries } from './ast-fields.js';
import type { DocumentNode } from './engine.js';
import { parse } from './tools.js';
import type { Workspace } from './workspace.js';

const CARVE_EXTENSIONS = new Set(['.crv', '.carve']);
const MAX_GRAPH_BYTES = 25_000_000;

type GraphKind = 'heading' | 'footnote' | 'abbreviation' | 'link' | 'image';
interface Location { path: string; line: number; column: number; start: number; end: number }
interface Definition extends Location { id: string; kind: Exclude<GraphKind, 'link' | 'image'> }
interface Reference extends Location { id: string; kind: GraphKind; targetPath: string; targetId?: string }
type CollectedReference = Reference & { invalid?: true };

function location(path: string, node: Record<string, unknown>): Location {
  const pos = (node.pos ?? {}) as Record<string, unknown>;
  return { path, line: Number(pos.startLine ?? 1), column: Number(pos.startColumn ?? 1), start: Number(pos.startOffset ?? 0), end: Number(pos.endOffset ?? 0) };
}

function linkTarget(from: string, href: string): { path: string; id?: string } | null {
  if (/^(?:[a-z][a-z0-9+.-]*:|\/\/|\/)/i.test(href)) return null;
  const hash = href.indexOf('#');
  const encodedPath = hash < 0 ? href : href.slice(0, hash);
  const encodedId = hash < 0 ? undefined : href.slice(hash + 1);
  let rawPath: string;
  let id: string | undefined;
  try {
    rawPath = decodeURIComponent(encodedPath.split('?', 1)[0]!);
    id = encodedId === undefined ? undefined : decodeURIComponent(encodedId);
  } catch { return null; }
  if (!rawPath) return { path: from, id };
  const path = posix.normalize(posix.join(dirname(from).replaceAll('\\', '/'), rawPath));
  if (path === '..' || path.startsWith('../') || rawPath.startsWith('/')) return null;
  return { path, id };
}

function collect(path: string, ast: unknown): { definitions: Definition[]; references: CollectedReference[]; anchors: string[] } {
  const anchors = footnoteAnchors(ast as DocumentNode);
  const definitions: Definition[] = [];
  const references: CollectedReference[] = [];
  const walk = (value: unknown): void => {
    if (Array.isArray(value)) { value.forEach(walk); return; }
    if (!value || typeof value !== 'object') return;
    const node = value as Record<string, unknown>;
    const at = location(path, node);
    const attrs = (node.attrs ?? {}) as Record<string, unknown>;
    const headingId = typeof attrs.id === 'string' ? attrs.id : typeof node.generatedId === 'string' ? node.generatedId : undefined;
    if (headingId !== undefined) anchors.push(headingId);
    if (node.type === 'heading' && headingId !== undefined) definitions.push({ ...at, kind: 'heading', id: headingId });
    if (node.type === 'footnote' && typeof node.key === 'string') definitions.push({ ...at, kind: 'footnote', id: node.key });
    if (node.type === 'abbreviation_def' && typeof node.key === 'string') definitions.push({ ...at, kind: 'abbreviation', id: node.key });
    if (node.type === 'xref' && node.namespace === 'heading' && typeof node.key === 'string') references.push({ ...at, kind: 'heading', id: node.key, targetPath: path, targetId: node.key });
    if (node.type === 'footnote_ref' && typeof node.key === 'string') references.push({ ...at, kind: 'footnote', id: node.key, targetPath: path, targetId: node.key });
    if (node.type === 'abbreviation' && typeof node.key === 'string') references.push({ ...at, kind: 'abbreviation', id: node.key, targetPath: path, targetId: node.key });
    if ((node.type === 'link' || node.type === 'image') && typeof (node.href ?? node.src) === 'string') {
      const href = String(node.href ?? node.src);
      const target = linkTarget(path, href);
      references.push({ ...at, kind: node.type, id: href, targetPath: target?.path ?? href, targetId: target?.id, ...(target ? {} : { invalid: true as const }) });
    }
    for (const [, child] of childEntries(node)) walk(child);
  };
  walk(ast);
  return { definitions, references, anchors };
}

export async function buildReferenceGraph(workspace: Workspace, rootIndex: number, options: { maxDepth?: number; limit?: number } = {}) {
  const listed = await workspace.list(rootIndex, options);
  const definitions: Definition[] = [];
  const references: CollectedReference[] = [];
  const errors: Array<{ path: string; message: string }> = [];
  const parsedPaths = new Set<string>();
  const anchors = new Set<string>();
  let totalBytes = 0;
  let sizeTruncated = false;
  for (const path of listed.files.filter((file) => CARVE_EXTENSIONS.has(extname(file).toLowerCase()))) {
    try {
      const read = await workspace.read(rootIndex, path);
      if (totalBytes + read.bytes > MAX_GRAPH_BYTES) { sizeTruncated = true; break; }
      totalBytes += read.bytes;
      const found = collect(path, parse(read.content));
      parsedPaths.add(path);
      definitions.push(...found.definitions);
      references.push(...found.references);
      for (const id of found.anchors) anchors.add(`${path}\0${id}`);
    } catch (error) {
      errors.push({ path, message: error instanceof Error ? error.message : String(error) });
    }
  }
  const byLocation = (left: Location, right: Location) => left.path.localeCompare(right.path) || left.start - right.start || left.end - right.end;
  definitions.sort(byLocation);
  references.sort(byLocation);
  const key = (kind: string, path: string, id: string) => `${kind}\0${path}\0${id}`;
  const definitionKeys = new Set(definitions.map((item) => key(item.kind, item.path, item.id)));
  const listedFiles = new Set(listed.files);
  const unscanned = new Set<string>();
  for (const { kind, targetPath, invalid } of references) {
    if (kind === 'link' && !invalid && !listedFiles.has(targetPath) && !unscanned.has(targetPath)
      && await workspace.hasDocument(rootIndex, targetPath)) unscanned.add(targetPath);
  }
  const edges = references.map(({ invalid, ...reference }) => {
    const localKind = reference.kind === 'heading' || reference.kind === 'footnote' || reference.kind === 'abbreviation';
    const resolved = localKind ? definitionKeys.has(key(reference.kind, reference.targetPath, reference.targetId ?? reference.id))
      : reference.kind === 'link' ? /^(?:[a-z][a-z0-9+.-]*:|\/\/|\/)/i.test(reference.id)
        || !invalid && (unscanned.has(reference.targetPath) ? (reference.targetId ? null : true) : listedFiles.has(reference.targetPath) && (!reference.targetId
          || (!CARVE_EXTENSIONS.has(extname(reference.targetPath).toLowerCase()) || !parsedPaths.has(reference.targetPath)
            ? null : anchors.has(`${reference.targetPath}\0${reference.targetId}`))))
      : /^(?:[a-z][a-z0-9+.-]*:|\/\/|\/)/i.test(reference.id) ? true : null;
    return { ...reference, resolved };
  });
  const used = new Set(edges.filter(({ resolved }) => resolved).map((edge) => key(edge.kind, edge.targetPath, edge.targetId ?? edge.id)));
  const orphans = definitions.filter((definition) => definition.kind === 'footnote' && !used.has(key(definition.kind, definition.path, definition.id)));
  return {
    rootIndex, definitions, references: edges, brokenReferences: edges.filter(({ resolved }) => resolved === false), orphans, errors,
    counts: { definitions: definitions.length, references: edges.length, broken: edges.filter(({ resolved }) => resolved === false).length, orphans: orphans.length },
    truncated: listed.truncated || sizeTruncated, totalBytes,
  };
}
