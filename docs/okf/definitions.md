---
type: Reference
title: Definitions
description: How to write source, model, with and function, and how files refer to each other.
tags: [sqpl, syntax]
---

A file contains any number of definitions in any order. Each ends with `;`. Names are not case-sensitive and cannot be quoted. Comments are `-- text` and `/* text */`.

# source

Declares a table that exists in the database.

```sql
source orders from raw.orders (
  order_id     int not null,
  customer_id  int not null references customers,
  status       text not null check (status in ('new', 'paid', 'cancelled')),
  amount       decimal(12, 2) not null check (amount >= 0),
  cancelled_at date check (status <> 'cancelled' or cancelled_at is not null)
)
grain order_id;

source customers from raw.customers (
  customer_id int not null,
  region      text not null description 'Sales region'
)
description 'People who bought something at least once'
grain customer_id;
```

- List only the columns that you use
- Types: `int`, `decimal`, `text`, `date`, `timestamp`, `timestamptz`, `bool`. Only a source can give the digits, as in `decimal(12, 2)`
- **In a `check`, NULL passes**, as in a database. Add `not null` if NULL is not allowed
- For "if A then B", write `check (not A or B)`. `implies` is only for contracts
- `references customers` means the `grain` of `customers`. For another column, write `references customers (column)`
- `grain` is required, and is how you say that a column, or several together, is unique. If you do not know it, write `grain unknown`, but then little can be proven
- A small table can be a CSV file next to the SQPL file: `source foods from 'foods.csv' (...)`

# model

The parts come in this order: name, `materialization`, contracts, `as`, query.

```sql
model region_sales
materialization table
description 'Sales that were not cancelled'
grain region
ensures total >= 0
as
with valid_orders
grain order_id
ensures status <> 'cancelled'
ensures amount >= 0
as (
  select order_id, customer_id, status, amount
  from orders
  where status <> 'cancelled'
)
select c.region, sum(o.amount) as total
from valid_orders o
join customers c on c.customer_id = o.customer_id
group by c.region;
```

- `grain` is required for each model **and for each query in `with`**. In `with`, the contracts are between the name and `as (`. Separate several queries with a comma, as in SQL
- A later query, or another model, knows about a column without a contract: whether it can be NULL, its range and possible values, references and totals. **It knows a rule between columns, such as `paid <= total` or one with `implies`, only from a contract.** Write the contract where the columns are calculated
- `materialization view` is the default. `table` saves the result, and it is built again on each run
- A contract uses the names of the result, not those of the tables that the query reads

# function

Names a calculation of one value. It is expanded in the output SQL.

```sql
function net_amount(amount decimal, status text) returns decimal
ensures status = 'cancelled' implies result = 0
as
case when status = 'cancelled' then 0 else amount end;

model net_orders
grain order_id
ensures net >= 0
as
select order_id, net_amount(amount, status) as net
from orders;
```

- In a contract, `result` is the value of the function
- Parameters can be NULL, and cannot have `not null` or `check`
- No `select`, aggregates, `grain` or `tested` in a function. Use `float` for the result of a division or `avg`

# Names in other files

Without a `sqpt.toml`, all files that you pass to one command share their names. In a project, each directory has its own names, and you write a path to use those of another directory: `from ../raw/orders`, `references ../raw/customers`, `sum(../raw/orders.amount)`. `/raw/orders` starts at the top directory of the SQL files. Without an alias, the table is then called `orders`.

More: [projects](../projects.md), [CSV files](../syntax.md#a-source-in-a-csv-file), [digits of decimals](../syntax.md#digits-of-decimals)
