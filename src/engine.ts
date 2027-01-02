import { createRequire } from 'node:module';
import {
  AST_VERSION,
  CarveRenderError,
  CarveWriteError,
  createWriterRegistry,
  encodeTree,
  formatWithDiagnostics,
  importDocument,
  lint as lintV2,
  parse as parseV2,
  parseWithDiagnostics,
  renderWithDiagnostics,
  validateTree,
  write,
  type Diagnostic,
  type DocumentNode,
  type ExtensionDefinition,
  type ExtensionRenderer,
  type HeadingIds,
  type IncludeConfig,
  type LintOptions,
  type RenderOptions,
} from '@markup-carve/carve';
import { autolink, citations, imgFence, semanticSpan, tabs, wikilinks, type CitationsOptions, type ExtensionBundle } from '@markup-carve/carve/extensions';
import { CarveExportError, registerExports } from '@markup-carve/carve/export';
import { importDocument as importForeign } from '@markup-carve/carve/import';
import { upgrade as upgradeV2, type UpgradeResult as UpgradeOutcome } from '@markup-carve/carve/upgrade';

const require = createRequire(import.meta.url);
/** Losses one refused write names; the Rust server uses the same number. */
const MAX_NAMED_WRITE_LOSSES = 3;
const enginePackagePath = require.resolve('@markup-carve/carve/package.json');
const enginePackage = require(enginePackagePath) as { version: string };

/** The engine is the 0.2 API of the pinned `@markup-carve/carve` package. */
export const ENGINE_VERSION = `${enginePackage.version} (Carve 0.2, AST ${AST_VERSION})`;
export const SPEC_VERSION = '0.2';
export const LINT_PLATFORMS = ['github'] as const;
export type LintPlatform = typeof LINT_PLATFORMS[number];
export type { Diagnostic, DocumentNode, HeadingIds };
export { AST_VERSION, CarveExportError, CarveRenderError };

export interface Warning {
  rule: string;
  message: string;
  severity: Diagnostic['severity'];
  channel: Diagnostic['channel'];
  line: number;
  column: number;
  /** UTF-16 offsets into the text the diagnostic names (the source, or `file`). */
  start: number;
  end: number;
  path?: string;
  file?: string;
}

/** Byte, UTF-16 and line positions in one text, built once so that a lookup scans nothing. */
export class TextPositions {
  private units: Uint32Array | undefined;
  private points: Uint32Array | undefined;
  private readonly starts = [0];

  constructor(readonly text: string) {
    for (let at = text.indexOf('\n'); at >= 0; at = text.indexOf('\n', at + 1)) this.starts.push(at + 1);
  }

  /** The UTF-16 offset of a UTF-8 byte offset; a byte inside a character gives the start of that character. */
  offset(byte: number): number {
    if (!this.units) {
      const units = new Uint32Array(Buffer.byteLength(this.text) + 1);
      let end = 0;
      let unit = 0;
      for (const character of this.text) {
        const start = end;
        end += Buffer.byteLength(character);
        units.fill(unit, start, end);
        unit += character.length;
      }
      units[end] = unit;
      this.units = units;
    }
    return this.units[Math.min(byte, this.units.length - 1)]!;
  }

  /** The UTF-16 offset where a 1-based line starts; past the last line, the end of the text. */
  lineStart(line: number): number {
    return this.starts[line - 1] ?? this.text.length;
  }

  /** The 1-based line and code point column of a UTF-16 offset. */
  lineColumn(offset: number): { line: number; column: number } {
    if (!this.points) {
      const points = new Uint32Array(this.text.length + 1);
      let unit = 0;
      let point = 0;
      for (const character of this.text) {
        points.fill(++point, unit + 1, unit + character.length + 1);
        unit += character.length;
      }
      this.points = points;
    }
    const at = Math.min(offset, this.text.length);
    let low = 0;
    let high = this.starts.length;
    while (high - low > 1) {
      const middle = (low + high) >> 1;
      if (this.starts[middle]! <= at) low = middle; else high = middle;
    }
    // C2-T-019: a leading BOM takes no column.
    const lineStart = low === 0 && at > 0 && this.text.startsWith('\uFEFF') ? 1 : this.starts[low]!;
    return { line: low + 1, column: this.points[at]! - this.points[lineStart]! + 1 };
  }
}

/** A diagnostic as the MCP warning shape; `positions` are those of the text its range indexes, if known. */
export function toWarning(diagnostic: Diagnostic, positions: TextPositions | undefined): Warning {
  const range = positions ? diagnostic.range : undefined;
  const start = range ? positions!.offset(range.startOffset) : 0;
  const end = range ? positions!.offset(range.endOffset) : 0;
  return {
    rule: diagnostic.code, message: diagnostic.message, severity: diagnostic.severity, channel: diagnostic.channel,
    ...(positions?.lineColumn(start) ?? { line: 1, column: 1 }), start, end,
    ...(diagnostic.path !== undefined ? { path: diagnostic.path } : {}),
    ...(diagnostic.file !== undefined ? { file: diagnostic.file } : {}),
  };
}

