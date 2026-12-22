# F-004 classify rewrite (2026-12-22)

A new task model, store, engine and API, a device per model, and the Mac as a
host. Seven epics and 116 tickets, built beside the old code and swapped in at
the end.

## Went wrong

- **Deleting the old engine removed behaviour nobody had listed.** Retries of
  transient failures (`[app].max_retries`), the global `[app].max_concurrent`,
  `[models.x].priority` and five metrics were read or counted only by the
  deleted files. The keys still parsed and the metrics still showed, at 0, and
  every test passed. The review found it by asking who still reads each key.
  See "Deleting or replacing code" in
  [pitfalls.md](../pitfalls.md#every-task).
- **Ported tests lost checks.** Several ports kept a test's name but dropped
  an assertion, or could no longer fail, and unit tests went away with the
  file they tested. Compare the old and new assertions one by one.
- **The switch to the new engine sent webhooks with an empty `results`
  list.** Each side was tested alone, and nothing compared a webhook's task
  with what `Get` returns. The review caught it.
- **The first Linux runs came at the very end.** A dead-code warning without a
  GPU backend and two tests that assumed a Mac cost one x86 run. A race cost
  the next, because `cargo test` stopped at the first failing test program.
  `bin/check` now runs every test program.
- **Two related counts were read under two locks.** The load sample and the
  status could count a task overall but not for its model. It showed only as
  a rare test failure on a slow runner, and looked like a flaky test. Read
  figures that must agree from one copy under one lock (`Admission::taken`).
- **Tests read state another task was still writing.** Each time it was a
  test that waited for a mark set before the work was done, or not at all.
  Wait for the last effect, not the first sign.
- **The example config's own model didn't load.** Its `id2label` names two ids
  "crane", and a new rule refused that. Tests with tiny models couldn't show
  it; a run with the real weights did.

## Went right

- **Golden fixtures came first.** Scores of tiny models, recorded before the
  rewrite for each CPU and Metal key, showed that they stayed bit-identical
  after every round.
- **Old and new code side by side.** The old code moved to `legacy` modules,
  so the workspace built and its tests passed after every round, and the
  deletion was its own step.
- **A review after every round of tickets**, with skeptics checking each
  finding. It found the lost behaviour above, which no test did.
- **A flaky test was treated as a bug until shown otherwise.** One was a real
  race in the engine.

## Next time

- Run the check on x86 Linux after the first epic that touches the engine, not
  after the last. The workflow has to be on `main` before that; plan it early.
- Give the deletion step a table of every config key, metric and RPC, with its
  reader before and after.
