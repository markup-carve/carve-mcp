import { Client, InMemoryTransport } from '@modelcontextprotocol/client';
import { afterEach, describe, expect, it } from 'vitest';
import { createServer } from './server.js';
import { DOCUMENT_TOOLS } from './tool-profile.js';

describe('MCP server', () => {
  const closeables: Array<{ close(): Promise<void> }> = [];
  afterEach(async () => Promise.all(closeables.splice(0).map((item) => item.close())));

  it('advertises and invokes the core tools over MCP', async () => {
    const server = await createServer();
    const client = new Client({ name: 'test-client', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    closeables.push(client, server);
    await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);

    const listed = await client.listTools();
    // The release gates read DOCUMENT_TOOLS, and profile 'all' short-circuits
    // without consulting it, so this is what keeps the declared contract equal
    // to the registered one.
    expect(listed.tools.map((tool) => tool.name)).toEqual([...DOCUMENT_TOOLS]);
    const summary = await client.callTool({ name: 'carve_lint_summary', arguments: { source: '<b>raw</b>\n' } });
    expect((summary.structuredContent as { summary: string }).summary).toContain('bare-html-tag');
    expect(summary.content).toEqual([{ type: 'text', text: (summary.structuredContent as { summary: string }).summary }]);
    expect(listed.tools).toEqual(expect.arrayContaining([
      expect.objectContaining({
        name: 'carve_lint',
        title: 'Lint Carve',
        annotations: expect.objectContaining({ readOnlyHint: true, openWorldHint: false }),
        inputSchema: expect.objectContaining({ type: 'object' }),
      }),
    ]));

    const called = await client.callTool({
      name: 'carve_render',
      arguments: { source: '= Hello', target: 'html' },
    });
    expect(called.isError).not.toBe(true);
    expect(called.content).toEqual([{ type: 'text', text: 'Produced the requested output.' }]);
    expect(called.structuredContent).toEqual(expect.objectContaining({ value: expect.stringContaining('<h1') }));
    expect(listed.tools.every((tool) => tool.outputSchema?.type === 'object')).toBe(true);
    const matrix = await client.callTool({ name: 'carve_check_targets', arguments: { source: '= Hello', targets: ['html', 'pdf'] } });
    expect(matrix.structuredContent).toMatchObject({ compatible: true, targetCount: 2, summary: { compatible: 2, warning: 0, lossy: 0, unavailable: 0 } });

    const diagnosed = await client.callTool({ name: 'carve_diagnose_and_fix', arguments: { source: '::: tip\nBody' } });
    const fixId = (diagnosed.structuredContent as { fixes: Array<{ id: string }> }).fixes[0]!.id;
    const fixed = await client.callTool({ name: 'carve_diagnose_and_fix', arguments: { source: '::: tip\nBody', applyFixIds: [fixId] } });
    expect(fixed.structuredContent).toMatchObject({ value: '::: tip\nBody\n:::\n', remainingWarningCount: 0, remainingValid: true, patch: { edits: [expect.any(Object)] }, undoPatch: { edits: [expect.any(Object)] } });

    const before = (await client.callTool({ name: 'carve_parse', arguments: { source: '# Before' } })).structuredContent;
    const after = (await client.callTool({ name: 'carve_parse', arguments: { source: '# After' } })).structuredContent;
    const patch = await client.callTool({ name: 'carve_create_ast_patch', arguments: { before, after } });
    expect(patch.structuredContent).toMatchObject({ operationCount: 2 });
    const applied = await client.callTool({
      name: 'carve_apply_ast_patch',
      arguments: { ast: before, operations: (patch.structuredContent as { operations: unknown[] }).operations },
    });
    expect(applied.structuredContent).toMatchObject({ source: expect.stringContaining('After') });
    const selected = await client.callTool({ name: 'carve_select_ast_nodes', arguments: { ast: before, selector: { kind: 'heading-id', value: 'Before' } } });
    expect(selected.structuredContent).toMatchObject({ matchCount: 1, matches: [expect.objectContaining({ type: 'heading' })] });
    const planned = await client.callTool({ name: 'carve_plan_ast_edit', arguments: { source: '# Before', selector: { kind: 'heading-id', value: 'Before' }, edit: { kind: 'replace-text', text: 'After' } } });
    expect(planned.structuredContent).toMatchObject({ edit: { kind: 'replace-text' }, match: { type: 'heading' }, sourcePatch: { edits: expect.any(Array) } });
    const reversible = await client.callTool({ name: 'carve_create_reversible_ast_patch', arguments: { before, after } });
    const sourceEdit = await client.callTool({ name: 'carve_apply_reversible_ast_patch', arguments: { source: '# Before', patch: reversible.structuredContent } });
    expect(sourceEdit.structuredContent).toMatchObject({ direction: 'forward', source: expect.stringContaining('After'), sourcePatch: { edits: expect.any(Array) } });
  });

  it('returns every migrate source format through the output schema', async () => {
    const server = await createServer();
    const client = new Client({ name: 'test-client', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    closeables.push(client, server);
    await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);
    for (const [format, source] of [['html', '<p><b>Hello</b></p>'], ['markdown', '**Hello**'], ['gfm', '~~gone~~'], ['djot', '*Hello*'], ['bbcode', '[b]Hello[/b]']]) {
      const migrated = await client.callTool({ name: 'carve_migrate', arguments: { source, format } });
      expect(migrated.isError, format).not.toBe(true);
      expect(migrated.structuredContent, format).toMatchObject({ report: { sourceFormat: format } });
    }
  });

  it('offers a small set of writer-controlled workflows', async () => {
    const server = await createServer();
    const client = new Client({ name: 'test-client', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    closeables.push(client, server);
    await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);
    const prompts = await client.listPrompts();
    expect(prompts.prompts.map((prompt) => prompt.name)).toEqual([
      'review-document', 'convert-markdown', 'prepare-for-github',
      'explain-warnings', 'preview-document', 'review-workspace',
    ]);
    const prompt = await client.getPrompt({ name: 'review-document' });
    expect(prompt.messages[0].content).toMatchObject({ type: 'text', text: expect.stringContaining("preserve the author's voice") });
  });

  it('advertises only tools in a selected profile', async () => {
    const server = await createServer(undefined, undefined, 'convert');
    const client = new Client({ name: 'test-client', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    closeables.push(client, server);
    await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);
    expect((await client.listTools()).tools.map(({ name }) => name)).toEqual([
      'carve_lint', 'carve_lint_summary', 'carve_render', 'carve_check_targets', 'carve_migrate', 'carve_upgrade',
    ]);
  });

  it('lists and reads versioned authoring resources', async () => {
    const server = await createServer();
    const client = new Client({ name: 'test-client', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    closeables.push(client, server);
    await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);

    const listed = await client.listResources();
    expect(listed.resources.map((resource) => resource.uri)).toEqual(['carve://guide', 'carve://rules', 'carve://spec', 'carve://upgrade-map']);
    const guide = await client.readResource({ uri: 'carve://guide' });
    expect(guide.contents[0]).toMatchObject({ mimeType: 'text/markdown', text: expect.stringContaining('quick start') });
    const rule = await client.readResource({ uri: 'carve://rules/C2-T-005' });
    expect(rule.contents[0]).toMatchObject({ text: expect.stringContaining('tooling') });
    const lintRule = await client.readResource({ uri: 'carve://lint-rules/unclosed-container-fence' });
    expect(lintRule.contents[0]).toMatchObject({ text: expect.stringContaining('Severity') });
    const spec = await client.readResource({ uri: 'carve://spec/UPGRADING' });
    expect(spec.contents[0]).toMatchObject({ text: expect.stringContaining('U-001') });
    const entry = await client.readResource({ uri: 'carve://upgrade-map/U-001' });
    expect(entry.contents[0]).toMatchObject({ text: expect.stringContaining('Before (0.1)') });
  });

  it('reports migration notices only when upgrade is set', async () => {
    const server = await createServer();
    const client = new Client({ name: 'test-client', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    closeables.push(client, server);
    await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);

    const rules = (result: { structuredContent?: unknown }) => (result.structuredContent as { warnings: Array<{ rule: string }> }).warnings.map(({ rule }) => rule);
    const source = 'a\n\n---\n';
    expect(rules(await client.callTool({ name: 'carve_lint', arguments: { source } }))).toEqual([]);
    expect(rules(await client.callTool({ name: 'carve_lint', arguments: { source, upgrade: true } }))).toEqual(['thematic-break-spelling']);
    expect(rules(await client.callTool({ name: 'carve_diagnose_and_fix', arguments: { source } }))).toEqual([]);
    expect(rules(await client.callTool({ name: 'carve_diagnose_and_fix', arguments: { source, upgrade: true } }))).toEqual(['thematic-break-spelling']);
  });

  it('returns an MCP tool error for oversized input', async () => {
    const server = await createServer();
    const client = new Client({ name: 'test-client', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    closeables.push(client, server);
    await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);
    const called = await client.callTool({
      name: 'carve_lint', arguments: { source: 'x'.repeat(1_000_001) },
    });
    expect(called.isError).toBe(true);
  });
});
