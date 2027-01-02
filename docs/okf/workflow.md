---
type: Playbook
title: Workflow
description: The steps to write a model, check it and correct it, and what not to change without asking.
tags: [sqpl, start]
---

# Steps

1. Find out what one row of each table means, which columns can be NULL, and which values are possible. Ask the user, or read the definition of the table. Write only what you know to be true in the `source`. The proofs assume it
2. Write the contracts of the model **before** the query. They say what the user wants: what one row is, which totals must stay the same, what may be NULL
3. Write the query
4. Run `sqpt check`. It needs no database and changes nothing
5. Correct the query until it passes. See [unproven contracts](unproven.md)
6. Show the user the contracts and every assumption that you added to a `source`. They can check these without reading the query

# A complete file

```sql
source orders from raw.orders (
  order_id    int not null,
  customer_id int not null,
  status      text not null check (status in ('new', 'paid', 'cancelled')),
  amount      int not null check (amount >= 0)
)
grain order_id;

model customer_sales
grain customer_id
ensures total >= 0
ensures sum(total) = sum(orders.amount)
as
select customer_id, sum(amount) as total
from orders
group by customer_id;
```

# Contracts instead of comments

If you would write a comment about what a row is, NULL, possible values or totals, write a contract instead. A comment can be wrong without anyone noticing.

| Comment | Contract |
|---|---|
| `-- one row per customer` | `grain customer_id` |
| `-- cancelled orders have no sales` | `ensures status = 'cancelled' implies sales = 0` |
| `-- includes customers without orders` | `ensures customer_id covers customers` |
| `-- no sales are lost or counted twice` | `ensures sum(total) = sum(orders.amount)` |

Comments are still useful for what a contract cannot say, such as why a rule exists.

# What not to do

The user relies on the contracts, so a check that passes after you weakened them is worse than one that fails. **Ask the user before you do any of these:**

- Remove a contract or make it weaker, for example by adding `is null or`
- Change `ensures` to `tested`, or add `tested ... because` to a grain. The reason after `because` must come from the user or a document, not from you
- Add `not null`, `check`, `references` or a smaller `grain` to a `source` only to make a proof work. If it is not true, `sqpt run` stops, and until then the proof means nothing
- Change what one row of a model represents

- Change what the query calculates only to make a proof work, for example with `greatest(x, 0)` or one more `where`. It changes the numbers, and can hide wrong data

A contract that you cannot prove may be right and the query wrong. Look there first.

**If you cannot ask, leave the check failing**, and tell the user why it fails and what the choices are. A failing check is a useful result. Contracts that you wrote yourself in this task are yours to change, but say what is not proven.

# Commands

| Command | What it does |
|---|---|
| `sqpt check [path]` | Proves the contracts. Use this while you work |
| `sqpt check --strict` | Also fails if there is a `tested` contract |
| `sqpt build` | Writes SQL files. Only if everything is proven |
| `sqpt run --database NAME` | Checks the sources on the real data, and creates the views and tables. It changes the database, so ask first |
| `sqpt show --database NAME model` | Shows the result of a model. Changes nothing |

Give all files that refer to each other to the same command. In a project, which has a `sqpt.toml`, run the commands without a path.

| Exit code of `check` | Meaning | What to do |
|---|---|---|
| 0 | All contracts are proven, or checked by a test | Read the warnings too |
| 1 | A contract is unproven, or a `cast` or `not in` may fail | See [unproven contracts](unproven.md) |
| 2 | Another error, such as syntax or types | Read the lines that start with `=` under the error. They often say what to write |

| Result of a contract | Meaning |
|---|---|
| `proven` | Holds for any data that matches the sources |
| `conditional` | Proven, but with the help of a `tested` contract |
| `tested` | Not proven. `sqpt run` checks it on the real data |
| `unproven` | sqpt writes no SQL |
