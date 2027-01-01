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
  stringOffsetOfByte,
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
export { AST_VERSION, CarveExportError, CarveRenderError, stringOffsetOfByte };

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

export function lineColumn(text: string, offset: number): { line: number; column: number } {
  let line = 1;
  let lineStart = 0;
  for (let index = 0; index < offset && index < text.length; index++) {
    if (text[index] === '\n') { line++; lineStart = index + 1; }
  }
  // C2-T-019: a leading BOM takes no column.
  if (lineStart === 0 && offset > 0 && text.startsWith('\uFEFF')) lineStart = 1;
  return { line, column: Array.from(text.slice(lineStart, offset)).length + 1 };
}

/** A diagnostic as the MCP warning shape; `text` is the source its range indexes, if known. */
export function toWarning(diagnostic: Diagnostic, text: string | undefined): Warning {
  const known = text !== undefined && diagnostic.range !== undefined;
  const start = known ? stringOffsetOfByte(text, diagnostic.range!.startOffset) : 0;
  const end = known ? stringOffsetOfByte(text, diagnostic.range!.endOffset) : 0;
  return {
    rule: diagnostic.code, message: diagnostic.message, severity: diagnostic.severity, channel: diagnostic.channel,
    ...(text === undefined ? { line: 1, column: 1 } : lineColumn(text, start)), start, end,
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
