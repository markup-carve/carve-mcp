import { McpServer, ResourceNotFoundError, ResourceTemplate, UriTemplate } from '@modelcontextprotocol/server';
import { createRequire } from 'node:module';
import { posix } from 'node:path';
import { CarveRenderError, ENGINE_VERSION as LIB_VERSION, LINT_PLATFORMS as KNOWN_LINT_PLATFORMS } from './engine.js';
import * as z from 'zod/v4';
import { applyReversibleStructuredAstPatch, applyStructuredAstPatch, createReversibleStructuredAstPatch, createStructuredAstPatch, format as formatCarve, lint, MAX_AST_PATCH_OPERATIONS, MAX_SEMANTIC_EDIT_STEPS, MAX_SOURCE_BYTES, migrate, parse, parseForTool, planSemanticAstEdit, render, selectAstNodes, StrictLossError, upgrade, type SemanticAstEdit, type SemanticAstEditStep } from './tools.js';
import { authoringGuide, ruleIds, ruleIndexMarkdown, ruleMarkdown, specDocument, specDocumentNames, specIndexMarkdown, upgradeEntryIds, upgradeEntryMarkdown, upgradeMapMarkdown } from './resources.js';
import { lintRuleMarkdown, lintRuleNames, lintSummary } from './lint-rules.js';
import { prepareWorkspace, type Workspace, type WorkspaceOptions } from './workspace.js';
import { includeScope } from './includes.js';
import { reviewWorkspace } from './project.js';
import { writerPrompts } from './prompts.js';
import type { ToolObserver } from './telemetry.js';
import { formatWorkspaceSource, prepareWorkspaceEdits, unifiedDiff } from './edits.js';
import { createSourcePatch } from './source-patch.js';
import { getBlocks, sha256Text } from './blocks.js';
import { replaceSource, SourceEditRefusal } from './splice.js';
import { createUndoReceipt, undoReviewedEdit } from './reviewed-edits.js';
import { diagnoseAndFix } from './diagnostics.js';
import { buildReferenceGraph } from './reference-graph.js';
import { compatibilityMatrix } from './compatibility.js';
import { toolEnabled, type ToolProfile } from './tool-profile.js';

const { version: packageVersion } = createRequire(import.meta.url)('../package.json') as { version: string };

const sourceSchema = z.string().describe('Carve source');
// z.record drops an own `__proto__` key, which would turn an unknown id into an empty map.
const lintRulesSchema = z.preprocess((raw, ctx) => {
  if (raw !== null && typeof raw === 'object' && Object.hasOwn(raw, '__proto__')) ctx.addIssue({ code: 'custom', message: 'Unknown lint rule in rules: "__proto__".' });
  return raw;
}, z.record(z.string(), z.enum(['on', 'off']))).optional().describe('Rule id: on/off; style rules default off');
const ALIGN_TABLES_DESCRIPTION = 'Pad table cells so columns align.';
const sourceEditOutput = z.object({ start: z.number().int().min(0).describe('Inclusive UTF-8 byte offset'), end: z.number().int().min(0).describe('Exclusive UTF-8 byte offset'), replacement: z.string(),
  kind: z.enum(['formatting', 'syntax-migration', 'quick-fix', 'refactor']), code: z.string().min(1) }).strict();
const sourcePatchOutput = z.object({ version: z.literal(1), sourceFingerprint: z.string().regex(/^fnv1a64:[0-9a-f]{16}$/),
  sourceBytes: z.number().int().min(0), edits: z.array(sourceEditOutput),
  unresolved: z.array(sourceEditOutput.extend({ message: z.string().min(1) })) }).strict();
const readOnly = { readOnlyHint: true, destructiveHint: false, openWorldHint: false } as const;
const renderSettings = {
  preset: z.enum(['default', 'portable', 'static-html']).default('default'),
  headingIds: z.enum(['off', 'keep-case', 'lower', 'ascii', 'ascii-lower', 'ascii-strict', 'ascii-strict-lower']).optional(),
  headingShift: z.number().int().min(0).max(5).optional(),
  idPrefix: z.string().max(128).regex(/^[A-Za-z0-9._~-]*$/).optional().describe('Prefix HTML IDs and local references.'),
  profile: z.enum(['full', 'article', 'comment', 'minimal']).optional(),
  strictLosses: z.boolean().default(false),
  maxRenderLosses: z.number().int().min(0).max(10_000).optional(),
  smartTypography: z.boolean().optional(),
  extensions: z.array(z.enum(['tabs', 'autolink', 'semantic-spans', 'wikilinks', 'citations', 'imgFence'])).max(6).default([]),
  citationMode: z.enum(['numbered', 'author-date']).optional(),
  allowRawHtml: z.boolean().default(false),
  sanitizeUrls: z.boolean().default(true),
};

const warningOutput = z.object({
  rule: z.string(), message: z.string(), line: z.number().int(), column: z.number().int(),
  start: z.number().int(), end: z.number().int(), resourceUri: z.string(), data: z.record(z.string(), z.unknown()).optional(),
}).loose();
const lintOutput = z.object({ valid: z.boolean(), warningCount: z.number().int(), warnings: z.array(warningOutput) }).loose();
const diagnosticFixOutput = lintOutput.extend({
  fixes: z.array(z.object({ id: z.string(), rule: z.string(), message: z.string(), applicability: z.enum(['automatic', 'writer-review']), edit: sourceEditOutput.nullable() }).strict()),
  appliedFixIds: z.array(z.string()), value: z.string(), remainingWarningCount: z.number().int(), remainingValid: z.boolean(),
  patch: sourcePatchOutput, undoPatch: sourcePatchOutput,
}).loose();
const renderOutput = z.object({ value: z.string(), losses: z.array(z.unknown()), totalLosses: z.number().int(), truncated: z.boolean() }).loose();
const parseOutput = z.object({ type: z.string(), astVersion: z.string(), children: z.array(z.unknown()) }).loose();
const patchChangeOutput = z.object({ kind: z.enum(['add', 'remove', 'replace']), path: z.string(), target: z.string(), summary: z.string() }).loose();
const astPatchCreateOutput = z.object({ operations: z.array(z.unknown()), operationCount: z.number().int(), changes: z.array(patchChangeOutput), changeCount: z.number().int() }).loose();
const astPatchApplyOutput = z.object({ ast: z.unknown(), source: z.string() }).loose();
const reversiblePatchSchema = z.object({ version: z.number().int().min(0).max(255),
  forward: z.array(z.unknown()).max(MAX_AST_PATCH_OPERATIONS), inverse: z.array(z.unknown()).max(MAX_AST_PATCH_OPERATIONS),
  beforeFingerprint: z.string(), afterFingerprint: z.string(), changes: z.array(patchChangeOutput).optional() }).strict();
