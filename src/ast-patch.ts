/**
 * JSON patch operations over a tree of contract 3.0.
 *
 * Carve 0.2 has no AST diff or patch call, so the server keeps its own subset
 * of RFC 6902 (`add`, `remove`, `replace`). Source positions (`pos`) and the
 * parse metadata (`srcByteLength`, `stages`) never take part: they describe
 * the source, not the document.
 */
export interface AstPatchOperation { op: 'add' | 'remove' | 'replace'; path: string; value?: unknown }

/** Whether `key` of `record` describes the source: authored fields may carry the same names. */
export function isSourceField(record: object, key: string): boolean {
  const owner = record as Record<string, unknown>;
  if (key === 'pos') {
    const pos = owner.pos as { startOffset?: unknown; startLine?: unknown } | null;
    return !!pos && typeof pos === 'object' && (typeof pos.startOffset === 'number' || typeof pos.startLine === 'number');
  }
  return owner.type === 'document' && (key === 'srcByteLength' || key === 'stages');
}

const NO_KEYS: ReadonlySet<string> = new Set();

export const SOURCE_DERIVED_KEYS = ['generatedId', 'number', 'n', 'resolvedAlign', 'resolvedValign',
  'href', 'src', 'display', 'colspan', 'rowspan', 'numberPrefix', 'tooltip', 'expansion'] as const;

/** Use the source reparse for every semantically matching subtree without core ids. */
export function canonicalizeIdFreeSubtrees<T extends object>(patched: T, reparsed: T): void {
  const containsId = (value: object): boolean => {
    const pending: object[] = [value];
    while (pending.length > 0) {
      const node = pending.pop()!;
      if (Array.isArray(node)) { for (const child of node) if (child && typeof child === 'object') pending.push(child); continue; }
      const record = node as Record<string, object | string | number | boolean | null>;
      if (typeof record.type === 'string' && typeof record.id === 'string') return true;
      for (const child of Object.values(record)) if (child && typeof child === 'object') pending.push(child);
    }
    return false;
  };
  const graft = (target: object, source: object): boolean => {
    if (Array.isArray(target) && Array.isArray(source)) {
      let identified = false;
      target.forEach((child, index) => {
        const sourceChild = source[index];
        if (!child || typeof child !== 'object') return;
        if (!sourceChild || typeof sourceChild !== 'object') { identified ||= containsId(child); return; }
        const childHasId = graft(child, sourceChild);
        identified ||= childHasId;
        if (!childHasId && sameAstExceptIds(child, sourceChild)) target[index] = sourceChild;
      });
      return identified;
    }
    if (Array.isArray(target) || Array.isArray(source)) return containsId(target);
    const record = target as Record<string, object | string | number | boolean | null>;
    const sourceRecord = source as typeof record;
    let identified = typeof record.type === 'string' && typeof record.id === 'string';
    for (const [key, child] of Object.entries(record)) {
      const sourceChild = sourceRecord[key];
      if (!child || typeof child !== 'object') continue;
      if (!sourceChild || typeof sourceChild !== 'object') { identified ||= containsId(child); continue; }
      const childHasId = graft(child, sourceChild);
      identified ||= childHasId;
      if (!childHasId && sameAstExceptIds(child, sourceChild)) record[key] = sourceChild;
    }
    return identified;
  };
  graft(patched, reparsed);
}

/** Definitions resolve keyed uses even when source writing joins preceding text. */
export function refreshKeyedFields<T extends object>(patched: T, reparsed: T): void {
  const resolved = new Map<string, Record<string, object | string | number | boolean | null>>();
  const sourceNodes: object[] = [reparsed];
  while (sourceNodes.length > 0) {
    const node = sourceNodes.pop()!;
    if (Array.isArray(node)) { for (const child of node) sourceNodes.push(child); continue; }
    const record = node as Record<string, object | string | number | boolean | null>;
    if (typeof record.type === 'string' && typeof record.key === 'string') {
      resolved.set(`${record.type}:${record.key}`, record);
    }
    for (const child of Object.values(record)) if (child && typeof child === 'object') sourceNodes.push(child);
  }
  const targetNodes: object[] = [patched];
  while (targetNodes.length > 0) {
    const node = targetNodes.pop()!;
    if (Array.isArray(node)) { for (const child of node) targetNodes.push(child); continue; }
    const record = node as Record<string, object | string | number | boolean | null>;
    if (typeof record.type === 'string' && typeof record.key === 'string') {
      const source = resolved.get(`${record.type}:${record.key}`);
      if (source) for (const key of SOURCE_DERIVED_KEYS) {
        if (Object.hasOwn(source, key)) record[key] = source[key];
        else delete record[key];
      }
    }
    for (const child of Object.values(record)) if (child && typeof child === 'object') targetNodes.push(child);
  }
}

