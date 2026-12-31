# sqpt (SQL Proof Tool)

A compiler that outputs SQL only when it can prove your contracts.
You write what must always be true before each query, and sqpt checks it without connecting to a database or reading any data.
If a contract cannot be proven, you get a compile error and no SQL is written.
It can also run the proven SQL on DuckDB or PostgreSQL, after checking that the real data matches your assumptions.

The person who writes a query knows what its result contains: whether "no sales" is 0, an empty text or NULL, and what one row stands for.
sqpt lets them write this down as contracts that are checked, not as notes that go out of date.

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

## Commands

| Command | What it does |
|---|---|
| `sqpt init` | Creates a [project](docs/projects.md), with a directory for each layer of your data |
| `sqpt check` | Proves the contracts |
| `sqpt build` | Proves them and writes SQL files for DuckDB, PostgreSQL, BigQuery or Snowflake |
| `sqpt run`, `sqpt show` | Checks the real data too, and creates the views and tables or shows a result (DuckDB and PostgreSQL) |
| `sqpt docs` | Writes a website with descriptions, what is proven, and column-level lineage |

`sqpt check --help` shows the options of a command.

The SQL for BigQuery and Snowflake has not been run on a real database yet.

## Documentation

**To write queries**

- [Syntax](docs/syntax.md): `source`, `grain`, `ensures` and the other additions to SQL
- [Projects](docs/projects.md): directories, settings and environments
- [Editors](docs/editors.md): see errors while you type, in VS Code and others
- [Examples](examples): try `sqpt check examples/ok`, and `sqpt check examples/fanout` for one that fails

**To use the result**

- [Running the SQL](docs/running.md): files, DuckDB and PostgreSQL
- [SQL dialects](docs/dialects.md): what differs, and how sqpt keeps the meaning
- [Documentation of your tables](docs/documentation.md): the website from `sqpt docs`
- [DuckDB bugs](docs/duckdb-bugs.md) that change the results of correct SQL, and how to avoid them

## Contributing

Please open an issue instead of a pull request. [CONTRIBUTING.md](CONTRIBUTING.md) says what helps the most.
To look inside sqpt, start with [Development](docs/development.md).

## License

[Apache License 2.0](LICENSE)
