---
type: Playbook
title: Unproven contracts
description: What to do when sqpt check says that a contract is unproven.
tags: [sqpl, contracts, errors]
---

Read the whole output. Under the contract, `reason:` says why, and `example data that breaks the contract` shows rows for which the query gives a wrong result. Sometimes, `suggested fix:` shows SQL that helps.

# If there is example data

The line starts with `violated:`. The contract is false for data that the sources allow. Ask which of these is true:

1. **The query is wrong.** Correct it. This is the most common case
2. **Such data cannot exist.** Then a declaration in the `source` is missing, such as `not null` or `check`. Ask the user if it is always true
3. **The contract asks for too much.** Ask the user before you change it

# If there is no example data

sqpt could not prove the contract, but does not know that it is false either.

1. If the output says to add a contract to a query in `with` or to another model, add it. This cannot hide a mistake, because the new contract must be proven too
2. Write the calculation in a simpler way, or move a part of it to a query in `with` with its own contracts
3. If it still fails, tell the user. They can decide to use `tested ... because`. sqpt suggests it too, but that is not a reason to use it without asking

# Common reasons

| The output says | What to do |
|---|---|
| One row can match several rows, or rows are multiplied | Group the other table into one row per key in a `with`, and join that. See [patterns](patterns.md) |
| The declared grain does not determine a single row | The same, or the grain has more columns than you wrote |
| A column can be NULL | `coalesce(x, 0)` if NULL means zero. Otherwise, ask whether NULL is allowed |
| It cannot prove that a `cast` never fails | Use `try_cast`, which gives NULL, or say in a `check` of the source that every text can be converted. See [casts](differences.md#casts) |
| The known range is unlimited, for a calculation such as `(a - b) * c` | Calculate `a - b` in a `with` first, with a contract. See [calculations in steps](#calculations-in-steps) |
| No condition of a `case` matches | Add the missing value, or `else` |
| NULL after a `left join` | The row has no match. Use `coalesce`, or `join` if every row has a match, which `references` in the source says |
| A total is different after `join` | Rows without a match are lost. Use `left join`, or declare `references` in the source if that is true |
| The column is not one of the first table in `from`, nor the `sum` of one | The total of `coalesce(x, 0)`, or of a column of a joined table, cannot be proven. Write the contract on the query in `with` that calculates the total, before the join |
| A total is different after `where` | The rows that are left out are missing in the total. Compare with a query in `with` that has the same `where` |

# A total of some rows

This asks for the total of the paid orders only. `sum(total) = sum(orders.amount)` would be false, because `orders` also has other orders. The contract compares with `paid_orders` instead, and `ensures all` proves that `paid_orders` has the right rows.

```sql
source orders from raw.orders (
  order_id    int not null,
  customer_id int not null,
  status      text not null check (status in ('new', 'paid', 'cancelled')),
  amount      int not null check (amount >= 0)
)
grain order_id;

model customer_paid_sales
grain customer_id
ensures sum(total) = sum(paid_orders.amount)
as
with paid_orders
grain order_id
ensures all orders where status = 'paid'
as (
  select order_id, customer_id, amount
  from orders
  where status = 'paid'
)
select customer_id, sum(amount) as total
from paid_orders
group by customer_id;
```

# Calculations in steps

sqpt knows the range of `price - discount` only after it has a name and a contract. `(price - discount) * nights >= 0` cannot be proven in one step, but this can:

```sql
source bookings from raw.bookings (
  booking_id int not null,
  price      int not null check (price >= 0),
  discount   int not null check (discount >= 0 and discount <= price),
  nights     int not null check (nights >= 1)
)
grain booking_id;

model booking_totals
grain booking_id
ensures total >= net_price
as
with net_prices
grain booking_id
ensures net_price >= 0
as (
  select booking_id, price - discount as net_price, nights
  from bookings
)
select booking_id, net_price, net_price * nights as total
from net_prices;
```

It needs `discount <= price` in the source. If you do not know that, ask.
