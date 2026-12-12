import { deepStrictEqual, ok } from 'node:assert';
import { execFileSync } from 'node:child_process';
import { Client } from '@modelcontextprotocol/client';
import { StdioClientTransport } from '@modelcontextprotocol/client/stdio';

const target = JSON.parse(execFileSync('cargo', [
  'metadata', '--manifest-path', 'rust/Cargo.toml', '--format-version=1', '--no-deps',
], { encoding: 'utf8' })).target_directory;
const rust = process.env.AST_PATCH_RUST_BIN ?? `${process.env.CARGO_TARGET_DIR ?? target}/debug/carve-mcp-rs`;
const clients = await Promise.all([
  [process.execPath, ['dist/index.js']],
  [rust, []],
].map(async ([command, args]) => {
  const client = new Client({ name: 'ast-patch-id-variants', version: '0.2.1' });
  await client.connect(new StdioClientTransport({ command, args, stderr: 'pipe' }));
  return client;
}));

async function call(client, name, args) {
  const response = await client.callTool({ name, arguments: args });
  ok(!response.isError, `${name}: ${JSON.stringify(response.content)}`);
  return response.structuredContent ?? JSON.parse(response.content[0].text);
}

function nodePaths(tree) {
  const found = new Map();
  function visit(value, path) {
    if (Array.isArray(value)) {
      value.forEach((child, index) => visit(child, `${path}/${index}`));
    } else if (value && typeof value === 'object') {
      if (['heading', 'paragraph', 'text', 'list_item', 'table_cell'].includes(value.type)
          && !found.has(value.type)) found.set(value.type, path);
      for (const [key, child] of Object.entries(value)) {
        if (key !== 'pos' && child && typeof child === 'object') visit(child, `${path}/${key}`);
      }
    }
  }
  visit(tree, '');
  return found;
}

try {
  for (let index = 0; index < 1000; index++) {
    const extra = ['','\n> Quoted sibling.\n','\nSecond paragraph.\n','\n```txt\ncode\n```\n'][index % 4];
    const source = `= Title ${index}\n\nBody ${'x'.repeat(index % 7 + 1)}.\n\n- item ${index}\n\n|= Head |= Qty |\n| Cell ${index} | 2 |\n${extra}`;
    const ast = await call(clients[0], 'carve_parse', { source, positions: false });
    const paths = nodePaths(ast);
    deepStrictEqual([...paths.keys()].sort(), ['heading', 'list_item', 'paragraph', 'table_cell', 'text']);
    for (const [kind, path] of paths) astAt(ast, path).id = `${kind}-${index}`;
    const textPath = paths.get('text');
    const operations = [
      { op: 'replace', path: `${textPath}/value`, value: `Revised ${index}` },
      { op: 'replace', path: `${textPath}/id`, value: `text-revised-${index}` },
    ];
    if (index % 5 === 0) operations.push({ op: 'add', path: `${paths.get('heading')}/children/1`,
      value: { type: 'text', value: ' joined', id: `joined-${index}` } });
    const results = await Promise.all(clients.map((client) => call(client, 'carve_apply_ast_patch', { ast, operations })));
    deepStrictEqual(results[1], results[0], `server parity at variant ${index}`);
    for (const result of results) {
      for (const [kind, path] of paths) {
        const expected = kind === 'text' ? `text-revised-${index}` : `${kind}-${index}`;
        deepStrictEqual(astAt(result.ast, path).id, expected, `${kind} id at variant ${index}`);
      }
      if (index % 5 === 0) deepStrictEqual(astAt(result.ast, `${paths.get('heading')}/children/1`).id,
        `joined-${index}`, `joined text id at variant ${index}`);
      ok(result.source.includes(`Revised ${index}`), `source at variant ${index}`);
    }
  }
  console.log('1000 AST patch ID variants passed on packaged Node and native Rust servers.');
} finally {
  await Promise.all(clients.map((client) => client.close()));
}

function astAt(tree, path) {
  return path.split('/').slice(1).reduce((value, part) => value[part], tree);
}
