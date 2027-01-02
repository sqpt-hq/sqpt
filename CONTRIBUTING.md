# Contributing

**Please open an issue instead of a pull request.** Only collaborators can open pull requests. A small mistake in the prover can make sqpt accept wrong SQL, and such a mistake is hard to find in a review.

These issues help the most:

- **A contract is reported as proven, but does not hold on real data.** This is the most serious kind of bug
- A contract that clearly holds cannot be proven
- An error message or a page of the documentation is hard to understand
- A rule about your data that you cannot write in sqpt

For a bug, please include:

- The output of `sqpt --version`, and the command that you ran
- The smallest SQPL file (`.sqpl` or `.sqpt`) that shows the problem. Replace names and values that you cannot publish
- What you expected, and what happened

You can use AI tools to write an issue, but run the example yourself first, and describe the problem in your own words. Issues that nobody has checked are closed.

You do not need to include a fix. If you have an idea for one, describe it in words.

[docs/development.md](docs/development.md) describes the code, the tests and the releases.
