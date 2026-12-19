import { Client, InMemoryTransport } from '@modelcontextprotocol/client';
import { afterEach, describe, expect, it } from 'vitest';
import { createServer } from './server.js';

type Linted = { warningCount: number; warnings: Array<{ rule: string }> };

describe('carve_lint rules option', () => {
  const closeables: Array<{ close(): Promise<void> }> = [];
  afterEach(async () => Promise.all(closeables.splice(0).map((item) => item.close())));

  async function connect() {
    const server = await createServer();
    const client = new Client({ name: 'test-client', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    closeables.push(client, server);
    await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);
    return client;
  }

  const rulesOf = (result: { structuredContent?: unknown }) => (result.structuredContent as Linted).warnings.map(({ rule }) => rule);

  it('turns an opt-in style rule on and a default rule off for one call', async () => {
    const client = await connect();
    const mixed = '= One\n\n## Two\n';
    expect(rulesOf(await client.callTool({ name: 'carve_lint', arguments: { source: mixed } }))).toEqual([]);
    expect(rulesOf(await client.callTool({ name: 'carve_lint', arguments: { source: mixed, rules: { 'heading-marker-mixed': 'on' } } })))
      .toEqual(['heading-marker-mixed']);
    expect(rulesOf(await client.callTool({ name: 'carve_lint', arguments: { source: mixed } }))).toEqual([]);
    expect(rulesOf(await client.callTool({ name: 'carve_lint', arguments: { source: '<b>raw</b>\n', rules: { 'bare-html-tag': 'off' } } })))
      .toEqual([]);
  });

  it('refuses unknown, parse-channel and malformed rule settings', async () => {
    const client = await connect();
    for (const id of ['no-such-rule', 'unclosed-container-fence']) {
      const refused = await client.callTool({ name: 'carve_lint', arguments: { source: 'a\n', rules: { [id]: 'on' } } });
      expect(refused.isError).toBe(true);
      expect(JSON.stringify(refused.content)).toContain(`Unknown lint rule in rules: \\"${id}\\"`);
    }
    for (const setting of ['yes', { off: null }]) {
      const malformed = await client.callTool({ name: 'carve_lint', arguments: { source: 'a\n', rules: { 'bare-html-tag': setting } } });
      expect(malformed.isError).toBe(true);
    }
    const proto = await client.callTool({ name: 'carve_lint', arguments: JSON.parse('{"source":"a\\n","rules":{"__proto__":"on"}}') });
    expect(proto.isError).toBe(true);
    expect(JSON.stringify(proto.content)).toContain('__proto__');
  });

  it('advertises rules on carve_lint', async () => {
    const client = await connect();
    const tool = (await client.listTools()).tools.find(({ name }) => name === 'carve_lint')!;
    expect(tool.inputSchema.properties).toHaveProperty('rules');
  });
});
