# Development and deployment

This page collects the technical setup that most writers do not need. For
normal installation, see [Connect Carve to your writing tool](client-setup.md).

## Run from source

Node.js 20.19 or newer is required.

```sh
npm install
npm run build
node dist/index.js
```

Configure an MCP client to launch that local build over stdio:

```json
{
  "mcpServers": {
    "carve": {
      "command": "node",
      "args": ["/absolute/path/to/carve-mcp/dist/index.js"]
    }
  }
}
```

## Workspace access

All source tools operate on text supplied by the caller. The server has no
filesystem access by default. To allow reads within particular folders, pass
one or more absolute roots at startup:

```sh
node dist/index.js --root /absolute/project/path
```

### Tool profiles

The default `--tool-profile all` keeps every available tool. Select a smaller
surface when a client places all tool schemas in model context:

| Profile | Intended work |
| --- | --- |
| `review` | Lint, automatic fixes, formatting, rendering, and target checks |
| `convert` | Migration, lint, rendering, and target checks |
| `structure` | Parsing, semantic selection, and reversible AST edits |
| `workspace` | Workspace review/edit tools plus document review tools |
| `all` | Every tool; backward-compatible default |

`workspace` still requires `--root`; its write tool additionally requires
`--allow-write`. Profiles affect tool discovery, not prompts or resources.

CI measures the parsed `tools/list` result with the pinned GPT-5/o200k
tokenizer. Update `scripts/schema-token-budget.json` deliberately when a useful
schema change exceeds its five-percent headroom.

`carve_workspace_info` lists root indexes without exposing host paths.
`carve_read_file` accepts common text-document extensions and excludes hidden
paths and dependency directories. The check runs on the requested path and again
on the resolved one, so a symlink such as `docs/env.md -> ../.env` is refused.

`carve_list_files` discovers eligible documents with bounded depth and result
limits. `carve_review_workspace` lints Carve documents in one call, groups
diagnostics, and checks explicit relative links for missing files or document
anchors. In a Djot document with a footnote reference, a missing `fn1` or `fnref1`
is not reported, because only a Djot renderer can number its notes. Pass `strict: true` to treat include warnings, including stale line
ranges, as errors. The result names files read, include dependencies, enabled
checks, scan limits and exclusions, scan completeness, and engine and MCP
versions. Strict review fails when the scan is truncated.
Unreadable document candidates are reported without
aborting the remaining review. A review reads at most 25 MB in total, in
addition to the 1 MB per-file limit.

For CI, run `carve-mcp-review --root docs --strict`. Use `--limit`,
`--max-depth`, and repeatable `--exclude` paths to set the scan scope. The
command prints JSON and exits 0 when valid, 1 when diagnostics or an incomplete
scan make it invalid, and 2 for an argument or workspace error. The normal MCP
review stays read-only and keeps include checks opt-in with `strict`, in both
servers.

`carve_prepare_edit` reads and canonically formats a `.crv` or `.carve` file,
then returns the proposed content, a source-preserving structured patch, a
bounded unified diff, and the source hash
without writing. `carve_prepare_workspace_edits` does the same for up to 100
selected or discovered Carve files and 25 MB of input. Each result says whether
the proposal is lossless automatic formatting or requires writer review. To
keep the batch response compact, full proposed content is opt-in with
`includeContent`; callers can otherwise request a single-file preview before
writing. A caller can inspect a proposal and pass its content and hash to
`carve_write_file`; batch preview never writes or weakens stale-write checks.

Patch ranges are half-open UTF-8 byte offsets. `sourceBytes` and the
`fnv1a64:` fingerprint reject accidental application to changed source; they
are not an integrity signature. The four edit kinds are `formatting`,
`syntax-migration`, `quick-fix`, and `refactor`, with `code` providing the
machine-readable reason. A lossy writer-review result returns `patch: null`:
use its losses and preview for a human decision instead of applying an edit.
If a future patch carries `unresolved` suggestions, never apply those
automatically.

Workspace review returns an ordered fix plan. Lossless canonical formatting is
kept separate from grouped diagnostics and any formatting that reports content
loss, so clients can present safe cleanup without implying that subjective or
lossy changes are automatic.
Formatting-loss groups list their affected paths in the fix plan; they do not
change lint-oriented `valid` or `warningCount` fields.