/** Per-call lint rule switches by rule id, as the engine's `rules` lint option. */
export type LintRuleSettings = Readonly<Record<string, 'on' | 'off'>>;

export function lintDiagnostics(source: string, platforms: readonly LintPlatform[], includes?: IncludeConfig, upgrade = false, rules: LintRuleSettings = {}): Diagnostic[] {
  const switched = Object.keys(rules).length > 0 ? { rules: rules as LintOptions['rules'] } : {};
  return lintV2(source, { platforms, ...switched, ...(includes ? { includes } : {}), ...(upgrade ? { upgrade } : {}) });
}

export type ExtensionName = 'tabs' | 'autolink' | 'semantic-spans' | 'wikilinks' | 'citations' | 'imgFence';

export function extensionOptions(names: readonly ExtensionName[] = [], citationOptions?: CitationsOptions): { extensions: ExtensionDefinition[]; renderers: Record<string, ExtensionRenderer> } {
  const extensions: ExtensionDefinition[] = [];
  const renderers: Record<string, ExtensionRenderer> = {};
  const bundles: ExtensionBundle[] = [];
  if (names.includes('tabs')) bundles.push(tabs());
  if (names.includes('autolink')) bundles.push(autolink());
  if (names.includes('semantic-spans')) bundles.push(semanticSpan());
  if (names.includes('wikilinks')) bundles.push(wikilinks());
  if (names.includes('citations')) bundles.push(citations(citationOptions));
  if (names.includes('imgFence')) bundles.push(imgFence());
  for (const bundle of bundles) {
    extensions.push(...bundle.extensions);
    Object.assign(renderers, bundle.renderers);
  }
  return { extensions, renderers };
}

export interface HtmlResult { html: string; diagnostics: Diagnostic[]; suppressedDiagnostics: number }

export function renderHtml(input: string | DocumentNode, options: RenderOptions): HtmlResult {
  return renderWithDiagnostics(input, options);
}

/** The writer targets of 0.1 that 0.2 serves through the exports of its writer registry. */
export const REGISTRY_TARGETS = { markdown: 'markdown', plain: 'plain', ansi: 'ansi' } as const;
export type RegistryTarget = keyof typeof REGISTRY_TARGETS;

const writers = registerExports(createWriterRegistry());

export function writerAvailable(target: RegistryTarget): boolean {
  return writers.has(REGISTRY_TARGETS[target]);
}

export function writeTarget(target: RegistryTarget, document: DocumentNode, options: { strictLosses?: boolean; smartTypography?: boolean; headingShift?: number; profile?: RenderOptions['profile']; maxLosses?: number } = {}) {
  const name = REGISTRY_TARGETS[target];
  if (!writers.has(name)) {
    throw new Error(`The ${name} writer is not available yet in Carve 0.2; the engine reserves the target and registers the writer once it is ported.`);
  }
  return writers.write(name, document, options);
}

export function parseTree(source: string, options: { includes?: IncludeConfig; positions?: boolean; extensions?: readonly ExtensionDefinition[] } = {}): DocumentNode {
  return parseV2(source, options);
}

export function parseTreeWithDiagnostics(source: string, options: { includes?: IncludeConfig; extensions?: readonly ExtensionDefinition[] } = {}) {
  return parseWithDiagnostics(source, options);
}

/** The JSON value of a tree, as `encodeTree` writes it. */
export function treeJson(document: DocumentNode): Record<string, unknown> {
  return JSON.parse(encodeTree(document)) as Record<string, unknown>;
}

export function assertTree(value: unknown): asserts value is DocumentNode {
  validateTree(value);
}

/** Writes a tree as Carve source, and names the first losses where the source cannot hold all of it. */
export function writeCarve(document: DocumentNode): string {
  try {
    return write(document);
  } catch (error) {
    if (!(error instanceof CarveWriteError)) throw error;
    const losses = error.diagnostics.filter(({ channel }) => channel === 'render-loss');
    const named = losses.slice(0, MAX_NAMED_WRITE_LOSSES).map(({ code, path }) => `${code} at ${path || '/'}`);
    if (losses.length > named.length) named.push(`${losses.length - named.length} more`);
    throw new Error(`Carve source cannot hold this document without a loss: ${named.join(', ')}.`);
  }
}

export function formatSource(source: string, alignTables: boolean) {
  return formatWithDiagnostics(source, alignTables ? { alignTables: true } : {});
}

export function importHtml(html: string) {
  return importDocument(html, { from: 'html' });
}

/** Markdown, GFM, Djot and BBCode import, outside the 0.2 specification (C2-T-003). */
export function importFormat(input: string, from: 'markdown' | 'gfm' | 'djot' | 'bbcode') {
  return importForeign(input, { from });
}

/** The 0.1 to 0.2 source upgrade of the pinned engine (C2-T-003), in process. */
export function upgradeSource(source: string): UpgradeOutcome {
  return upgradeV2(source);
}
