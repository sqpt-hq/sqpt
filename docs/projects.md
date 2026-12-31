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
  README.md       empty, for you to fill in
  sqls/
    sources/
    facts/
    dimensions/
```

`init` never overwrites a file. The three directories are only a suggestion: you can rename or remove them, and add others at any depth.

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
| `../sources/orders` | in `sources`, next to this directory |
| `/sources/orders` | in `sources`, from the top directory (`sqls`) |

Paths work wherever a source, model or function is used: in `from` and `join`, `references`, totals such as `sum(../sources/orders.amount)`, and function calls such as `../functions/net(amount)`.

```sql
-- sqls/sources/shop.sqpt
source orders from raw.orders (
  order_id    int not null,
  customer_id int not null references customers,
  amount      int not null
)
grain order_id;

source customers from raw.customers (
  customer_id int not null,
  region      text not null
)
grain customer_id;
```

```sql
-- sqls/dimensions/customers.sqpt
model customers
grain customer_id
as
select customer_id, region
from ../sources/customers;
```

```sql
-- sqls/facts/orders.sqpt
model orders
grain order_id
ensures customer_id references ../dimensions/customers
ensures sum(amount) = sum(../sources/orders.amount)
as
select order_id, customer_id, amount
from ../sources/orders;
```

- The namespace is the directory. The names of the files do not matter
- Without an alias, a table is called by the last part of its path: `orders` for `../sources/orders`. If two tables would have the same name, give one of them an alias
- A path cannot contain spaces. `a / b` is always a division
- Directory names can contain letters, digits and `_`, and are not case-sensitive

## Names in the database

The view or table of a model is named after its whole path, joined with `__`: `sqls/facts/orders.sqpt` above creates `facts__orders`. The directories are always included, so adding a file never changes the name of an existing view.

- If two models would get the same name, sqpt reports an error
- If you move a model to another directory, its name changes, and `run` creates it under the new name. The old view or table stays until you drop it
- A `source` keeps the name of its table in the database

The SQL contains the path of the file as a comment, so that you can go from a query in the history of the database back to the file:

```text
create or replace view facts__orders as
-- sqpt: sqls/facts/orders.sqpt
select
...
```

## Settings

`sqpt.toml` has two settings, and both are optional.

```toml
sqls = "sqls"

[materialization]
"facts" = "table"
"facts/daily" = "view"
```

- **`sqls`**: the directory with the `.sqpt` files. The default is `sqls`. Files outside it are not read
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