### Include expansion

`{{ path }}` directives stay literal unless a call names a root. `carve_render`,
`carve_parse` and `carve_lint` take `includeRootIndex`, an index into the roots configured
with `--root`, and expansion then runs under that root through the engine's
contained filesystem resolver with its default depth, byte, file-size and
include budgets. One document expands at most 1,000 includes, counted over all
files and including refused ones. Further includes stay literal and are reported
as `include-budget`. Includes follow the same document policy as `carve_read_file`, on
the written and the resolved path: hidden paths, `node_modules`, `vendor`,
`target` and unknown extensions are refused, and only regular files are read,
so a FIFO cannot block the server. A code-block include (`@code`) may name a file
of any extension, so `{{ src/server.js @region:start @code:js }}` renders the
region as a code block; the hidden-path and dependency-directory refusals still
apply to it. Each directive resolves on its own: a source file named without
`@code` stays literal even when another directive shows it as code. A containment root can only come from the server's own
configuration, never from document text and never from the process working
directory, so the two options are advertised only on a server that was started
with a root.

`sourcePath` is the calling document's path inside that root. It places the
document so a bare sibling resolves against its own directory rather than
against the root.

Results of `carve_parse` and `carve_render` carry an `includes` report:
`warnings`, `dependencies`, and `suppressedWarnings`. A dependency names a
target expansion touched and says whether any directive read it, so a client can
watch an unresolved one and re-render when it appears. Every path in the report
is relative to the root, as is `pos.file` on nodes `carve_parse` returns from an
included file, and a warning never carries the resolver's own error text: a
refused target and one outside the root report `include-outside-root` whether or
not the file exists, so the report cannot be used to probe the server's
filesystem. A missing document reports `include-not-found`. `carve_render` also
lists each of them as the render loss `include-unresolved`.

`carve_lint` with a root also lints the content the includes pull in, as
`carve lint --include-root` does. A finding inside an included file carries that
file's root-relative `file` and an `includedBy` chain of the directives that
reached it, top-level first; its `line`, `column`, `start` and `end` are in that
file, with offsets in UTF-16 code units like every other lint offset. An include
that does not expand is reported as its `include-*` rule.

Add `--allow-write` to register `carve_write_file`. Writes default to dry runs,
stay inside canonicalized roots, preserve existing file modes, and require the
SHA-256 returned by the preceding read when overwriting a file. This detects
concurrent changes.

### Project configuration

Pass `--config path/to/carve-mcp.json` to keep read-only project defaults beside
the documentation. Relative roots are resolved beside the configuration file:

```json
{
  "roots": ["docs"],
  "review": {
    "platforms": ["github"],
    "exclude": ["archive", "generated"],
    "maxDepth": 12,
    "limit": 1000,
    "checkLinks": true,
    "checkAnchors": true
  }
}
```

Unknown fields and unsafe paths are rejected. Configuration cannot enable
writes; `--allow-write` remains a separate operator decision. CLI review-tool
arguments override configured depth, limit, and platforms for one call.

## Render and migration controls

`carve_render` supports `default`, `portable`, and HTML-only `static-html`
presets. The portable preset lowercases heading IDs and transliterates where it
can. Callers can also choose heading-ID behavior, loss policy, smart typography,
and extensions. On Carve 0.2 smart typography is a boolean (`true` substitutes
quotes, ellipses and dashes, `false` keeps what the author typed); the 0.1
`glyph`, `source` and `{ "quotes": false }` shapes are gone. The `tabs`
extension, the `autolink` extension and the `semantic-spans` and `wikilinks`
bundles of `@markup-carve/carve/extensions` work. `citations` registers its
matcher, renderer, and document transform; `citationMode` selects `numbered`
or `author-date`.
`imgFence` registers both the `img` and `image` SVG fences with the engine's
sanitizer. `headingShift` (0 through 5) and `profile` (`full`, `article`,
`comment`, `minimal`) pass through to the renderer. Markdown export accepts
`headingShift`; plain and ANSI export refuse it.

`carve_import` imports HTML through the core entry and Markdown, GFM, Djot and
BBCode through `@markup-carve/carve/import`, since 0.2 specifies no importer for
them (C2-T-003). It has no dialect switches on 0.2. Raw HTML passthrough is disabled by default (`rawHtml`), and
the URL policy blanks dangerous schemes unless a caller explicitly disables it.

