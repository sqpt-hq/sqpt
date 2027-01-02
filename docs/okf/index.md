---
okf_version: "0.3"
title: SQPL for AI agents
description: How to write SQPL, the SQL with contracts that the sqpt command proves. Read it before you write or change a .sqpl or .sqpt file.
license: Apache-2.0
---

SQPL looks like SQL, but it is a language of its own: it has contracts, and it leaves out parts of SQL. Do not guess from other databases. Read the workflow and the differences first, and the other pages when you need them.

# Start here

* [Workflow](workflow.md) - The steps to write a model, check it and correct it, and what not to change without asking.
* [Differences from SQL](differences.md) - What ordinary SQL has and SQPL does not, what to write instead, and all functions.

# Reference

* [Definitions](definitions.md) - How to write source, model, with and function, and how files refer to each other.
* [Contracts](contracts.md) - Every kind of contract, what it means for NULL, and which one to choose.
* [Dates and times](dates.md) - Types, time zones, days and months, and how to select yesterday or last month.

# Solve a problem

* [Unproven contracts](unproven.md) - What to do when sqpt check says that a contract is unproven.
* [Patterns](patterns.md) - Complete models for common tasks, such as joins without double counting, the latest row and running totals.
