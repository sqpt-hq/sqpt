sqpt is an alpha version. Try it on a copy of your data, not in production.

**New since 0.1.0-alpha.7**

- `sqpt check` shows the share of proven contracts, and how many models have a contract other than `grain`. `sqpt docs` shows it for each model and function too, and `catalog.json` has the counts. [What the numbers mean](https://github.com/sqpt-hq/sqpt/blob/main/docs/running.md#prove-the-contracts)
- If a `tested` contract can be proven, `sqpt check` and the editor say so and show what to write instead

**What works**

- Proving contracts on SQL files, with reasons and example data when a contract cannot be proven
- Creating views and tables on DuckDB and PostgreSQL
- Small tables in CSV files
- A website that shows what is known about each table and column
- Checks in VS Code and other editors

**What to know first**

- The syntax and the commands may still change between versions
- For BigQuery and Snowflake, sqpt only writes SQL files. They have not been run on a real database yet
- The files are not signed, so macOS and Windows may block them when they are downloaded with a browser
- Some common SQL is not supported. [The list](https://github.com/sqpt-hq/sqpt/blob/main/docs/syntax.md#sql-that-is-not-supported) says what to write instead

Start with the [quick start](https://github.com/sqpt-hq/sqpt/blob/main/docs/quickstart.md). If something goes wrong, or the explanation of an error does not help, please open an issue.
