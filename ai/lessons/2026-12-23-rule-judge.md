# F-005 rule judge (2026-12-23)

A judge that scores a whole subject from stored results by a policy file, with
bulk work, deadlines, `DeleteSubject` and `judge try`. Fifteen epics and 88
tickets; the LLM judge isn't part of it.

## Went wrong

- **Two builds side by side froze the development Mac.** After that only one
  cargo run at a time was allowed, over all agents. See
  [pitfalls.md](../pitfalls.md#cargo-and-disk).
- **A test program left running wrote hundreds of GB over many hours.** It was
  one of the engine's. Look for such programs after a run that was stopped.
- **Bugs sat where two correct parts met, and all tests passed.** The reviews
  found them:
  - A server that stops waited for its running judges, and a judge waited for
    its secret to be compared with the database.
  - With `max_retries = 0`, one text the model failed on failed every text of
    its batch.
  - `DeleteSubject` read the stored content of each source, so one damaged row
    kept a subject from being deleted.
  - A webhook was still sent for a task that was fenced while its event was
    being read.
  - `calibrate` and `judge try` could remove the staged uploads of a server
    that uses the same `cache_dir`.
  - A create that timed out but was stored after all left a claim that no
    instance ran or gave up.
- **Hiding our own values wasn't enough for private logs.** At `trace`,
  `tokenizers` logs every text it reads, and the SurrealDB client's websocket
  logs every message. The privacy scan found the first. It ran on SQLite only,
  so the second was found by reading the source.
- **Tests that didn't test.** Storage tests run without `test-util` skipped all
  backend tests without a word. One assertion compared a value with its own
  copy, and hid that the test's name was wrong.
- **A stored time came back with another last bit.** `serde_json` reads some
  numbers inexactly, so two video frames exactly a window apart no longer
  confirmed each other after a restart.
- **A rule worked out ticket by ticket had a gap.** Which results of a source
  count as evidence was settled for the required ones only. The final review
  found labels that depended on the order of a plan's steps.

## Went right

- **Two fresh reviewers per epic, each with its own question.** They hadn't
  written the code and read it for different faults. A final review of the
  whole change still found bugs between epics.
- **New tests were seen to fail.** Agents broke the code on purpose and checked
  that a test noticed.
- **The privacy scan is one test.** It fills every text of a subject with a
  marker and searches logs, errors, metrics, status, replies and webhooks.
- **Tests compare the docs with the code:** keys, commands, messages, metrics
  and samples.
- **No caller could create a judge task until the whole path existed,** so
  every epic left a working server.
- **The golden fixtures stayed unchanged.**

## Next time

- Give each wait of a run a list of what ends it: a stop, a cancel, a
  deadline, a lost claim. Test each.
- For every call that times out, ask what happens when it succeeds later.
- Run a new end-to-end scan on both databases from the start.
- Before the evidence of a new kind of input is built, write one table of
  which results count, with the order of the steps as a case.
- Let agents write in parallel, and let one of them build.
