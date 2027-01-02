---
type: Reference
title: Contracts
description: Every kind of contract, what it means for NULL, and which one to choose.
tags: [sqpl, contracts]
---

# Which one to choose

| What the user wants | Contract |
|---|---|
| One row per customer | `grain customer_id` |
| One row per customer and day | `grain customer_id, day` |
| Always a value | `ensures total is not null` |
| A range | `ensures total >= 0`, `ensures rate between 0 and 1` |
| Some values only | `ensures label in ('active', 'cancelled')` |
| A rule for some rows | `ensures status = 'cancelled' implies net = 0` |
| Compare columns | `ensures paid <= total`, `ensures paid + unpaid = total` |
| No amount is lost or counted twice | `ensures sum(total) = sum(orders.amount)` |
| Every value is also in another table | `ensures customer_id references customers` |
| No customer is missing | `ensures customer_id covers customers` |
| Exactly these rows are used | `ensures all orders where status = 'paid'` |
| True, but it cannot be proven | `tested discount <= amount because 'the shop system limits discounts'` |

A model that changes the number of rows, or adds up amounts, should have more than `grain`. `sum(...) = sum(...)` finds most mistakes with joins.

```sql
source customers from raw.customers (
  customer_id int not null
)
grain customer_id;

source orders from raw.orders (
  order_id    int not null,
  customer_id int not null references customers,
  status      text not null check (status in ('new', 'paid', 'cancelled')),
  amount      int not null check (amount >= 0),
  discount    int
)
grain order_id;

model customer_totals
grain customer_id
ensures customer_id references customers
ensures total >= 0
ensures paid <= total
ensures sum(total) = sum(orders.amount)
as
select
  customer_id,
  sum(amount) as total,
  coalesce(sum(amount) filter (where status = 'paid'), 0) as paid
from orders
group by customer_id;

model customer_order_counts
grain customer_id
ensures customer_id covers customers
as
select c.customer_id, count(o.order_id) as orders
from customers c
left join orders o on o.customer_id = c.customer_id
group by c.customer_id;

model paid_orders
grain order_id
ensures customer_id references customers
ensures all orders where status = 'paid'
ensures discount is null or discount >= 0
tested discount is null or discount <= amount because 'the shop system limits discounts to the amount'
as
select
  order_id,
  customer_id,
  amount,
  case when discount >= 0 then discount else null end as discount
from orders
where status = 'paid';
```

# NULL

**In a contract, a condition means "there is a value, and it satisfies the condition".** This is the opposite of `check` in a source.

| | A row with NULL |
|---|---|
| `check (amount >= 0)` in a source | Passes |
| `ensures amount >= 0` | Violates it |
| `ensures amount is null or amount >= 0` | Passes |
| `ensures a = 1 implies b = 2` | Not checked if `a` is NULL. Violated if `a = 1` and `b` is NULL |
| `references`, `covers` | NULL is not checked |

# Rules

- `ensures` has one condition on the columns of a row, or one of the forms for whole tables. Use several `ensures` for several rules
- The total on the right of `sum(a) = sum(table.column)` is of a source, a model, or a query in the same `with`. No other aggregate can be in a contract
- `sum` over no rows is NULL, not 0. So `sum(total) = sum(orders.amount)` cannot be proven if `total` is `coalesce(..., 0)` after a `left join`. Write it before the join. See [totals after a left join](patterns.md#join-a-table-with-several-rows-per-key)
- `implies` cannot be chained, or used with `references` or `covers`
- `references` and `covers` take one column. Without a column after the table, it is the `grain` of that table
- In `ensures all table where ...`, `table` is the first one in `from`, and the condition uses only its columns. With `group by`, it is about the rows before grouping. It cannot be used with `having` or a `union`
- A `tested` contract needs `because` and a reason. For a grain: `grain a tested because 'reason'`
- The result of a division or `avg` can only be compared with 0, 1 and -1, because of rounding errors
