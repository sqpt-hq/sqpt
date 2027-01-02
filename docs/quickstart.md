# Quick start with DuckDB

This guide creates a small database, runs a query that sqpt can prove, and then shows two ways it can fail. It takes about 5 minutes.

You need the `sqpt` command (see [Installation](../README.md#installation)) and the [`duckdb` command](https://duckdb.org/install/). Run everything in an empty directory.

## 1. Create some data

There are three orders. Order 1 was paid in two payments.

```sh
duckdb shop.duckdb "
create table orders (order_id int, customer_id int, amount int);
insert into orders values (1, 1, 100), (2, 1, 50), (3, 2, 70);
create table payments (payment_id int, order_id int, paid int);
insert into payments values (1, 1, 60), (2, 1, 40), (3, 3, 70);
"
```

## 2. A query that succeeds

This file declares the `orders` table and a model that adds up the sales of each customer.

```sh
cat > sales.sqpt <<'END'
source orders from orders (
  order_id    int not null,
  customer_id int not null,
  amount      int not null check (amount >= 0)
)
grain order_id;

model customer_sales
grain customer_id
ensures sum(total) = sum(orders.amount)
as
select customer_id, sum(amount) as total
from orders
group by customer_id;
END
```

- `source` says what you know about a table in the database
- `grain customer_id` promises one row per customer
- `ensures` promises that no sales are lost or counted twice

Run it:

```sh
sqpt run --database shop.duckdb sales.sqpt
```

```text
model customer_sales (view)
  ✓ proven       grain customer_id
  ✓ proven       ensures sum(total) = sum(orders.amount)

contracts: 2 proven (100%), 0 conditional, 0 tested, 0 unproven
models with a contract other than `grain`: 1 of 1
✓ `source` declarations that match the real data: 8 (0.00 s)
creating in shop.duckdb:
  view customer_sales    0.00 s
saved the changes. Total time: 0.04 s

✓ passed: all 2 contracts are proven
```

`✓` marks what is fine and `✗` what is not. `•` marks what depends on a test on the real data, which `run` does and `check` does not. The last line says whether everything passed.

sqpt proved both promises from the SQL alone, checked that the data matches the `source`, and created a view. (It also prints a note about bugs in DuckDB. See [DuckDB bugs](duckdb-bugs.md).)

Look at the result:

```sh
sqpt show --database shop.duckdb customer_sales sales.sqpt
```

```text
customer_sales
  customer_id | total
  ------------+------
  1           | 150
  2           | 70
```

## 3. A query that fails: the total is wrong

Now add the paid amount by joining `payments`. This looks correct, but it has a common mistake.

```sh
cat > sales.sqpt <<'END'
source orders from orders (
  order_id    int not null,
  customer_id int not null,
  amount      int not null check (amount >= 0)
)
grain order_id;

source payments from payments (
  payment_id int not null,
  order_id   int not null,
  paid       int not null
)
grain payment_id;

model customer_sales
grain customer_id
ensures sum(total) = sum(orders.amount)
as
select o.customer_id, sum(o.amount) as total, sum(p.paid) as paid
from orders o
left join payments p on p.order_id = o.order_id
group by o.customer_id;
END
```

```sh
sqpt run --database shop.duckdb sales.sqpt
```

```text
violated: contract `ensures sum(total) = sum(orders.amount)` is false (counterexample found)
  --> sales.sqpt:17:9
   |
17 | ensures sum(total) = sum(orders.amount)
   |         ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   = reason: one row of `orders` (alias o) can match several rows of `payments` (alias p), so its amount is counted more than once (the grain of `payments` is payment_id)

  suggested fix: first group into one row per order_id, and join `payments_by_order_id` instead of `payments`
...
  sum(total) is 2, but sum(orders.amount) is 1
```

An order with two payments is counted twice, so customer 1 would have sales of 250 instead of 150. sqpt found this without reading your data. It did not even open the database, so the view from step 2 is unchanged.

The full output also shows the `JOIN` that causes the problem and a small example of data that breaks the promise.

### Fix it

Follow the suggestion: group the payments into one row per order before joining.

```sh
cat > sales.sqpt <<'END'
source orders from orders (
  order_id    int not null,
  customer_id int not null,
  amount      int not null check (amount >= 0)
)
grain order_id;

source payments from payments (
  payment_id int not null,
  order_id   int not null,
  paid       int not null
)
grain payment_id;

model customer_sales
grain customer_id
ensures sum(total) = sum(orders.amount)
as
with payments_by_order_id
grain order_id
as (
  select order_id, sum(paid) as paid
  from payments
  group by order_id
)
select o.customer_id, sum(o.amount) as total, sum(p.paid) as paid
from orders o
left join payments_by_order_id p on p.order_id = o.order_id
group by o.customer_id;
END
```

```sh
sqpt run --database shop.duckdb sales.sqpt
sqpt show --database shop.duckdb customer_sales sales.sqpt
```

```text
contracts: 3 proven (100%), 0 conditional, 0 tested, 0 unproven
models with a contract other than `grain`: 1 of 1
...
  customer_id | total | paid
  ------------+-------+-----
  1           | 150   | 100
  2           | 70    | 70
```

## 4. Data that fails: a declaration is not true

The proofs rely on the `source` declarations. If someone adds an order with a negative amount, `amount >= 0` is no longer true.

```sh
duckdb shop.duckdb "insert into orders values (4, 2, -30)"
sqpt run --database shop.duckdb sales.sqpt
```

```text
violated: the data in orders does not match the declaration in source orders: `check (amount >= 0)`
...
  order_id | customer_id | amount
  ---------+-------------+-------
  4        | 2           | -30

the database was not changed
```

The SQL is still correct, but the data is not what you declared. Either fix the data, or remove the `check` if negative amounts are valid.

## Next steps

- [Syntax reference](syntax.md): the promises you can write, and everything else that sqpt adds to SQL
- [Editors](editors.md): see errors while you type
- [`examples`](../examples): more models that succeed and fail
