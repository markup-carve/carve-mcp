#!/usr/bin/env node
import { createRequire } from 'node:module';
import { StdioServerTransport } from '@modelcontextprotocol/server/stdio';
import { parseErrorFilter } from './stdio.js';
import { createServer } from './server.js';
import { informationalOutput, parseArgs } from './args.js';
import { createHttpServer } from './http.js';
import { loadProjectConfiguration } from './config.js';

const { version } = createRequire(import.meta.url)('../package.json') as { version: string };
const information = informationalOutput(process.argv.slice(2), version);
if (information !== undefined) {
  console.log(information);
  process.exit(0);
}

let parsed: ReturnType<typeof parseArgs>;
let project: Awaited<ReturnType<typeof loadProjectConfiguration>> = {};
try {
  parsed = parseArgs(process.argv.slice(2));
  if (parsed.config) project = await loadProjectConfiguration(parsed.config);
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error));
  process.exit(2);
}
const { roots: cliRoots, allowWrite, http, host, port, toolProfile } = parsed;
const roots = [...new Set([...(project.roots ?? []), ...cliRoots])];
if (allowWrite && roots.length === 0) {
  console.error('--allow-write requires at least one configured root.');
  process.exit(2);
}
const workspace = { roots, allowWrite, review: project.review };
const observe = process.env.CARVE_MCP_LOG_LEVEL === 'info'
  ? (event: { tool: string; status: string; durationMs: number }) => console.error(JSON.stringify({ level: 'info', event: 'tool_call', ...event }))
  : undefined;
if (http) {
  const token = process.env.CARVE_MCP_TOKEN;
  const allowedHosts = process.env.CARVE_MCP_ALLOWED_HOSTS?.split(',').map((value) => value.trim()).filter(Boolean);
  const httpServer = createHttpServer({ host, port, token, allowedHosts, workspace, toolProfile, observe, metrics: process.env.CARVE_MCP_METRICS === '1' });
  httpServer.server.on('error', (error) => {
    console.error(`carve-mcp HTTP server error: ${error.message}`);
    process.exitCode = 1;
  });
  httpServer.server.listen(port, host, () => {
    const address = httpServer.server.address();
    const actualPort = address && typeof address !== 'string' ? address.port : port;
    console.error(`carve-mcp listening on http://${host}:${actualPort}/mcp`);
  });
  const close = () => void httpServer.shutdown().catch((error: unknown) => {
    console.error(`carve-mcp shutdown error: ${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 1;
  });
  process.once('SIGINT', close);
  process.once('SIGTERM', close);
} else {
const server = await createServer(workspace, observe, toolProfile);
const input = process.stdin.pipe(parseErrorFilter(process.stdout));
const transport = new StdioServerTransport(input, process.stdout);
transport.onerror = (error) => {
  console.error(`carve-mcp transport error: ${error.message}`);
  process.exitCode = 1;
};
await server.connect(transport);

function shutdown(): void {
  // A client that keeps its pipe open would otherwise keep the process alive.
  process.stdin.unpipe(input);
  process.stdin.destroy();
  void server.close().catch((error: unknown) => {
    const message = error instanceof Error ? error.message : String(error);
    console.error(`carve-mcp shutdown error: ${message}`);
    process.exitCode = 1;
  });
}
process.once('SIGINT', shutdown);
process.once('SIGTERM', shutdown);
}
