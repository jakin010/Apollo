# Release checklist

A release is a `v*` tag, which starts `.github/workflows/release.yml`. Before
you push the tag, the commit it names passes every gate below.

## CI

- `ci.yml` passes on the commit: the Linux job (format, clippy, every test on
  SQLite and SurrealDB) and the macOS job (build, the minimum-OS check,
  clippy, the CPU tests with Metal off).
- The golden fixtures pass on x86: dispatch "Record fixtures"
  (`record-fixtures.yml`) with `mode: check` on the commit
  ([mac.md → Golden fixtures](../mac.md#golden-fixtures)).

## The Mac gate

CI has no usable Metal, so the Metal tests run only on the dev Mac (M1 Max,
32 GB). On it, on AC power and with the `APOLLO_TEST_SURREAL_*` variables of a
throwaway SurrealDB set:

```bash
bin/check --metal
```

It passes, with no Metal test or Metal golden fixture skipped: `--metal`
turns each skip into a failure. If the Metal fixtures are missing because
macOS was updated, re-record and commit them first
([mac.md → macOS updates and numerics](../mac.md#macos-updates-and-numerics)).

## The release build

`release.yml` checks each macOS binary's minimum OS with `vtool -show-build`
(11.0 on arm64, 10.12 on x86_64) and fails otherwise; `MACOSX_DEPLOYMENT_TARGET`
stays unset ([mac.md → The deployment target](../mac.md#the-deployment-target)).
