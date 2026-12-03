---
name: surrealql-functions
description: "Find SurrealDB's built-in SurrealQL functions and their exact, version-current signatures: a namespace catalog linking every function group to its docs, checked against the official docs or a SurrealQL language server already on PATH. Use when looking up which built-in function to use, its exact signature/arguments, or confirming a function exists in the SurrealDB version Apollo targets. Triggers: SurrealQL function, built-in function, function signature, string::, array::, math::, type::, time::, crypto::, record::."
metadata:
  author: surrealdb
  version: "0.1.0-apollo"
---

# SurrealQL Functions

SurrealDB ships hundreds of built-in functions grouped into namespaces
(`string::`, `array::`, `math::`, `type::`, …). Names and signatures change
between releases, so check them instead of writing them from memory. Apollo
targets SurrealDB 4.0 (the `surrealdb` SDK in `crates/storage/Cargo.toml`; CI
pins the server in `.github/workflows/ci.yml`).

## How to look a function up

1. Find its namespace in [references/catalog.md](references/catalog.md); each
   group links to its docs page.
2. Read that page with the `surrealdb-docs` skill (HTTPS, `.md` suffix) for the
   exact signature and examples.
3. When it matters that the function exists in the running version, run it
   against the local test instance (see the storage tests' `APOLLO_TEST_SURREAL_*`
   variables) rather than trusting the docs alone.

## Language server

The [surrealql-language-server](https://github.com/surrealdb/surrealql-language-server)
gives completions, hover and signature help for `.surql` files. Use it only if
`command -v surrealql-language-server` already finds it. Never install it
(`cargo install` writes to `~/.cargo/bin`, which this project's agents must not
touch); if it is missing, use the steps above.