`carve_upgrade` calls the engine's 0.1-to-0.2 upgrade tool in process
(`upgrade` from `@markup-carve/carve/upgrade`, no `carve` subprocess) and
returns its records; the vendored upgrade map is served as
`carve://upgrade-map`. The native Rust server has no upgrader of its own and runs
`carve upgrade` of the JavaScript CLI (`npm install -g @markup-carve/carve`),
which must come before any other `carve` command on `PATH`.

Inputs are limited to 1 MB. Tools that run the Carve writer (`carve_format`,
`carve_apply_ast_patch`, `carve_apply_reversible_ast_patch`, `carve_plan_ast_edit`, the workspace formatting
previews) refuse a document nested deeper than 256 AST levels with a tool error
before writing, because the writer's cost climbs steeply with depth.
A `carve_parse` result is limited to 16 MiB of
JSON; a larger one is refused with a tool error. Pass `positions: false` to drop
the `pos` objects, which make up most of the output.

## Structured AST patches

Call `carve_parse` for each document, then pass the two PART 12 trees to
`carve_create_ast_patch`. The returned JSON-Patch subset ignores source
positions, so formatting-only movement does not become a semantic edit.
`carve_apply_ast_patch` validates the base tree, every operation, and the
patched result before returning a new AST and canonical Carve preview. It never
writes a workspace file; use the existing hash-guarded write flow separately.

ASTs and operation payloads share the 1 MB limit, and a patch may contain at
most 1,000 operations. Changes to an array's length replace that array rather
than producing element-by-element operations. Returned ASTs omit source
positions and have no `srcByteLength`; render the included canonical source when
presenting the result to a writer.

Generated patches include concise change explanations tied to their operation
paths. Use `carve_select_ast_nodes` to find headings by ID, footnotes by label,
or all nodes of a given type. The tool returns every match (up to 100) and never
silently chooses one when a selector is ambiguous. Treat the returned path as
a resolved location for the current AST, not as a durable identifier across
unrelated edits.

The `id` selector matches any node whose attributes carry that ID: a paragraph,
div, admonition, table, list, or code block marked with `{#id}`, a span, or a
heading's explicit or generated ID. `heading-id` stays limited to headings.
An author-written ID is the address that survives edits elsewhere in the
document, so prefer it over an AST path when the source has one:

```json
{ "selector": { "kind": "id", "value": "pricing-note" },
  "edit": { "kind": "replace-text", "text": "Prices include VAT." } }
```

### Reading one block

`carve_get_block` takes the same selectors and returns the source text of each
match instead of an AST. Each block carries its AST path, node type, identity,
UTF-8 byte range, and line range, and the result carries the sha256 of the
whole source. The text is the authored bytes: CRLF line endings, tabs, and
spacing such as `-   item` come back unchanged. A block attribute line such as
`{#id}` sits outside the node's range. Pass `includeAst: true` to also get each
matched node's AST.

With `scope: "section"`, a heading's range runs to the end of the last node
before the next heading of the same or a higher level in the same container.
Blank lines after the section and the next heading's attribute line stay
outside it.

```json
{ "rootIndex": 0, "path": "guide.crv",
  "selector": { "kind": "id", "value": "pricing-note" } }
```

Engine offsets are UTF-8 bytes, the unit every source patch in this server uses.
Columns count Unicode code points.

### Replacing one block's source

`carve_replace_source` takes the same document input, selector, and `scope`
as `carve_get_block`, plus `text`: the Carve source that replaces the selected
range. The tool splices `text` over those exact bytes. Everything outside the
range keeps its bytes, so CRLF line endings, tabs, `-   item` spacing, a
missing final newline, and a leading BOM survive. Text inside the range is
exactly what the caller sent; nothing is reformatted.

Before returning, the tool re-parses the edited document and refuses the edit,
changing nothing, when:

- `expectedSha256` does not match the current source (`reason: "stale-source"`);
- the node at the selected AST path is no longer the same type starting at the
  same place (`reason: "node-kind-changed"`), for example a paragraph that now
  parses as a heading;
- a node outside the range or enclosing it no longer parses with the same
  type, properties, and attributes at its shifted position, or untouched text
  stops being text (`reason: "surroundings-changed"`). Examples: an unclosed
  code fence that swallows the rest of the document, a blank line that makes a
  tight list loose, or a trailing `{#id}` line that attaches to the next block;
