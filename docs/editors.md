# Editors

`sqpt lsp` runs as a server for editors, using the Language Server Protocol. It shows the same results as `check` while you type.

- Syntax errors, contracts that cannot be proven, and gaps in `case`, with the reasons, data that breaks the contract, suggested fixes, and contracts that are missing in another query
- Hover over a contract to see its proof status, or over a table name to see its columns and grain
- Go to definition from a table name

## VS Code

The extension works with `.sqpl` and `.sqpt` files. VS Code shows their language as SQPL, and gives them the icon of sqpt unless your icon theme has its own.

The extension is not in the Marketplace. Install the `sqpt` command first. Then download `sqpt.vsix` from the same [release](https://github.com/sqpt-hq/sqpt/releases), and install it:

```sh
code --install-extension sqpt.vsix
```

Or build it in a clone of the repository:

```sh
cd editors/vscode
npm install
npm run package
code --install-extension sqpt.vsix
```

If `sqpt` is not on your PATH, set its location in the `sqpt.path` setting.

A directory with `sqpt.toml` is checked as [a project](projects.md). Without one, the whole open folder is checked together. If tables in different directories then have the same name, separate them with `sqpt.projects`. This repository uses `examples/*`.

## Other editors

Configure your editor to start `sqpt lsp` and communicate over standard input and output. You can pass `{"projects": [...], "dialect": "duckdb"}` as `initializationOptions`.
