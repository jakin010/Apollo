# F-002 model labels (2026-12-17)

Labels for vit and text models from `id2label`, `labels_file` or the repo's
`config.json`, known before the weights download. Four steps over config,
inference, engine and docs, worked ticket by ticket by agents.

## Went wrong

- **A test-only feature changed production behaviour.** The engine's offline
  Hub address was on under `test-util`, which `cargo test` and
  `--all-targets` unify into the `apollo` binary, so those builds would never
  download labels. Caught by an agent's flag, not a test. See the `test-util`
  point in [pitfalls.md](../pitfalls.md#cargo-and-disk).
- **The first EPIC-04 pass published labels only from `load_model`.** Classify
  and preload loads load weights too, so E-9 missed them. The review caught
  it. When a spec says "every load", grep every caller of the load path.
- **A scripted edit corrupted a file.** An agent rewrote `model_config.rs`
  with a script that matched too much and had to rebuild it from `HEAD` plus
  its own edits. Use exact, unique replacements and check the diff right
  after.

## Went right

- **The spec review before approval** merged 31 findings into 20 fixes. Each
  epic's review, skeptic pass and fixer then found only a few real problems.
- **Rules lived in one type.** `LabelMap` owns the id-map rules, so inline
  labels, label files and repo `config.json` all fail the same way, and the
  review found the one duplicate fast.
- **Bit-identical loading was checked, not assumed.** The vit load change was
  compared line by line with candle's `from_mmaped_safetensors`.

## Next time

- When a spec says where code goes (`worker.rs`) and the code lands
  elsewhere for a good reason (the engine owns `Live`), flag it in the ticket
  right away so the user sees the deviation before review.
