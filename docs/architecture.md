# Architecture

For people who change sqpt itself.

## From a file to SQL

```text
.sqpt files -> syntax -> resolve -> prove -> command
               (AST)     (IR)       (Proof)  check / build / docs / run / show
```

| Step | Where | What it gives |
|---|---|---|
| Parse | `crates/syntax` | A syntax tree with positions. It knows nothing about tables |
| Resolve | `crates/core/src/resolve` | `ir::Program`: names and types are resolved, functions are expanded, and tables are in dependency order |
| Prove | `crates/core/src/prove` | `Proof`: the outcome of each contract, and what is known about each column |
| Execute | `crates/cli/src/command.rs` | SQL files, a website, or views in a database |

`syntax` does not depend on the other crates, and `core` does not depend on `cli`. `core` reads no files and prints nothing.

## Places that are made to be extended

| To add | Do this | Pattern |
|---|---|---|
| A command | Implement `Command`, describe it in `help.rs`, and create it in `args.rs`. `command::run` has the steps that all commands share | Command, Template Method |
| An option | Add it to `help::OPTIONS`, which also decides which commands accept it, and read it in `args.rs` | |
| A SQL dialect | Implement `Dialect` and add it to `dialect::ALL` | Strategy |
| A database for `run` and `show` | Implement `Database` and add it to `exec::CONNECTORS` | Adapter, Factory |
| A rule of the prover | Add it to the file of its topic in `prove/`, and add a wrong version of it to `Fault`. The fault tests must find it | |

## Rules that are in one place

| What | Where |
|---|---|
| The names of the outcomes, such as `conditional` | `prove::Verdict`. The CLI, the editor and `docs` all use it |
| What stops a check before the contracts, and in which order | `report::errors`. The CLI and the editor both use it |

## Why there is no Visitor

Expressions are an `enum`, and each analysis is a function with one `match`. If a new kind of expression is added, the compiler lists every `match` without a default case that must handle it. A Visitor would spread each analysis over many methods.

In the prover, a `match` with a default case must give the safe answer, which is "not known".
