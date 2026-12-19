import { readFileSync } from 'node:fs';

interface LintRule { id: string; severity: string; channel?: string; status: string; default: string; reports?: string; clauses?: string[]; messages?: Array<string | { text: string }> }

const catalog = JSON.parse(readFileSync(new URL('../resources/spec-0.2/lint-rules.json', import.meta.url), 'utf8')) as { rules: LintRule[] };
const guidanceByRule = JSON.parse(readFileSync(new URL('../resources/lint-guidance.json', import.meta.url), 'utf8')) as Record<string, string>;
const rules = new Map(catalog.rules.filter((rule) => ['kept', 'new', 'renamed'].includes(rule.status)).map((rule) => [rule.id, rule]));

/** The 0.2 lint catalog (spec/0.2/data/lint-rules.json). */
export const lintRuleNames = [...rules.keys()];

/** Ids the `rules` lint option accepts: lint-channel rules, so both servers refuse parse and render-loss ids alike. */
const switchableRules = new Set([...rules.values()].filter((rule) => rule.channel === 'lint').map((rule) => rule.id));

function compareCodePoints(left: readonly string[], right: readonly string[]): number {
  for (let index = 0; index < Math.min(left.length, right.length); index++) {
    const difference = left[index]!.codePointAt(0)! - right[index]!.codePointAt(0)!;
    if (difference !== 0) return difference;
  }
  return left.length - right.length;
}

export function assertLintRuleIds(settings: Readonly<Record<string, 'on' | 'off'>>): void {
  // Code point order and count, as the Rust server's BTreeMap and chars(), so both name the same id alike.
  const unknown = Object.keys(settings).map((id) => Array.from(id))
    .sort((left, right) => compareCodePoints(left, right))
    .find((id) => !switchableRules.has(id.join('')));
  if (unknown !== undefined) throw new Error(`Unknown lint rule in rules: ${JSON.stringify(unknown.slice(0, 100).join(''))}. Completing carve://lint-rules/{ruleName} lists the rule ids.`);
}

function shortGuidance(message: string, rule: string): string {
  const verbs = /^(?:use|change|add|remove|link|check|give|write|close|escape|replace|rename|move|make|set|mark|wrap|enable|disable|open|delete|quote|separate|indent|correct|specify|choose)\b/i;
  const sentences = message.trim().split(/[.;]\s+/);
  const remedy = sentences.reverse().find((sentence) => verbs.test(sentence.trim()));
  const oneLine = remedy && !remedy.includes('${') ? remedy.trim().replace(/\s+/g, ' ') : `Check ${rule} at the listed positions against its clause.`;
  const chars = Array.from(oneLine);
  return chars.length <= 160 ? oneLine : `${chars.slice(0, 76).join('')} ... ${chars.slice(-76).join('')}`;
}

function escapePathChar(char: string): string {
  if (char === '\\') return '\\\\';
  if (char === '\n') return '\\n';
  if (char === '\r') return '\\r';
  if (char === '\t') return '\\t';
  const code = char.codePointAt(0)!;
  const control = code <= 0x1f || (code >= 0x7f && code <= 0x9f) || code === 0x61c
    || (code >= 0x200e && code <= 0x200f) || (code >= 0x2028 && code <= 0x202e)
    || (code >= 0x2066 && code <= 0x2069);
  return control ? `\\u${code.toString(16).toUpperCase().padStart(4, '0')}` : char;
}

function shortPath(path: string): string {
  const chars = Array.from(Array.from(path, escapePathChar).join(''));
  return chars.length <= 80 ? chars.join('') : `${chars.slice(0, 25).join('')}...${chars.slice(-50).join('')}`;
}

export function lintRuleMarkdown(name: string): string | undefined {
  const rule = rules.get(name.toLowerCase());
  if (!rule) return undefined;
  const clauses = rule.clauses?.length ? `\n\nClauses: ${rule.clauses.map((id) => `\`carve://rules/${id}\``).join(', ')}` : '';
  const reports = rule.reports ? `\n\nReports ${rule.reports}.` : '';
  return `# ${rule.id}\n\nSeverity: ${rule.severity}. Default: ${rule.default}.${reports}${clauses}\n\nThe warning returned by \`carve_lint\` includes the exact location and a document-specific explanation.\n`;
}

/** A bounded, stable summary suitable for an agent response or CLI output. */
export function lintSummary(warnings: ReadonlyArray<{ rule: string; message: string; line: number; column: number; file?: string }>): string {
  if (warnings.length === 0) return 'No lint findings.';
  const grouped = new Map<string, typeof warnings[number][]>();
  for (const warning of warnings) {
    const group = grouped.get(warning.rule) ?? [];
    group.push(warning);
    grouped.set(warning.rule, group);
  }
  const names = [...grouped.keys()].sort();
  const lines = [`${warnings.length} lint finding${warnings.length === 1 ? '' : 's'} across ${names.length} rule${names.length === 1 ? '' : 's'}.`];
  let shown = 0;
  for (const name of names) {
    const entries = grouped.get(name)!;
    const clauses = rules.get(name)?.clauses?.join(', ') || 'clause unavailable';
    const template = rules.get(name)?.messages?.[0];
    const trusted = typeof template === 'string' ? template : template?.text ?? '';
    const guidance = guidanceByRule[name] ?? shortGuidance(trusted, name);
    const positions = entries.slice(0, 8).map((entry) => `${entry.file ? `${shortPath(entry.file)}:` : ''}${entry.line}:${entry.column}`).join(', ');
    const suffix = entries.length > 8 ? `, +${entries.length - 8} more` : '';
    const row = `${name} (${entries.length}) [${clauses}]\n  Fix: ${guidance}\n  At: ${positions}${suffix}`;
    if (shown === 20 || Buffer.byteLength(lines.join('\n'), 'utf8') + 1 + Buffer.byteLength(row, 'utf8') > 3900) break;
    lines.push(row);
    shown++;
  }
  if (shown < names.length) lines.push(`Truncated: ${names.length - shown} rules omitted.`);
  return lines.join('\n');
}
