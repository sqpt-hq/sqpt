# DuckDB bugs

Some optimizers in DuckDB 2.0.1 change the results of correct SQL. Even when a contract is proven, running the SQL with the default settings can give a wrong result. All the bugs that our random tests found had already been reported to DuckDB (as of 2026-12-31).

| Optimizer | When it happens | What goes wrong | Reports | Example |
|---|---|---|---|---|
| `statistics_propagation` | A condition leaves the right side of a `LEFT JOIN` empty, and a `sum` over it is then compared | Conditions such as `having sum(x) >= 2` are always false, and rows silently disappear | [#27641](https://github.com/duckdb/duckdb/issues/27641), [#29456](https://github.com/duckdb/duckdb/issues/29456) (fixed in the development version) | [SQL](duckdb-sum-statistics.sql) |
| `common_subplan` | An aggregate that joins the same table twice is used twice in one SQL statement | The column from the wrong side is aggregated, and values silently change | [#28432](https://github.com/duckdb/duckdb/issues/28432), [#30706](https://github.com/duckdb/duckdb/issues/30706) (open) | [SQL](duckdb-common-subplan.sql) |
| `outer_join_simplification` | A column from the right side of a `LEFT JOIN` is filtered with `is null` and also used inside an `or` in a later join condition | The query stops with an internal error, or rows silently disappear | [#27652](https://github.com/duckdb/duckdb/issues/27652) (open) | See the report |

`run` and `show` turn these optimizers off for their own connection. To avoid the bugs in other tools, run `set disabled_optimizers = 'statistics_propagation,common_subplan,outer_join_simplification';` before the SQL. `run` and `build` also show this note when the output is for DuckDB.
The random tests turn off the first two. When data causes an internal error, it is checked again with all optimizers turned off.
