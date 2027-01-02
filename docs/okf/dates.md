---
type: Reference
title: Dates and times
description: Types, time zones, days and months, and how to select yesterday or last month.
tags: [sqpl, dates]
---

| Type | Meaning | Constant |
|---|---|---|
| `timestamptz` | A point in time | `timestamptz '2026-01-05 09:00:00+09:00'` |
| `timestamp` | What a clock shows, without a place | `timestamp '2026-01-05 09:00:00'` |
| `date` | A date | `date '2026-01-05'` |

**Ask the user which time zone decides the date.** SQPL never takes it from the connection, so you have to write it. Put it into a `function`, so that it is in one place.

```sql
function order_date(t timestamptz) returns date
as cast(t at time zone 'Asia/Tokyo' as date);

source orders from raw.orders (
  order_id   int not null,
  ordered_at timestamptz not null,
  amount     int not null check (amount >= 0)
)
grain order_id;

model daily_sales
grain day
ensures sum(total) = sum(orders.amount)
as
select order_date(ordered_at) as day, sum(amount) as total
from orders
group by day;

model monthly_sales
grain month
ensures sum(total) = sum(daily_sales.total)
as
select date_trunc('month', day) as month, sum(total) as total
from daily_sales
group by month;

model yesterday_orders
grain order_id
ensures all orders where order_date(ordered_at) = today('Asia/Tokyo') - 1
as
select order_id, ordered_at, amount
from orders
where ordered_at >= start_of_day(today('Asia/Tokyo') - 1, 'Asia/Tokyo')
  and ordered_at <  start_of_day(today('Asia/Tokyo'), 'Asia/Tokyo');

model last_month_orders
grain order_id
ensures all orders
  where date_trunc('month', order_date(ordered_at)) = date_trunc('month', today('Asia/Tokyo')) - interval '1 month'
as
select order_id, ordered_at, amount
from orders
where ordered_at >= start_of_day(date_trunc('month', today('Asia/Tokyo')) - interval '1 month', 'Asia/Tokyo')
  and ordered_at <  start_of_day(date_trunc('month', today('Asia/Tokyo')), 'Asia/Tokyo');
```

# Rules

- Select a period with `>=` its start and `<` the start of the next one. `between` with `23:59:59` loses rows
- Write the wish with `ensures all`, in terms of the date, and the query in terms of the time. sqpt proves that they are the same
- `day + 1` and `day - 1` are days. The number is a constant. `day_a - day_b` is the number of days between two dates
- Add an `interval` of months or years only to the first day of a month, such as the result of `date_trunc('month', ...)`. For days and weeks, add a number
- `date_trunc` takes `'year'`, `'quarter'`, `'month'` or `'week'`, and for a `timestamp` also `'day'`, `'hour'` or `'minute'`. A week starts on Monday
- `extract` takes `year`, `quarter`, `month`, `day` or `isodow`, where 1 is Monday. There is no `dow`
- If a table has UTC times in a `timestamp` column, write `created_at at time zone 'UTC'` to get a `timestamptz`
- You cannot compare a `timestamptz` with a `date`, add hours, or convert a time to or from `text`