- linting the result finds something that linting the original did not
  (`reason: "new-lint-findings"`, with the findings in `introduced`).

Findings outside the range are matched by rule and shifted position; findings
inside it are matched by rule. A finding that was already there does not block
the edit, and `lint.resolved` lists findings the edit removed. The lint wording
comes from each server's engine, so the TypeScript and Rust servers can phrase
the same finding differently.

The result carries `start` and `end` (UTF-8 bytes in the original), the
`sha256` of the original and `resultSha256` of the edited source, and two
source patches in the same version 1 format as the other tools. `patch` replaces
`start..end` with `text`; `undoPatch` applies to the edited source and puts the
original bytes back. `includeSource: true` also returns the whole edited
source.

When the server runs with `--allow-write`, the tool also accepts `dryRun`.
With `rootIndex` and `path`, `dryRun: false`, and `expectedSha256`, it writes
the result through the same atomic, hash-guarded write as `carve_write_file`
and reports that write under `write`. Without `--allow-write` the tool is
read-only and does not offer `dryRun`. To undo a written edit, call the tool
again with the original block text from `carve_get_block` and the new
`resultSha256`.

```json
{ "rootIndex": 0, "path": "guide.crv",
  "selector": { "kind": "id", "value": "pricing-note" },
  "text": "Prices include VAT and shipping.",
  "expectedSha256": "<sha256 from carve_get_block>", "dryRun": false }
```

### Workspace files instead of inline source

When the server has a `--root`, `carve_get_block`, `carve_plan_ast_edit`, and
`carve_apply_reversible_ast_patch` accept `rootIndex` and `path` in place of
`source`. The file must be `.crv` or `.carve`. Passing both forms is an error.
Path-based results include the file's `sha256`, which `carve_write_file` takes
as `expectedSha256`. Without a root, these tools advertise only `source`, and it
stays required.

`carve_apply_reversible_ast_patch` no longer returns the patched AST by
default. Pass `includeAst: true` when a caller needs it; the canonical source
and the source patch are always returned.

### Planning an edit

For a review-first edit, `carve_plan_ast_edit` combines the current source, one
selector, and one intent. It refuses zero or multiple matches and returns a
reversible AST patch plus the narrowest stale-guarded source replacement. The
initial intents are `replace-text` for headings and paragraphs,
`rename-heading-id`, `delete-node`, `replace-node`, `insert-before`, and
`insert-after`. Structural intents accept one PART 12 AST node. Review and
apply the returned source patch separately; the planner never writes files.
When a semantic selector is ambiguous, pass one of the paths returned by
`carve_select_ast_nodes` back as an `ast-path` selector. Paths resolve only
against the supplied source and are protected by the returned fingerprints.
`replace-text` accepts one line of plain text, replaces inline formatting in
that heading or paragraph, and preserves existing heading IDs; the result
includes notices for those effects. A referenced footnote cannot be deleted
until its references are removed.

Pass additional selector-and-intent pairs in `then` when several changes must
succeed or fail together. The planner resolves every selector against the
original document, refuses overlapping targets, and returns one patch for the
whole plan. This allows linked changes such as removing a footnote reference
and its definition together, or handing a heading ID from one heading to
another. Plans are limited to 100 steps so they remain practical to review.

For an undoable workflow, create a patch with
`carve_create_reversible_ast_patch`, then pass the current source and patch to
`carve_apply_reversible_ast_patch`. The apply tool checks a semantic AST
fingerprint before replaying either the forward or inverse operations. It also
returns a versioned source patch guarded by the exact source bytes. The source
patch is the narrowest single UTF-8 replacement between the authored source
and canonical preview; bytes outside that range remain untouched. Review the
preview because formatting inside the changed range may be canonicalized. On
non-canonical input, that range can span nearly the whole document even for a
small semantic change.

The version 1 MCP patch format deliberately uses cross-engine `fnv1a64`
fingerprints. Treat it as an MCP wire contract rather than passing it directly
to an engine's in-process reversible-patch API, whose fingerprint encoding may
differ. Both directions are verified during apply so a successful preview is
also safe to reverse.

## Native Rust server

