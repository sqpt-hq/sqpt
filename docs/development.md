# Development

For people who change sqpt itself. [Architecture](architecture.md) explains how the parts work together and where to add things.

## Repository layout

| Path | Role |
|---|---|
| `crates/syntax` | Lexer, parser, and syntax tree with source positions |
| `crates/core` | Name resolution, type checking, prover, counterexample search, and SQL output |
| `crates/cli` | `init` / `check` / `build` / `docs` / `run` / `show` / `lsp` and error messages |
| `crates/testing` | Random tests and fault tests |
| `editors/vscode` | VS Code extension |
| `assets` | The icon. `icon.svg` is the original of the two PNG files: `assets/avatar.png` for GitHub, and `editors/vscode/icon.png` |
| `install.sh` | Installs a released `sqpt` on macOS and Linux |

## Testing

```sh
cargo test                                                 # tests for the rules and the CLI (needs the duckdb command)
SQPT_TEST_POSTGRES=test_db cargo test --test postgres      # `run` and `show` on PostgreSQL (needs psql and a database for tests)
cargo run --release -p sqpt-testing -- random 10000        # random tests
cargo run --release -p sqpt-testing -- faults              # fault tests: break the prover on purpose and check that the random tests notice

# VS Code extension. Opens a temporary VS Code window, separate from your usual settings
cargo build && npm --prefix editors/vscode test

# Compare with PostgreSQL (requires Node.js)
npm install --ignore-scripts --prefix crates/testing/postgres
cargo run --release -p sqpt-testing -- export 1000 | node crates/testing/postgres/check.mjs
```

`sqpt-testing` builds DuckDB from source, so the first build takes about 5 minutes. With `--no-default-features`, it downloads a prebuilt DuckDB instead, which is faster.
If you change the rules of the prover, run both the random tests and the fault tests.
The fault tests first try the programs in `crates/testing/src/faults.txt`, which found the faults before. If you change how the random programs are made, or add a fault, they search again, which takes much longer. Update the file with `faults --save`.

`random` also prints the number of the program with the slowest proof. `show <number> <seed>` prints that program.

GitHub Actions runs the same tests for pull requests and `main` (`.github/workflows/ci.yml`). The random tests use fewer cases there, and a different seed for each run. They are skipped if only documents or the VS Code extension changed, and on `main` if the pull request already tested the same files (`.github/needs-random-tests.sh`). If one fails, use the seed shown in the log to reproduce it locally.

The random tests found bugs in DuckDB itself. See [DuckDB bugs](duckdb-bugs.md).

## Two documents about SQPL

[`docs/syntax.md`](syntax.md) is for people. [`docs/okf/`](okf/index.md) is for AI agents that write SQPL. It is shorter, and uses the [Open Knowledge Format](https://github.com/open-knowledge-format/open-knowledge-format). If you change one of them, check whether the other one needs the same change.

`cargo test` checks all examples in both, and that both mention every function and keyword. It cannot tell whether an explanation is still right.

## Releasing

To make a release:

1. Set the new version in `Cargo.toml` (`workspace.package`), `editors/vscode/package.json` and the example in `.github/ISSUE_TEMPLATE/bug.yml`. Run `cargo check` and `npm install --prefix editors/vscode` to update the lock files, and merge the change into `main`
2. Push a tag with that version, such as `v0.1.0-alpha.1`. GitHub Actions builds the command for macOS, Linux and Windows and the VS Code extension, and puts them in a **draft** release (`.github/workflows/release.yml`)
   The text of the release comes from `.github/release-notes.md`, so update it in the same pull request as the version
3. Check the draft on GitHub and publish it. Users cannot download anything before that. Do not mark it as a pre-release while there are only alpha versions, because `install.sh` then finds no latest version

The [README](../README.md#installation) says how users install the latest release. The files are not signed, so macOS and Windows may block them when they are downloaded with a browser.
