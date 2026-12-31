# sqpt (SQL Proof Tool)

A compiler that outputs SQL only when it can prove your contracts.
You write what must always be true before each query, and sqpt checks it without connecting to a database or reading any data.
If a contract cannot be proven, you get a compile error and no SQL is written.
It can also run the proven SQL on DuckDB or PostgreSQL, after checking that the real data matches your assumptions.

## Installation

You need [Rust](https://www.rust-lang.org/tools/install). In a clone of this repository, run:

```sh
cargo install --locked --path crates/cli
```

This installs the `sqpt` command in `~/.cargo/bin`. Run it again after you update the repository.

## Quick start

Write a query together with what must be true about its result:

```
source orders from orders (
  order_id    int not null,
  customer_id int not null,
  amount      int not null check (amount >= 0)
)
grain order_id;

model customer_sales
grain customer_id                         -- one row per customer
ensures sum(total) = sum(orders.amount)   -- no sales are lost or counted twice
as
select customer_id, sum(amount) as total
from orders
group by customer_id;
```

`sqpt run` proves it and creates the view in DuckDB:

```
  proven       grain customer_id
  proven       ensures sum(total) = sum(orders.amount)
```

If you then join a table that has several payments per order, sales are counted more than once. sqpt refuses to run the query, and suggests a fix:

```
violated: contract `ensures sum(total) = sum(orders.amount)` is false (counterexample found)
   = reason: one row of `orders` (alias o) can match several rows of `payments` (alias p), so its amount is counted more than once (the grain of `payments` is payment_id)
```

**[Try it yourself in 5 minutes](docs/quickstart.md)**, including the fix and what happens when the data itself is wrong.

## Usage

```sh
sqpt check examples/ok       # prove the contracts
sqpt build examples/ok       # if they are proven, write SQL to sqpt-out
sqpt check examples/fanout   # a failing example: shows the cause and data that breaks the contract
```

The output of `build` has two kinds of SQL.

- `models/`: SQL that creates views and tables. Run the files in numeric order
- `tests/`: SQL that checks the `source` declarations and the `tested` contracts. A test passes when it returns 0 rows

The proofs assume that the `source` declarations match the real data. Run `tests/` to check this, or let `sqpt run` do it for you.

## Running on a database

`check` and `build` never connect to a database. `run` and `show` do. They support DuckDB and PostgreSQL, and use the [`duckdb`](https://duckdb.org/install/) or [`psql`](https://www.postgresql.org/download/) command.

```sh
sqpt run --database shop.duckdb examples/ok                   # create the views and tables
sqpt show --database shop.duckdb customer_sales examples/ok   # show the first 20 rows of a model

sqpt run --dialect postgres --database shop examples/ok       # the same on PostgreSQL
```

`run` works in this order and stops at the first step that fails.

1. Prove the contracts. If any is unproven, it does not connect to the database
2. Check that the real data matches the `source` declarations. If not, it shows rows that do not match
3. Create the views and tables, in the schema given by `--schema` if there is one
4. Check the `tested` contracts on the real data. With `--verify`, check the proven contracts too

Steps 2 to 4 are one transaction and see the data at one point in time. If anything fails, the database stays as it was.
`run` never replaces a view or table that it did not create itself, including those created from the output of `build`. Drop them first if you want `run` to manage them.

`show` does steps 1 and 2, and then calculates the model from your files. It opens the database read-only and does not use the existing views and tables of the models. It does not check `tested` contracts.

Proven contracts do not need a check, because the proofs hold for any data that matches the `source` declarations. `--verify` is a second safety net against bugs in sqpt or the database. It adds a query for each contract, so it is slower. Contracts of functions are not included, because they have no data of their own.

Views read the current data each time, so run `sqpt run` again when the data changes, to check that the `source` declarations still hold.

### PostgreSQL

`--database` takes a database name, a URL such as `postgresql://user@host/shop`, or connection settings such as `service=shop`. It is passed to `psql -d`.

- **Passwords**: sqpt does not ask for a password. Put it in [`~/.pgpass`](https://www.postgresql.org/docs/current/libpq-pgpass.html) or the `PGPASSWORD` environment variable. Do not put it in `--database`, where other users of the computer can see it
- **What is replaced**: `run` replaces a view in place if its columns stay the same or are only added at the end. Otherwise it drops the view and creates it again, together with the views of your models that read it. A `materialized` table is always created again
- **Permissions and indexes**: anything that is created again loses the permissions and indexes you added by hand. `alter default privileges` can set the permissions of new views and tables
- **Views of other people**: if a view that `run` did not create reads something that must be dropped, `run` stops with an error and changes nothing. The same happens with a view of a model that you have removed from your files
- **Locks**: queries that read a dropped or replaced view or table wait until `run` finishes

## What contracts mean

A condition in a contract means "there is a value, and it satisfies the condition". NULL means "not set" and is different from `0`.

| Contract | Rows with NULL |
|---|---|
| `ensures total >= 0` | Violation |
| `ensures total is null or total >= 0` | Pass ("not set" is allowed) |
| `ensures status = 'cancelled' implies amount = 0` | Violation if `amount` is NULL. Rows where `status` is NULL are not checked |

Only `check` in a `source` has the same meaning as a database CHECK constraint, where NULL passes.

`implies` is proven by following the branches of `case` and `coalesce`.

`ensures label in ('active', 'cancelled')` proves that the column can only have the listed values. The possible values come from `check (status in (...))` in a `source`, integer ranges, and the contracts of upstream models.

### Gaps in `case`

If a `case` has no `else` and some rows may match none of its conditions, sqpt warns you even when there is no contract. The exit code does not change. Write `else null` if you want NULL. A `case` with a fallback such as `else 'other'` is not treated as having a gap.

Example: `sqpt check examples/status`

### Functions

You can name a common calculation and reuse it.

```
function net_amount(amount int, cancelled_at date) returns int
ensures cancelled_at is not null implies result = 0
as
case when cancelled_at is not null then 0 else amount end;
```

- The contract is proven where the function is defined, for all arguments including NULL. `result` is the result of the function
- Where the function is used, its expression is expanded before proving, so sqpt can also prove properties that the function's contract does not mention
- The expression is expanded in the output SQL too, so no function is created in the database
- A function can only calculate a single value. `select`, aggregates, recursion, and `tested` are not allowed

Example: `sqpt check examples/function`

### Keeping only the latest row

If you number rows with `row_number()` and keep only number 1, sqpt can prove a grain such as "one row per customer".

```
with numbered
grain change_id
as (
  select change_id, customer_id, plan,
    row_number() over (partition by customer_id order by changed_at desc, change_id desc) as n
  from plan_changes
)
select customer_id, plan
from numbered
where n = 1
```

- sqpt warns you if the order may have ties, because it is then undefined which row is kept and the result can change between runs. The exit code does not change
- NULLs come last, even with `desc`. Write `nulls first` to put them first. The output SQL always states the position, so that dialects do not differ
- `row_number()` is only allowed as a column of a SELECT. Other window functions, such as `rank()` and `sum(...) over (...)`, and `qualify` are not supported

Example: `sqpt check examples/latest`

### Combining tables (`union all`)

You can combine rows from several tables, such as store orders and online orders.

```
model all_orders
grain channel, order_id
as
select 'store' as channel, order_id, amount from store_orders
union all
select 'online' as channel, order_id, amount from online_orders;
```

- A grain is proven only when rows from different SELECTs cannot overlap. Add a column with a different constant in each SELECT, or use `where` conditions that keep the values apart
- Contracts on individual rows are proven by checking that they hold in every SELECT
- Columns are matched by position, so different names are an error. This catches columns written in the wrong order
- If only one side has a column, write `null as column_name` on the other side
- `union`, which removes duplicates, is also supported. `intersect`, `except`, and contracts on the total of a combined result are not

Example: `sqpt check examples/union`

### Saving a model as a table (`materialized`)

A model is a view by default, so it is calculated each time you read it. Write `materialized` after the name to save the result as a table instead, for example for a slow aggregate.

```
model daily_sales materialized
grain ordered_on
ensures sum(total) = sum(orders.amount)
as
select ordered_on, sum(amount) as total
from orders
group by ordered_on;
```

- The whole table is rebuilt each time you run `sqpt run` or the output of `build`. Updating only new rows is not supported
- Until then, the table keeps the old data. A contract that compares totals with another table, such as `sum(total) = sum(orders.amount)`, holds for the data at the time of the run
- The proofs are the same as for a view, and other models can use the table in the same way

Example: `sqpt check examples/table`

### When the grain is not what you declared

If a grain cannot be proven, sqpt shows what one output row really represents, which `JOIN` multiplied the rows, and how to fix it. For contracts on totals, it also shows the `JOIN` that multiplies rows.
A fix is suggested only after sqpt has confirmed that it stops the rows from multiplying. sqpt never rewrites your SQL.

Example: `sqpt check examples/grain`

## SQL dialects

Choose the output dialect with `--dialect`. The default is `duckdb`.

```sh
sqpt build --dialect postgres --schema marts examples/ok
sqpt check --dialect all examples/tax   # compare what changes between dialects
```

| Dialect | Tested on a real engine | Notes |
|---|---|---|
| `duckdb` | Yes (2.0.1) | |
| `postgres` | Yes (PGlite, PostgreSQL 19) | If you change the columns of a view or their types, drop the view by hand first. `create or replace view` cannot replace it: it fails and the old view remains. A `materialized` table cannot be rebuilt while a view reads from it, so drop that view first. `sqpt run` does both for the models in your files |
| `bigquery` | **Not yet** | `--schema dataset` is required. Products of two decimals may be rounded |
| `snowflake` | **Not yet** | Products of two decimals may be rounded |

sqpt handles each difference between dialects in one of these ways, so that the meaning does not change without you noticing.

- **Convert it**: when it can be rewritten with the same meaning, such as integer division in PostgreSQL
- **Include it in the proof**: for example, rounding in products of two decimals. Only contracts that hold even with rounding are reported as proven, and sqpt warns about columns whose values may change
- **Report an error**: for example, a constant with more digits than the dialect can represent

To add a dialect, implement `Dialect` in `crates/core/src/dialect.rs` and add it to `ALL`.
An adapter does more than change the syntax. It must reproduce the meaning that the prover assumes, for example that division does not truncate.
Differences that cannot be reproduced must be included in the proof or reported as errors.

## Editors

`sqpt lsp` runs as a server for editors, using the Language Server Protocol. It shows the same results as `check` while you type.

- Syntax errors, contracts that cannot be proven, and gaps in `case`, with the reasons, data that breaks the contract, and suggested fixes
- Hover over a contract to see its proof status, or over a table name to see its columns and grain
- Go to definition from a table name

### VS Code

The extension is not published. Install the `sqpt` command first, then build and install the extension:

```sh
cd editors/vscode
npm install
npm run package
code --install-extension sqpt.vsix
```

If `sqpt` is not on your PATH, set its location in the `sqpt.path` setting.

The whole open folder is checked as one project. If tables in different directories have the same name, separate them with `sqpt.projects`. This repository uses `examples/*`.

### Other editors

Configure your editor to start `sqpt lsp` and communicate over standard input and output. You can pass `{"projects": [...], "dialect": "duckdb"}` as `initializationOptions`.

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

GitHub Actions runs the same tests for pull requests and `main` (`.github/workflows/ci.yml`). The random tests use fewer cases there, and a different seed for each run. If one fails, use the seed shown in the log to reproduce it locally.

### DuckDB bugs

Some optimizers in DuckDB 2.0.1 change the results of correct SQL. Even when a contract is proven, running the SQL with the default settings can give a wrong result. All the bugs that our random tests found had already been reported to DuckDB (as of 2026-12-31).

| Optimizer | When it happens | What goes wrong | Reports | Example |
|---|---|---|---|---|
| `statistics_propagation` | A condition leaves the right side of a `LEFT JOIN` empty, and a `sum` over it is then compared | Conditions such as `having sum(x) >= 2` are always false, and rows silently disappear | [#27641](https://github.com/duckdb/duckdb/issues/27641), [#29456](https://github.com/duckdb/duckdb/issues/29456) (fixed in the development version) | [SQL](docs/duckdb-sum-statistics.sql) |
| `common_subplan` | An aggregate that joins the same table twice is used twice in one SQL statement | The column from the wrong side is aggregated, and values silently change | [#28432](https://github.com/duckdb/duckdb/issues/28432), [#30706](https://github.com/duckdb/duckdb/issues/30706) (open) | [SQL](docs/duckdb-common-subplan.sql) |
| `outer_join_simplification` | A column from the right side of a `LEFT JOIN` is filtered with `is null` and also used inside an `or` in a later join condition | The query stops with an internal error, or rows silently disappear | [#27652](https://github.com/duckdb/duckdb/issues/27652) (open) | See the report |

`run` and `show` turn these optimizers off for their own connection. To avoid the bugs in other tools, run `set disabled_optimizers = 'statistics_propagation,common_subplan,outer_join_simplification';` before the SQL. `run` and `build` also show this note when the output is for DuckDB.
The random tests turn off the first two. When data causes an internal error, it is checked again with all optimizers turned off.

## Releasing

There is no release yet. To make one:

1. Set the new version in `Cargo.toml` (`workspace.package`) and `editors/vscode/package.json`. Run `cargo check` and `npm install --prefix editors/vscode` to update the lock files, and merge the change into `main`
2. Push a tag with that version, such as `v0.1.0`. GitHub Actions builds the command for macOS, Linux and Windows and the VS Code extension, and puts them in a **draft** release (`.github/workflows/release.yml`)
3. Check the draft on GitHub and publish it. Users cannot download anything before that

While the repository is private, only people with access to it can download a release. Once it is public, this will install the latest version in `~/.local/bin` on macOS and Linux:

```sh
curl -fsSL https://github.com/okoshi-f/sqpt/releases/latest/download/install.sh | sh
```

On Windows, users will download and extract `sqpt-x86_64-pc-windows-msvc.zip`. The files are not signed, so macOS and Windows may block them when they are downloaded with a browser.

## Repository layout

| Path | Role |
|---|---|
| `crates/syntax` | Lexer, parser, and syntax tree with source positions |
| `crates/core` | Name resolution, type checking, prover, counterexample search, and SQL output |
| `crates/cli` | `check` / `build` / `run` / `show` / `lsp` and error messages |
| `crates/testing` | Random tests and fault tests |
| `editors/vscode` | VS Code extension |
| `install.sh` | Installs a released `sqpt` on macOS and Linux |
