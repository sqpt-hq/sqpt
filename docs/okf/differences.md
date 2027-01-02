---
type: Reference
title: Differences from SQL
description: What ordinary SQL has and SQPL does not, what to write instead, and all functions.
tags: [sqpl, syntax, functions]
---

# Not supported

| Do not write | Write this instead |
|---|---|
| `select *` | The names of the columns |
| A calculated column without a name | `amount * 2 as double_amount` |
| A subquery in `from` or `select`, or `with` inside `with` | Another query in the same `with` |
| `from schema.table` | A `source`, and its name |
| `order by` or `limit` at the end of a query | Nothing, because the rows of a model have no order. For the first 10: `qualify row_number() over (order by amount desc, order_id) <= 10` |
| `group by 1`, `group by all` | The names of the columns, or the names in the `select` |
| `right join`, `natural join`, `from a, b` | `left join`, `join ... using (id)`, `join ... on` |
| `value::date` | `cast(value as date)` |
| `current_date`, `now()` | `today('Asia/Tokyo')`. The time zone is required |
| `distinct on`, `first_value`, `last_value` | `qualify row_number() over (...) = 1` |
| `concat(a, b)` | `a \|\| b`, with two texts |
| `ifnull`, `nvl`, `if`, `iff` | `coalesce`, `case` |
| `countif(c)` | `count(*) filter (where c)` |
| `floor`, `ceil` | Only `round` |
| `except all`, `intersect all`, `with recursive`, `range between`, `ntile` | No direct replacement |
| Quoted names such as `"Order"` | Ordinary names |

# Different on purpose

- **`/` always divides exactly**, also for two `int`s: `7 / 2` is 3.5. The result is a floating-point value, and `round(a / b, 2)` is an error
- Divide with `a / nullif(b, 0)`, so that the result is NULL where `b` is 0
- `join` is the same as `inner join`, and `left join` as `left outer join`
- `order by a` is the same as `order by a asc`. NULLs come last, also with `desc`. Write `nulls first` for the opposite
- `not in (select ...)` is accepted only if neither side can be NULL. `not exists` always works
- A cast from `text` is accepted only if it cannot fail. See below
- `cast(t as date)` is an error for a `timestamptz`. See [dates and times](dates.md)
- A `case` without `else` gives a warning if a row can match no condition. Write `else null` if you want NULL
- In `union`, the columns need the same names in the same order

# Casts

`try_cast(x as type)` gives NULL for a text that cannot be converted. `cast(x as type)` needs a proof that every text can be converted, such as this `check`:

```sql
source payments from raw.payments (
  payment_id int not null,
  paid_on    text not null check (try_cast(paid_on as date) is not null),
  fee        text
)
grain payment_id;

model payment_dates
grain payment_id
ensures paid_on is not null
as
select payment_id, cast(paid_on as date) as paid_on, try_cast(fee as decimal) as fee
from payments;
```

Possible: `text` to `int`, `decimal` or `date`. `int` to `decimal` or `text`. `date` to `text`. `timestamp` to `date`. Nothing else, so no `decimal` to `int` or `text`, and nothing with `bool`.

# All functions

| | |
|---|---|
| Aggregates | `sum`, `count`, `min`, `max`, `avg`, `string_agg(text, ', ' order by column)`. Each can have `filter (where ...)` and `distinct` |
| With `over (partition by ... order by ...)` | `sum`, `count`, `min`, `max`, `avg`, `lag`, `lead`, `row_number`, `rank`, `dense_rank`. Also `rows between 6 preceding and current row`, with `following` and `unbounded` |
| NULL | `coalesce`, `nullif` |
| Numbers | `round(a, 2)`, `abs`, `greatest`, `least`, `a % 10` |
| Text | `a \|\| b`, `lower`, `upper`, `trim`, `substring(a, 1, 3)`, `like`, `ilike`, `escape` |
| Dates | `today`, `start_of_day`, `date_trunc`, `extract(month from day)`, `interval`, `at time zone`, `day_a - day_b` |
| Conversion | `cast`, `try_cast` |
| Comparison | `between`, `in`, `is distinct from`, `is not distinct from` |

There are no others. Write a `function` of your own for a calculation that you use several times.

# Where they can be used

- Functions with `over` only in the columns of a `select`, and not together with `group by`. To filter by the result, use `qualify` or the next query in `with`
- `qualify` compares one `row_number()`, `rank()` or `dense_rank()` with a whole number
- `exists (select ...)` and `in (select ...)` only in `where`, joined with `and`. The query inside reads one table. Inside, write the columns of the outer query with the name of their table
- `string_agg` needs `order by`, and only takes texts
- `full join` must be the first join, with only `=` in `on`, and not in the same `select` as `group by`, `distinct`, `over` or `qualify`. `cross join`, `join` and `left join` have no such limits
- The pattern of `like`, the places of `round`, and the start and length of `substring` must be constants

Databases differ in what they support. On BigQuery and Snowflake, some functions here are [not available yet](../dialects.md).
