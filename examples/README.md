# Examples

Try `sqpt check examples/ok`. Each directory is an example of its own. Those marked with ✗ contain a mistake on purpose, to show what sqpt says about it.

| Directory | | What it shows |
|---|---|---|
| [`ok`](ok) | ✓ | Sales of each customer, without losing or repeating any |
| [`fanout`](fanout) | ✗ | A join that counts sales more than once |
| [`grain`](grain) | ✗ | A result that does not have one row per order |
| [`cancel`](cancel) | ✗ | A cancelled order whose sales are not 0 |
| [`status`](status) | ✗ | A `case` that forgets a new status |
| [`function`](function) | ✓ | A calculation with contracts, used in several places |
| [`star`](star) | ✓ | Facts and dimensions, with `references` |
| [`union`](union) | ✓ | Store orders and online orders in one table |
| [`latest`](latest) | ✓ | The latest row of each customer, with `qualify` |
| [`table`](table) | ✓ | A slow aggregate, saved as a table |
| [`csv`](csv) | ✓ | A small table in a CSV file, next to the SQL |
| [`docs`](docs) | ✓ | Descriptions. Write the website with `sqpt docs examples/docs` |
| [`tax`](tax) | ✓ | Rounding. Compare the dialects with `sqpt check --dialect all examples/tax` |
