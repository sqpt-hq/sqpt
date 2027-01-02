# Documentation of your tables

`sqpt docs` writes a website for people who use the tables but do not read SQL.

```sh
sqpt docs examples/docs                # writes to sqpt-out/docs
sqpt docs --open examples/docs         # also opens it in the web browser
sqpt docs --out site --title 'Shop data' examples/docs
```

With `--open`, the website opens in your web browser. You can also open `index.html` yourself. No server is needed.

## What it shows

| | |
|---|---|
| Descriptions | From [`description`](syntax.md#description). A column that is passed on unchanged keeps the description of its source |
| What is known | What one row is, whether a column can be NULL, possible values, ranges, references, and all contracts. sqpt also shows what it can prove without a contract |
| Proven contracts | How many of the contracts are proven, for the whole project and for each model and function. A model includes its queries in `with`. The start page also shows how many models have a contract other than `grain` |
| Lineage of tables | All tables in one diagram (`lineage.html`), and for each table what comes before and after it |
| Lineage of columns | For each column, the columns that it is calculated from, back to the sources, and the columns that are calculated from it. Casts and other calculations are shown in the diagram, including those in `with` |
| Use | How many models use each table, column and function directly, and which others a change can affect |

Each statement says how sure it is:

| Label | Meaning |
|---|---|
| Proven | Holds for any data that matches the declarations of the sources |
| Proven if tests pass | The proof uses a statement that is only checked by a test |
| Checked by a test | Written with `tested`, so it held for the data when the test ran. The reason is shown |
| Declared | Stated in a `source`. `sqpt run` checks it on the table of the database, and `sqpt check` on a CSV file |

If a column has no statement about NULL, it may contain NULL.

- Like `build`, it writes nothing if a contract is unproven
- It does not connect to the database, so it shows no data and no row counts
- On the page of a model, the diagrams go through each query in its `with`. Other models are one box each, with their calculations in it, so long queries stay readable. If there are more than 40 boxes, the diagram shows less detail and says so
- Columns in `where`, `on`, `group by` and `having` do not change a value but choose the rows, so they are listed separately
- The use counts only cover the files that you pass. sqpt does not know who else reads a view, so "not used" does not mean that it can be removed

## Publish it

The files are HTML, CSS and JSON, and load nothing from other sites. Copy the directory to any web server.

For GitHub Pages, write the site to `docs` in the repository, commit it, and choose "Deploy from a branch" with the folder `/docs` in the settings of the repository:

```sh
sqpt docs --out docs
```

**Check who can read it first.** The pages contain the names of tables and columns, conditions, reasons and SQL. A GitHub Pages site can be public even if its repository is private.

- The same input gives the same files, so you can review the changes of the documentation in a pull request
- Running it again replaces its own files, and removes the pages of tables that no longer exist. It never overwrites a file that sqpt did not write, and stops with an error instead

## `catalog.json`

`catalog.json` has the same information for other tools. The most important parts:

```text
contracts            proven, conditional, tested: how many contracts have each result
models, models_with_more_than_grain
tables[]
  name, kind (source / model), database_name, data_file (a CSV file), description, grain[]
  known[]            text, code, status (proven / conditional / tested / declared)
  contracts          like above, including those in `with`. null for a source
  reads[], read_by[], use_count, affects[]
  with[]             queries in `with`: name, description, grain[], known[], columns[]
  columns[]
    name, type, description, description_from
    known[]
    calculation[]    with_column (null for the column itself), code. Empty if passed on unchanged
    last_step        calculation[], from[]. Goes through `with` one query at a time
    from[]           columns of other tables that it is calculated from directly
    origins[]        columns of sources where the value starts
    used_in_columns[], used_for_rows_in[], use_count
functions[]
  name, description, parameters[], returns, known[], contracts, calculation
  used_in_models[], used_in_functions[], use_count, call_count
```

The format can still change while sqpt is an alpha version.
