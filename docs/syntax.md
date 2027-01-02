# SQPL reference

SQPL (Structured Query and Proof Language) is SQL with a few additions, mainly contracts. sqpt proves the contracts and turns SQPL into ordinary SQL. This page describes the additions. The rest is ordinary `select` statements, with the limits listed in [SQL that is not supported](#sql-that-is-not-supported).

| Syntax | What it is for |
|---|---|
| [`source`](#source) | Declare a table in the database and what you know about it |
| [`source ... from 'file.csv'`](#a-source-in-a-csv-file) | Keep a small table, such as a list of foods, in a file next to your SQL |
| [`model`](#model) | Name a query and its contracts. Creates a view |
| [`materialization`](#materialization) | Choose whether a model is saved as a view or a table |
| [`grain`](#grain) | Say what one row represents |
| [`ensures`](#ensures) | A contract that must be proven |
| [`implies`](#implies) | A contract for some of the rows |
| [`references`](#references) | Every value of a column is also in another table |
| [`covers`](#covers) | A column has every value of a column in another table |
| [`ensures all`](#ensures-all) | The query uses exactly the rows that it should, such as all orders of yesterday |
| [`tested ... because`](#tested) | A contract that is checked on the real data instead of proven |
| [Contracts in `with`](#contracts-in-with) | Contracts on intermediate results |
| [`function`](#function) | Name a calculation, with its own contracts |
| [`description`](#description) | Explain a table or column to people. Shown by [`sqpt docs`](documentation.md) |
| [`cast`, `try_cast`](#converting-types-cast) | Convert a type, with proof that no value is lost |
| [`qualify`](#keeping-only-the-latest-row) | Keep one row per key, such as the latest order |
| [`sum() over`, `lag`, `rank`](#using-values-of-other-rows-over) | Running totals, shares, and the previous row |
| [`exists`, `in (select ...)`](#keeping-rows-with-a-match-exists-in) | Keep rows with or without a match in another table |
| [`union all`](#combining-tables-union-all), [`except`, `intersect`](#comparing-tables-except-intersect) | Combine or compare the rows of two queries |
| [`full join`](#keeping-all-rows-of-two-tables-full-join) | Keep all rows of two tables |
| [`string_agg`](#joining-texts-of-several-rows-string_agg) | Put the texts of a group into one |
| [`at time zone`, `today`, `start_of_day`, `date_trunc`](#dates-and-times) | Say which time zone decides the date, select days, and group by month or week |

In the patterns below, `[ ]` marks an optional part and `...` marks a part that can be repeated.

## Files

- The name of a file ends with `.sqpl` or `.sqpt`. Both mean the same, so if another tool uses one of them, choose the other. sqpt reads the files with either one, unless the [settings of a project](projects.md#settings) say which
- A file contains any number of `source`, `model` and `function` definitions, each ending with `;`
- The order does not matter, and a definition can refer to those in other files. All the files that you pass to one command are read together, so each name must be unique among them. In a [project](projects.md), each directory has its own names, and `../raw/orders` refers to another directory
- sqpt creates the models in the order that their references need. Circular references are an error
- Names are not case-sensitive. Quoted names such as `"Order"` are not supported
- Comments are `-- to the end of the line` or `/* ... */`

## `source`

```text
source name from [[database.]schema.]table (
  column type [not null] [check (condition)] [references source [(column)]],
  ...
)
grain column, ...;
```

Declares a table that already exists in the database. Models refer to it by `name`.

```sql
source orders from raw.orders (
  order_id     int not null,
  customer_id  int not null,
  status       text not null check (status in ('new', 'paid', 'cancelled')),
  amount       int not null check (amount >= 0),
  discount     int check (discount >= 0),
  cancelled_at date
)
grain order_id;
```

- The proofs assume that these declarations are true. `sqpt run` checks them on the real data, and so do the files that `sqpt build` writes to `tests/`
- List only the columns that you use
- The types are `int`, `decimal`, `text`, `date`, `timestamp`, `timestamptz` and `bool`. You can add the number of digits to `decimal` in a source: see [Digits of decimals](#digits-of-decimals). See [Dates and times](#dates-and-times) for the difference between the two timestamps
- `check` has the same meaning as in a database: NULL passes. Add `not null` if NULL is not allowed. The condition can use other columns of the same row, and functions
- `check` can also state a rule across columns. For "A implies B", write `not A or B`, such as `check (status <> 'cancelled' or amount is null)`. The proofs use both parts
- `grain` is required. If you do not know what one row represents, write `grain unknown`. Many contracts then cannot be proven

### Digits of decimals

`decimal(12, 2)` declares that a column has at most 12 digits, of which at most 2 are decimal places. It is optional. Without it, sqpt assumes at most 9 decimal places in DuckDB, and `sqpt run` stops if the column has a type with more.

```sql
source price_history from raw.price_history (
  price_id int not null,
  price    decimal(12, 2) not null,
  rate     decimal(6, 4)
)
grain price_id;
```

This matters in DuckDB, where every decimal has room for 38 digits. When `coalesce`, `case`, `greatest`, `least` or `union` combines a sum with a number that has more decimal places, DuckDB would drop decimal places without an error. sqpt converts the values first, so that they stay exact:

- A number that is too large for the converted type is an error in the database, not a wrong result
- Without declared digits, some columns have more zeros at the end than needed, such as `1.250000000`. Declare the digits to avoid that
- If more than 18 decimal places would be needed, sqpt reports an error. Declare the digits, or use `round` first

The digits can be declared only in a source. Elsewhere, write just `decimal`.

### A source in a CSV file

A small table that people edit by hand, such as food codes, tax rates or a list that groups other values, can be a CSV file next to your SQL. Write the path of the file in quotes instead of the name of a table.

```sql
source foods from 'foods.csv' (
  code     text not null,
  name     text not null,
  tax_rate decimal not null check (tax_rate between 0 and 1)
)
grain code;
```

```csv
code,name,tax_rate
RI,Rice,0.08
TE,"Tea, green",0.08
```

`sqpt check` compares the file with the declaration without a database, and shows the line of each problem:

```text
error: more than one row has code = 'RI'
 --> foods.csv:4:1
  |
4 | RI,Rice,0.10
  | ^^
  = the grain is `code`, and the first of these rows is on line 2
```

`sqpt run` creates the table again each time, before the models. It gets a [name](projects.md#names-in-the-database) like a model. `sqpt show` uses the values without creating the table. `sqpt build` writes the values into the SQL.

- The path starts at the directory of the SQPL file. The CSV file must be in the same project, or, without a project, in that directory or below it
- The file follows [RFC 4180](https://www.rfc-editor.org/rfc/rfc4180): values are separated with commas, and a value that contains a comma, a line break or a `"` is in quotes, with each `"` in it written twice. Lines can end with LF or CRLF. The encoding is UTF-8
- The first line has the names of the columns, in any order. Columns that are not declared are ignored
- **An empty field is NULL, and `""` is an empty text.** Programs such as Excel do not keep this difference when they save a file. Add `not null` to notice it
- Spaces are a part of the value
- Numbers and dates have the same form as in [`cast`](#converting-types-cast), such as `1200.5` and `2024-01-31`. A `bool` is `true` or `false`, in upper or lower case. `timestamp` and `timestamptz` are not supported yet
- A file can have up to 10,000 rows and 1 MB. Load larger data into the database with another tool
- The proofs use only the declaration, not the values, so a new row cannot break the proof of a model. To use the possible values in a proof, write them in a `check`, such as `check (code in ('RI', 'TE'))`
- A `check` that depends on the current date, or changes the case of letters outside ASCII, can only be decided by the database. `sqpt check` shows a warning, and `sqpt run` checks it
- If you remove the source, the table stays until you drop it

## `model`

```text
model name
[materialization view | table]
contracts
as
query;
```

Names a query. Each model becomes a view, and other models can read it by name.

```sql
model customer_sales
grain customer_id
ensures customer_id is not null
ensures total >= 0
ensures sum(total) = sum(orders.amount)
as
select customer_id, sum(amount) as total
from orders
group by customer_id;
```

The contracts are `grain`, `ensures` and `tested`, in any order. `grain` is required, and the others are optional. A contract refers to the columns of the result, not to the columns of the tables that the query reads.

If any contract is unproven, sqpt writes no SQL and does not touch the database.

## `materialization`

Chooses how a model is saved: `materialization table` or `materialization view`. A table can help with a slow aggregate, for example. Write it right after the name, before the contracts. Without it, the model is a view, or what the [settings of the project](projects.md#settings) say for its directory.

```sql
model status_sales
materialization table
grain status
ensures sum(total) = sum(orders.amount)
as
select status, sum(amount) as total
from orders
group by status;
```

- `materialization` in a model has priority over the settings of the project
- The whole table is rebuilt each time you run `sqpt run` or the output of `build`. Updating only new rows is not supported
- Until then, the table keeps the old data. A contract that compares totals with another table, such as `sum(total) = sum(orders.amount)`, holds for the data at the time of the run
- The proofs are the same as for a view, and other models can use the table in the same way

Example: `sqpt check examples/table`

## `grain`

```text
grain column, ...
grain column, ... tested because 'reason'
```

Says that there is only one row for each combination of these columns. `grain customer_id` means one row per customer.

- It is required for every `source`, `model` and query in `with`. If you leave it out, the error message lists the grains that can be proven
- In a model, the columns must be in its result
- The second form checks the grain on the real data instead of proving it. See [`tested`](#tested). A `source` cannot use it, because its declarations are always checked

### When the grain is not what you declared

If a grain cannot be proven, sqpt shows what one output row really represents, which `JOIN` multiplied the rows, and how to fix it. For contracts on totals, it also shows the `JOIN` that multiplies rows.
A fix is suggested only after sqpt has confirmed that it stops the rows from multiplying. sqpt never rewrites your SQL.

Example: `sqpt check examples/grain`

## `ensures`

```text
ensures condition
ensures condition implies condition
```

A contract that sqpt must prove. The condition can be any condition on the columns of one row, or one of the forms for whole tables below. These are examples of what can be proven:

| Form | Example |
|---|---|
| Not NULL | `total is not null` |
| Always NULL, usually after [`implies`](#implies) | `discount is null` |
| Compare a column with a number | `total >= 0`, `amount between 1 and 10`, `quantity <> 0` |
| Compare columns with each other | `paid <= total`. See [Comparing columns](#comparing-columns) |
| Parts add up to the whole | `paid + unpaid = total` |
| One of a list of values | `label in ('active', 'cancelled')` |
| Equal to a text, date or bool value, or not | `label = 'active'`, `label <> 'cancelled'` |
| A comparison or list above, or NULL | `total is null or total >= 0` |
| The total is the same as in another table | `sum(total) = sum(orders.amount)` |
| Compare a date or time with a fixed one | `day = today('Asia/Tokyo') - 1` |
| All rows of a table that match a condition are used | `all orders where status = 'active'`. See [`ensures all`](#ensures-all) |
| Every value is also in another table | `customer_id references dim_customers`. See [`references`](#references) |
| No value of another table is missing | `customer_id covers dim_customers`. See [`covers`](#covers) |

```sql
model order_labels
grain order_id
ensures label in ('active', 'cancelled')
ensures amount >= 0 and amount is not null
ensures discount is null or discount >= 0
as
select
  order_id,
  amount,
  discount,
  case when status = 'cancelled' then 'cancelled' else 'active' end as label
from orders;
```

- You can join forms with `and`. This is the same as writing separate contracts
- If a contract is true but sqpt cannot prove it, use [`tested`](#tested)
- For totals, the left side is a column of the result, and the right side is `table.column`, where `table` is a source, a model, or a query in the same `with`. No other aggregate can be used in a contract
- Possible values for `in` come from `check (column in (...))` in a `source`, integer ranges, and the contracts of upstream models

### Comparing columns

sqpt follows how each column is calculated, and uses the `check` conditions of the sources, the conditions of the query, and the contracts of upstream models.

```sql
source card_payments from raw.card_payments (
  payment_id  int not null,
  customer_id int not null,
  status      text not null,
  amount      decimal not null check (amount >= 0),
  paid_on     date not null
)
grain payment_id;

model payment_totals
grain customer_id
ensures paid <= total
ensures paid + unpaid = total
ensures paid_count <= payment_count
ensures paid_rate between 0 and 1
ensures first_day <= last_day
as
select
  customer_id,
  sum(amount) as total,
  sum(case when status = 'paid' then amount else 0 end) as paid,
  sum(case when status = 'paid' then 0 else amount end) as unpaid,
  count(*) as payment_count,
  sum(case when status = 'paid' then 1 else 0 end) as paid_count,
  sum(case when status = 'paid' then 1 else 0 end) / count(*) as paid_rate,
  min(paid_on) as first_day,
  max(paid_on) as last_day
from card_payments
group by customer_id;
```

- `paid <= total` needs `check (amount >= 0)`. If an amount could be negative, the part could be larger than the whole
- An amount after a discount can be compared with the full price: `price * (1 - rate) <= price` needs `check (price >= 0)` and `check (rate between 0 and 1)`
- `paid + unpaid = total` shows that no row is left out or counted twice. If the two `case` expressions compared `status` with `'paid'` and `'open'`, a third status would break it
- The result of a division or `avg` is a floating-point value. Because of rounding errors, sqpt proves only the bounds 0, 1 and -1 for it. The divisor must be known not to be 0, for example `having sum(amount) > 0`

### NULL in contracts

A condition in a contract means "there is a value, and it satisfies the condition". NULL means "not set" and is different from `0`.

| Contract | Rows with NULL |
|---|---|
| `ensures total >= 0` | Violation |
| `ensures total is null or total >= 0` | Pass ("not set" is allowed) |
| `ensures status = 'cancelled' implies amount = 0` | Violation if `amount` is NULL. Rows where `status` is NULL are not checked |

This is different from `check` in a `source`, where NULL passes.

### Saying what "no value" is

"A cancelled order has no sales" can mean `0`, an empty text or NULL in the data. A contract says which one, so that nobody has to look at the data to find out.

| What the data contains | Contract |
|---|---|
| `0` | `ensures status = 'cancelled' implies sales = 0` |
| An empty text | `ensures status = 'cancelled' implies label = ''` |
| NULL | `ensures status = 'cancelled' implies sales is null` |

The same rule about a table in the database is a `check` in its `source`. `sqpt run` then finds the rows that do not follow it.

```sql
source refunds from raw.refunds (
  refund_id   int not null,
  state       text not null check (state in ('open', 'paid')),
  paid_amount int check (state <> 'open' or paid_amount is null)
)
grain refund_id;

model refund_amounts
grain refund_id
ensures state = 'open' implies paid_amount is null
as
select refund_id, state, paid_amount
from refunds;
```

## `implies`

`A implies B` means that B must hold in the rows where A is true. Other rows are not checked.

```sql
model net_sales
grain order_id
ensures status = 'cancelled' implies net = 0
ensures status <> 'cancelled' implies net >= 0
as
select
  order_id,
  status,
  case when status = 'cancelled' then 0 else amount end as net
from orders;
```

- A can be any condition on the columns of the result. B can be any condition on single rows
- `implies` cannot be chained. Write separate contracts
- It is proven by following the branches of `case` and `coalesce`

Example: `sqpt check examples/cancel`, which contains a mistake

## `references`

```text
column type references source [(column)]        -- in a source
ensures column references table [(column)]      -- in a model or a query in `with`
```

Says that every value of the column is also in a column of another table, like a foreign key. This is useful in a star schema, where a fact table is joined with its dimensions: without it, a fact whose dimension row is missing disappears in a `join`, and the totals change.

```sql
source products from raw.products (
  product_id int not null,
  category   text not null
)
grain product_id;

source sales from raw.sales (
  sale_id    int not null,
  product_id int not null references products,
  quantity   int not null
)
grain sale_id;

model dim_products
grain product_id
as
select product_id, category
from products;

model fact_sales
grain sale_id
ensures product_id references dim_products
as
select sale_id, product_id, quantity
from sales;

model category_sales
grain category
ensures sum(total) = sum(fact_sales.quantity)
as
select p.category, sum(s.quantity) as total
from fact_sales s
join dim_products p on p.product_id = s.product_id
group by p.category;
```

- If you leave out the column, it is the `grain` of the other table, which must then be a single column
- NULL is not checked. Add `not null` if every row must have a match
- In a `source`, the other table must be a `source` too. `sqpt run` checks it on the real data, which reads the column in both tables. If both are [CSV files](#a-source-in-a-csv-file), `sqpt check` compares them
- In a model, sqpt proves it from the `references` of the sources, if the other table has not lost any rows, for example in a `where`. If it cannot be proven, use [`tested`](#tested)
- `references` with several columns, and `implies` with `references`, are not supported

It is used in proofs when the `on` of a join only compares the two columns with `=`, and the column is not NULL:

| Join | What sqpt knows |
|---|---|
| `join` | No row is lost. If the other column is the grain, no row is repeated either, so totals stay the same |
| `left join` | Every row has a match, so columns that are `not null` in the other table are not NULL in the result |

Example: `sqpt check examples/star`

## `covers`

```text
ensures column covers table [(column)]
```

Says that every value of a column in another table is also in this column. It is the opposite direction of [`references`](#references), and finds customers, days or products that are missing from the result.

```sql
source shoppers from raw.shoppers (
  shopper_id int not null
)
grain shopper_id;

source shop_visits from raw.shop_visits (
  visit_id   int not null,
  shopper_id int not null references shoppers
)
grain visit_id;

model shopper_visits
grain shopper_id
ensures shopper_id covers shoppers
as
select s.shopper_id, count(v.visit_id) as visits
from shoppers s
left join shop_visits v on v.shopper_id = s.shopper_id
group by s.shopper_id;
```

With `join` instead of `left join`, shoppers without a visit would be missing, and sqpt would not accept the contract.

- If you leave out the column, it is the `grain` of the other table, which must then be a single column
- NULL in the other table is not checked
- It can be proven for a column of the first table in FROM, if no row of that table is removed. In a `union`, one of the SELECTs must have all values
- Unlike [`ensures all`](#ensures-all), it allows a row to be used more than once
- `implies` with `covers` is not supported

## `ensures all`

```text
ensures all table
ensures all table where condition
```

The query uses every row of `table` where the condition is true, each exactly once, and no other rows. This finds a period that is off by one day, and a condition or join that removes rows by accident.

```sql
function order_date(t timestamptz) returns date
as cast(t at time zone 'Asia/Tokyo' as date);

source shop_orders from raw.shop_orders (
  order_id   int not null,
  ordered_at timestamptz not null,
  amount     decimal not null
)
grain order_id;

model yesterday_orders
grain order_id
ensures all shop_orders where order_date(ordered_at) = today('Asia/Tokyo') - 1
as
select order_id, ordered_at, amount
from shop_orders
where ordered_at >= start_of_day(today('Asia/Tokyo') - 1, 'Asia/Tokyo')
  and ordered_at <  start_of_day(today('Asia/Tokyo'), 'Asia/Tokyo');
```

For last month, compare the month:

```sql
model last_month_orders
grain order_id
ensures all shop_orders
  where date_trunc('month', order_date(ordered_at)) = date_trunc('month', today('Asia/Tokyo')) - interval '1 month'
as
select order_id, ordered_at, amount
from shop_orders
where ordered_at >= start_of_day(date_trunc('month', today('Asia/Tokyo')) - interval '1 month', 'Asia/Tokyo')
  and ordered_at <  start_of_day(date_trunc('month', today('Asia/Tokyo')), 'Asia/Tokyo');
```

The contract says what is wanted, and the query says how to get it. The two can be written differently, as above. These mistakes are reported:

- `<=` instead of `<`, which also uses an order at exactly 0:00 today
- `between` with `23:59:59` as the end, which misses an order at 23:59:59.5
- `order_date(ordered_at) <= today('Asia/Tokyo')` as the end of this month, which misses orders with a later date
- `'UTC'` instead of `'Asia/Tokyo'` in one of the places
- One more condition such as `amount > 0`, or an inner join that can remove orders

Some limits:

- `table` must be the first table in `from`. The condition uses only its columns
- With `group by` or `distinct`, the contract is about the rows before grouping
- It cannot be used with `having` or a `union`. Write it on a query in `with` instead
- It says nothing about whether the data has arrived. If some orders of yesterday are not in the table yet, the contract still holds

## `tested`

```text
tested condition because 'reason'
tested condition implies condition because 'reason'
grain column, ... tested because 'reason'
```

Use this when a contract is true but sqpt cannot prove it, for example because it depends on a rule of another system. sqpt does not prove it. `sqpt run` checks it on the real data after creating the models, and undoes everything if it does not hold.

```sql
model discounts
grain order_id
tested discount <= amount because 'the shop system limits discounts to the amount'
as
select order_id, amount, discount
from orders
where discount is not null;
```

- The reason is required
- The condition can be any condition on the columns of one row, including comparisons between columns. It can also be one of the forms for whole tables, such as totals
- It holds only for the data at the time of the check, while a proven contract holds for any data that matches the `source` declarations
- A contract that is proven using a `tested` contract is shown as `conditional`
- If sqpt can prove the contract after all, `sqpt check` and the editor say so and show what to write instead. This is only a note, and does not change the exit code
- `--strict` makes sqpt fail if there is any `tested` contract

## Contracts in `with`

```text
with name
contracts
as (
  select ...
),
...
```

Each query in `with` has contracts too, written between its name and `as`. `grain` is required.

```sql
model customer_paid_sales
grain customer_id
ensures total >= 0
as
with paid_orders
grain order_id
ensures amount >= 0
as (
  select order_id, customer_id, amount
  from orders
  where status = 'paid'
)
select customer_id, sum(amount) as total
from paid_orders
group by customer_id;
```

A later query, or another model, knows some things without a contract: whether a column can be NULL, its range and possible values, references and totals. So `total >= 0` above would also be proven without `ensures amount >= 0`. It knows a rule between columns, such as `paid <= total` or one with `implies`, only if it is a contract here.

If a contract cannot be proven because one is missing in a `with` query or in another model, sqpt shows which one to add and where. It tries this first, so the suggestion is known to work.

## `function`

```text
function name(parameter type, ...) returns type
[contracts]
as
expression;
```

Names a calculation that you use in several places.

```sql
function net_amount(amount int, cancelled_at date) returns int
ensures cancelled_at is not null implies result = 0
as
case when cancelled_at is not null then 0 else amount end;

model order_net_amounts
grain order_id
ensures net >= 0
as
select order_id, net_amount(amount, cancelled_at) as net
from orders;
```

- In its contracts, `result` is the result of the function. You can also use the parameters
- The contract is proven where the function is defined, for all arguments including NULL. Parameters cannot have `not null` or `check`, so write `ensures condition implies result ...` instead
- Where the function is used, its expression is expanded before proving. sqpt can therefore also prove properties that the function's contract does not mention, such as `net >= 0` above
- The expression is expanded in the output SQL too, so no function is created in the database
- A function calculates a single value. `select`, aggregates, recursion, `grain` and `tested` are not allowed
- `float`, the type of divisions and `avg`, can be used here in addition to the types of a `source`

Example: `sqpt check examples/function`

## `description`

```text
column type description 'text'     -- for a column in a source
description 'text'                 -- for the source, model or function itself
description column 'text'          -- for a column of the result, a parameter, or `result`
```

Explains a definition to people who use the data. The proofs do not use it. [`sqpt docs`](documentation.md) puts the descriptions on a website, together with what is proven, and the editor shows them when you point at a name.

```sql
source shops from raw.shops (
  shop_id int not null description 'Number on the sign of the shop',
  region  text not null description 'Sales region'
)
description 'Shops that are open or were open before'
grain shop_id;

model shop_counts
description 'Number of shops in each region'
description shops 'Includes shops that have closed'
grain region
as
select region, count(*) as shops
from shops
group by region;
```

- In a model, function or query in `with`, write it between the name and `as`, in any order with the contracts. In a source, write it after the columns
- A column that is passed on without a calculation, such as `region` above, keeps its description. Write it again only if the meaning changes
- `description` is still available as the name of a column

## SQL with special rules

These are written as in ordinary SQL, but sqpt treats them in a special way.

### Gaps in `case`

If a `case` has no `else` and some rows may match none of its conditions, sqpt warns you even when there is no contract. The exit code does not change. Write `else null` if you want NULL. A `case` with a fallback such as `else 'other'` is not treated as having a gap. There is also no warning if an aggregate contains a `case` with one condition, such as `count(case when status = 'paid' then 1 end)`, because this only chooses the rows to count.

Example: `sqpt check examples/status`

### Converting types (`cast`)

`cast(x as type)` and `try_cast(x as type)` convert a value. They differ when a text cannot be converted:

| | A text that cannot be converted |
|---|---|
| `try_cast` | Gives NULL |
| `cast` | Must not exist. If sqpt cannot prove that every text can be converted, it reports an error and writes no SQL |

Usually only the person who writes the query knows that a text column always contains numbers. Say it in the `check` of the `source`. `sqpt run` then checks it on the real data, and the proofs can use it:

```sql
source payments from raw.payments (
  payment_id text not null check (try_cast(payment_id as int) is not null),
  paid_on    text check (paid_on is null or try_cast(paid_on as date) is not null),
  fee        text
)
grain payment_id;

model payment_dates
grain payment_id tested because 'the payment system writes numbers without leading zeros'
ensures payment_id is not null
as
select
  cast(payment_id as int) as payment_id,
  cast(paid_on as date) as paid_on,
  try_cast(fee as decimal) as fee
from payments;
```

- In a `check`, always write `is not null`. `check (try_cast(payment_id as int) > 0)` is not enough, because the condition is NULL for a text that cannot be converted, and NULL passes
- `cast` also takes into account the possible values from `check (column in (...))`, the conditions of `where` and `case` before it, and the contracts of upstream models. For `where`, only the conditions to its left count
- NULL stays NULL, which is not a failure
- A `cast` in a `function` is checked where the function is called
- `check` and contracts can only use `try_cast` to convert a text

These conversions are supported. The accepted texts are the same in every dialect, although the databases differ, and the output SQL checks them before converting:

| From | To | Accepted |
|---|---|---|
| `text` | `int` | `12`, `-12`, `007` (which is 7), with up to 18 digits |
| `text` | `decimal` | The same, and `12.50`, with up to 9 decimal places |
| `text` | `date` | A date that exists, in the form `2026-01-05` |
| `int` | `decimal`, `text` | Everything |
| `date` | `text` | Everything, in the form `2026-01-05` |
| `timestamp` | `date` | Everything. For `timestamptz`, see [Dates and times](#dates-and-times) |

- Spaces, `+5`, `1e3`, `1,000` and `2026/01/05` are not accepted
- `'7'` and `'007'` become the same number, so the grain of a text column cannot be proven after converting it to a number. Use `tested`, as above. In the same way, all times of a day become the same date. The other conversions keep different values different, so their grain can be proven
- `decimal` to `int` or `text`, and conversions to or from `bool`, are not supported. Databases do them in different ways

### Functions and operators

These work as in the database, and the proofs know something about each result:

| | Result | What the proofs know |
|---|---|---|
| `a \|\| b` | The two texts, one after the other. NULL if either is NULL | Not NULL if neither is NULL |
| `lower(a)`, `upper(a)` | The text in lower or upper case | The possible values, if those of `a` are known |
| `trim(a)` | The text without spaces at both ends | The same |
| `substring(a, 1, 3)` | A number of characters from a position. The first character is 1. Without the number, everything from there | The same |
| `a / b` | A floating-point value, also for two `int`s: `7 / 2` is 3.5 in every dialect | See [Comparing columns](#comparing-columns) |
| `nullif(a, b)` | NULL if `a = b`, otherwise `a` | `x / nullif(y, 0)` never divides by 0 |
| `greatest(a, b)`, `least(a, b)` | The largest or smallest value, leaving out NULL | At least, or at most, each argument that is not NULL |
| `abs(a)` | The number without its sign | At least 0 |
| `round(a, 2)` | The number rounded to 2 decimal places, or to a whole number without the 2. `-3` rounds to thousands. Exactly half is rounded away from 0 | The range |
| `a % 10` | The remainder of an `int`. It has the sign of `a` | From 0 to 9, if `a` is not negative |
| `extract(month from a)` | A part of a date or `timestamp`: `year`, `quarter`, `month`, `day`, or `isodow` (1 for Monday to 7 for Sunday) | From 1 to 12, and so on |
| `shipped_on - ordered_on` | The number of days between two dates | At least 0, if `shipped_on >= ordered_on` |

```sql
source shipments from raw.shipments (
  shipment_id int not null,
  country     text not null check (country in ('jp', 'us')),
  ordered_on  date not null,
  shipped_on  date check (shipped_on >= ordered_on),
  items       int not null check (items >= 0),
  weight      decimal not null check (weight >= 0)
)
grain shipment_id;

model shipping_times
grain shipment_id
ensures country in ('JP', 'US')
ensures days is null or days >= 0
ensures ordered_month between 1 and 12
as
select
  shipment_id,
  upper(country) as country,
  shipped_on - ordered_on as days,
  extract(month from ordered_on) as ordered_month,
  round(weight, 1) as weight,
  weight / nullif(items, 0) as weight_per_item
from shipments;
```

These conditions and forms can be used too:

| | Meaning | What the proofs know |
|---|---|---|
| `a like '%@example.com'`, `not like` | `%` is any text, and `_` is one character | `a` is not NULL in the rows that are kept |
| `a ilike 'jp%'` | The same, ignoring upper and lower case. Written as `lower(a) like 'jp%'` in the output | The same |
| `a is distinct from b` | True if they differ. NULL is treated as a value, so the result is never NULL | `a is null or a <> 0`, for `a is distinct from 0` |
| `a is not distinct from b` | The opposite. In a join, NULL matches NULL | A row has at most one match, if `b` is the grain |
| `sum(a) filter (where ...)` | Only the rows where the condition is true. Works with all aggregates, and `count(*)` | The same as for `sum(case when ... then a end)` |
| `join b using (id)` | The same as `on a.id = b.id`. Without a table name, `id` is the column of the first table | The same as for `on` |

```sql
source members from raw.members (
  member_id int not null,
  email     text
)
grain member_id;

source member_payments from raw.member_payments (
  payment_id int not null,
  member_id  int not null references members,
  status     text not null check (status in ('paid', 'refunded')),
  amount     decimal not null check (amount >= 0)
)
grain payment_id;

model company_members
grain member_id
ensures email is not null
ensures paid <= total
as
select
  member_id,
  m.email,
  sum(p.amount) as total,
  coalesce(sum(p.amount) filter (where p.status = 'paid'), 0) as paid
from members m
join member_payments p using (member_id)
where m.email like '%@example.com'
group by member_id, m.email;
```

- A sum is NULL if the `filter` keeps no rows of a group. Use `coalesce(..., 0)` if it should be 0
- To look for `%` or `_` itself, choose a character that makes them ordinary, such as `like '100!%' escape '!'`
- The pattern must be written as a constant, and `ilike` accepts only letters from a to z in it

Where databases give different results, sqpt reports an error instead:

- A pattern with `\` needs `escape`, because `\` is a special character in PostgreSQL but not in DuckDB
- `round` cannot be used for the result of a division or `avg`. These are floating-point values, and 2.5 becomes 2 in PostgreSQL but 3 in DuckDB
- The start and length in `substring`, the places in `round` and the number after `%` must be written as constants. The start is 1 or more
- `extract(dow from ...)` is not supported, because databases count the days of the week in different ways. For a `timestamptz`, add `at time zone` first
- `a || b` needs two texts. Convert a number or a date with `cast(... as text)`

Three things to keep in mind:

- Dividing by 0 is an error in PostgreSQL, but gives infinity in DuckDB. Write `a / nullif(b, 0)` to get NULL in both
- `trim` removes only the ordinary space, not tabs or the wide space of Japanese text. In DuckDB, `trim` in your own SQL also removes the wide space, so sqpt writes `trim(both ' ' from a)`
- PostgreSQL may leave letters such as `É` unchanged in `lower` and `upper`, depending on the settings of the database

### Dates and times

| Type | Meaning | Constant |
|---|---|---|
| `timestamptz` | A point in time, the same everywhere in the world | `timestamptz '2026-01-05 09:00:00+09:00'` |
| `timestamp` | What a clock shows, without saying where | `timestamp '2026-01-05 09:00:00'` |
| `date` | A date | `date '2026-01-05'` |

These are the types of the same name in DuckDB and PostgreSQL. BigQuery and Snowflake are [not supported yet](https://github.com/sqpt-hq/sqpt/issues/32) for the two timestamps.

An order at 20:00 on January 1 in UTC is an order on January 2 in Tokyo. If you convert a `timestamptz` to a date directly, databases use the time zone of the connection, so daily sales would depend on who runs the query. sqpt therefore requires the time zone. A function keeps the rule of your business in one place:

```sql
function business_date(t timestamptz) returns date
as cast(t at time zone 'Asia/Tokyo' as date);

source visits from raw.visits (
  visit_id   int not null,
  visited_at timestamptz not null
)
grain visit_id;

model daily_visits
grain day
as
select business_date(visited_at) as day, count(*) as visits, max(visited_at) as last_visit
from visits
group by business_date(visited_at);
```

- `cast(visited_at as date)` is an error for a `timestamptz`. For a `timestamp`, it is allowed
- `at time zone` turns a `timestamptz` into a `timestamp`. The time zone is `'UTC'`, or an area and a city such as `'America/New_York'`
- A `timestamptz` cannot be compared with a `timestamp` or a `date`. Convert it first
- Constants have up to 6 decimal places in the seconds. The offset, such as `+09:00`, is required for `timestamptz`
- sqpt shows example data that breaks a contract only for `UTC` and a few zones in Asia that have no daylight saving time. The proofs work for all zones
- Not supported: converting to or from text, adding or subtracting hours, and the current time

These functions select days:

| | Result |
|---|---|
| `today('Asia/Tokyo')` | The date today in the time zone |
| `today('Asia/Tokyo') - 1` | A number of days before or after a date. The number must be written as a constant |
| `date_trunc('month', today('Asia/Tokyo')) - interval '1 month'` | A number of months or years before or after the start of a month |
| `start_of_day(date, 'Asia/Tokyo')` | The point in time at which the date starts there, as a `timestamptz` |

- `current_date` is an error, because it depends on the time zone of the connection
- An `interval` can only be added to the first day of a month: a date from `date_trunc` with `'month'`, `'quarter'` or `'year'`, or a constant such as `date '2026-01-01'`. One month before March 31 does not exist, and databases would choose another day. For a quarter, write `interval '3 months'`. For days and weeks, write the number of days. The result is a `date`
- In a view, `today` is the day on which the view is read. A table keeps the day on which it was created, so contracts with `today` on a table are not used to prove contracts of the models that read it
- `start_of_day` also gives the right time on days when clocks change. In `'America/Havana'` and `'Atlantic/Azores'`, midnight happens twice on some days, so it is an error there

To prove that a query uses exactly the rows of a day, see [`ensures all`](#ensures-all).

Tables often store times in UTC in a `timestamp` column. Say so once with `at time zone 'UTC'`, which turns the `timestamp` into a `timestamptz`. For example, `created_at at time zone 'UTC' at time zone 'Asia/Tokyo'` is the time in Tokyo.

- sqpt cannot check that the times are really in UTC
- Only `'UTC'` is possible in this direction. In other time zones, some times happen twice or never when clocks change

`date_trunc` gives the start of the period that contains a date or `timestamp`:

```sql
model monthly_visits
grain month
ensures sum(visits) = sum(daily_visits.visits)
as
select date_trunc('month', day) as month, sum(visits) as visits
from daily_visits
group by month;
```

- `group by` and `having` can use a name from the SELECT, such as `month`, or repeat the calculation. If a table has a column with the same name, they use that column
- The units are `'year'`, `'quarter'`, `'month'` and `'week'`, and for a `timestamp` also `'day'`, `'hour'` and `'minute'`. Weeks start on Monday
- The result has the same type as the input. A date stays a date, although DuckDB and PostgreSQL would return a timestamp
- For a `timestamptz`, add `at time zone` first, because the start of a month depends on the time zone

### Keeping only the latest row

`qualify` keeps rows by their `row_number()`. If it keeps only one number, sqpt can prove a grain such as "one row per customer".

```sql
model latest_orders
grain customer_id
as
select customer_id, order_id, amount
from orders
qualify row_number() over (partition by customer_id order by order_id desc) = 1;
```

- `qualify` can only compare one `row_number()`, `rank()` or `dense_rank()` with a whole number. It can also use the name of a column, as in `row_number() over (...) as n` and `qualify n = 1`
- `rank()` gives the same number to rows with the same order, so `rank() over (...) = 1` can keep several rows per customer
- PostgreSQL has no `qualify`. There, the output uses a SELECT inside a SELECT, which means the same
- You can also number the rows in a `with`, and write `where n = 1` in the next SELECT
- sqpt warns you if the order may have ties, because it is then undefined which row is kept and the result can change between runs. The exit code does not change
- NULLs come last, with `asc` and even with `desc`. Write `nulls first` to put them first. The output SQL always states the position, so that dialects do not differ

Example: `sqpt check examples/latest`

### Using values of other rows (`over`)

A function with `over` calculates a value from several rows without grouping them, so the grain stays the same.

```sql
model order_history
grain order_id
ensures total_so_far >= amount
ensures share is null or share between 0 and 1
ensures previous_amount is null or previous_amount >= 0
as
select
  order_id,
  amount,
  sum(amount) over (partition by customer_id order by order_id) as total_so_far,
  amount / nullif(sum(amount) over (partition by customer_id), 0) as share,
  lag(amount) over (partition by customer_id order by order_id) as previous_amount,
  avg(amount) over (order by order_id rows between 6 preceding and current row) as average_of_7,
  rank() over (order by amount desc) as place
from orders;
```

| Function | Result |
|---|---|
| `sum`, `count`, `min`, `max`, `avg` | Over the whole group. With `order by`, up to the current row |
| The same with `rows between ... and ...` | Over some rows before or after the current one, such as `6 preceding`, `current row`, `1 following` or `unbounded preceding` |
| `lag(x)`, `lead(x)` | The value in the previous or next row. `lag(x, 2)` goes back 2 rows, and `lag(x, 1, 0)` gives 0 if there is no such row |
| `row_number()` | 1, 2, 3 and so on |
| `rank()`, `dense_rank()` | The same number for rows with the same order. After two rows with 1, `rank` continues with 3 and `dense_rank` with 2 |

- They can be part of a calculation, but only in the columns of a SELECT. To filter by the result, calculate it in a `with` first, or use [`qualify`](#keeping-only-the-latest-row)
- They cannot be in the same SELECT as `group by` or an aggregate without `over`. Aggregate in a `with` first
- `where` removes rows before they are calculated, and `qualify` after that
- `lag` and `lead` are NULL in the first or last row. A contract has to allow that, or you can give a value for that case
- `rows between 6 preceding and current row` counts rows, not days. If a day has no row, or several, it is not the last 7 days
- In a running total such as `sum(amount) over (order by ordered_on)`, rows with the same date all get the total that includes that whole date
- As with `row_number()`, sqpt warns you if the order may have ties, for `lag`, `lead` and `rows between`. The other results do not depend on the order of such rows

### Keeping rows with a match (`exists`, `in`)

Unlike a join, `exists` and `in` never repeat a row, so the grain stays the same.

```sql
source customers from raw.customers (customer_id int not null)
grain customer_id;

model customers_with_orders
grain customer_id
ensures customer_id references orders (customer_id)
as
select customer_id
from customers c
where exists (select 1 from orders o where o.customer_id = c.customer_id and o.amount >= 100);

model customers_without_orders
grain customer_id
as
select customer_id
from customers
where customer_id not in (select customer_id from orders where customer_id is not null);
```

- They can only be used in `where`, next to other conditions with `and`. To use the result elsewhere, use a `left join`
- The SELECT inside reads one table, with an optional `where`. Put joins and aggregates into a `with`, and read that
- Inside, a column without a table name belongs to the table inside. A column of the outer SELECT always needs its table name. In many databases, a wrong column name inside can silently mean a column of the outer SELECT, which keeps all rows. Here it is an error
- After `where a in (select b from t)`, sqpt knows that `a` is not NULL and that it `references t (b)`. It also knows the conditions inside
- **`not in` with a NULL removes all rows.** sqpt therefore only accepts `not in` if it can prove that neither side is NULL. Otherwise, add `is not null`, or write `not exists`

### Combining tables (`union all`)

You can combine rows from several tables, such as store orders and online orders.

```sql
source store_orders from raw.store_orders (
  order_id int not null,
  amount   int not null
)
grain order_id;

model all_orders
grain channel, order_id
ensures channel in ('online', 'store')
as
select 'online' as channel, order_id, amount, discount from orders
union all
select 'store' as channel, order_id, amount, null as discount from store_orders;
```

- A grain is proven only when rows from different SELECTs cannot overlap. Add a column with a different constant in each SELECT, or use `where` conditions that keep the values apart
- Contracts on individual rows are proven by checking that they hold in every SELECT
- Columns are matched by position, so different names are an error. This catches columns written in the wrong order
- If only one side has a column, write `null as column_name` on the other side
- `union`, which removes duplicates, is also supported. Contracts on the total of a combined result are not

Example: `sqpt check examples/union`

### Comparing tables (`except`, `intersect`)

`except` gives the rows of the first SELECT that are not in the second, and `intersect` the rows that are in both:

```sql
model customers_to_contact
grain customer_id
ensures customer_id references customers (customer_id)
as
select customer_id from customers
except
select customer_id from orders;
```

- All columns are compared, and NULL counts as the same as NULL. To compare only a key, use [`not exists`](#keeping-rows-with-a-match-exists-in)
- Duplicates are removed, so all columns together are always a grain. `except all` and `intersect all` are not supported
- A contract on `except` is proven from the first SELECT. For `intersect`, it is enough that it holds in one of them
- Columns with results of division or `avg` cannot be compared, because of rounding errors

### Keeping all rows of two tables (`full join`)

A `full join` also keeps the rows of each table that have no match in the other:

```sql
source shop_days from raw.shop_days (
  day    date not null,
  amount int not null check (amount >= 0)
)
grain day;

source web_days from raw.web_days (
  day    date not null,
  amount int not null check (amount >= 0)
)
grain day;

model total_days
grain day
ensures day is not null
ensures day covers shop_days
ensures day covers web_days
ensures sum(shop_amount) = sum(shop_days.amount)
ensures sum(web_amount) = sum(web_days.amount)
ensures total >= 0
as
select
  day,
  s.amount as shop_amount,
  w.amount as web_amount,
  coalesce(s.amount, 0) + coalesce(w.amount, 0) as total
from shop_days s
full join web_days w using (day);
```

- With `using (day)`, `day` is the one that is not NULL. With `on`, write `coalesce(s.day, w.day)`. Using only `s.day` is a common mistake, because it is NULL for the days that are only in `web_days`. Its grain or `not null` cannot be proven then
- `on` can only have `=` between a value of each table, joined with `and`. To leave out rows of one table, use `where` in a `with` first. In `on`, such a condition would keep those rows, without a match
- It has to be the first join of a SELECT. To join three tables this way, join two in a `with`, and then the third
- It cannot be in the same SELECT as `group by`, aggregates, `distinct`, `over` or `qualify`. Do that in the next SELECT

### Joining texts of several rows (`string_agg`)

`string_agg(text, separator order by ...)` puts the texts of a group into one:

```sql
model customer_statuses
grain customer_id
as
select
  customer_id,
  string_agg(distinct status, ', ' order by status) as statuses,
  string_agg(status, ' > ' order by order_id) as history
from orders
group by customer_id;
```

- `order by` is required. Without it, the result can change on each run even if the data is the same. For the same reason, sqpt warns you if rows with the same order can have different texts
- NULL is left out. If there is nothing else, the result is NULL
- Only a text can be used. Convert other types, such as `cast(order_id as text)`
- With `distinct`, the order can only be the text itself
- It cannot be used with `over`

## SQL that is not supported

| Not supported | Write this instead |
|---|---|
| `select *` | The column names |
| A calculated column without a name | `calculation as name` |
| Subqueries except for [`exists` and `in`](#keeping-rows-with-a-match-exists-in), and `with` inside `with` | Another query in the same `with` |
| `schema.table` in `from` | A [`source`](#source), and its name |
| `right join` | `left join`, with the two tables swapped |
| `natural join`, joining with a comma | `join ... on`, or `join ... using`. For every combination of two tables, `cross join` |
| `group by 1`, `group by all` | The column names |
| `order by`, `limit` in a query | For the first 10 rows, `qualify row_number() over (order by amount desc) <= 10`. Otherwise nothing, because the rows of a model have no order |
| `value::date` | `cast(value as date)` |
| `first_value`, `last_value` | For the latest row, [`qualify`](#keeping-only-the-latest-row) |
| `ntile`, `range between`, a named `window` | `rows between`, or no direct replacement |
| `distinct on` | [`row_number()`](#keeping-only-the-latest-row) |
| `concat(a, b)` | `a \|\| b` |
| `except all`, `intersect all` | `except`, `intersect` |
| `with recursive` | No direct replacement |

The available functions are `sum`, `count`, `min`, `max`, `avg`, [`string_agg`](#joining-texts-of-several-rows-string_agg), `coalesce`, `cast`, `try_cast`, `date_trunc`, `today`, `start_of_day`, those with [`over`](#using-values-of-other-rows-over), those in [Functions and operators](#functions-and-operators), and your own.
