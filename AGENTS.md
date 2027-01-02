# Instructions for AI agents that change sqpt

sqpt proves the contracts of SQL files, and writes SQL only if they hold. To write SQPL instead of changing sqpt, read [docs/okf/index.md](docs/okf/index.md).

- Read [docs/architecture.md](docs/architecture.md) before you change the code, and [docs/development.md](docs/development.md) for all tests
- Before you finish, run `cargo fmt --all`, `cargo clippy --workspace --all-targets --locked -- -D warnings` and `cargo test --locked`. If you changed the prover, also run the random tests and the fault tests
- If sqpt cannot decide whether a contract holds, it must say that it is unproven. Never accept a contract to make a test pass
- If you change `docs/syntax.md` or `docs/okf/`, check whether the other one needs the same change
- Write code, comments, commit messages and pull requests in English
