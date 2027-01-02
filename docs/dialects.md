# SQL dialects

Choose the output dialect with `--dialect`, or in the settings of a [project](projects.md#settings). The default is `duckdb`.

```sh
sqpt build --dialect postgres --schema marts examples/ok
sqpt check --dialect all examples/tax   # compare what changes between dialects
```

| Dialect | Tested on a real engine | Notes |
|---|---|---|
| `duckdb` | Yes (2.0.1) | Decimals have at most 38 digits. See [Digits of decimals](syntax.md#digits-of-decimals) |
| `postgres` | Yes (PGlite, PostgreSQL 19) | Converting a text to a date needs PostgreSQL 16 or later. If you change the columns of a view or their types, drop the view by hand first. `create or replace view` cannot replace it: it fails and the old view remains. A table cannot be rebuilt while a view reads from it, so drop that view first. `sqpt run` does both for the models in your files |
| `bigquery` | Yes (January 2027) | `--schema dataset` is required. Products of two decimals may be rounded. `create or replace` works, except when a model changes from a view to a table or the other way round. Then drop the old one by hand first. `timestamp`, `timestamptz`, `date_trunc`, `today`, `start_of_day`, `interval`, adding days, subtracting dates, `trim`, `round`, `greatest`, `least`, `%`, `extract` and `like` are not supported yet |
| `snowflake` | **Not yet** | Products of two decimals may be rounded. `timestamp`, `timestamptz`, `date_trunc`, `today`, `start_of_day`, `interval`, adding days, subtracting dates, `trim`, `round`, `greatest`, `least`, `%`, `extract` and `like` are not supported yet |
| Databricks | No | **Not supported yet**, so `--dialect` does not accept it. [Issue #104](https://github.com/sqpt-hq/sqpt/issues/104) has the plan |

sqpt handles each difference between dialects in one of these ways, so that the meaning does not change without you noticing.

- **Convert it**: when it can be rewritten with the same meaning, such as integer division in PostgreSQL
- **Include it in the proof**: for example, rounding in products of two decimals. Only contracts that hold even with rounding are reported as proven, and sqpt warns about columns whose values may change
- **Report an error**: for example, a constant with more digits than the dialect can represent

To add a dialect, implement `Dialect` in a new file in `crates/core/src/dialect/` and add it to `ALL` in `crates/core/src/dialect.rs`.
An adapter does more than change the syntax. It must reproduce the meaning that the prover assumes, for example that division does not truncate.
Differences that cannot be reproduced must be included in the proof or reported as errors.