const reversibleAstPatchOutput = z.object({ version: z.number().int(), forward: z.array(z.unknown()), inverse: z.array(z.unknown()),
  beforeFingerprint: z.string(), afterFingerprint: z.string(), changes: z.array(patchChangeOutput) }).loose();
const reversibleAstPatchApplyOutput = z.object({ direction: z.enum(['forward', 'inverse']), ast: z.unknown().optional(), source: z.string(), sourcePatch: sourcePatchOutput, sha256: z.string().optional() }).loose();
const astSelector = z.object({ kind: z.enum(['id', 'heading-id', 'footnote-label', 'node-type', 'ast-path']), value: z.string().min(1).max(4096) }).strict();
const astSelectionOutput = z.object({ selector: astSelector, matchCount: z.number().int(), matches: z.array(z.object({ path: z.string(), type: z.string(), identity: z.string().optional(), preview: z.string(), previewTruncated: z.boolean() }).loose()), truncated: z.boolean() }).loose();
const semanticEditKind = z.enum(['replace-text', 'rename-heading-id', 'delete-node', 'replace-node', 'insert-before', 'insert-after']);
const semanticEdit = z.object({ kind: semanticEditKind, text: z.string().optional(), id: z.string().optional(), node: z.unknown().optional() }).strict();
const semanticEditStep = z.object({ selector: astSelector, edit: semanticEdit }).strict();
const semanticEditStepOutput = z.object({ selector: astSelector, edit: z.object({ kind: semanticEditKind }).loose(),
  match: z.object({ path: z.string(), type: z.string(), identity: z.string().optional(), preview: z.string(), previewTruncated: z.boolean() }).loose(), notices: z.array(z.string()) }).loose();
const semanticEditPlanOutput = z.object({
  selector: astSelector, edit: z.object({ kind: semanticEditKind }).loose(),
  match: z.object({ path: z.string(), type: z.string(), identity: z.string().optional(), preview: z.string(), previewTruncated: z.boolean() }).loose(),
  notices: z.array(z.string()),
  editCount: z.number().int(), steps: z.array(semanticEditStepOutput),
  reversiblePatch: reversibleAstPatchOutput, sourcePatch: sourcePatchOutput, sha256: z.string().optional(),
}).loose();
const blockOutput = z.object({ sha256: z.string(), sourceBytes: z.number().int(), matchCount: z.number().int(),
  blocks: z.array(z.object({ path: z.string(), type: z.string(), identity: z.string().optional(), start: z.number().int(), end: z.number().int(),
    startLine: z.number().int(), endLine: z.number().int(), source: z.string(), node: z.unknown().optional() }).loose()), truncated: z.boolean() }).loose();
const migrationDiagnostic = z.object({
  code: z.string().min(1), message: z.string().min(1), severity: z.enum(['info', 'warning', 'error']),
  path: z.string().optional(),
}).loose();
const migrateOutput = z.object({ value: z.string(), report: z.object({
  schemaVersion: z.literal(3), sourceFormat: z.enum(['html', 'markdown', 'gfm', 'djot', 'bbcode']), diagnostics: z.array(migrationDiagnostic),
}).loose() }).loose();
const upgradeOutput = z.object({ value: z.string(), writable: z.boolean(), records: z.array(z.unknown()) }).loose();
const compatibilityOutput = z.object({ receiptVersion: z.number().int().min(2).max(2), source: z.object({ format: z.literal('carve'), sha256: z.string().regex(/^[0-9a-f]{64}$/) }), versions: z.object({ engine: z.string(), mcp: z.string() }), compatible: z.boolean(), targetCount: z.number().int(), summary: z.object({ compatible: z.number().int(), warning: z.number().int(), lossy: z.number().int(), unavailable: z.number().int() }), targets: z.array(z.unknown()) }).loose();
const readOutput = z.object({ rootIndex: z.number().int(), path: z.string(), content: z.string(), sha256: z.string(), bytes: z.number().int() }).loose();
const listOutput = z.object({ rootIndex: z.number().int(), files: z.array(z.string()), truncated: z.boolean(), maxDepth: z.number().int(), limit: z.number().int() }).loose();
const workspaceInfoOutput = z.object({ roots: z.array(z.object({ rootIndex: z.number().int() })), allowWrite: z.boolean() }).loose();
const writeOutput = z.object({ rootIndex: z.number().int(), path: z.string(), dryRun: z.boolean(), created: z.boolean(), currentSha256: z.string().nullable(), sha256: z.string(), bytes: z.number().int() }).loose();
const sourceReplaceOutput = z.object({ match: z.object({ path: z.string(), type: z.string(), identity: z.string().optional() }).loose(),
  sha256: z.string(), resultSha256: z.string(), start: z.number().int(), end: z.number().int(),
  patch: z.object({ edits: z.array(z.unknown()) }).loose(), undoPatch: z.object({ edits: z.array(z.unknown()) }).loose(),
  lint: z.object({ introduced: z.array(z.unknown()), resolved: z.array(z.unknown()) }), source: z.string().optional(), write: z.unknown().optional() }).loose();
const undoReceipt = z.object({ rootIndex: z.number().int().min(0), path: z.string(), expectedSha256: z.string(),
  originalSha256: z.string(), undoPatch: sourcePatchOutput,
  originalProjectWarnings: z.array(z.object({ rule: z.string(), path: z.string(), target: z.string().optional(),
    message: z.string(), severity: z.enum(['error', 'warning']) }).strict()),
  signature: z.string().regex(/^[a-f0-9]{64}$/) }).strict();
