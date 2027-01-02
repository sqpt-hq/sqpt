# Projects

A project is a directory with a `sqpt.toml` file. In a project, each directory is a namespace, and you can choose for each directory whether models are saved as views or tables.

Without `sqpt.toml`, all files that you pass to a command share one namespace, and the rest of this page does not apply.

## Create a project

```sh
sqpt init my_project    # or `sqpt init` for the current directory
```

```text
my_project/
  sqpt.toml       settings
  README.md       what the directories and commands are for. Change it as you like
  .gitignore      keeps the generated files in sqpt-out out of Git
  sqls/
    raw/          views that receive the tables of the database
    facts/
    dimensions/
```

`init` never overwrites a file. If there is already a `.gitignore`, it says which line to add. The three directories are only a suggestion: you can rename or remove them, and add others at any depth.

Run the commands anywhere inside the project. They always use all files of the project together, and `build` writes to `sqpt-out` in the project directory:

```sh
sqpt check
sqpt run --database shop.duckdb
sqpt show --database shop.duckdb facts/orders
```

## Refer to other directories

A name without a path means the same directory. For other directories, write a path:

| Path | Meaning |
|---|---|
| `orders` | `orders` in the same directory |
| `./daily/orders` | in `daily`, below this directory |
| `../raw/orders` | in `raw`, next to this directory |
| `/raw/orders` | in `raw`, from the top directory (`sqls`) |

Paths work wherever a source, model or function is used: in `from` and `join`, `references`, totals such as `sum(../raw/orders.amount)`, and function calls such as `../logic/net(amount)`.

- The namespace is the directory. The names of the files do not matter
- Without an alias, a table is called by the last part of its path: `orders` for `../raw/orders`. If two tables would have the same name, give one of them an alias
- A path cannot contain spaces. `a / b` is always a division
- Directory names can contain letters, digits and `_`, and are not case-sensitive

## What to put where

The names of the directories have no special meaning to sqpt. This is one way to use those that `init` creates.

**`raw`** has one view for each table of the database. The `source` declaration says what you know about the table, and the model next to it gives the columns the names and values that you want to work with. Both cannot have the same name in one directory, so the declarations here start with `src_`:

```sql
-- sqls/raw/orders.sqpl
source src_orders from shop.orders (
  id   int not null,
  cust int not null references src_customers,
  amt  int check (amt >= 0)
)
grain id;

model orders
grain order_id
ensures amount >= 0
as
select id as order_id, cust as customer_id, coalesce(amt, 0) as amount
from src_orders;
```

```sql
-- sqls/raw/customers.sqpl
source src_customers from shop.customers (
  id     int not null,
  region text not null
)
grain id;

model customers
grain customer_id
as
select id as customer_id, region
from src_customers;
```

**`facts` and `dimensions`** read the views in `raw`, not the tables of the database:

```sql
-- sqls/dimensions/customers.sqpl
model customers
grain customer_id
as
select customer_id, region
from ../raw/customers;
```

```sql
-- sqls/facts/orders.sqpl
model orders
grain order_id
ensures customer_id references ../dimensions/customers
ensures sum(amount) = sum(../raw/orders.amount)
as
select order_id, customer_id, amount
from ../raw/orders;
```

There is no directory for steps in between, because such a directory tends to collect SQL that has no clear place. Often there is a better one:

| What you want to write | Where |
|---|---|
| A step that only one model needs | In the `with` of that model. It [has contracts too](syntax.md#contracts-in-with) |
| A calculation that several models need | A [`function`](syntax.md#function), for example in a directory `logic`. It creates nothing in the database |
| Better names, a value instead of NULL, or a [type conversion](syntax.md#converting-types-cast) | In the view in `raw` |
| A join or an aggregate that several models need | A model of its own, in a directory that you add |

## Names in the database

The view or table of a model is named after its whole path, joined with `__`: `sqls/facts/orders.sqpl` above creates `facts__orders`. The directories are always included, so adding a file never changes the name of an existing view.

- If two models would get the same name, sqpt reports an error
- If you move a model to another directory, its name changes, and `run` creates it under the new name. The old view or table stays until you drop it
- A `source` keeps the name of its table in the database. A source in a [CSV file](syntax.md#a-source-in-a-csv-file) is named like a model

The SQL contains the path of the file as a comment, so that you can go from a query in the history of the database back to the file:

```text
create or replace view facts__orders as
-- sqpt: sqls/facts/orders.sqpl
select
...
```

## Settings

`sqpt.toml` has these settings, and all are optional.

```toml
sqls = "sqls"
extension = "sqpl"
dialect = "bigquery"
schema = "marts"

[env.dev]
schema = "dev"

[env.dev.source_schemas]
"shop" = "shop_dev"

[materialization]
"facts" = "table"
"facts/daily" = "view"
```

- **`sqls`**: the directory with the SQPL files (`.sqpl` or `.sqpt`). The default is `sqls`. Files outside it are not read
- **`extension`**: `"sqpl"` or `"sqpt"`. Reads only the files with this extension, for example if another tool uses the other one. Without it, both are read. The editor follows it too
- **`dialect`**: the [SQL dialect](dialects.md). The default is `duckdb`. The option `--dialect` has priority
- **`schema`**: where to create the views and tables (a dataset on BigQuery). The option `--schema` has priority
- **`[env.name]`**: other schemas to write and read, for `--env name`. See [Environments](#environments)
- **`[materialization]`**: how to save the models in a directory, `"view"` or `"table"`. It also applies to all directories below it. If several lines apply to a model, the one for the deepest directory is used. In this example, models in `facts` and `facts/monthly` are tables, and those in `facts/daily` and `facts/daily/recent` are views

Write the directories from `sqls`, in quotes. `"."` means all models. Models are views if no line applies.

To change a single model, for example for performance, write [`materialization`](syntax.md#materialization) in the model. It has priority over all settings, and the name in the database stays the same:

```text
model orders
materialization view
grain order_id
...
```

`sqpt check` shows how each model is saved, and marks those that are set in the model.

A misspelled setting, or a directory that does not exist, is an error.

## Environments

The queries are the same in every environment, so what you test in development is what runs in production. Only the places of the tables can differ:

- **The connection**. `run` and `show` use the database that you give with `--database`. On BigQuery, you can run the same output of `build` in different projects, if the datasets have the same names and the names of the tables do not contain a project
- **The schema of the views and tables**, with `schema`. If environments share one database, give each its own
- **The schemas that sources read**, with `source_schemas`. With the settings above, `source src_orders from shop.orders` reads `shop_dev.orders` in `dev`. Schemas that are not listed stay the same

```sh
sqpt build              # reads shop.orders and creates marts.facts__orders
sqpt build --env dev    # reads shop_dev.orders and creates dev.facts__orders
```

An environment must have a `schema`, so that data for development never replaces the tables in the shared one by accident. The option `--schema` has priority, for example for a schema of your own: `sqpt build --env dev --schema dev_ana`.

A schema can include the database (the project on BigQuery) on both sides, such as `"shop" = "dev-project.shop"`. Write the left side exactly as the sources do. Tables without a schema cannot be changed.

Without `--env`, the `schema` at the top is used, and sources read the tables they name. If there is no `schema` at the top, `build` and `run` require `--env`, so that you cannot forget to choose.

Conditions, calculations and the dialect cannot depend on the environment. To read less data in development, use a schema with a smaller copy of the tables. The proofs hold for any data that matches the `source` declarations, so they are the same for all environments. `run` checks the declarations on the tables that it reads.
