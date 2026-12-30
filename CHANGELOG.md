# Changelog

All notable changes to this project are documented in this file.

## Unreleased

## 0.2.4 - 2026-12-31

Edits, include reports and link checks are more exact in both MCP servers, and the native server supports citations, image fences and BBCode import.

### Breaking

- The npm package requires Node.js 20.19 or later. On Node.js 20.0 to 20.18, update Node.js first, or use the native binary (#184).
- One document expands at most 1,000 includes, refused ones counted too. Further includes stay unexpanded and are reported as `include-budget`, so split a document that needs more (#185).

### Fixes

- Replacing a block keeps its attribute lines, and a heading keeps its id when its text changes. Both servers refuse an edit that would realign a whole table column or remove a footnote or link definition that is still used (#178).
- A reversible patch that could not be undone is refused, and a lint fix counts as automatic only if it removes its finding (#178).
- The TypeScript server keeps U+FEFF in source patches, and the native server accepts block replacements beside multibyte text (#178).
- `carve_render` with strict losses fails and lists the losses when content was lost. Loss totals count every loss, also when fewer are listed (#178).
- The workspace review decodes percent escapes in links, ignores their query, and no longer reports a file outside the scan limit as missing. The reference graph resolves explicit block ids and lists abbreviation uses (#178).
- Reviewed edits and strict reviews resolve includes and name the included file that has the problem. Dependency paths are relative to the root, and a refused include gets the same answer whether or not the file exists (#178).
- The native server refuses invalid bounds and unknown properties, and gives a reason for each tool failure (#178).
- The native server reads each included file once per call and keeps at most 32 MiB of included text. Further files are refused with `include-budget` (#178).
- The native server checks reference links in Markdown files and reads their definitions as CommonMark does: also before a table in the same paragraph, with labels of up to 999 characters, and without taking a non-breaking space for a normal one (#181, #182, #183).
- The TypeScript server uses the first of two Markdown link definitions with the same label (#181).
- The native server keeps file names apart that differ only in bytes that are not UTF-8, and rendering several includes of an oversized file no longer slows down (#181).
- `carve_upgrade` in the native server says that it needs the JavaScript CLI when `PATH` has the `carve` command of another engine, or none. It reports `writable: false` where that CLI refuses to write, and an error when the CLI stops early (#184).
- The TypeScript server exits on SIGTERM and SIGINT while a client keeps its pipe open (#178).
- `carve-mcp --help` and `carve-mcp --version` print their text instead of an unknown-argument error (#177). `carve-mcp-review` answers both as well (#184).
- The container and lockfile use hono 4.13.28, which fixes [GHSA-fchq-xxfc-3c5m](https://github.com/advisories/GHSA-fchq-xxfc-3c5m) (#184).
- The npm package uses parse5 8.1.1, which fixes [GHSA-wp8c-jm64-5g84](https://github.com/advisories/GHSA-wp8c-jm64-5g84) (#185).

### Improvements

- Both servers use the published carve-js and carve-rs 0.2.4 engines and serve the 0.2.4 specification, rule index and upgrade map (#185).
- `carve_lint` reports the separator row of a pasted Markdown table with the new default rule `markdown-table-separator-row` (#185).
- The native server applies `headingShift` and `profile`, supports citations and image fences, imports BBCode, and accepts `strict: true` in `carve_review_workspace` (#178).

**Full Changelog**: https://github.com/markup-carve/carve-mcp/compare/0.2.3...0.2.4

## 0.2.3 - 2026-12-19

Both MCP servers run the Carve 0.2.3 engines. Style lint rules such as `heading-marker-mixed` and `plus-attach` are now off by default, and `carve_lint` takes a `rules` map to turn them on.

### Fixes

- The native server reports a denied link destination at the URL instead of the whole link (#172).
- `carve://lint-rules/{ruleName}` lists the style rules as off by default, matching what both servers lint (#174).

### Improvements

- `carve_lint` takes `rules`, such as `{"heading-marker-mixed": "on"}`, to turn single lint rules on or off for one call, in both servers (#175).
- Both servers use the published carve-js and carve-rs 0.2.3 engines, with their diagnostic position, writer, import and frontmatter round-trip fixes, and serve the 0.2.3 specification, rule index and upgrade map (#172, #174).

**Full Changelog**: https://github.com/markup-carve/carve-mcp/compare/0.2.2...0.2.3

## 0.2.2 - 2026-12-15

Both MCP servers are built on Carve 0.2.2.

### Fixes

- Lint summaries now include guidance for the `plus-attach` and `plus-refused` diagnostics (#171).

### Improvements

- The TypeScript and Rust servers use the published 0.2.2 engines and serve the matching specification, rule index, and upgrade map (#171).

**Full Changelog**: https://github.com/markup-carve/carve-mcp/compare/0.2.1...0.2.2

## 0.2.1 - 2026-12-12

The MCP servers use the published Carve 0.2.1 engines and specification.

### Fixes

- `carve_apply_ast_patch` keeps core AST 3.0 node IDs in both servers (#170).
- The native Rust package includes its lint guidance and passes Cargo's package and publish dry-run checks (#168).
- Both servers install and run against the published 0.2.1 engines, including the updated extension, include, and AST APIs (#162, #165).
- `carve_render` can prefix generated HTML IDs and their references with the bounded `idPrefix` option (#161).

### Improvements

- `carve_import` is the clearer name for foreign-format import (#158).
- `carve_lint_summary` returns compact findings in both servers (#156).
- `carve_render` supports citation styles and SVG image fences (#160).
- Release documentation cites the complete engine API and MCP change set (#166, #167).

**Full Changelog**: https://github.com/markup-carve/carve-mcp/compare/0.2.0...0.2.1

## 0.2.0 - 2026-12-04

Both servers move to Carve 0.2: the TypeScript server runs carve-js (#131), the native Rust server runs carve-rs (#144).

### Breaking

- Trees are Carve 2.0 trees: list, table and definition children sit in `children`, `keyValues` is a list of pairs, and positions count UTF-8 bytes (#131).
- `carve_check_targets` writes a version 2 receipt, whose `unavailable` status marks a target without a registered writer (#131).
- `wikilinks` reads the 0.2 spelling `:wiki[Page]` (#131, #133).
- `smartTypography` takes a boolean only (#131).
- `carve_migrate` returns a version 3 report, adds GFM and drops the Markdown dialect switches (#131).
- `carve://rules` serves the 0.2 clauses by `C2-*` ID; the `CARVE-*` IDs are gone (#131).
- `carve_format` and every source-writing tool write canonical 0.2 source, such as `=` headings (#131).

### Fixes

- The Docker image installs the MCP SDK 2.4 and Zod 4.6.7, which close three high-severity advisories (#153).
- `carve_lint` with an include root reports an include finding once, not once from lint and again from the parse (#133).
- `carve_migrate` with `format: "bbcode"` returns the Carve result instead of an output-schema error (#139).
- `carve_replace_source` and `carve_reviewed_edit` measure their edits in UTF-8 bytes and keep a block's attribute lines out of the replaced range (#131).

### Improvements

- The engine is the renamed carve-js 0.2 line (`@markup-carve/carve` package root, `carve` command line) (#133).
- `carve_render` and `carve_check_targets` write Markdown, plain text and ANSI through the engine's exports again (#133).
- The `semantic-spans` and `wikilinks` extensions work on 0.2 (#133).
- `carve_migrate` imports Markdown, GFM, Djot and BBCode through the engine library instead of its command line (#133).
- `carve://spec`, `carve://rules` and `carve://upgrade-map` follow the carve 0.2 spec (#133, #143, #149).
- The `autolink` extension renders bare URLs again, through the carve-js 0.2 extension (#136).
- Lint findings from an included file carry the include chain in `includedBy` (#137).
- `carve_migrate` and the `convert-markdown` prompt point ordinary Markdown at `gfm`; `markdown` is strict CommonMark (#141).
- `carve_upgrade` runs the carve-js upgrader in process instead of spawning the command line (#145).
- The native Rust server gains the reference graph, reviewed edit, signed undo and source upgrade tools; its `carve_migrate` has no BBCode import (#144).
- New `carve_upgrade` tool rewrites Carve 0.1 source as 0.2 and returns the upgrade records (#131).
- New `carve://spec` and `carve://upgrade-map` resources serve the vendored 0.2 specification and the 0.1-to-0.2 upgrade map (#131).
- `carve_lint` and `carve_diagnose_and_fix` take `upgrade` to report the 0.1 migration notices (#149).

## 0.1.13 - 2026-11-12

Both MCP servers move to the published Carve 0.1.14 wave: carve-js 0.1.16 from npm, carve-rs 0.1.14 from crates.io and the 0.1.14 rule index (#130).

### Breaking

- Lint rule resources follow the engines' rule ids: `fence-delimiter-indentation` and `raw-block-syntax` are retired, `table-alignment-run-padding` and `table-cell-attribute-before-marker` report as `table-marker-run-padding`, and the new ids such as `thematic-break-spelling` and `deprecated-cell-alignment` have resources (#128).
- `carve_format` writes native `|=` header cells and `***` thematic breaks, and reads the 0.1.14 spec readings, such as one attach rule for `+` and braced cell alignment (#128).
- The rule index follows the Carve 0.1.14 release; retired clauses such as CARVE-P10-020 (`data-djot-` importer carriers, markup-carve/carve#5735) point at their replacement (#130).

### Fixes

- TypeScript `carve_check_targets` warnings link to their lint rule resource, like the Rust server (#127).
- `carve_check_targets` no longer reports an alignment loss under a header colspan's `<` placeholder (#126).

### Improvements

- The authoring guide shows braced cell alignment (`|={>}`, `|{~}`) (#128).

**Full Changelog**: https://github.com/markup-carve/carve-mcp/compare/0.1.12...0.1.13

## 0.1.12 - 2026-10-25

Both MCP servers now use the published Carve engines with progress and blocked task states.

### Fixes

- Native compatibility receipts report the installed Carve engine version (#123).

### Improvements

- Parsing and formatting accept progress `[/]`, blocked `[!]`, and open alias `[_]` task markers (#123).

**Full Changelog**: https://github.com/markup-carve/carve-mcp/compare/0.1.11...0.1.12

## 0.1.11 - 2026-10-24

MCP rule resources match the released Carve specification, and both servers use the published Carve 0.1.12 engines for parsing, rendering, linting, and Markdown export.

### Fixes

- Rule resource links resolve for the current spec validation rules (#119).

### Improvements

- Node and Rust tools follow the current table span, continuation marker, attribute, and Markdown loss behavior (#121).

**Full Changelog**: https://github.com/markup-carve/carve-mcp/compare/0.1.10...0.1.11

## 0.1.10 - 2026-10-23

### Fixes

- Every lint rule in the spec's validation table has a `carve://lint-rules/<rule>` resource on both servers, so a warning for an include rule, `continuation-marker-refused` or another id added in this wave no longer points at a missing resource (#113, #112).
- The Rust server's Markdown `carve_migrate` matches carve-js 0.1.13: trailing blank lines end in one newline, and with no dialect option set, input holding `^[...]` or `[text]{...}` gets a per-construct assessment instead of `fidelity-unverified` (#112).
- The Rust server's GitHub `platform-mention-token` check no longer counts a trailing period as part of the name, and its include warnings omit `file` instead of sending `null`, matching the Node server (#116).

### Improvements

- `carve_format` takes an `alignTables` option on both servers and returns the aligned table layout (#111, #112).
- Update to carve-js 0.1.13 and carve-lang 0.1.11 for Carve 0.1.11 syntax and lint rules (#112).
- Code-block includes accept source files of any extension, so `{{ src/server.js @region:start @code:js }}` renders through `carve_render` and `carve_parse`; text includes keep the document policy (#114, #116).
- `carve_lint` takes `includeRootIndex` and `sourcePath` and lints included content, reporting each finding with the included file's path and the directive chain that reached it (#115, #116).

## 0.1.9 - 2026-10-18

### Fixes

- Resolve block ids, included ids and reviewed workspace files in cross-file link checks; report incomplete strict scans and missing include targets (#100).
- Check Markdown reference links and repeated heading slugs; decode local targets and report malformed or out-of-workspace paths (#107).
- Preserve a leading UTF-8 BOM through workspace reads and edits (#108).
- Forward include warning positions and optional Rust render-loss fields (#99).

### Improvements

- Add `carve-mcp-review` for strict project review, JSON output, exit codes and receipts (#100).
- Add checked block edit previews and application to the Node server (#101).
- Return version 1 target-check receipts with source hash and package versions on both servers (#102).
- Allow reviewed edits to be undone during the server process (#103).
- Update to carve-rs 0.1.10 and carve-js 0.1.12 for Carve 0.1.10 syntax and AST contract 1.2 (#99).

## 0.1.8 - 2026-10-15

### Breaking

- `carve_migrate` reads `*[TERM]: expansion` in Markdown as an abbreviation definition by default on both servers, following carve-js 0.1.11 and carve-lang 0.1.9. Pass `markdownDialect: { abbreviations: false }` to keep the old reading (#87).

### Security

- Include expansion in `carve_render` and `carve_parse` follows the `carve_read_file` document policy on both servers: `{{ .env }}`, `{{ .git/config }}`, a path under `node_modules`, `vendor` or `target`, or an unsupported extension stays unresolved, checked on the written and the resolved path (#93).
- `carve_read_file` and `carve_write_file` check the hidden-path and extension policy on the resolved path too, so a symlink such as `docs/env.md -> ../.env`, or a new file under a directory symlink such as `docs/hidden -> ../.git`, is refused on both servers (#93, #96).
- `carve_parse` with includes reports `pos.file` relative to the root instead of as an absolute host path, on both servers (#93).
- An include naming a FIFO or other non-regular file is refused instead of read, which blocked the Node event loop or pinned a Rust worker (#93).
- Tools that run the Carve writer refuse a document nested deeper than 256 AST levels with a tool error instead of stalling every other request, on both servers. The Rust server gives its runtime workers a 64 MiB stack, so a deep `carve_render` no longer overflows in an unoptimized build (#93).
- A workspace write into a missing directory names the requested path instead of the absolute host path; other workspace errors on the Node server have the root path removed (#93).

### Fixed

- The Rust server's `carve_migrate` reports `fidelity-unverified` for Markdown dialect options and constructs exactly as the JavaScript server does, instead of certifying them (#87).
- The Rust server's `carve_migrate` returns a tool error when the Carve writer refuses the imported Markdown, for example past its nesting ceiling, instead of panicking (#90).
- The Rust server's `carve_migrate` keeps a final newline the Markdown or Djot source ends with, as the JavaScript server does; it used to drop it (#91, #92).
- The Rust server's default HTML render no longer drops empty elements or structure: `[](https://example.com)` renders its link and a footnote definition inside a quote keeps its blockquote, matching the Node server. A denied destination is still blanked and reported. `carve_check_targets` renders the same way (#94).
- The Rust server parses ASTs of any depth the engine produces; a nested list 31 levels deep made `carve_parse`, `carve_check_targets` and the AST tools fail with a serde_json recursion error (#94).
- The Rust server answers a request nested deeper than 128 JSON levels instead of dropping it and leaving the client waiting. It accepts up to 2048 levels and answers a deeper or wrongly shaped request with `-32600` (#94).
- Both servers answer malformed JSON with a JSON-RPC `-32700` parse error on stdio, and the Node server does so over HTTP too, instead of ignoring the line or replying in plain text (#94).
- A Node tool error's text content is the error message; it used to read "Completed successfully" (#94).

### Added

- Both servers describe the new `table-span-marker-blocked` lint rule (#87).
- `carve_render` takes carve-js's `smartTypography` shape on both servers: `'glyph'`, `'source'`, a boolean, or `{ quotes: false }`, which keeps typed quotes and apostrophes as written while ellipses and dashes are still substituted (#89, #95, #96).
- `carve_parse` takes `positions` (default `true`); `false` leaves out the `pos` objects. Results larger than 16 MiB of JSON are refused with a tool error on both servers (#94).

### Changed

- Requires `@markup-carve/carve` 0.1.11 and `carve-lang` 0.1.9 (#87).

## 0.1.7 - 2026-10-08

### Added

- `carve_get_block` returns the exact source text of each selected block,
  without an AST. It takes the selector kinds the edit tools already use and a
  `scope`, so changing one paragraph in a large document no longer means sending
  the whole source in and taking a full AST back (#73).
- `carve_replace_source` splices Carve source over exactly the selected byte
  range and keeps every other byte, so CRLF endings and author spacing such as
  `-   item` survive an edit that the re-render-and-diff path would have
  normalized (#74).
- An `id` selector kind on `carve_select_ast_nodes` and `carve_plan_ast_edit`,
  matching any node whose attributes carry that id. An author-written `{#id}`
  on a paragraph, div, admonition, table, list, code block or span is
  addressable directly; `heading-id` reads headings only (#72).

### Fixed

- Every name lookup compares exactly, in both servers, following
  markup-carve/carve#2732. The project review's `broken-local-anchor` check
  compares a fragment against a Carve document's heading ids as written, while
  Markdown and Djot targets keep the case-insensitive comparison their own
  renderers' slug rules imply. `carve_reference_graph` keys footnote and
  link-reference definitions by their written label; every kind except headings
  was lowercased, so `Used[^note]` resolved against `[^Note]:` and that
  definition was not reported as an orphan (#75).

### Changed

- `sanitizeUrls` selects whether a denied URL scheme is reported, not whether
  it is written. A dangerous destination is blanked in both servers at either
  setting; the Node server passed `false` through to the engine and emitted the
  authored `javascript:` href on request (#78, #80).
- The Rust server blanks a denied URL scheme's destination and reports the
  render loss, matching the Node server and PART 9 §25. It removed the element
  instead and reported nothing, so `carve_check_targets` called a document with
  three `javascript:` destinations `compatible` through the native binary and
  `lossy` through the Node one. An explicitly set `LinkPolicy::default()` was
  the cause: it routes the denial through a branch that drops the element and
  never reaches the loss collector, where the implicit default blanks and
  reports. A loss row also no longer carries `format` or `pos` as null; the
  published render-loss schema types them and forbids `format` on this code, so
  a consumer validating the wire rejected every row (#76).
- `carve_check_targets` assesses table preservation separately. Merged cells,
  captions, header roles, grouping and alignment can mark a target lossy even
  when the engine reports zero render losses, in the Node and the Rust server
  alike. A report states its scope and leaves a final PDF artifact unassessed
  (#71).
- The servers take the JavaScript engine at 0.1.10, from 0.1.9, and the native
  Rust engine at 0.1.8, from 0.1.7. Engine 0.1.10 derives its ordered AST walk
  from the schema rather than holding a `CHILD_FIELDS` literal, so the parity
  test imports that list instead of scraping it out of `dist/ast-sidecars.js`,
  where a scrape that no longer matched would have read as a failure. Its two
  extra slots, `terms` and `definitions`, belong to the engine's internal
  record shape; the wire AST spells a definition list as `items` and
  `children`, which the fixture now reaches into.

## 0.1.6 - 2026-10-01

### Fixed

- `carve_select_ast_nodes`, `carve_plan_ast_edit` and the node previews reach
  content in all twenty fields the AST schema puts nodes in. Seven went
  unvisited, so a figure's target, a block extension's fallback, a citation's
  prefix, locator and suffix, a substitution's two halves, a ruby's base and
  annotation, and a table cell holding blocks each hid everything inside them
  (#61, #62).
- A footnote reference is read from `label`, the field the wire carries since
  the engines moved. The reference graph recorded no footnote reference at all,
  so every definition was reported as an orphan, and `carve_plan_ast_edit` had
  stopped refusing `delete-node` on a footnote that is still referenced (#59).
- `carve_review_workspace` no longer calls a link broken when its destination
  heading exists outside `children`, such as a heading in a list item or under
  a figure caption (#63).
- A Markdown, Djot or BBCode import is no longer certified as `preserved` /
  `exact` when the dialect pass rewrote the source before the importer saw it.
  The fidelity report describes the source the caller sent (#59).
- The Rust server reports an unclosed container once instead of twice (#59).

### Changed

- The servers take the JavaScript engine at 0.1.9, from 0.1.7, and the native
  Rust engine at 0.1.7, from 0.1.6 (#59).

## 0.1.5 - 2026-09-19

### Added

- Opt-in `review`, `convert`, `structure`, and `workspace` tool profiles that
  reduce MCP schema context while keeping `all` as the default.
- A review-first semantic edit planner that can combine up to 100 non-overlapping
  AST edits into one explained, reversible, stale-guarded source patch without
  writing.
- `carve_diagnose_and_fix` previews automatic and writer-review diagnostics,
  applies only explicitly selected safe fixes, and returns guarded forward and
  undo source patches.
- A bounded workspace reference graph for headings, footnotes, abbreviations,
  document links, and images, with broken-edge and orphan reporting.
- A publishing-target compatibility matrix with target-specific lint warnings,
  rendering losses, and fallback guidance.
- `includeRootIndex` on `carve_render` and `carve_parse`, an index into the
  roots the server was started with. Expansion runs under that root through the
  engine's contained filesystem resolver, at its default depth, byte, file-size
  and resolver-call budgets, and both servers return the same root-relative
  `includes` report. Omit it and every directive stays literal; the option is
  offered only when workspace roots exist, so document text can never choose a
  file on the server host.

### Changed

- Migration tools now expose the shared version 2 report contract and support
  BBCode in both TypeScript and Rust. Unverified Markdown, Djot, and BBCode
  imports fail closed as `dropped` / `fallback` instead of claiming clean fidelity.
- Both engines are named by their published version rather than by a commit:
  the JavaScript engine moves from 0.1.5 to 0.1.7 and the native Rust engine
  from 0.1.4 to 0.1.6, each taken from npm and crates.io. The Rust crate can be
  packaged and verified from the registry as a result.
- **Breaking:** A substitution node in the tree carries `old` and `new` as
  arrays of inline nodes, where it carried the strings `oldText` and `newText`.
  A client reading that node walks the halves instead of reading them
  (markup-carve/carve-rs#1756).

## 0.1.4 - 2026-09-09

### Added

- Semantic AST selectors and concise, structured explanations for generated
  patch operations.

### Fixed

- Completed the release that 0.1.3 could not publish: the release smoke-test
  harness now reads the render result from `structuredContent.value`, so the
  release binaries and the npm publish complete.

## 0.1.3 - 2026-09-09

### Added

- Schema-declared structured results alongside concise human-readable tool
  summaries, with direct diagnostic explanation resource URIs.
- Six writer-controlled prompts for review, conversion, GitHub publishing,
  warning explanation, previews, and documentation-folder review.
- Bounded workspace file discovery and project review, including conservative
  checks for missing relative files and heading anchors outside code examples.
- Read-only formatting previews that return hash-guarded proposals before an
  explicitly enabled write.
- Guarded workspace discovery, review, previews, and atomic writes in the
  native Rust server.
- End-to-end writer workflow coverage, stable project diagnostic codes with
  prioritized next actions, and an honest client compatibility checklist.
- Optional project configuration shared by the package and Rust servers.
- Privacy-safe tool event logging and opt-in HTTP aggregate metrics.
- Ordered workspace fix plans that distinguish lossless canonical formatting
  from diagnostics or rendering losses requiring writer judgment.
- Bounded single-file and selective batch previews with unified diffs,
  opt-in batch content, and per-file stale-write hashes in both servers.
- Versioned, fingerprint-guarded UTF-8 source patches on single-file and batch
  previews, shared by the npm and native Rust servers.
- Worker-safe asynchronous client initialization and concrete Content Security
  Policy guidance for browser-hosted editors.
- Position-independent structured AST patches, plus reversible forward/inverse
  patches that preview as stale-guarded UTF-8 source edits in both servers.

## 0.1.2 - 2026-09-06

The npm server is unchanged. No tool, resource, option, or rendered output
differs from 0.1.1.

### Added

- The native `carve-mcp-rs` binary serves the authoring guide, the normative
  rule index and rule lookup, lint-diagnostic explanations, and completions,
  matching the npm server. It previously exposed only the five source-based
  tools, and is no longer a preview: shared conformance tests drive both
  implementations through MCP and compare tool schemas, results, and resources.
- `carve-mcp-rs --help` and `--version`, reporting the resolved engine version.
- Prebuilt binaries for statically linked Linux x86_64 (musl) and Linux arm64.

HTTP transport and guarded workspace access remain npm-only.

## 0.1.1 - 2026-09-06

The server's behavior is unchanged from 0.1.0: no tool, resource, option, or
rendered output differs, and the npm package ships the same compiled server.

### Added

- A container image published for each release, as an alternative to npm and
  the prebuilt binaries.
- A client setup guide and runnable Carve examples in the repository.

## 0.1.0 - 2026-09-05

First release of the Carve MCP server: it gives MCP-compatible assistants the
same parser, linter, formatter, and renderers as the JavaScript implementation.

### Tools

- `carve_lint` returns structured, position-aware diagnostics with explanations.
- `carve_format` produces canonical Carve and reports rendering losses.
- `carve_render` renders HTML, Markdown, plain text, or ANSI.
- `carve_parse` returns the resolved, position-aware interchange AST.
- `carve_migrate` converts HTML, Markdown, or Djot with fidelity diagnostics and
  explicit Markdown dialect flags, so migration does not invent constructs the
  source format did not enable.

`carve_render` ships `default`, `portable`, and HTML-only `static-html` presets,
plus heading-ID behavior, loss policy, smart typography, and the `autolink`,
`semantic-spans`, and `wikilinks` extensions. Target-specific options are
rejected rather than silently ignored.

### Resources

- `carve://guide` - authoring quick start.
- `carve://rules` and `carve://rules/{ruleId}` - versioned normative rule lookup
  with completion, byte-faithful to the recorded `markup-carve/carve` commit.
- `carve://lint-rules/{ruleName}` - explanation for every diagnostic `carve_lint`
  emits, including platform-specific checks.

Resources are static and read-only, and identify the language spec version,
JavaScript engine version, and pinned snapshot separately.

### Workspace access (opt-in)

No filesystem tools exist by default. Operators configure absolute roots at
startup (`--root /absolute/path`) to register `carve_read_file` and
`carve_workspace_info`; `carve_write_file` needs an additional `--allow-write`.

Operations are confined to canonicalized roots and reject traversal, symlink
escapes, hidden paths, dependency directories, binary files, unsupported
extensions, and oversized content. Writes are dry runs by default, require the
previously read SHA-256 to overwrite, preserve file modes, and replace files
atomically. Host paths never appear in MCP results.

### HTTP transport (opt-in)

Stdio remains the default. `--http` adds a stateless Streamable HTTP endpoint at
`/mcp` with an unauthenticated `/health` probe. Non-loopback binds and HTTP
workspace writes require a bearer token supplied through the environment, never
a command-line argument. Host and origin headers are validated, and request
size, concurrency, and rate state are bounded.

### Security defaults

- Raw HTML passthrough is off, because MCP input is untrusted. Callers handling
  trusted documents opt in with `allowRawHtml`.
- Dangerous URL sanitization stays on unless explicitly disabled.
- Source input is capped at 1 MB.
- Tool failures are returned with the MCP `isError` flag.

### Native Rust preview

A Rust stdio server built on the official Rust MCP SDK and `carve-lang` exposes
preview versions of the five source-based tools. It is a preview until shared
cross-language fixtures pin every input and result shape: advanced render
settings, loss reports, migration reports, platform-specific linting, and
diagnostic offset normalization are not yet at parity, and HTTP, resources, and
workspace operations remain TypeScript-only. Choose the TypeScript server for
the complete contract.

Requires Node.js 20 or newer.