const editOutput = z.object({ rootIndex: z.number().int(), path: z.string(), expectedSha256: z.string(), changed: z.boolean(), proposedContent: z.string(), unifiedDiff: z.string(), diffTruncated: z.boolean(), patch: sourcePatchOutput.nullable(), losses: z.array(z.unknown()), totalLosses: z.number().int(), truncated: z.boolean() }).loose();
const batchEditOutput = z.object({ rootIndex: z.number().int(), filesDiscovered: z.number().int(), filesPrepared: z.number().int(), filesChanged: z.number().int(), errorCount: z.number().int(), items: z.array(z.unknown()), truncated: z.boolean(), totalBytes: z.number().int() }).loose();
const reviewOutput = z.object({ rootIndex: z.number().int(), valid: z.boolean(), filesDiscovered: z.number().int(), filesChecked: z.number().int(), warningCount: z.number().int(), ruleCounts: z.record(z.string(), z.number().int()), summary: z.object({ bySeverity: z.object({ error: z.number().int(), warning: z.number().int() }), nextActions: z.array(z.string()) }), fixPlan: z.object({ automatic: z.array(z.unknown()), writerReview: z.array(z.unknown()) }), files: z.array(z.unknown()), projectWarnings: z.array(z.unknown()), truncated: z.boolean(), totalBytes: z.number().int(),
  checks: z.object({ localLint: z.boolean(), localLinks: z.boolean(), anchors: z.boolean(), includes: z.boolean(), suppressedIncludeWarnings: z.boolean(), complete: z.boolean() }),
  includeDependencies: z.array(z.object({ path: z.string(), dependency: z.string(), resolved: z.boolean() })), filesRead: z.array(z.string()),
  includeAdjustments: z.array(z.unknown()),
  scope: z.object({ maxDepth: z.number().int(), limit: z.number().int(), excluded: z.array(z.string()) }),
  versions: z.object({ engine: z.string(), mcp: z.string() }),
}).loose();
const referenceGraphOutput = z.object({ rootIndex: z.number().int(), definitions: z.array(z.unknown()), references: z.array(z.unknown()), brokenReferences: z.array(z.unknown()), orphans: z.array(z.unknown()), errors: z.array(z.unknown()), counts: z.object({ definitions: z.number().int(), references: z.number().int(), broken: z.number().int(), orphans: z.number().int() }), truncated: z.boolean(), totalBytes: z.number().int() }).loose();

function summary(value: unknown): string {
  if (value && typeof value === 'object') {
    const record = value as Record<string, unknown>;
    if (typeof record.summary === 'string') return record.summary;
    if (typeof record.warningCount === 'number') return record.warningCount === 0 ? 'No issues found.' : `Found ${record.warningCount} issue${record.warningCount === 1 ? '' : 's'}.`;
    if (typeof record.filesPrepared === 'number') return `Prepared ${record.filesPrepared} file preview${record.filesPrepared === 1 ? '' : 's'}; ${record.filesChanged} would change.`;
    if (Array.isArray(record.files)) return `Found ${record.files.length} document file${record.files.length === 1 ? '' : 's'}.`;
    if (typeof record.proposedContent === 'string') return record.changed ? `Formatting would change ${String(record.path)}.` : `${String(record.path)} is already canonical.`;
    if (typeof record.content === 'string' && typeof record.path === 'string') return `Read ${record.path}.`;
    if (typeof record.dryRun === 'boolean' && typeof record.path === 'string') return record.dryRun ? `Previewed the write to ${record.path}; no file changed.` : `Wrote ${record.path}.`;
    if (record.type === 'document') return 'Parsed the document successfully.';
    if (record.undoPatch && record.lint && record.match) return record.write
      ? `Replaced the ${String((record.match as Record<string, unknown>).type)} source and wrote the file.`
      : `Prepared a byte-exact replacement for the ${String((record.match as Record<string, unknown>).type)} source; no file was changed.`;
    if (Array.isArray(record.blocks) && typeof record.matchCount === 'number') return `Found ${record.matchCount} matching block${record.matchCount === 1 ? '' : 's'}.`;
    if (typeof record.matchCount === 'number') return `Found ${record.matchCount} matching AST node${record.matchCount === 1 ? '' : 's'}.`;
    if (record.sourcePatch && record.match && record.edit) return typeof record.editCount === 'number' && record.editCount > 1
      ? `Planned ${record.editCount} atomic semantic edits; no file was changed.`
      : `Planned ${String((record.edit as Record<string, unknown>).kind)} for one matching AST node; no file was changed.`;
    if (typeof record.operationCount === 'number') return `Created ${record.operationCount} AST patch operation${record.operationCount === 1 ? '' : 's'}.`;
    if (Array.isArray(record.forward) && Array.isArray(record.inverse)) return `Created a reversible AST patch with ${record.forward.length} forward and ${record.inverse.length} inverse operations.`;
    if (record.sourcePatch && typeof record.direction === 'string') return `${record.direction === 'inverse' ? 'Reverted' : 'Applied'} the AST patch and prepared a stale-guarded source edit.`;
    if (record.ast && typeof record.source === 'string') return 'Applied the AST patch and produced canonical Carve source.';
    if (typeof record.value === 'string') return 'Produced the requested output.';
  }
  return 'Completed successfully.';
}

function result(value: unknown) {
  const structuredContent = value && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : { result: value };
  return { content: [{ type: 'text' as const, text: summary(structuredContent) }], structuredContent };
}

function failure(message: string, details: Record<string, unknown> = {}) {
  return { content: [{ type: 'text' as const, text: message }], structuredContent: { error: message, ...details }, isError: true };
}

