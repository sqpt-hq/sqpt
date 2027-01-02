---
type: Reference
title: Patterns
description: Complete models for common tasks, such as joins without double counting, the latest row and running totals.
tags: [sqpl, examples]
---

All examples use these sources:

```sql
source customers from raw.customers (
  customer_id int not null,
  region      text not null
)
grain customer_id;

source orders from raw.orders (
  order_id    int not null,
  customer_id int not null references customers,
  ordered_on  date not null,
  amount      int not null check (amount >= 0)
)
grain order_id;

source payments from raw.payments (
  payment_id int not null,
  order_id   int not null references orders,
  paid       int not null check (paid >= 0)
)
grain payment_id;
```

# Join a table with several rows per key

An order has several payments. Joining them directly repeats the amount of the order. Work in steps, and write each total where it can be proven:

1. Group the payments into one row per order. Here, the total is the same as in `payments`
2. Join the result to the orders, with `coalesce(..., 0)` for orders without payments. **Do not write `sum(paid) = sum(payments.paid)` here.** It is false if there are no payments at all: `sum` over no rows is NULL, but the model has 0. The contracts of step 1 are enough: its total is right, and `order_id references orders` says that each payment finds its order
3. If you group further, compare the totals with step 2

```sql
model order_payments
grain order_id
ensures order_id references orders
ensures paid >= 0
ensures sum(amount) = sum(orders.amount)
as
with paid_by_order
grain order_id
ensures paid >= 0
ensures order_id references orders
ensures sum(paid) = sum(payments.paid)
as (
  select order_id, sum(paid) as paid
  from payments
  group by order_id
)
select o.order_id, o.amount, coalesce(p.paid, 0) as paid
from orders o
left join paid_by_order p on p.order_id = o.order_id;
```

This is step 3. It reads the model above, but all three steps can also be in one `with`:

```sql
model customer_payments
grain customer_id
ensures sum(amount) = sum(order_payments.amount)
ensures sum(paid) = sum(order_payments.paid)
as
select o.customer_id, sum(p.amount) as amount, sum(p.paid) as paid
from order_payments p
join orders o on o.order_id = p.order_id
group by o.customer_id;
```

# Add a column of another table

`references customers` in the source says that every order has a customer, so `join` loses no order.

```sql
model region_sales
grain region
ensures sum(total) = sum(orders.amount)
as
select c.region, sum(o.amount) as total
from orders o
join customers c on c.customer_id = o.customer_id
group by c.region;
```

# Keep the latest row

Add a unique column at the end of `order by`. Otherwise, it is not defined which of two rows with the same date is kept, and sqpt warns you.

```sql
model latest_orders
grain customer_id
as
select customer_id, order_id, ordered_on, amount
from orders
qualify row_number() over (partition by customer_id order by ordered_on desc, order_id desc) = 1;
```

# Running total, share and previous row

```sql
model order_history
grain order_id
ensures total_so_far >= amount
ensures share is null or share between 0 and 1
as
select
  order_id,
  amount,
  sum(amount) over (partition by customer_id order by ordered_on, order_id) as total_so_far,
  amount / nullif(sum(amount) over (partition by customer_id), 0) as share,
  lag(amount) over (partition by customer_id order by ordered_on, order_id) as previous_amount
from orders;
```

# Rows with or without a match

`exists` never repeats a row. A join can.

```sql
model customers_with_orders
grain customer_id
as
select customer_id
from customers c
where exists (select 1 from orders o where o.customer_id = c.customer_id);

model customers_without_orders
grain customer_id
as
select customer_id
from customers c
where not exists (select 1 from orders o where o.customer_id = c.customer_id);
```

# Combine the rows of two tables

A column with a different constant in each `select` proves that the rows cannot overlap.

```sql
source store_orders from raw.store_orders (
  order_id int not null,
  amount   int not null check (amount >= 0)
)
grain order_id;

model all_orders
grain channel, order_id
ensures channel in ('online', 'store')
ensures amount >= 0
as
select 'online' as channel, order_id, customer_id, amount from orders
union all
select 'store' as channel, order_id, null as customer_id, amount from store_orders;
```

# Keep all rows of two tables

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
ensures day covers shop_days
ensures day covers web_days
ensures total >= 0
as
select day, coalesce(s.amount, 0) + coalesce(w.amount, 0) as total
from shop_days s
full join web_days w using (day);
```

For more kinds of SQL, such as `except` and `intersect`, see the [full reference](../syntax.md).
