import { parseToolProfile, TOOL_PROFILES, type ToolProfile } from './tool-profile.js';

export interface CliOptions { roots: string[]; allowWrite: boolean; http: boolean; host: string; port: number; toolProfile: ToolProfile; config?: string }

export const HELP = `carve-mcp - MCP server for Carve

Usage: carve-mcp [--config FILE] [--root PATH ...] [--allow-write] [--tool-profile PROFILE]
                 [--http [--host HOST] [--port PORT]]
       carve-mcp [--help | --version]

Options:
  --config FILE           Read roots and review settings from a JSON file
  --root PATH             Allow file access below this absolute path; repeatable
  --allow-write           Allow writes below the roots; needs a configured root
  --tool-profile PROFILE  ${TOOL_PROFILES.join(', ')} (default: all)
  --http                  Serve Streamable HTTP instead of standard input and output
  --host HOST             HTTP host (default: 127.0.0.1)
  --port PORT             HTTP port, 0 to 65535 (default: 3000)
  -h, --help              Show this help
  -V, --version           Show the version`;

/** The text for a lone help or version flag. Like the native server, neither combines with other arguments. */
export function informationalOutput(args: string[], version: string): string | undefined {
  if (args.length !== 1) return undefined;
  if (args[0] === '-h' || args[0] === '--help') return HELP;
  if (args[0] === '-V' || args[0] === '--version') return `carve-mcp ${version}`;
  return undefined;
}

export function parseArgs(args: string[]): CliOptions {
  const roots: string[] = [];
  let allowWrite = false;
  let http = false;
  let host = '127.0.0.1';
  let port = 3000;
  let config: string | undefined;
  let toolProfile: ToolProfile = 'all';
  for (let index = 0; index < args.length; index += 1) {
    const argument = args[index];
    if (argument === '--allow-write') allowWrite = true;
    else if (argument.startsWith('--tool-profile=')) toolProfile = parseToolProfile(argument.slice(15));
    else if (argument === '--tool-profile') {
      const value = args[++index];
      if (!value || value.startsWith('--')) throw new Error('--tool-profile requires a profile name.');
      toolProfile = parseToolProfile(value);
    }
    else if (argument.startsWith('--config=')) {
      config = argument.slice(9);
      if (!config) throw new Error('--config requires a JSON file path.');
    }
    else if (argument === '--config') {
      const value = args[++index];
      if (!value || value.startsWith('--')) throw new Error('--config requires a JSON file path.');
      config = value;
    }
    else if (argument === '--http') http = true;
    else if (argument.startsWith('--host=')) host = argument.slice(7);
    else if (argument === '--host') {
      const value = args[++index];
      if (!value || value.startsWith('--')) throw new Error('--host requires a hostname or IP address.');
      host = value;
    }
    else if (argument.startsWith('--port=')) port = Number(argument.slice(7));
    else if (argument === '--port') {
      const value = args[++index];
      if (!value || value.startsWith('--')) throw new Error('--port requires an integer from 0 to 65535.');
      port = Number(value);
    }
    else if (argument.startsWith('--root=')) roots.push(argument.slice(7));
    else if (argument === '--root') {
      const value = args[++index];
      if (!value || value.startsWith('--')) throw new Error('--root requires an absolute path.');
      roots.push(value);
    } else throw new Error(`Unknown argument: ${argument}`);
  }
  if (roots.some((root) => !isAbsolute(root))) throw new Error('Workspace roots must be absolute paths.');
  if (host.length === 0) throw new Error('--host requires a hostname or IP address.');
  if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error('--port must be an integer from 0 to 65535.');
  return { roots: [...new Set(roots)], allowWrite, http, host, port, toolProfile, config };
}

import { isAbsolute } from 'node:path';