/** A rule id such as `a11y/image-alt` holds a slash, which a simple template expression does not match. */
class LintRuleTemplate extends UriTemplate {
  override match(uri: string) {
    const name = /^carve:\/\/lint-rules\/([^?#]+)$/.exec(uri)?.[1];
    if (name === undefined) return null;
    try { return { ruleName: decodeURIComponent(name) }; } catch { return null; }
  }
}

function observeSafely(observe: ToolObserver | undefined, event: Parameters<ToolObserver>[0]): void {
  try { observe?.(event); } catch { /* Observability must never change tool behavior. */ }
}

function safe<T extends unknown[]>(tool: string, observe: ToolObserver | undefined, fn: (...args: T) => unknown) {
  return async (...args: T) => {
    const started = performance.now();
    try {
      const value = result(await fn(...args));
      observeSafely(observe, { tool, status: 'ok', durationMs: Math.round(performance.now() - started) });
      return value;
    }
    catch (error) {
      observeSafely(observe, { tool, status: 'error', durationMs: Math.round(performance.now() - started) });
      const message = error instanceof Error ? error.message : String(error);
      if (error instanceof SourceEditRefusal) return failure(message, error.details);
      if (error instanceof CarveRenderError || error instanceof StrictLossError) {
        const losses = error.diagnostics.filter((entry) => entry.channel === 'render-loss');
        const suppressed = error instanceof StrictLossError ? error.suppressed : 0;
        return failure(message, { losses, totalLosses: losses.length + suppressed, truncated: suppressed > 0 });
      }
      return failure(message);
    }
  };
}

export async function createServer(workspaceOptions?: WorkspaceOptions, observe?: ToolObserver, toolProfile: ToolProfile = 'all'): Promise<McpServer> {
  const server = new McpServer({ name: 'carve-mcp', version: packageVersion });
  const workspace: Workspace | undefined = workspaceOptions?.roots.length ? await prepareWorkspace(workspaceOptions) : undefined;
  // Offered only where a root exists to authorize. A server started without
  // --root can expand nothing, so advertising the options would cost every
  // session tokens for a pair of fields that can only ever be refused.
  // Terse on purpose: scripts/check-schema-budget.mjs bounds what the tool
  // schemas cost, and the `includes` report is documented in the README.
  const includeFields = {
    includeRootIndex: z.number().int().min(0).optional().describe('Configured root for includes; omitted, they stay literal.'),
    sourcePath: z.string().min(1).optional().describe('Document path inside that root.'),
  };
  // Cast so the handlers keep one argument type either way. Dropping the
  // fields only stops them being ADVERTISED; zod strips an unadvertised key,
  // the handler sees undefined, and `includeScope` returns undefined, which is
  // the same literal-directive outcome as omitting them.
  const includeSettings = (workspace ? includeFields : {}) as typeof includeFields;
  // With a root configured, a document tool may name a workspace file instead
  // of carrying its text. Without one, `source` stays required.
  const documentFields = (workspace ? {
    source: sourceSchema.optional(),
    rootIndex: z.number().int().min(0).optional().describe('Workspace root holding path; use instead of source.'),
    path: z.string().min(1).optional().describe('.crv or .carve file inside that root.'),
  } : { source: sourceSchema }) as { source: z.ZodOptional<typeof sourceSchema>; rootIndex: z.ZodOptional<z.ZodNumber>; path: z.ZodOptional<z.ZodString> };
  const documentSource = async (input: { source?: string; rootIndex?: number; path?: string }) => {
    const named = input.rootIndex !== undefined || input.path !== undefined;
    if (input.source !== undefined) {
      if (named) throw new Error('Pass either source or rootIndex and path, not both.');
      return { source: input.source, sha256: sha256Text(input.source), fromFile: false };
    }
    if (!workspace || input.rootIndex === undefined || input.path === undefined) throw new Error('Pass source, or rootIndex and path.');
    if (!['.crv', '.carve'].some((extension) => input.path!.toLowerCase().endsWith(extension))) throw new Error('Workspace document tools require a .crv or .carve file.');
    const file = await workspace.read(input.rootIndex, input.path);
    return { source: file.content, sha256: file.sha256, fromFile: true };
  };
  if (workspace) {
    if (toolEnabled(toolProfile, 'carve_read_file')) server.registerTool('carve_read_file', {
      title: 'Read Carve workspace file',
      description: 'Read a UTF-8 text file inside an explicitly configured workspace root.',
      inputSchema: z.object({ rootIndex: z.number().int().min(0), path: z.string().min(1) }).strict(), outputSchema: readOutput,
      annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    }, safe('carve_read_file', observe, ({ rootIndex, path }) => workspace.read(rootIndex, path)));
    if (toolEnabled(toolProfile, 'carve_list_files')) server.registerTool('carve_list_files', {
      title: 'List Carve workspace files',
      description: 'List supported document files inside an explicitly configured root, with bounded recursion and no host paths.',
      inputSchema: z.object({ rootIndex: z.number().int().min(0), maxDepth: z.number().int().min(0).max(25).default(10), limit: z.number().int().min(1).max(2_000).default(500) }).strict(),
      outputSchema: listOutput,
      annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    }, safe('carve_list_files', observe, ({ rootIndex, maxDepth, limit }) => workspace.list(rootIndex, { maxDepth, limit })));
    if (toolEnabled(toolProfile, 'carve_review_workspace')) server.registerTool('carve_review_workspace', {
      title: 'Review Carve workspace',
      description: 'Lint Carve files and validate local links across a bounded workspace scan. Strict mode also checks includes and fails incomplete scans.',
      inputSchema: z.object({ rootIndex: z.number().int().min(0), maxDepth: z.number().int().min(0).max(25).optional(), limit: z.number().int().min(1).max(2_000).optional(), platforms: z.array(z.enum(KNOWN_LINT_PLATFORMS)).optional(), strict: z.boolean().default(false) }).strict(),
      outputSchema: reviewOutput,
      annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    }, safe('carve_review_workspace', observe, async ({ rootIndex, maxDepth, limit, platforms, strict }) => ({
      ...await reviewWorkspace(workspace, rootIndex, {
        maxDepth: maxDepth ?? workspace.review.maxDepth ?? 10,
        limit: limit ?? workspace.review.limit ?? 500,
        platforms: platforms ?? workspace.review.platforms ?? [],
        checkLinks: workspace.review.checkLinks, checkAnchors: workspace.review.checkAnchors,
        strict,
      }), versions: { engine: LIB_VERSION, mcp: packageVersion },
    })));
    if (toolEnabled(toolProfile, 'carve_reviewed_edit')) server.registerTool('carve_reviewed_edit', {
      title: 'Preview or apply a reviewed block edit',
      description: 'Replace one selected Carve block, check the proposed result against local lint and workspace references and includes, then return exact forward and undo patches. A write requires the source hash and a complete project scan.',
      inputSchema: z.object({ rootIndex: z.number().int().min(0), path: z.string().min(1), selector: astSelector,
        scope: z.enum(['node', 'section']).default('node'), text: sourceSchema,
        expectedSha256: z.string().regex(/^[a-f0-9]{64}$/).optional(),
        ...(workspace.allowWrite ? { dryRun: z.boolean().default(true) } : {}),
      }).strict(),
      outputSchema: sourceReplaceOutput.extend({ project: z.object({ filesRead: z.array(z.string()), includeDependencies: z.array(z.unknown()),
        includeAdjustments: z.array(z.unknown()), introduced: z.array(z.unknown()), existing: z.array(z.unknown()), complete: z.boolean() }).loose(),
        undoReceipt: z.string().optional() }),
      annotations: workspace.allowWrite ? { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: false } : readOnly,
    }, safe('carve_reviewed_edit', observe, async ({ rootIndex, path, selector, scope, text, expectedSha256, dryRun }) => {
      const document = await documentSource({ rootIndex, path });
      const checkedPath = posix.normalize(path.replaceAll('\\', '/'));
      if (dryRun === false && !expectedSha256) throw new Error('expectedSha256 is required when dryRun is false.');
      const { output, result } = replaceSource(document.source, selector, text, { scope, expectedSha256, sha256: document.sha256,
        includes: includeScope(workspace, { includeRootIndex: rootIndex, sourcePath: checkedPath }) });
      const options = { maxDepth: workspace.review.maxDepth ?? 10, limit: workspace.review.limit ?? 500,
        platforms: workspace.review.platforms ?? [], checkLinks: true, checkAnchors: true, strict: true };
      const before = await reviewWorkspace(workspace, rootIndex, options);
      const after = await reviewWorkspace(workspace, rootIndex, { ...options, replacements: new Map([[checkedPath, result]]) });
      if (!after.filesRead.includes(checkedPath)) {
        throw new SourceEditRefusal('The edited file is outside the workspace review scope.',
          { reason: 'outside-project-scope', filesRead: after.filesRead });
      }
      if (before.truncated || after.truncated || before.checks.suppressedIncludeWarnings || after.checks.suppressedIncludeWarnings
          || before.projectWarnings.some((warning) => warning.rule === 'unreadable-document')
          || after.projectWarnings.some((warning) => warning.rule === 'unreadable-document')) {
        throw new SourceEditRefusal('The workspace scan is incomplete; the edit cannot be reviewed.',
          { reason: 'incomplete-project-check', filesRead: after.filesRead });
      }
      const key = (warning: { rule: string; path: string; target?: string; message: string }) =>
        `${warning.rule}\u0000${warning.path}\u0000${warning.target ?? ''}\u0000${warning.message}`;
      const existing = new Map<string, number>();
      for (const warning of before.projectWarnings) existing.set(key(warning), (existing.get(key(warning)) ?? 0) + 1);
      const introduced = after.projectWarnings.filter((warning) => {
        const id = key(warning);
        const count = existing.get(id) ?? 0;
        if (count > 0) { existing.set(id, count - 1); return false; }
        return warning.severity === 'error';
      });
      if (introduced.length) throw new SourceEditRefusal('The edit introduces project validation errors.',
        { reason: 'new-project-findings', introduced });
      const project = { filesRead: after.filesRead, includeDependencies: after.includeDependencies,
        includeAdjustments: after.includeAdjustments, introduced, existing: after.projectWarnings, complete: after.checks.complete };
      if (dryRun !== false) return { ...output, project };
      const write = await workspace.write(rootIndex, checkedPath, result, document.sha256, false);
      return { ...output, project, write, undoReceipt: createUndoReceipt({ rootIndex, path: checkedPath,
        expectedSha256: write.sha256, originalSha256: document.sha256, undoPatch: output.undoPatch,
        originalProjectWarnings: before.projectWarnings.map(({ rule, path, target, message, severity }) =>
          ({ rule, path, ...(target ? { target } : {}), message, severity })) }) };
    }));
    if (workspace.allowWrite && toolEnabled(toolProfile, 'carve_undo_reviewed_edit')) server.registerTool('carve_undo_reviewed_edit', {
      title: 'Undo a reviewed block edit',
      description: 'Restore exact source bytes from a signed receipt while the edited file hash still matches.',
      inputSchema: z.object({ receipt: z.string() }).strict(), outputSchema: writeOutput,
      annotations: { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: false },
    }, safe('carve_undo_reviewed_edit', observe, ({ receipt }) => undoReviewedEdit(workspace, undoReceipt.parse(JSON.parse(receipt)))));
    if (toolEnabled(toolProfile, 'carve_reference_graph')) server.registerTool('carve_reference_graph', {
      title: 'Build Carve reference graph',
      description: 'Index headings, footnotes, abbreviations, links, and images across bounded Carve workspace files; report resolved edges, broken references, and orphaned definitions.',
      inputSchema: z.object({ rootIndex: z.number().int().min(0), maxDepth: z.number().int().min(0).max(25).optional(), limit: z.number().int().min(1).max(2_000).optional() }).strict(),
      outputSchema: referenceGraphOutput,
      annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    }, safe('carve_reference_graph', observe, ({ rootIndex, maxDepth, limit }) => buildReferenceGraph(workspace, rootIndex, {
      maxDepth: maxDepth ?? workspace.review.maxDepth ?? 10,
      limit: limit ?? workspace.review.limit ?? 500,
    })));
    if (toolEnabled(toolProfile, 'carve_prepare_edit')) server.registerTool('carve_prepare_edit', {
      title: 'Preview canonical Carve formatting',
      description: 'Read and canonically format a Carve workspace file without writing. A lossless result includes a stale-guarded patch with UTF-8 byte ranges; a lossy writer-review result has patch: null.',
      inputSchema: z.object({ rootIndex: z.number().int().min(0), path: z.string().min(1) }).strict(), outputSchema: editOutput,
      annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    }, safe('carve_prepare_edit', observe, async ({ rootIndex, path }) => {
      if (!['.crv', '.carve'].some((extension) => path.toLowerCase().endsWith(extension))) throw new Error('Edit previews require a .crv or .carve file.');
      const current = await workspace.read(rootIndex, path);
      const proposal = formatWorkspaceSource(current.content);
      const patch = proposal.totalLosses === 0
        ? createSourcePatch(current.content, proposal.value, 'formatting', 'canonical-format')
        : null;
      const diff = unifiedDiff(path, current.content, proposal.value);
      return { rootIndex, path, expectedSha256: current.sha256, changed: proposal.value !== current.content, proposedContent: proposal.value,
        unifiedDiff: diff.value, diffTruncated: diff.truncated, patch, losses: proposal.losses, totalLosses: proposal.totalLosses, truncated: proposal.truncated };
    }));
    if (toolEnabled(toolProfile, 'carve_prepare_workspace_edits')) server.registerTool('carve_prepare_workspace_edits', {
      title: 'Preview canonical formatting across a workspace',
      description: 'Prepare bounded formatting proposals and unified diffs without writing. Lossless items include stale-guarded UTF-8 byte patches; lossy writer-review items have patch: null.',
      inputSchema: z.object({
        rootIndex: z.number().int().min(0), paths: z.array(z.string().min(1)).max(100).optional(),
        maxDepth: z.number().int().min(0).max(25).default(10), limit: z.number().int().min(1).max(100).default(100),
        maxDiffBytes: z.number().int().min(1_000).max(200_000).default(100_000),
        includeContent: z.boolean().default(false),
      }).strict(),
      outputSchema: batchEditOutput,
      annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    }, safe('carve_prepare_workspace_edits', observe, ({ rootIndex, paths, maxDepth, limit, maxDiffBytes, includeContent }) => (
      prepareWorkspaceEdits(workspace, rootIndex, { paths, maxDepth, limit, maxDiffBytes, includeContent })
    )));
    if (toolEnabled(toolProfile, 'carve_workspace_info')) server.registerTool('carve_workspace_info', {
      title: 'List configured Carve workspace roots',
      description: 'List root indexes and whether writes are enabled. Paths are intentionally not exposed.',
      inputSchema: z.object({}).strict(),
      outputSchema: workspaceInfoOutput,
      annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    }, safe('carve_workspace_info', observe, () => ({ roots: workspace.roots.map((_, rootIndex) => ({ rootIndex })), allowWrite: workspace.allowWrite })));
    if (workspace.allowWrite && toolEnabled(toolProfile, 'carve_write_file')) {
      server.registerTool('carve_write_file', {
        title: 'Write Carve workspace file',
        description: 'Dry-run by default; atomically write UTF-8 text only when dryRun is false. Overwrites require the hash returned by carve_read_file.',
        inputSchema: z.object({ rootIndex: z.number().int().min(0), path: z.string().min(1), content: sourceSchema, expectedSha256: z.string().regex(/^[a-f0-9]{64}$/).optional(), dryRun: z.boolean().default(true) }).strict(),
        outputSchema: writeOutput,
        annotations: { readOnlyHint: false, destructiveHint: true, idempotentHint: true, openWorldHint: false },
      }, safe('carve_write_file', observe, ({ rootIndex, path, content, expectedSha256, dryRun }) => workspace.write(rootIndex, path, content, expectedSha256, dryRun)));
    }
  }

  for (const prompt of writerPrompts) {
    server.registerPrompt(prompt.name, { title: prompt.title, description: prompt.description }, () => ({
      messages: [{ role: 'user' as const, content: { type: 'text' as const, text: prompt.text } }],
    }));
  }

  server.registerResource('carve-authoring-guide', 'carve://guide', {
    title: 'Carve authoring quick start',
    description: 'Concise, human-facing guidance for common Carve writing tasks.',
    mimeType: 'text/markdown',
  }, async (uri) => ({ contents: [{ uri: uri.href, mimeType: 'text/markdown', text: authoringGuide }] }));

  server.registerResource('carve-rule-index', 'carve://rules', {
    title: 'Normative Carve rule index',
    description: 'The Carve 0.2 clause documents and the clause lookup resource.',
    mimeType: 'text/markdown',
  }, async (uri) => ({ contents: [{ uri: uri.href, mimeType: 'text/markdown', text: ruleIndexMarkdown() }] }));

  server.registerResource('carve-rule', new ResourceTemplate('carve://rules/{ruleId}', {
    list: undefined,
    complete: { ruleId: (value) => ruleIds.filter((id) => id.startsWith(value.toUpperCase())) },
  }), {
    title: 'Carve rule',
    description: 'One normative Carve 0.2 clause selected by its C2-* ID.',
    mimeType: 'text/markdown',
  }, async (uri, variables) => {
    const ruleId = String(variables.ruleId);
    const text = ruleMarkdown(ruleId);
    if (!text) throw new ResourceNotFoundError(uri.href, `Unknown Carve rule ID: ${ruleId.slice(0, 100)}`);
    return { contents: [{ uri: uri.href, mimeType: 'text/markdown', text }] };
  });

  server.registerResource('carve-spec-index', 'carve://spec', {
    title: 'Carve 0.2 specification',
    description: 'Index of the vendored Carve 0.2 specification documents.',
    mimeType: 'text/markdown',
  }, async (uri) => ({ contents: [{ uri: uri.href, mimeType: 'text/markdown', text: specIndexMarkdown() }] }));

  server.registerResource('carve-spec', new ResourceTemplate('carve://spec/{document}', {
    list: undefined,
    complete: { document: (value) => specDocumentNames.filter((name) => name.startsWith(value)) },
  }), {
    title: 'Carve 0.2 specification document',
    description: 'One document of the Carve 0.2 specification, such as syntax-blocks or UPGRADING.',
    mimeType: 'text/markdown',
  }, async (uri, variables) => {
    const name = String(variables.document);
    const text = specDocument(name);
    if (!text) throw new ResourceNotFoundError(uri.href, `Unknown Carve specification document: ${name.slice(0, 100)}`);
    return { contents: [{ uri: uri.href, mimeType: 'text/markdown', text }] };
  });

  server.registerResource('carve-upgrade-map', 'carve://upgrade-map', {
    title: 'Carve 0.1 to 0.2 upgrade map',
    description: 'Every source and tree change between Carve 0.1 and 0.2.',
    mimeType: 'text/markdown',
  }, async (uri) => ({ contents: [{ uri: uri.href, mimeType: 'text/markdown', text: upgradeMapMarkdown() }] }));

  server.registerResource('carve-upgrade-entry', new ResourceTemplate('carve://upgrade-map/{entryId}', {
    list: undefined,
    complete: { entryId: (value) => upgradeEntryIds.filter((id) => id.startsWith(value.toUpperCase())) },
  }), {
    title: 'Carve upgrade map entry',
    description: 'The 0.1 and 0.2 spelling of one upgrade map entry.',
    mimeType: 'text/markdown',
  }, async (uri, variables) => {
    const id = String(variables.entryId);
    const text = upgradeEntryMarkdown(id);
    if (!text) throw new ResourceNotFoundError(uri.href, `Unknown Carve upgrade entry: ${id.slice(0, 100)}`);
    return { contents: [{ uri: uri.href, mimeType: 'text/markdown', text }] };
  });

  server.registerResource('carve-lint-rule', new ResourceTemplate(new LintRuleTemplate('carve://lint-rules/{ruleName}'), {
    list: undefined,
    complete: { ruleName: (value) => lintRuleNames.filter((name) => name.startsWith(value.toLowerCase())) },
  }), {
    title: 'Carve lint diagnostic',
    description: 'An author-facing explanation selected by the stable diagnostic name returned by carve_lint.',
    mimeType: 'text/markdown',
  }, async (uri, variables) => {
    const ruleName = String(variables.ruleName);
    const text = lintRuleMarkdown(ruleName);
    if (!text) throw new ResourceNotFoundError(uri.href, `Unknown Carve lint rule: ${ruleName.slice(0, 100)}`);
    return { contents: [{ uri: uri.href, mimeType: 'text/markdown', text }] };
  });

  if (toolEnabled(toolProfile, 'carve_lint')) server.registerTool('carve_lint', {
    title: 'Lint Carve',
    description: 'Find Carve lint issues.',
    inputSchema: z.object({ source: sourceSchema, platforms: z.array(z.enum(KNOWN_LINT_PLATFORMS)).default([]), upgrade: z.boolean().default(false), rules: lintRulesSchema, ...includeSettings }),
    outputSchema: lintOutput,
    annotations: readOnly,
  }, safe('carve_lint', observe, ({ source: document, platforms, upgrade, rules, includeRootIndex, sourcePath }) => {
    const output = lint(document, platforms, includeScope(workspace, { includeRootIndex, sourcePath }), upgrade, rules);
    return { ...output, warnings: output.warnings.map((warning) => ({ ...warning, resourceUri: `carve://lint-rules/${warning.rule}` })) };
  }));

  if (toolEnabled(toolProfile, 'carve_lint_summary')) server.registerTool('carve_lint_summary', {
    title: 'Lint summary',
    description: 'Compact rule groups with fixes.',
    inputSchema: z.object({ source: z.string(), ...includeSettings }),
    outputSchema: z.object({ summary: z.string() }),
    annotations: readOnly,
  }, safe('carve_lint_summary', observe, ({ source: document, includeRootIndex, sourcePath }) => {
    const output = lint(document, [], includeScope(workspace, { includeRootIndex, sourcePath }));
    return { summary: lintSummary(output.warnings) };
  }));

  if (toolEnabled(toolProfile, 'carve_diagnose_and_fix')) server.registerTool('carve_diagnose_and_fix', {
    title: 'Diagnose and fix Carve',
    description: 'Diagnose source, propose or apply selected safe fix IDs with forward and undo patches. Writer fixes require review.',
    inputSchema: z.object({ source: sourceSchema, platforms: z.array(z.enum(KNOWN_LINT_PLATFORMS)).default([]), applyFixIds: z.array(z.string()).max(100).default([]), upgrade: z.boolean().default(false) }).strict(),
    outputSchema: diagnosticFixOutput,
    annotations: readOnly,
  }, safe('carve_diagnose_and_fix', observe, ({ source: document, platforms, applyFixIds, upgrade }) => {
    const output = diagnoseAndFix(document, platforms, applyFixIds, upgrade);
    return { ...output, warnings: output.warnings.map((warning) => ({ ...warning, resourceUri: `carve://lint-rules/${warning.rule}` })) };
  }));

  if (toolEnabled(toolProfile, 'carve_format')) server.registerTool('carve_format', {
    title: 'Format Carve',
    description: 'Format canonically; report losses.',
    inputSchema: z.object({ source: sourceSchema, alignTables: z.boolean().default(false).describe(ALIGN_TABLES_DESCRIPTION) }),
    outputSchema: renderOutput,
    annotations: readOnly,
  }, safe('carve_format', observe, ({ source: document, alignTables }) => formatCarve(document, { alignTables })));

  if (toolEnabled(toolProfile, 'carve_render')) server.registerTool('carve_render', {
    title: 'Render Carve',
    description: 'Render Carve and report losses.',
    inputSchema: z.object({ source: sourceSchema, target: z.enum(['html', 'markdown', 'plain', 'ansi']), ...renderSettings, ...includeSettings }),
    outputSchema: renderOutput,
    annotations: readOnly,
  }, safe('carve_render', observe, ({ source: document, target, includeRootIndex, sourcePath, ...settings }) => render(document, target, settings,
    includeScope(workspace, { includeRootIndex, sourcePath }))));

  if (toolEnabled(toolProfile, 'carve_check_targets')) server.registerTool('carve_check_targets', {
    title: 'Check Carve publishing targets',
    description: 'Compare Carve output targets and report losses.',
    inputSchema: z.object({ source: sourceSchema, targets: z.array(z.enum(['html', 'markdown', 'plain', 'ansi', 'github', 'wordpress', 'pdf'])).min(1).max(7).default(['html', 'markdown', 'github', 'wordpress', 'pdf']) }).strict(),
    outputSchema: compatibilityOutput,
    annotations: readOnly,
  }, safe('carve_check_targets', observe, ({ source: document, targets }) => compatibilityMatrix(document, targets)));

  if (toolEnabled(toolProfile, 'carve_parse')) server.registerTool('carve_parse', {
    title: 'Parse Carve',
    description: 'Parse and resolve Carve into its position-aware interchange AST.',
    inputSchema: z.object({ source: sourceSchema, positions: z.boolean().default(true).describe('Include source positions.'), ...includeSettings }),
    outputSchema: parseOutput,
    annotations: readOnly,
  }, safe('carve_parse', observe, ({ source: document, positions, includeRootIndex, sourcePath }) => parseForTool(document, includeScope(workspace, { includeRootIndex, sourcePath }), positions)));

  if (toolEnabled(toolProfile, 'carve_create_ast_patch')) server.registerTool('carve_create_ast_patch', {
    title: 'Create structured AST patch',
    description: 'Compare two PART 12 Carve ASTs and return position-independent add, replace, and remove operations.',
    inputSchema: z.object({
      before: z.unknown().describe(`PART 12 AST before the edit (maximum ${MAX_SOURCE_BYTES} JSON bytes)`),
      after: z.unknown().describe(`PART 12 AST after the edit (maximum ${MAX_SOURCE_BYTES} JSON bytes)`),
    }),
    outputSchema: astPatchCreateOutput,
    annotations: readOnly,
  }, safe('carve_create_ast_patch', observe, ({ before, after }) => createStructuredAstPatch(before, after)));

  if (toolEnabled(toolProfile, 'carve_apply_ast_patch')) server.registerTool('carve_apply_ast_patch', {
    title: 'Apply structured AST patch',
    description: 'Validate and apply structured operations to a PART 12 Carve AST, returning the patched AST and canonical Carve source.',
    inputSchema: z.object({
      ast: z.unknown().describe(`PART 12 base AST (maximum ${MAX_SOURCE_BYTES} JSON bytes)`),
      operations: z.array(z.unknown()).max(MAX_AST_PATCH_OPERATIONS)
        .describe(`Structured patch operations (maximum ${MAX_AST_PATCH_OPERATIONS} operations and ${MAX_SOURCE_BYTES} JSON bytes)`),
    }),
    outputSchema: astPatchApplyOutput,
    annotations: readOnly,
  }, safe('carve_apply_ast_patch', observe, ({ ast, operations }) => applyStructuredAstPatch(ast, operations)));

  if (toolEnabled(toolProfile, 'carve_select_ast_nodes')) server.registerTool('carve_select_ast_nodes', {
    title: 'Find AST nodes by semantic selector',
    description: 'Resolve an element ID on any node, a heading ID, footnote label, node type, or current AST path to reviewable PART 12 AST paths without silently choosing among multiple matches.',
    inputSchema: z.object({ ast: z.unknown().describe(`PART 12 AST (maximum ${MAX_SOURCE_BYTES} JSON bytes)`), selector: astSelector }),
    outputSchema: astSelectionOutput, annotations: readOnly,
  }, safe('carve_select_ast_nodes', observe, ({ ast, selector }) => selectAstNodes(ast, selector)));

  if (toolEnabled(toolProfile, 'carve_get_block')) server.registerTool('carve_get_block', {
    title: 'Get Carve source blocks',
    description: "Return the exact source text of the nodes a selector matches, or a heading's section, with UTF-8 byte offsets and the source sha256. No AST unless includeAst.",
    inputSchema: z.object({ ...documentFields, selector: astSelector,
      scope: z.enum(['node', 'section']).default('node').describe('section: a heading through its content, up to the next heading of the same or higher level.'),
      includeAst: z.boolean().default(false) }).strict(),
    outputSchema: blockOutput, annotations: readOnly,
  }, safe('carve_get_block', observe, async ({ selector, scope, includeAst, ...input }) => {
    const document = await documentSource(input);
    return getBlocks(document.source, selector, { scope, includeAst, sha256: document.sha256 });
  }));

  // Only a server that may write offers dryRun and the destructive annotation.
  const canWrite = workspace?.allowWrite === true;
  const writeFields = (canWrite ? { dryRun: z.boolean().default(true).describe('With a path, false writes the result through the hash-guarded write.') } : {}) as { dryRun: z.ZodDefault<z.ZodBoolean> };
  if (toolEnabled(toolProfile, 'carve_replace_source')) server.registerTool('carve_replace_source', {
    title: 'Replace Carve source of one node',
    description: 'Splice Carve text over the exact source bytes of one selected node or heading section, leaving every other byte untouched. Refuses if the node kind changes, the rest of the document parses differently, or new lint findings appear. Returns forward and undo patches.',
    inputSchema: z.object({ ...documentFields, selector: astSelector,
      scope: z.enum(['node', 'section']).default('node').describe('section: a heading through its content, up to the next heading of the same or higher level.'),
      text: z.string().describe('Carve source that replaces the selected range.'),
      expectedSha256: z.string().regex(/^[a-f0-9]{64}$/).optional().describe('Source sha256 from carve_get_block; a mismatch refuses the edit.'),
      includeSource: z.boolean().default(false).describe('Also return the whole edited source.'), ...writeFields }).strict(),
    outputSchema: sourceReplaceOutput,
    annotations: canWrite ? { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: false } : readOnly,
  }, safe('carve_replace_source', observe, async ({ selector, scope, text, expectedSha256, includeSource, dryRun, ...input }) => {
    const document = await documentSource(input);
    const write = dryRun === false;
    if (write && !document.fromFile) throw new Error('dryRun: false requires rootIndex and path.');
    if (write && !expectedSha256) throw new Error('expectedSha256 is required when dryRun is false.');
    const { output, result } = replaceSource(document.source, selector, text, { scope, expectedSha256, sha256: document.sha256, includeSource });
    if (!write) return output;
    return { ...output, write: await workspace!.write(input.rootIndex!, input.path!, result, document.sha256, false) };
  }));

  if (toolEnabled(toolProfile, 'carve_plan_ast_edit')) server.registerTool('carve_plan_ast_edit', {
    title: 'Plan a semantic AST edit',
    description: 'Plan one or more atomic semantic AST edits and return a human-readable, reversible, stale-guarded source patch without writing the document.',
    inputSchema: z.object({ ...documentFields, selector: astSelector, edit: semanticEdit,
      then: z.array(semanticEditStep).max(MAX_SEMANTIC_EDIT_STEPS - 1).default([])
        .describe(`Additional atomic edits resolved against the original source (maximum ${MAX_SEMANTIC_EDIT_STEPS} total steps).`) }),
    outputSchema: semanticEditPlanOutput, annotations: readOnly,
  }, safe('carve_plan_ast_edit', observe, async ({ selector, edit, then, ...input }) => {
    const document = await documentSource(input);
    const plan = planSemanticAstEdit(document.source, selector, edit as SemanticAstEdit, then as SemanticAstEditStep[]);
    return document.fromFile ? { ...plan, sha256: document.sha256 } : plan;
  }));

  if (toolEnabled(toolProfile, 'carve_create_reversible_ast_patch')) server.registerTool('carve_create_reversible_ast_patch', {
    title: 'Create reversible AST patch',
    description: 'Compare two PART 12 ASTs and return forward and inverse operations with semantic stale-edit fingerprints.',
    inputSchema: z.object({
      before: z.unknown().describe(`PART 12 AST before the edit (maximum ${MAX_SOURCE_BYTES} JSON bytes)`),
      after: z.unknown().describe(`PART 12 AST after the edit (maximum ${MAX_SOURCE_BYTES} JSON bytes)`),
    }), outputSchema: reversibleAstPatchOutput, annotations: readOnly,
  }, safe('carve_create_reversible_ast_patch', observe, ({ before, after }) => createReversibleStructuredAstPatch(before, after)));

  if (toolEnabled(toolProfile, 'carve_apply_reversible_ast_patch')) server.registerTool('carve_apply_reversible_ast_patch', {
    title: 'Preview reversible AST patch as source edits',
    description: 'Verify a reversible AST patch against source, apply or undo it, and return a minimal stale-guarded UTF-8 source edit without writing files.',
    inputSchema: z.object({
      ...documentFields,
      patch: reversiblePatchSchema.describe(`Version 1 reversible AST patch (maximum ${MAX_SOURCE_BYTES} JSON bytes and ${MAX_AST_PATCH_OPERATIONS} operations per direction)`),
      inverse: z.boolean().default(false).describe('Apply inverse operations to undo the patch.'),
      includeAst: z.boolean().default(false).describe('Also return the patched AST.'),
    }), outputSchema: reversibleAstPatchApplyOutput, annotations: readOnly,
  }, safe('carve_apply_reversible_ast_patch', observe, async ({ patch, inverse, includeAst, ...input }) => {
    const document = await documentSource(input);
    const { ast, ...applied } = applyReversibleStructuredAstPatch(document.source, patch, inverse);
    return { ...applied, ...(includeAst ? { ast } : {}), ...(document.fromFile ? { sha256: document.sha256 } : {}) };
  }));

  if (toolEnabled(toolProfile, 'carve_import')) server.registerTool('carve_import', {
    title: 'Import to Carve',
    description: 'Import HTML, Markdown, GFM, Djot or BBCode. Use gfm for ordinary Markdown; markdown means strict CommonMark.',
    inputSchema: z.object({ source: sourceSchema, format: z.enum(['html', 'markdown', 'gfm', 'djot', 'bbcode']) }),
    outputSchema: migrateOutput,
    annotations: readOnly,
  }, safe('carve_import', observe, ({ source: document, format: sourceFormat }) => migrate(document, sourceFormat)));

  if (toolEnabled(toolProfile, 'carve_upgrade')) server.registerTool('carve_upgrade', {
    title: 'Upgrade Carve 0.1 to 0.2',
    description: 'Rewrite Carve 0.1 source as 0.2. writable is false when a person must review records.',
    inputSchema: z.object({ source: sourceSchema }).strict(),
    outputSchema: upgradeOutput,
    annotations: readOnly,
  }, safe('carve_upgrade', observe, ({ source: document }) => upgrade(document)));

  return server;
}
