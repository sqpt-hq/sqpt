# Security

## Reporting a vulnerability

Please do not write about it in a public issue. Open the **Security** tab of this repository and choose **Report a vulnerability**. Only the maintainers can see the report.

Say what an attacker could do, and how to reproduce it. A small `.sqpt` file or project helps most. Leave out passwords and real data.

## Versions

While there are only alpha versions, only the latest one gets fixes.

## What counts

sqpt should be safe to use on a project from someone else, as long as nothing is run on a database. These are vulnerabilities:

- `check`, `build`, `docs` or the editor runs a program from the project, or writes outside the output directory
- A name or a text in a `.sqpt` file becomes SQL, a command of `duckdb` or `psql`, or HTML
- A released file or `install.sh` can be replaced by someone else

These are not, but please report them as normal issues:

- A contract that is reported as proven but can be violated
- A file that makes sqpt slow or stops it with an error

`run` and `show` send the queries of a project to your database. Read a project from someone else before you run it, as you would with any SQL.
