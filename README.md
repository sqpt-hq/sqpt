<img src="assets/icon.svg" alt="" width="72">

# sqpt (SQL Proof Tool)

**Your SQL runs. But does it mean what you think?**

One wrong join, and sales are counted twice. No error, just a wrong number on a dashboard.

Write down what must be true, and sqpt proves it before the query touches your data. If it can't, you get the reason, and no SQL.

sqpt is a data transformation tool, the T in ETL and ELT: it turns the tables already in your analytical database into the tables you report from. It does not extract data from other systems or load it into the database, except small tables that you keep as [CSV files](docs/syntax.md#a-source-in-a-csv-file) next to your SQL.

You write the transformations in **SQPL** (Structured Query and Proof Language): SQL with contracts that sqpt proves. sqpt turns it into ordinary SQL for your database.

sqpt is an alpha version: the syntax and the commands may still change.

- **Prove**: sqpt checks the contracts without reading any data. If one cannot be proven, you get an error with the reason, and no SQL
- **Run**: it checks that the real data matches your assumptions, and then creates the views and tables on DuckDB or PostgreSQL
- **Explain**: it writes a website that shows what is known about each table and column, and where each value comes from

## Why proofs may help with AI

sqpt has no AI features, and it does not call any AI service. But contracts and proofs may be useful when AI writes your SQL:

- **AI writes SQL faster than people can review it.** You can review the contracts, which are usually shorter, and sqpt proves that the SQL keeps them
- **An error says what is missing.** An AI agent can read the reason, fix the SQL and run `sqpt check` again, without a database
- **The answer does not depend on an AI.** The same files always give the same result

sqpt only proves what you write down. If a contract is wrong or missing, it cannot know that. We have not measured yet how much this helps.

## Installation

On macOS and Linux, this installs the latest release in `~/.local/bin`. Run it again to update:

```sh
curl -fsSL https://github.com/sqpt-hq/sqpt/releases/latest/download/install.sh | sh
```

On Windows, download `sqpt-x86_64-pc-windows-msvc.zip` from the [latest release](https://github.com/sqpt-hq/sqpt/releases/latest), extract it, and put `sqpt.exe` in a directory on your PATH.

Or build it yourself. You need [Rust](https://www.rust-lang.org/tools/install). In a clone of this repository, run:

```sh
cargo install --locked --path crates/cli
```

This installs the `sqpt` command in `~/.cargo/bin`. Run it again after you update the repository.

## Quick start

Write a query in SQPL, together with what must be true about its result:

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
  ✓ proven       grain customer_id
  ✓ proven       ensures sum(total) = sum(orders.amount)
```

If you then join a table that has several payments per order, sales are counted more than once. sqpt refuses to run the query, and suggests a fix:

```
violated: contract `ensures sum(total) = sum(orders.amount)` is false (counterexample found)
   = reason: one row of `orders` (alias o) can match several rows of `payments` (alias p), so its amount is counted more than once (the grain of `payments` is payment_id)
```

**[Try it yourself in 5 minutes](docs/quickstart.md)**, including the fix and what happens when the data itself is wrong.

## Commands

| Command | What it does |
|---|---|
| `sqpt init` | Creates a [project](docs/projects.md), with a directory for each layer of your data |
| `sqpt check` | Proves the contracts |
| `sqpt build` | Proves them and writes SQL files for DuckDB, PostgreSQL, BigQuery or Snowflake |
| `sqpt run`, `sqpt show` | Checks the real data too, and creates the views and tables or shows a result (DuckDB and PostgreSQL) |
| `sqpt docs` | Writes a website with descriptions, what is proven, and column-level lineage |
| `sqpt lsp` | Runs the server for [editors](docs/editors.md), which start it themselves |

`sqpt check --help` shows the options of a command.

The SQL for Snowflake has not been run on a real database yet.

## Documentation

**To write queries**

- [SQPL](docs/syntax.md): `source`, `grain`, `ensures` and the other additions to SQL
- [Projects](docs/projects.md): directories, settings and environments
- [SQPL for AI agents](docs/okf/index.md): a short version of the reference. If an AI writes SQPL for you, let it read this first
- [Editors](docs/editors.md): see errors while you type, in VS Code and others
- [Examples](examples/README.md): try `sqpt check examples/ok`, and `sqpt check examples/fanout` for one that fails

**To use the result**

- [Checking and running](docs/running.md): what the output means, exit codes, SQL files, DuckDB and PostgreSQL
- [SQL dialects](docs/dialects.md): what differs, and how sqpt keeps the meaning
- [Documentation of your tables](docs/documentation.md): the website from `sqpt docs`
- [DuckDB bugs](docs/duckdb-bugs.md) that change the results of correct SQL, and how to avoid them

## Contributing

Please open an issue instead of a pull request. [CONTRIBUTING.md](CONTRIBUTING.md) says what helps the most.
To look inside sqpt, start with [Development](docs/development.md).

## Disclaimer

Use sqpt at your own risk. It is provided as is, without warranties of any kind. To the extent permitted by law, the authors and contributors are not liable for any problem or damage that results from using it, such as wrong results, lost data or the costs of a database. Sections 7 and 8 of the [license](LICENSE) have the full terms.

## License

[Apache License 2.0](LICENSE)
