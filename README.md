# Carve MCP server

MCP server for the Carve parser, linter, formatter, and renderers. The TypeScript and native Rust servers use the released Carve 0.2 engines. File access is enabled only for configured roots. Read the [Carve documentation](https://markup-carve.github.io/carve/) for the language syntax.

`carve_lint_summary` returns a compact, bounded text summary grouped by lint rule. Each group includes a clause, a one-line fix hint, and up to eight `line:column` locations. It reports when further rules are omitted.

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

## License

[MIT](LICENSE)