/** Caption numbering follows source order, even after inline text joins shift paths. */
export function refreshCaptionNumbers<T extends object>(patched: T, reparsed: T): void {
  const numbers: Array<number | undefined> = [];
  const sourceNodes: object[] = [reparsed];
  while (sourceNodes.length > 0) {
    const node = sourceNodes.pop()!;
    if (Array.isArray(node)) { for (const child of node) sourceNodes.push(child); continue; }
    const record = node as Record<string, object | string | number | boolean | null>;
    if (record.type === 'caption_number') numbers.push(typeof record.n === 'number' ? record.n : undefined);
    for (const child of Object.values(record)) if (child && typeof child === 'object') sourceNodes.push(child);
  }
  const targetNodes: object[] = [patched];
  const targets: Array<Record<string, object | string | number | boolean | null>> = [];
  while (targetNodes.length > 0) {
    const node = targetNodes.pop()!;
    if (Array.isArray(node)) { for (const child of node) targetNodes.push(child); continue; }
    const record = node as Record<string, object | string | number | boolean | null>;
    if (record.type === 'caption_number') targets.push(record);
    for (const child of Object.values(record)) if (child && typeof child === 'object') targetNodes.push(child);
  }
  if (targets.length !== numbers.length) return;
  targets.forEach((node, index) => {
    if (numbers[index] === undefined) delete node.n;
    else node.n = numbers[index]!;
  });
}

/** Keep authored fragments separate while adopting the writer's terminal trim. */
export function reconcileTerminalText<T extends object>(patched: T, reparsed: T): void {
  const pending: Array<[object, object]> = [[patched, reparsed]];
  while (pending.length > 0) {
    const [target, source] = pending.pop()!;
    if (Array.isArray(target) && Array.isArray(source)) {
      const last = target.at(-1) as { type?: string; value?: string } | undefined;
      const sourceLast = source.at(-1) as { type?: string; value?: string } | undefined;
      if (last?.type === 'text' && sourceLast?.type === 'text'
        && typeof last.value === 'string' && typeof sourceLast.value === 'string') {
        let start = target.length - 1;
        while (start > 0 && target[start - 1]?.type === 'text') start--;
        const joined = target.slice(start).map((node) => node.value as string).join('');
        if (joined.trimEnd() === sourceLast.value && sourceLast.value.trimEnd() === sourceLast.value) {
          last.value = last.value.trimEnd();
        }
      }
      target.forEach((node, index) => {
        if (node && source[index] && typeof node === 'object' && typeof source[index] === 'object') {
          pending.push([node, source[index]]);
        }
      });
      continue;
    }
    if (!Array.isArray(target) && !Array.isArray(source)) {
      for (const [key, child] of Object.entries(target)) {
        const sourceChild = (source as Record<string, object>)[key];
        if (child && sourceChild && typeof child === 'object' && typeof sourceChild === 'object') {
          pending.push([child, sourceChild]);
        }
      }
    }
  }
}

function segment(part: string): string {
  return part.replaceAll('~', '~0').replaceAll('/', '~1');
}

function equal(left: unknown, right: unknown, ignored: ReadonlySet<string> = NO_KEYS): boolean {
  if (Object.is(left, right)) return true;
  if (Array.isArray(left) || Array.isArray(right)) {
    return Array.isArray(left) && Array.isArray(right) && left.length === right.length && left.every((item, index) => equal(item, right[index], ignored));
  }
  if (!left || !right || typeof left !== 'object' || typeof right !== 'object') return false;
  const leftKeys = Object.keys(left).filter((key) => !ignored.has(key) && !isSourceField(left, key)).sort();
  const rightKeys = Object.keys(right).filter((key) => !ignored.has(key) && !isSourceField(right, key)).sort();
  return leftKeys.length === rightKeys.length && leftKeys.every((key, index) => key === rightKeys[index]
    && equal((left as Record<string, unknown>)[key], (right as Record<string, unknown>)[key], ignored));
}

/** Paths correspond only when source writing changed no semantic field or node structure. */
export function sameAstExceptIds<T>(left: T, right: T): boolean {
  const ignored = new Set(['id', 'generatedId']);
  return equal(left, right, ignored) || equal(normalizeJoinedText(left), normalizeJoinedText(right), ignored);
}

