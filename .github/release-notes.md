sqpt is an alpha version. Try it on a copy of your data, not in production.

**New since 0.1.0-alpha.6**

- A small table that people edit by hand can be a CSV file next to the SQL, as in `source foods from 'foods.csv' (...)`. `sqpt check` compares it with the declaration and shows the line of each problem, and `sqpt run` turns it into a table. [How to use it](https://github.com/sqpt-hq/sqpt/blob/main/docs/syntax.md#a-source-in-a-csv-file)
- The VS Code extension checks again when a CSV file changes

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
