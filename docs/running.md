# Checking and running

`sqpt check` proves the contracts. You can then write the SQL to files and run them yourself, or let sqpt run it.

## Prove the contracts

```sh
sqpt check examples/ok   # files or directories. In a project, just `sqpt check`
```

`check` lists each contract with its result. The other commands prove the contracts in the same way first.

| Result | Meaning |
|---|---|
| `✓ proven` | Holds for any data that matches the `source` declarations |
| `• conditional` | Proven, but the proof uses a `tested` contract. It holds if that test passes |
| `• tested` | Written with [`tested`](syntax.md#tested). `sqpt run` checks it on the real data, and `check` does not. A note says if it could be proven instead |
| `✗ unproven` | Not accepted. Below the list, sqpt shows the reason, a suggested fix if it knows one, and example data that breaks the contract if it finds any |

An unproven contract can still be correct. The message says `violated` if sqpt found example data that breaks it, and `unproven` if it did not.

Below the list, `check` counts the results:

```text
contracts: 3 proven (60%), 1 conditional, 1 tested, 0 unproven
models with a contract other than `grain`: 2 of 2
```

- The more contracts are proven, the less depends on tests on the real data. The share is rounded down, so 100% means that all of them are proven
- 100% is not the goal. Some contracts cannot be proven, for example because they depend on a rule of another system. What matters is that you can see them: each `tested` contract is listed with its reason
- The share says nothing about contracts that are missing. Every model needs a `grain`, so a project can reach 100% without any contract about its calculations. That is why the second line is there

[`sqpt docs`](documentation.md) shows the same numbers for the project, and the share for each model.

The last line says whether everything passed, and the exit code says the same to scripts and CI:

| Exit code | Meaning |
|---|---|
| 0 | Success. There can be warnings |
| 1 | A contract is unproven, or the real data does not match a declaration or contract |
| 2 | Another error, such as wrong syntax or a database that cannot be opened |

With `--strict`, `tested` contracts are not accepted either.

## Write SQL files

```sh
sqpt build examples/ok   # writes to sqpt-out
```

The output of `build` has two kinds of SQL.

- `models/`: SQL that creates views and tables, including those of [CSV files](syntax.md#a-source-in-a-csv-file). Run the files in numeric order
- `tests/`: SQL that checks the `source` declarations and the `tested` contracts. A test passes when it returns 0 rows

The proofs assume that the `source` declarations match the real data. Run `tests/` to check this, or let `sqpt run` do it for you (see below).

## Run on a database

`check` and `build` never connect to a database. `run` and `show` do. They support DuckDB and PostgreSQL, and use the [`duckdb`](https://duckdb.org/install/) or [`psql`](https://www.postgresql.org/download/) command.

```sh
sqpt run --database shop.duckdb examples/ok                   # create the views and tables
sqpt show --database shop.duckdb customer_sales examples/ok   # show the first 20 rows of a model

sqpt run --dialect postgres --database shop examples/ok       # the same on PostgreSQL
```

`run` works in this order and stops at the first step that fails.

1. Prove the contracts. If any is unproven, it does not connect to the database
2. Check that the real data matches the `source` declarations. If not, it shows rows that do not match
3. Create the tables of [CSV files](syntax.md#a-source-in-a-csv-file), and then the views and tables of the models, in the schema given by `--schema` if there is one
4. Check the `tested` contracts on the real data. With `--verify`, check the proven contracts too

`run` shows each view and table as soon as it is created, with the time it took, and the time of the checks. A view takes almost no time to create, because the database calculates it each time it is read. If a view is slow to read, [`materialization table`](syntax.md#materialization) saves its result.

Steps 2 to 4 are one transaction and see the data at one point in time. If anything fails, the database stays as it was.
`run` never replaces a view or table that it did not create itself, including those created from the output of `build`. Drop them first if you want `run` to manage them.

`show` does steps 1 and 2, and then calculates the model from your files. It opens the database read-only and does not use the existing views and tables of the models. It does not check `tested` contracts.

Proven contracts do not need a check, because the proofs hold for any data that matches the `source` declarations. `--verify` is a second safety net against bugs in sqpt or the database. It adds a query for each contract, so it is slower. Contracts of functions are not included, because they have no data of their own.

In a project, `--env` chooses the schemas to read and write. See [Environments](projects.md#environments).

By default, each `not null` and `check` of a `source` is a query of its own. With `--combine-checks`, `run` and `show` check all of them for one `source` in one query, and read the table again only to show the rows that do not match. This can cost less on a large table, or on a database that charges by the amount of data read. `build` accepts it too, and then writes one file for them to `tests/`, which returns the number of violations of each. The checks of types, `grain` and `references` stay separate.

Views read the current data each time, so run `sqpt run` again when the data changes, to check that the `source` declarations still hold.

## Notes for DuckDB

- **Wrong results in other tools**: some optimizers of DuckDB change the results of correct SQL. `run` and `show` turn them off, but other tools that read the views do not. [DuckDB bugs](duckdb-bugs.md) has the setting for them. A table that `run` created is not affected, because its rows are already calculated
- **One program at a time**: DuckDB does not let `run` change a file while another program has it open

## Notes for PostgreSQL

`--database` takes a database name, a URL such as `postgresql://user@host/shop`, or connection settings such as `service=shop`. It is passed to `psql -d`.

- **Passwords**: sqpt does not ask for a password. Put it in [`~/.pgpass`](https://www.postgresql.org/docs/current/libpq-pgpass.html) or the `PGPASSWORD` environment variable. Do not put it in `--database`, where other users of the computer can see it
- **What is replaced**: `run` replaces a view in place if its columns stay the same or are only added at the end. Otherwise it drops the view and creates it again, together with the views of your models that read it. A table is always created again
- **Permissions and indexes**: anything that is created again loses the permissions and indexes you added by hand. `alter default privileges` can set the permissions of new views and tables
- **Views of other people**: if a view that `run` did not create reads something that must be dropped, `run` stops with an error and changes nothing. The same happens with a view of a model that you have removed from your files
- **Locks**: queries that read a dropped or replaced view or table wait until `run` finishes