/** Writer merges text and trims trailing text space on a source line. */
function normalizeJoinedText<T>(value: T, trimLeaf = true): T {
  if (Array.isArray(value)) {
    const items = value.map((item) => normalizeJoinedText(item, false));
    const joined: typeof items = [];
    for (const item of items) {
      const current = item as { type?: string; value?: string };
      const previous = joined.at(-1) as typeof current | undefined;
      if (current?.type === 'text' && current.value === '') continue;
      if (current?.type === 'text' && previous?.type === 'text'
        && typeof current.value === 'string' && typeof previous.value === 'string') {
        previous.value += current.value;
      } else joined.push(item);
    }
    const last = joined.at(-1) as { type?: string; value?: string } | undefined;
    if (last?.type === 'text' && typeof last.value === 'string') {
      last.value = last.value.trimEnd();
      if (last.value === '') joined.pop();
    }
    return joined as T;
  }
  if (!value || typeof value !== 'object') return value;
  const node = Object.fromEntries(Object.entries(value).map(([key, child]) => [key, normalizeJoinedText(child)]));
  if (trimLeaf && node.type === 'text' && typeof node.value === 'string') node.value = node.value.trimEnd();
  return node as T;
}

/** Strip positions and parse metadata from a copy of `value`. */
export function withoutPositions<T>(value: T): T {
  if (Array.isArray(value)) return value.map((item) => withoutPositions(item)) as T;
  if (!value || typeof value !== 'object') return value;
  return Object.fromEntries(Object.entries(value)
    .filter(([key]) => !isSourceField(value, key))
    .map(([key, item]) => [key, withoutPositions(item)])) as T;
}

export function createAstPatch(before: unknown, after: unknown): AstPatchOperation[] {
  const operations: AstPatchOperation[] = [];
  const diff = (left: unknown, right: unknown, path: string): void => {
    if (equal(left, right)) return;
    const bothArrays = Array.isArray(left) && Array.isArray(right);
    const bothObjects = !!left && !!right && typeof left === 'object' && typeof right === 'object' && !Array.isArray(left) && !Array.isArray(right);
    if (bothArrays && left.length === right.length) {
      left.forEach((item, index) => diff(item, right[index], `${path}/${index}`));
      return;
    }
    if (bothObjects) {
      const leftRecord = left as Record<string, unknown>;
      const rightRecord = right as Record<string, unknown>;
      for (const key of Object.keys(leftRecord)) {
        if (isSourceField(leftRecord, key)) continue;
        if (!Object.hasOwn(rightRecord, key)) operations.push({ op: 'remove', path: `${path}/${segment(key)}` });
      }
      for (const key of Object.keys(rightRecord)) {
        if (isSourceField(rightRecord, key)) continue;
        if (!Object.hasOwn(leftRecord, key)) operations.push({ op: 'add', path: `${path}/${segment(key)}`, value: withoutPositions(rightRecord[key]) });
        else diff(leftRecord[key], rightRecord[key], `${path}/${segment(key)}`);
      }
      return;
    }
    operations.push({ op: 'replace', path, value: withoutPositions(right) });
  };
  diff(before, after, '');
  return operations;
}

function parts(path: string): string[] {
  if (path === '') return [];
  if (!path.startsWith('/')) throw new Error(`patch path ${JSON.stringify(path)} is not a JSON pointer`);
  return path.slice(1).split('/').map((part) => part.replaceAll('~1', '/').replaceAll('~0', '~'));
}

export function applyAstPatch<T>(document: T, operations: readonly AstPatchOperation[]): T {
  let root: unknown = structuredClone(document);
  for (const operation of operations) {
    const keys = parts(operation.path);
    if (keys.length === 0) {
      if (operation.op === 'remove') throw new Error('patch cannot remove the document');
      root = structuredClone(operation.value);
      continue;
    }
    let parent: unknown = root;
    for (const key of keys.slice(0, -1)) {
      if (!parent || typeof parent !== 'object' || !Object.hasOwn(parent, key)) throw new Error(`patch path ${operation.path} does not exist`);
      parent = (parent as Record<string, unknown>)[key];
    }
    const last = keys.at(-1)!;
    if (!parent || typeof parent !== 'object') throw new Error(`patch path ${operation.path} does not exist`);
    if (Array.isArray(parent)) {
      const index = last === '-' && operation.op === 'add' ? parent.length : /^(0|[1-9]\d*)$/.test(last) ? Number(last) : -1;
      const bound = operation.op === 'add' ? parent.length : parent.length - 1;
      if (index < 0 || index > bound) throw new Error(`patch path ${operation.path} is out of range`);
      if (operation.op === 'add') parent.splice(index, 0, structuredClone(operation.value));
      else if (operation.op === 'remove') parent.splice(index, 1);
      else parent[index] = structuredClone(operation.value);
      continue;
    }
    const record = parent as Record<string, unknown>;
    if (operation.op !== 'add' && !Object.hasOwn(record, last)) throw new Error(`patch path ${operation.path} does not exist`);
    if (operation.op === 'remove') delete record[last];
    else record[last] = structuredClone(operation.value);
  }
  return root as T;
}
