sqpt is an alpha version. Try it on a copy of your data, not in production.

**New since 0.1.0-alpha.9**

- `sqpt docs --open` opens the website in your web browser after writing it. This has not been tried on Windows yet
- `.sqpl` and `.sqpt` files have the sqpt icon in VS Code
- If sqpt finds no files, the error says where it looked
- The SQL for BigQuery was run on a real project for the first time, and four problems are fixed. **If you use it, run `sqpt build` again**: `avg` of decimals was rounded to 9 decimal places without a warning. The others were errors on BigQuery: a calculated key of `group by` in `having` or inside another expression, `string_agg` and some aggregates with `over (order by ...)`, and CSV files with one column

**What works**

- Proving contracts on SQL files, with reasons and example data when a contract cannot be proven
- Creating views and tables on DuckDB and PostgreSQL
- Small tables in CSV files
- A website that shows what is known about each table and column
- Checks in VS Code and other editors

**What to know first**

- The syntax and the commands may still change between versions
- For BigQuery and Snowflake, sqpt only writes SQL files. Those for Snowflake have not been run on a real database yet
- The files are not signed, so macOS and Windows may block them when they are downloaded with a browser
- Some common SQL is not supported. [The list](https://github.com/sqpt-hq/sqpt/blob/main/docs/syntax.md#sql-that-is-not-supported) says what to write instead

Start with the [quick start](https://github.com/sqpt-hq/sqpt/blob/main/docs/quickstart.md). If something goes wrong, or the explanation of an error does not help, please open an issue.