The native server uses `carve-lang` directly and exposes the same document
tools, prompts, structured results, authoring resources, and guarded workspace
workflow over stdio:

```sh
cargo run --manifest-path rust/Cargo.toml
```

Authorize a workspace explicitly when it is needed:

```sh
cargo run --manifest-path rust/Cargo.toml -- --root /absolute/project/path
```

Add `--allow-write` only when the client should be able to apply a separately
previewed, hash-guarded edit.

GitHub releases provide Linux x86-64 (GNU and static musl), Linux ARM64,
macOS x86-64 and Apple Silicon, and Windows x86-64 binaries. Shared conformance
tests require the Rust and TypeScript servers to return the same tool and
resource contracts.

Choose TypeScript when you need HTTP. Choose Rust for a standalone native
executable over stdio. Their shared conformance checks cover document tools,
prompts, structured output contracts, and authoring resources; workspace
security and project-review behavior have implementation-specific tests.

## HTTP deployment

Stdio is the default transport. Start the local HTTP listener with:

```sh
node dist/index.js --http --port=3000
```

The default bind is `127.0.0.1:3000`. The MCP endpoint is `/mcp`; `/health` is
an intentionally unauthenticated deployment probe. Non-loopback binds require
a bearer token supplied through the environment:

```sh
CARVE_MCP_TOKEN='replace-with-a-long-random-secret' \
CARVE_MCP_ALLOWED_HOSTS='mcp.example.com' \
  node dist/index.js --http --host=0.0.0.0 --port=3000
```

`CARVE_MCP_ALLOWED_HOSTS` is a comma-separated hostname allowlist without
ports. HTTP mode validates host and origin headers, limits request bodies to 7
MB, allows 60 MCP requests per minute per socket peer, caps concurrent MCP
requests at 32, and applies request, header, and keep-alive timeouts. Workspace
writes over HTTP require a token even on loopback.

Both servers answer a request that is not valid JSON with a JSON-RPC parse
error (`-32700`, `id: null`), on stdio and, for the Node server, over HTTP with
status 400. The Rust server accepts requests nested up to 2048 levels and
answers a deeper one, or one of the wrong shape, with `-32600`.

Put public deployments behind TLS. When a reverse proxy terminates TLS, apply
client-aware rate limits there because the built-in listener sees the proxy as
the socket peer.

Set `CARVE_MCP_LOG_LEVEL=info` for JSON tool events containing only the tool
name, success or error status, and duration. Set `CARVE_MCP_METRICS=1` to expose
aggregate counters at `/metrics`. Neither feature records tool arguments,
document text, rendered output, file paths, or hashes. Protect the metrics
endpoint at the reverse proxy on non-local deployments.

## Container

The non-root container supports AMD64 and ARM64:

```sh
docker run --rm -p 3000:3000 \
  -e CARVE_MCP_TOKEN='replace-with-a-long-random-secret' \
  ghcr.io/markup-carve/carve-mcp:latest
```

Connect to `http://127.0.0.1:3000/mcp` with an `Authorization: Bearer …`
header. Set `CARVE_MCP_ALLOWED_HOSTS` when the client uses a hostname other than
localhost.

## Verify a change

### Engine drift

The daily `Engine drift` workflow compares the JavaScript and Rust versions in
the lockfiles with the newest npm and crates.io releases. Run the same check
manually with `npm run check:engine-current`. When either engine moves, update
both pins as needed and rerun the Node, Rust, and cross-engine conformance tests
below before accepting the new versions.

Between releases, `main` may pin a merged engine commit instead of a release:
`github:markup-carve/carve-js#<sha>` in `package.json` and a `git` + `rev`
dependency for `carve-lang` in `rust/Cargo.toml`. Pull request CI accepts those
pins, and still requires crates.io sources for every other Rust dependency. The publish job in `release.yml` refuses them: `release:check` with
`REQUIRE_RELEASE_TAG=1` requires registry versions and the exact
`carve-lang = "=X.Y.Z"` pin, and `scripts/check-rust-package.mjs` requires
crates.io sources before `cargo package`.

```sh
npm run check
npm test
npm run build
npm run test:workflow
cargo test --manifest-path rust/Cargo.toml --locked
npm run test:rust-conformance
```

The workflows also build the container, verify downloaded release archives,
and publish checksums.
