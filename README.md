# Carve MCP server

[![CI](https://img.shields.io/github/actions/workflow/status/markup-carve/carve-mcp/ci.yml?branch=main&label=CI)](https://github.com/markup-carve/carve-mcp/actions/workflows/ci.yml)
[![npm](https://img.shields.io/npm/v/@markup-carve/carve-mcp)](https://www.npmjs.com/package/@markup-carve/carve-mcp)
[![License](https://img.shields.io/github/license/markup-carve/carve-mcp)](LICENSE)

MCP server for the Carve parser, linter, formatter, and renderers. The TypeScript and native Rust servers use the released Carve 0.2 engines. File access is enabled only for configured roots. Read the [Carve documentation](https://markup-carve.github.io/carve/) for the language syntax.

`carve_lint_summary` returns a compact, bounded text summary grouped by lint rule. Each group includes a clause, a one-line fix hint, and up to eight `line:column` locations. It reports when further rules are omitted.

`carve_lint` takes a `rules` map that turns single lint rules on or off for one call. Style rules such as `heading-marker-mixed` and `plus-attach` are off by default, so a caller who wants them asks for them:

```json
{
  "source": "= One\n\n## Two\n",
  "rules": { "heading-marker-mixed": "on", "bare-html-tag": "off" }
}
```

Each key is a lint rule id, as completed for the `carve://lint-rules/{ruleName}` resource, and each value is `on` or `off`. Unknown ids and parse or render-loss codes are refused with an error. Rules left out keep their catalog default.

## Install

```sh
npm install -g @markup-carve/carve-mcp
```

## Usage

```sh
carve-mcp --help
```

## Documentation

- [Carve documentation](https://markup-carve.github.io/carve/)
- [Documentation index](docs/README.md)
- [Development](docs/development.md)
- [Client setup](docs/client-setup.md)
