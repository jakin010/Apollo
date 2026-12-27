# Configuration

Apollo is configured with a single **TOML** file. This document lists every section and field, its default, and what it does, plus the CLI for reading/writing config and minting auth tokens.

Working examples ship in the repo: [`config.example.toml`](../config.example.toml) and [`taxonomy.example.toml`](../taxonomy.example.toml).

---

## File location

The config file is resolved in this order:

1. the `--config <path>` flag, else
2. the built‑in default path: the per‑user application config directory —
   - Linux: `~/.config/apollo/config.toml`
   - macOS: `~/Library/Application Support/apollo/config.toml`
   - Windows: `%APPDATA%\apollo\config.toml`
   - (falls back to `./apollo/config.toml` when no home directory is known).

The server **exits at startup if no `[models.<label>]` section is defined** — there would be nothing to serve. Unknown keys are rejected (`deny_unknown_fields`), so a typo fails fast rather than being silently ignored. A config that doesn't load or validate, or names a device that can't be used, ends `apollo` with exit status 78 before any model loads (see [operations.md → Exit codes](./operations.md#exit-codes)).

Relative paths inside a model (`path`, `labels_file`, `taxonomy_file`, `hash_list`), a judge's `policy` and `[privacy].subject_key_secret_file` are resolved against the **config file's directory**.

A running server picks up an edited file with `apollo reload` (or `SIGHUP`), without a restart; a few settings (the listen address, TLS, most of `[auth]`, `[privacy]`, the database, `[app].device`, …) still need one. See [operations.md → Live config reload](./operations.md#live-config-reload).

### Units

- **Sizes** are a bare byte count or a number with a binary suffix: `kb`/`kib`/`k`, `mb`/`mib`/`m`, `gb`/`gib`/`g`, `tb`/`tib`/`t` (all powers of 1024), or `b`. Case and spaces don't matter, and decimals such as `1.5gb` work. Zero in any spelling (`0`, `0mb`) means "no limit / off", except for `[limits].max_subject_bytes`, which refuses it. A value that is not a size, or an empty one, fails config validation with an error naming the key.
- **Durations** in `retention`, `max_wait` and cache TTLs use compact forms like `30d`, `12h`, `90m`, `3600s`: a whole number and one unit, `s`, `m`, `h`, `d` or `w`.

---

## `[app]` — application‑wide settings

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `endpoint` | string | `"0.0.0.0"` | Bind host/IP. (The example uses `127.0.0.1` for local‑only.) |
| `port` | u16 | `8080` | Bind port. |
| `cache_dir` | string | *(none)* | Optional directory for Apollo's local files: the Hugging Face download cache, staged uploads (`uploads/`) and `path-hashes.json`, the hashes of [local model folders](#local-models-path) by file path, size and modified time. Without it, downloads go to the Hugging Face default cache, and uploads and `path-hashes.json` to `apollo` in the per-user cache directory (the temp directory when there is none). Servers with different databases must not share it: each removes, when it starts, uploads over an hour old that no unfinished task in its own database reads. Restart-only. |
| `max_concurrent` | u32 | `20` | Most tasks this instance runs at once, whatever their models: fetching their input and running their models (your VRAM and memory budget). A task past it waits in the database, held by nobody, until this instance or another one sharing the database has a free slot; a cancel ends it at once. Restart-only. |
| `max_concurrent_bulk` | u32 | *(half of `max_concurrent`, at least 1)* | Most of those tasks that may be bulk work at once: a Classify sent with `class` `WORK_CLASS_BULK`, and every Judge task. Waiting interactive tasks start first, but with more than one place the next free one goes to a waiting bulk task when none runs. From 1 to `max_concurrent`. Restart-only. |
| `idle_timeout` | u32 (secs) | `300` | How long a model stays resident while idle before its weights are unloaded, unless it sets `keep_in_memory`. |
| `log_level` | string | `"info"` | `trace`/`debug`/`info`/`warn`/`error`. The `RUST_LOG` env var overrides this at startup. The `trace` lines of some libraries (`tokenizers`, `tungstenite`, `ureq`) never come out, as they can hold texts. |
| `max_memory` | size | `"4gb"` | Soft ceiling on the server process's memory. New work is rejected with `RESOURCE_EXHAUSTED` while usage is above it (`0` = off). On macOS usage is the process's physical footprint (what Activity Monitor and `footprint` show), which includes Metal GPU buffers; on Apple Silicon these hold the model weights and activations and are not part of the resident set size. Elsewhere it is the resident set size, so CUDA device memory is not counted. |
| `max_pending` | u32 | `1024` | Max waiting interactive tasks (every task not sent as bulk), over all instances sharing the database, before interactive submissions are rejected with `RESOURCE_EXHAUSTED`, tagged `apollo-overloaded: queue` (backpressure). Running tasks don't count. Each instance counts once a second, so several together may go over it by what they accept within a second. `0` = off. |
| `max_pending_bulk` | u32 | `1024` | Max waiting bulk Classify tasks, over all instances sharing the database, before more are rejected with `RESOURCE_EXHAUSTED`, tagged `apollo-overloaded: bulk`. `0` = off. They count toward this limit only, not toward `max_pending`, so a full bulk queue refuses no interactive work. Judge tasks count toward their judge's `max_queued` instead. |
| `max_wait` | duration | `"24h"` | How long a Classify task may take, waiting included, from when it is accepted. A task that hasn't finished by then fails with `ERROR_TYPE_WAIT_EXPIRED`, also while it runs; the results of finished steps stay readable. At least `1m`, at most `36500d`. A Judge task has its own deadline instead. Applies on reload, to tasks accepted from then on. |
| `max_retries` | u32 | `3` | Times a step is retried after a **transient** failure (network error, HTTP 5xx/408/429, model timeout or load failure, inference error, a short ffmpeg step timing out or ffmpeg briefly failing to start): a failed fetch is re‑fetched, a failed step re‑runs while finished ones are kept. A fetch's retries count toward each step that reads its content. Retries wait 1 s, 2 s, 4 s, … up to 30 s; a cancel ends the wait. Permanent failures (refused URL, HTTP 4xx, undecodable or over‑limit input) are not retried. `0` = no retries. |
| `node_id` | string | *(kept in the state dir)* | This instance's name among instances sharing one database: its uploads and local-file inputs stay with this name, and other instances fail them only once this one hasn't been seen for 5 minutes. 1 to 64 letters, digits, `.`, `_` or `-`, and not `main`, `any`, `prefer` or `only`. Without it, an id is made on first start and kept in the state directory (one per upload directory). Set it where the state directory doesn't survive a restart (containers). Restart-only. |
| `device` | string | `"auto"` | The device of every model that sets no `device` of its own: `auto`, `cpu`, `metal`, `metal:N`, `cuda` or `cuda:N`. See [Devices](#devices). Restart-only. |
| `drain_delay_secs` | u32 (s) | `0` | How long a stop keeps serving after `SIGTERM` or Ctrl-C, while it reports itself unready so load balancers stop sending it work. At most 3600. Applies on reload. See [operations.md → Health checks and load balancers](./operations.md#health-checks-and-load-balancers). |
| `drain_timeout_secs` | u32 (s) | `15` | How long a stop then waits for the calls still open (an upload or a `ClassifyStream`, say) and the tasks running on this instance before it cuts the calls and hands the unfinished tasks back. A `Classify` waiting in `wait_seconds` doesn't hold it: it returns the task as it is, unfinished, when this wait begins (after the drain delay). At most 3600; `0` = no limit: a stop then waits until every call has closed and every running task has finished, which for a long video can take hours, unless a second `SIGTERM` or Ctrl-C forces it. Applies on reload. |
| `max_connection_age_secs` | u32 (s) | `0` (off) | How long a gRPC connection stays open before it is told to finish (`GOAWAY`), give or take 10% so connections opened together don't all go at once. Its client then opens a new one, which an L4 or DNS balancer may send to another instance. Restart-only. See [operations.md → Several instances](./operations.md#several-instances-sending-work-to-a-less-busy-one). |
| `max_connection_age_grace_secs` | u32 (s) | `300` | How long the calls still open on such a connection then get before it is cut. At least 300, the longest `wait_seconds`. Restart-only. |

---

## `[inference]` — how models compute

Optional.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `cpu_threads` | integer | *(unset)* | Threads the CPU work runs on: the thread pool and the split of each matrix multiplication. At least 1. Unset, it is `RAYON_NUM_THREADS` or `CANDLE_NUM_THREADS` from the server's environment, else one thread per physical core the server may run on: the performance cores on Apple silicon, and on Linux no more than its CPU affinity (`taskset`) and container CPU limit allow. Set, it wins over both variables. Restart-only. |

The count is logged at startup (`CPU threads for inference`). Leave it unset unless other heavy processes share the machine; then set fewer.

**CPU speed features.** Three build features make inference on the CPU faster, at the cost of bit-for-bit reproducible scores: they move in the last digits (at most 1e-5; no label changed in testing). They are off by default; enable them with `cargo build -p apollo --release --features <name>[,<name>]`. A build with any of them keeps result-cache entries of its own, as a model on another device does (see [`[cache]`](#cache--result-cache)).

| Feature | Where | Effect (measured) |
|---|---|---|
| `accelerate` | macOS | Matmuls on Apple's BLAS (the AMX units on Apple silicon): 1.7–3.7× faster CPU inference. |
| `avx512` | x86-64 CPUs with AVX-512 (AMD Zen 4/5, Intel Xeon) | `gemm`'s AVX-512 matmul kernels: images, video and long texts 1.2–1.7× faster, batched short texts 1.2–1.3×. Small matmuls (a few tokens) stay on the AVX2 kernels, so single short texts are not slower. |
| `fast-gelu` | any CPU | Vectorized GELU: 1.1–1.2× on BERT and ViT models. `CANDLE_FAST_GELU=0` turns it off at run time. |

---

## Devices

Each model runs on one device. A model's own `[models.<label>].device` names it; a model without one takes `[app].device`. Both take the same values:

| Value | Device |
|-------|--------|
| `auto` | The first that opens of CUDA 0, Metal 0 and the CPU, in that order. |
| `cpu` | The CPU, also on a machine with a GPU. |
| `metal`, `metal:N` | Metal GPU 0, or GPU `N` (macOS). |
| `cuda`, `cuda:N` | CUDA GPU 0, or GPU `N` (builds with the `cuda` feature). |

```toml
[app]
device = "auto"          # the default for every model below

[models.ocr]
architecture = "paddleocr_vl"
repo         = "PaddlePaddle/PaddleOCR-VL"
device       = "cuda:1"  # this model on the second GPU
```

What each kind of model may run on:

| Models | `auto` tries | May name |
|--------|--------------|----------|
| Image and text classifiers, `paddleocr_vl` | CUDA 0, Metal 0, the CPU | `cpu`, `metal[:N]`, `cuda[:N]` |
| `pdq` | the CPU | nothing: a `pdq` model runs on the CPU |

A `pdq` model takes no `device`: any value, `cpu` and `auto` included, is a config error. It ignores `[app].device`.

**Nothing falls back.** A device that is named, by the model or inherited from `[app].device`, opens as named or is a config error. These are errors: a backend this build doesn't have (`cuda` without the `cuda` feature), an ordinal past the device count (`metal:3` on a Mac with one GPU), a device that fails to open, a device the table above refuses, and Metal on a macOS older than Apollo's Metal floor. The error names the model, the device and the key it came from, and lists the devices allowed:

```text
model `ocr`: device `cuda:1` from `[models.ocr].device` does not exist: this machine has 1 CUDA device; use …
```

Only `auto` moves on: it skips a backend this build doesn't have, Metal below the floor, and a device that fails to open (logging a warning), and ends on the CPU.

**When devices are checked.** At startup each enabled model's device is opened once as a test, and the macOS version checked, before any model loads; an error ends `apollo start` with exit status 78. Each model's worker then opens its own handle of its device. A reload checks the devices of the models it changes the same way, and an error refuses the reload, keeping the running config. A change to `[models.<label>].device` applies on reload and rebuilds only that model's worker; `[app].device` is restart-only.

**The Metal floor.** Apollo compiles its Metal shaders for a fixed Metal language version, and opens Metal only on a macOS that compiles it: the newer of macOS 15 and the first release with that version (macOS 26 for this build). Below it, `auto` uses the CPU.

**Where a model runs** shows in `apollo status`, the `Catalog` reply and the `apollo_model_device` metric, with `auto` resolved. A model's cached results are keyed by what its device computes with (the CPU's features, or the GPU's family and software versions, never the ordinal), so a model on Metal and one on the CPU don't share cache entries (see [`[cache]`](#cache--result-cache)).

**Memory budgets.** Each device's memory is a budget that `apollo status` and the metrics show with its limit and footprint: on Apple silicon one unified budget of `min([app].max_memory, RAM)`, with its Metal part; elsewhere a CPU budget of `[app].max_memory` (the RAM when it is 0) and one per CUDA GPU in use, of its total memory. They are shown only: `[app].max_memory` is what refuses new work. See [operations.md → Devices and memory budgets](./operations.md#devices-and-memory-budgets).

---

## `[webhook]` — outbound delivery

Optional. Omit the whole section, or set `enabled = false`, to disable delivery and let clients poll. See [webhooks.md](./webhooks.md) for semantics. Instances sharing one database need the same `url` (and `secret`): each sends only the pending events of its own receiver. The section is restart-only: a reload that changes it keeps the running one and says so.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `enabled` | bool | `true` | Send webhooks. `false` turns delivery off but keeps the settings: nothing is sent, nor kept to send once it's on again. `--webhook-url` turns it on for a run. |
| `url` | string | *(required if section present)* | gRPC receiver target. Scheme selects transport: `https` = TLS, `http` = plaintext. Path is ignored. |
| `secret` | string | *(none)* | Shared secret. When set, each delivery is signed: `x-apollo-webhook-signature` = `v1=` + hex HMAC‑SHA256 over the delivery timestamp and the exact payload bytes (see [webhooks.md → Signing](./webhooks.md#signing-and-authenticity)). |
| `redelivery_secs` | u32 | `60` | Background retry interval for failed deliveries. `0` disables periodic retry (still retried on restart). |

---

## `[auth]` — authentication

**On by default.** Every `Tasks`, `Catalog` and `Blocklist` RPC must carry a valid PASETO v4 token (health and reflection stay open). The section is optional: with no `[auth]` at all, authentication is still enabled. `[auth.scopes]` applies on reload; the other keys are restart-only.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `enabled` | bool | `true` | Require a token on every `Tasks`, `Catalog` and `Blocklist` RPC. Set `false` only on a trusted network — anyone who can reach the port can then submit work, read results and run the calibration profile (the server logs a warning at startup). `Blocklist` then refuses every call. |
| `public_key` | string | *(none)* | PASERK‑encoded v4 **public** key (`k4.public.…`) used to verify tokens. When unset, the server uses a **local keypair** (below). On a shared SurrealDB it is also stored in the database if none is; a different stored key refuses the start. |
| `revocation_file` | string | `<state dir>/revoked_tokens` | Revoked token ids / subjects, written by `apollo revoke` and re‑read by running servers within ~10 s. Relative paths resolve from the config file's directory. On a shared database `apollo revoke` also stores the revocation there, and servers apply both lists. |

### `[auth.scopes]` — what a subject may do besides its own tasks

Each scope lists token subjects (`sub`). A subject in none of them only sees the tasks it created. The scopes apply on reload, to calls from then on.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `admin` | list | `[]` | May read, cancel and delete **every** task. |
| `blocklist` | list | `[]` | May use the `Blocklist` service: create the [lists in the database](#lists-in-the-database), add and remove their hashes, and read them. Nobody else may, admins included, and nobody may with authentication disabled. Being listed gives no access to other subjects' tasks. |
| `calibrator` | list | `[]` | May submit a Classify with the calibration run profile (no early exit, no cache, every SigLIP label kept; see [grpc-api.md → Run profiles](./grpc-api.md#run-profiles) and [operations.md → Threshold calibration](./operations.md#threshold-calibration)). Others get `PERMISSION_DENIED`. |

```toml
[auth.scopes]
admin      = ["ops"]
blocklist  = ["trust-and-safety"]
calibrator = ["tuning"]
```

An empty subject is a config error. Give every instance sharing a database the same scopes.

**Zero‑config (local keypair).** Without `public_key`, the server creates a signing keypair on first start and keeps it in `auth.key` in its private per‑user state directory (`~/.local/state/apollo` on Linux, `~/Library/Application Support/apollo` on macOS; owner‑only). `apollo token` reads that file when no other secret key is given, so the minimal setup is:

```bash
apollo start --daemon                                   # first start creates the keypair
apollo token --subject my-client --expires 30d           # prints a token for a client to present
```

Run `apollo token` as the same OS user as the server (it looks in that user's state directory).

**Explicit keypair** (e.g. several servers sharing one key, or keys managed by your secret store):

```bash
apollo keygen                                 # prints public_key + secret_key (PASERK)
apollo config set auth.public_key "k4.public.…"   # keep secret_key safe
export APOLLO_SECRET_KEY="k4.secret.…"
apollo token --subject ci-runner --expires 30d
```

**Several instances on one SurrealDB.** They verify with one public key, stored in the database. The first instance to start publishes its own (its local keypair's, or `public_key`); its secret key stays on that host. The others verify with it, without making a keypair of their own, and log the node that published it. Mint tokens on that host, or with its secret key (`--secret-key-file` / `APOLLO_SECRET_KEY`): `apollo token` refuses a secret key whose public key isn't the shared one (`--no-db-check` skips the check; pass `--config` for a config other than the standard one). An instance whose `public_key` differs from the stored key refuses to start. Anyone who can write to the database can replace the key (taking effect as instances restart) or remove its revocations, so the database is part of the trust boundary: set `public_key` on every instance to pin it.

**Rotating the shared key.**

```bash
(umask 077; apollo keygen > new.key)                     # owner-only; keep new.key safe
apollo publish-key --replace --secret-key-file new.key   # store its public key as the shared one
apollo token --secret-key-file new.key --subject …       # mint tokens with it
```

Then restart every instance (and change `public_key` where it is set): each verifies with the new key from its restart on, rejecting tokens signed with the old one. `apollo publish-key` without `--replace` stores a key only when none is.

To turn authentication off: `apollo config set auth.enabled false`.

**Task ownership.** Every task records the subject (`sub`) of the token that submitted it. `Tasks.Get`, `Watch`, `Cancel` and `Delete` from any other subject return `NOT_FOUND` — the same answer as for an id that does not exist — unless the caller's subject is in the `admin` scope. `Tasks.List` lists only the caller's own tasks, or every task for an admin. Tasks submitted while authentication was disabled have no owner and are visible only to admins once it is on. Give each client (or tenant) its own subject.

**Revoking tokens.** `apollo token` gives every token a random id and prints it on stderr. To revoke without rotating the keypair:

```bash
apollo revoke --id 3f9c…             # one token, by the id `apollo token` printed
apollo revoke --token "v4.public.…"  # one token, reading its id from the token
apollo revoke --subject ci-runner    # every token of a subject (incl. tokens minted before ids existed)
```

Each command appends a line (`id <id>` or `subject <name>`) to the revocation file; running servers pick it up within about 10 seconds. On a database instances share, it also stores the revocation there, so every instance applies it. `apollo revoke --undo …` takes a revocation back, from this host's file and the database (an instance whose own revocation file lists it keeps refusing it). The file is plain text: deleting a line also un‑revokes, unless the database revokes it too. Run `apollo revoke` as the server's OS user, with `--config <the servers' config>` whenever the servers don't use the standard config path: that config's `[database]` is where instances sharing a database read revocations, and its `revocation_file` the file it writes. Without a config it changes only this host's file, and says so. If the file becomes unreadable, the server keeps the last list it loaded.

Clients send the token in the **`authorization`** metadata header (with or without a `Bearer ` prefix). See [grpc-api.md → Authentication and scopes](./grpc-api.md#authentication-and-scopes).

---

## `[tls]` — serve over TLS

Optional. With this section the gRPC API is served over TLS (HTTP/2 + ALPN); without it Apollo speaks plaintext, which is fine on loopback or behind a TLS‑terminating proxy. The server logs a warning when it serves plaintext on a non‑loopback address.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `cert_file` | string | *(required)* | PEM certificate chain, leaf first. |
| `key_file` | string | *(required)* | PEM private key for the certificate. |
| `client_ca_file` | string | *(none)* | PEM CA bundle. When set, **mutual TLS** is required: clients must present a certificate signed by it (in addition to any `[auth]` token). |

Relative paths resolve from the config file's directory; startup fails if a file is missing. Certificates are read at startup — restart after renewing them.

```toml
[tls]
cert_file = "/etc/apollo/tls/fullchain.pem"
key_file  = "/etc/apollo/tls/privkey.pem"
# client_ca_file = "/etc/apollo/tls/clients-ca.pem"   # require client certificates
```

Clients then connect to `https://host:port`. With `apollo-client`, a private or self‑signed CA is trusted via `.ca_certificate(pem)`, a client certificate for mutual TLS is set via `.client_identity(cert_pem, key_pem)`, and `.tls_domain_name(name)` overrides the name checked against the certificate.

---

## `[limits]` — input safety (SSRF, local‑file, and resource guards)

Guards applied to inputs: SSRF protection when fetching remote URLs, a gate on local‑file inputs, and caps that bound resource use during download and decode.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `max_download` | size | `"512mb"` | Per‑input download cap (also the upload cap for `ClassifyStream` and inline `Source.data`; an `expected_size` over it is refused before the content is accepted, and on `ClassifyStream` before any is sent). `0` = unlimited. |
| `connect_timeout` | u32 | `10` | Seconds a download may take to connect: the DNS lookup, TCP and TLS together. `0` = no limit of its own (`read_timeout` then covers connecting too). |
| `read_timeout` | u32 | `30` | Seconds a download may wait for the next piece of its content. The first answer may take `connect_timeout` and `read_timeout` together (40 s with the defaults). `0` = no limit. |
| `download_timeout` | u32 | `600` | Seconds one download may take altogether, so a server that sends a few bytes at a time can't hold an item forever. Raise it for large files on slow links. `0` = no limit. |
| `upload_idle_timeout` | u32 | `60` | Seconds a `ClassifyStream` upload may go without content (the first message counts too), so a client that stalls can't keep a half-sent file open. The call then ends with `DEADLINE_EXCEEDED` and its file is removed. Empty messages don't count as content, and a message counts once it has arrived whole: on slow links, send small pieces. `0` = no limit. |
| `max_video_seconds` | u32 | `3600` | Reject videos longer than this. `0` = unlimited. |
| `block_private_ips` | bool | `true` | Refuse hosts resolving to private / loopback / link‑local addresses (SSRF guard). |
| `allowed_schemes` | list | `["http", "https"]` | URL schemes permitted for remote fetches. |
| `allow_local_files` | bool | `false` | Allow `file://` and bare local‑path inputs. Off by default; even when on, a path must resolve inside one of `local_roots`. A task with such an input, also as fallback, stays with the server that accepted it (its `[app].node_id`): no other one runs it. |
| `local_roots` | list | `[]` | Directories a local‑file input may resolve inside (checked after canonicalization, so `..`/symlinks can't escape). Empty means no local path is permitted, even with `allow_local_files = true`. A task stays with the server that accepted it also when several servers share the folder. |
| `max_pixels` | u64 | `50000000` | Max decoded image pixels (width × height), rejecting decompression bombs before the pixel buffer is allocated. `0` = unlimited. Applies to still images and to sampled video frames. |
| `max_text` | size | `"100kb"` | Max size of a text input. Inline text over it is rejected at submit; uploaded text fails the task. `0` = unlimited. |
| `max_request_bytes` | size | `"4mb"` | Largest gRPC request message the server decodes, inline content included (`0` = unlimited). A larger message is refused with `OUT_OF_RANGE`, before it reaches the service. On `ClassifyStream` each message is checked on its own, so stream large files in chunks below it. Restart-only. |
| `max_subject_parts` | u32 | `300` | The most parts the subject of a judge request may have. At least 1. |
| `max_subject_bytes` | size | `"1mb"` | Max size of the subject of a judge request. Always limited, so `0` is refused. With a judge configured, at least `max_text` and at most `max_request_bytes`; a bound that is `0` (unlimited) isn't checked. |

> The three timeouts apply to each source on its own: after `main` times out, `fallback` gets its full time. A download that times out fails with an error naming the setting, and is retried like any network error (`[app].max_retries`). Each attempt counts anew. Cancelling or deleting a task stops its download at once.

> Video inputs are probed and decoded by ffmpeg restricted to the local `file` protocol, so a crafted container or playlist cannot make ffmpeg open network URLs. Downloads are stored under a fixed name (keeping only a known media extension), and frame dimensions are checked against `max_pixels` before any frame is decoded.
>
> If `HTTP_PROXY`/`HTTPS_PROXY` are set, remote fetches go through that proxy and the proxy resolves hostnames, so `block_private_ips` can only vet what Apollo itself resolves — enforce egress rules on the proxy too.

> `max_download` caps the *encoded* bytes; `max_pixels` caps the *decoded* resolution — a small, highly compressible image can blow past memory even under the download cap, so both matter. Local‑file inputs (`file://` / bare paths) are refused unless you explicitly opt in via `allow_local_files` **and** list `local_roots`; this keeps an untrusted request from reading arbitrary files off the server.

---

## `[cache]` — result cache

Optional. A bare `[cache]` section turns it on (`enabled` defaults to `true`). When enabled, each step's value is cached by the **content** it read (its BLAKE3 hash, or the hash of the text an earlier step read), the model and the model's cache key, so identical inputs skip inference. The key (`sr1`) hashes every setting that changes the model's output: its architecture and source (`repo` and `revision`, or a `path` folder's files by content), its labels, prompts, taxonomy or hash-list contents, size limits, video strategy and [`scan`](#modelslabelscan), Apollo's output versions, and what its device computes with (see [Devices](#devices)). The `trigger` is not in it: it only sets which labels fired. Instances sharing a database share results only where those match. A `pdq` model whose list is in the database is never cached. See [database.md → Result cache](./database.md#result-cache).

A URL also records the content it gave, so a later task with the same URL can take every step's value from the cache without downloading. That assumes a URL's content does not change within `ttl_secs` (forever, without a TTL); set a TTL if your URLs can serve different content over time. The hint is recorded only when the content came from `main`, not from `fallback`, and never for local files, which are read each time. A plan with a `stop_if` never takes this shortcut: it downloads, and each step reads the cache by content.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `enabled` | bool | `true` | Master switch (so `[cache]` alone enables caching). |
| `ttl_secs` | u64 | *(none)* | Freshness window in seconds; older entries are ignored and deleted by an hourly purge. Omit for entries that never expire. |

---

## `[metrics]` — Prometheus metrics

Optional, off by default. When enabled, `GET /metrics` serves Prometheus metrics (queue, memory and its budgets, per-model devices, inferences, batch sizes and latency, loads, scans, fetches, webhooks, …) on a separate listener. The endpoint is not authenticated, so it binds to loopback unless you change it, and `allow` can limit who may connect. `allow` applies on reload; `enabled`, `endpoint` and `port` need a restart. A scrape answers even while the database is down: it waits at most `[database].timeout`, and never more than 5 s, then leaves out the database counts. See [operations.md → Prometheus metrics](./operations.md#prometheus-metrics) for every metric.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `enabled` | bool | `false` | Serve the endpoint. |
| `endpoint` | string | `"127.0.0.1"` | Bind host/IP. A non-loopback address without `allow` logs a warning. |
| `port` | u16 | `9464` | Bind port. `--metrics-port` overrides it for a run, e.g. for several instances on one host. |
| `allow` | list of strings | *(unset: anyone)* | The peers that may connect, as IPs or CIDRs, IPv4 or IPv6: `["10.0.0.0/8", "127.0.0.1"]`. Other peers are reset as they connect. `["0.0.0.0/0", "::/0"]` allows everyone. See [operations.md → Who may connect](./operations.md#who-may-connect). |

`allow` is checked against the peer's own address only. An IPv4 peer reaching an IPv6 socket matches as IPv4, and an IPv4 entry never matches an IPv6 peer. These entries are config errors, each with a hint: an empty list, a hostname, a port, brackets, a zone id (`fe80::1%eth0`), leading zeros (`010.0.0.0/8`), host bits (`10.0.0.1/8`; write `10.0.0.0/8`), an IPv4-mapped address (`::ffff:10.0.0.1`; write `10.0.0.1`), a bare `0.0.0.0` or `::` (write `0.0.0.0/0` or `::/0`), and multicast addresses. A link-local entry (`fe80::/10`) is accepted with a warning: it matches on every interface. At startup and on reload, the list is checked against the bound address. A list with no entry that can match there is an error (for example `["10.0.0.0/8"]` on the default `127.0.0.1`), and each entry that can't match logs a warning. A reload that fails the check keeps the running config.

---

## `[health]` — health checks for load balancers

Optional, off by default. When enabled, plaintext HTTP/1.1 health checks answer on a port of their own, from the moment the server starts until it exits: `GET /livez` (200 while the process runs), `GET /readyz` (200 only while it's ready for work), `GET /readyz/strict` (also 503 while cut off from a shared database) and `GET /load` (the load figure, as JSON). They have no authentication and no TLS. Every field but `degraded_at` needs a restart. See [operations.md → Health checks and load balancers](./operations.md#health-checks-and-load-balancers) for what each answers and how to point a load balancer at them.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `enabled` | bool | `false` | Serve the health checks. |
| `endpoint` | string | *(`[app].endpoint`)* | Bind host/IP. Unset, they bind where the gRPC port does. |
| `port` | u16 | `9465` | Bind port. `--health-port` overrides it for a run, e.g. for several instances on one host. |
| `allow` | list of strings | *(unset: anyone)* | The peers that may connect, as IPs or CIDRs, by the same rules as `[metrics].allow`, except that it needs a restart: a list with no entry that can match on the bound address fails the start. A reload that changes it (and not `endpoint` or `port`) checks it against the running health port, and `apollo reload` warns when the next start would fail. Other peers are reset as they connect. It covers the health port and the agent port only: `[metrics].allow` doesn't apply here, nor this list there. Unset logs `health 0.0.0.0:9465 allows everyone` at info. See [operations.md → Who may connect](./operations.md#who-may-connect). |
| `agent_port` | u16 | `0` (off) | Port of a HAProxy agent for `agent-check`, on the same address as the health port. Each connection gets one line, `up ready 60%` (the weight) when ready or `drain` when not, and is closed. Once the server is stopping, the port is closed. It runs only with `enabled = true`; without it, the start logs a warning. See [operations.md → The HAProxy agent](./operations.md#the-haproxy-agent). |
| `degraded_at` | f64 | `0.9` | The utilization (0 to 1) from which a ready server reports itself degraded for `load`: `/readyz` answers `200 ok degraded: load` with `x-envoy-degraded: 1`. It clears below `degraded_at − 0.15` (0.75 by default), or below half of `degraded_at` when that is higher (a `degraded_at` under 0.3). Above 0 and at most 1. Applies on reload. See [operations.md → Degraded](./operations.md#degraded). |

Each connection carries one request, and is closed after its answer. At most 256 connections are open at once; more wait until one closes. A connection that sends no complete request head within 10 s is closed. The agent port takes at most 64 at once, and closes each within 2 s.

---

## `[database]` — persistence

See [database.md](./database.md) for the full picture.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `backend` | enum | `sqlite` | `sqlite` \| `postgres` \| `surrealdb`. (`postgres` is a future seam and currently fails at startup.) |
| `retention` | duration | *(none)* | How long to keep finished tasks, and the [tombstones](./database.md#deleted-tasks) of deleted ones (e.g. `"30d"`). Omit to keep forever. |
| `lease_secs` | u32 | `30` | Seconds a task's claim lasts unless its runner renews it (every third of this); 1 to 3600. With instances sharing one database (SurrealDB), a task whose instance crashed waits again once its lease has lapsed, and any instance may take it. A runner whose last confirmed renewal was sent 5/6 of this ago stops its tasks and hands them back once the database answers: a database outage of a third to 5/6 of this can stop them, depending on when it starts. Also how long a finished webhook's delivery claim lasts unless renewed. Keep it the same on every instance. Restart-only. |
| `timeout` | u32 (s) | `30` | How long a client's call waits for the database before it fails with `UNAVAILABLE`, and how long connecting to SurrealDB may take at startup (the schema migration after it has no limit). Background work (running tasks, webhooks) always waits, so none of its writes is dropped. A Classify told `UNAVAILABLE` may still have its task stored and run once the database answers: retry it with the same `request_id` to get that task. `0` waits as long as it takes, except for reads of [lists in the database](#lists-in-the-database) (at startup and each poll), which then wait at most 30 s each. Lease renewals have their own limit (a third of `lease_secs`), whatever this is. |

Each backend has its own sub‑table; the one matching `backend` is required (except `sqlite`, which has defaults).

### `[database.sqlite]`

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `path` | string | `"apollo.db"` | Database file path. |
| `wal` | bool | `true` | Enable WAL so concurrent reads don't block. With WAL, `synchronous = NORMAL` is used: commits skip the per‑transaction fsync and the database stays consistent after a crash or power loss, at the cost of possibly losing the last few writes (resume redoes them). Without WAL, `FULL`. |
| `busy_timeout` | u32 (ms) | `5000` | How long to wait on a momentarily locked file. |
| `max_connections` | u32 | `5` | Connection pool size. |

### `[database.surrealdb]`

Connects to a remote SurrealDB over `ws(s)://` or `http(s)://`.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `url` | string | *(required)* | SurrealDB endpoint. Prefer `ws(s)://`: an `http(s)://` connection stops working once its sign-in token expires (see [database.md → SurrealDB versions and upgrades](./database.md#surrealdb-versions-and-upgrades)). |
| `namespace` | string | *(required)* | Namespace. |
| `database` | string | *(required)* | Database name. |
| `user` | string | *(none)* | Username (omit user/password for an unauthenticated server). |
| `password` | string | *(none)* | Password. |

### `[database.postgres]` — future

Present in the schema for shape; selecting `backend = "postgres"` currently fails at startup. Fields: `host`, `port` (default `5432`), `user`, `password`, `dbname`, `sslmode`, `max_connections` (default `10`).

---

## `[strategies.<name>]` — applying an image classifier to a video

A named, reusable recipe: how to sample frames, how to aggregate their scores, and whether to early‑exit. Referenced by a model via `video_strategy`.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `aggregation` | enum | `mean` | How per‑frame scores roll up into one video result: `max` or `mean` (alias: `average`). |
| `early_exit` | bool | `false` | Stop the scan as soon as a frame reaches the model's [scan](#modelslabelscan) labels and threshold (by default its `trigger`'s; without either, no effect). |
| `confirm` | u32 | `0` | Don't trust a single frame. A frame reaching the model's scan threshold only counts as a trigger if at least this many **other** frames within `confirm_window` seconds of it reach it too; when the scan has no frames there, it samples `confirm` frames either side of it. An unconfirmed frame doesn't stop the scan, and in the video's aggregated result it counts as its surroundings (the highest score below the threshold around it), so a lone spike can't flag the video. Per‑frame results are reported as classified. Needs the model's `trigger`; at most `8`. `0` trusts single frames. |
| `max_frames` | u32 | *(none)* | Most frames the sampling and `refine` steps may classify per video, for a predictable worst case on small servers. Steps take frames in order; the step that doesn't fit is thinned to what's left — keeping its **strongest** scene cuts, or otherwise spreading its frames evenly across the video — and later steps get none; `refine` gets the remainder, looking at the most ambiguous frames first. Frames sampled to `confirm` a trigger don't count. |
| `confirm_window` | float (s) | `0.25` | How far either side of a triggering frame `confirm` looks. Above `0.05`, at most `5`. Keep it short: real content lasts longer than a frame, while a model flickering on one frame doesn't. |
| `sampling` | list | *(required, non‑empty)* | Ordered sampling steps (see below). |

### `[[strategies.<name>.sampling]]` — a sampling step

Steps run in ascending `step` order (cheapest first, typically). Each step's required parameter depends on its `method`:

| `method` | Required param | Meaning |
|----------|----------------|---------|
| `iframes` | *(none)* | Keyframes only — cheapest, no full decode. |
| `fps` | `fps` (float) | Sample at N frames per second. |
| `uniform` | `count` (u32) | N frames spread across the clip: one in each of N equal stretches, at its midpoint. With `random = true`, at a random time within each stretch instead, all chosen when the step is planned. The times are fixed per scan (a retry, a resume and every model scanning the input get the same frames) but can't be known before the task exists, so nothing can be placed between them on purpose. |
| `every_nth` | `nth` (u32) | Take every Nth frame. |
| `scene` | `threshold` (0..1) | One frame per shot change above the threshold. Optional `min_gap` (seconds, default 0): of cuts closer together than this, keep only the strongest (highest scene score). That caps the cost on fast‑cut video, but an insert shorter than `min_gap` has both its cuts (in and out) inside it, and only the frame at the cut *in* shows it, so it is found only when that cut scores higher: about half the time. Leave `min_gap` at 0 where short inserts matter and cap the cost with `max_frames`. Detection decodes every frame, including non‑reference (B‑)frames, where a cut no keyframe marks can land, and skips the deblocking filter. |
| `refine` | `min_score` (0..1), `window` (s), `fps` | **Look closer.** After every other step has run without a trigger, sample at `fps` within `window` seconds either side of each frame whose score on the scan labels was ambiguous — from `min_score` up to the model's scan threshold. Needs the model's `trigger`, and must be the last step(s). Clean, confidently scored video gets no extra frames. |

Frames closer than 0.05 s to one already chosen by an earlier step are skipped, and a resumed scan re-plans exactly the same frames (including `refine`'s, which are planned from the stored scores).

Steps are planned **lazily**: a step that needs a probe — keyframes for `iframes`, a full decode for `scene` — is only planned once the steps before it were classified without a trigger, so a video that triggers early never pays for scene detection. The probe starts in the background while the earlier frames are classified (and is cancelled if they trigger), and steps that need no probe are planned and classified together with the step before them.

All models scanning the same video share the work: keyframe and scene detection run once per video (per threshold), and each frame is decoded once per input size and handed to every model that samples it — also when they ask at the same moment, and on a retry. Recently decoded frames are kept briefly (up to 128 per video) for models that ask later.

Two strategies from `config.example.toml`, for different hardware:

```toml
# Sparse but thorough — suited to CPU-only servers. On the test set it used
# 10-25x fewer frames than progressive_scan on clean video, and still caught
# inserts from a single frame to 2 s at hard cuts, and brief moments inside a
# continuous shot.
[strategies.coverage_scan]
aggregation = "max"
early_exit  = true

[[strategies.coverage_scan.sampling]]
step = 1
method = "uniform"           # an early, spread-out look; finds long segments fast
count = 8
random = true                # a random frame in each eighth: no gaps to aim at

[[strategies.coverage_scan.sampling]]
step = 2
method = "scene"             # a frame at every hard cut: catches short inserts
threshold = 0.3
min_gap = 0                  # every cut; a larger gap can skip inserts shorter than it

[[strategies.coverage_scan.sampling]]
step = 3
method = "fps"               # gap filler: long single shots get a frame every 8 s
fps = 0.125

[[strategies.coverage_scan.sampling]]
step = 4
method = "refine"            # look closer around anything the model was unsure about
min_score = 0.1
window = 4.0
fps = 5

# Dense — ends in a 5 fps pass (~5 model runs per second of clean video), so it
# misses nothing the model can see. Best with a GPU.
[strategies.progressive_scan]
aggregation = "max"
early_exit  = true

[[strategies.progressive_scan.sampling]]
step = 1
method = "iframes"           # cheap first pass

[[strategies.progressive_scan.sampling]]
step = 2
method = "scene"
threshold = 0.4

[[strategies.progressive_scan.sampling]]
step = 3
method = "fps"               # densest; only reached if earlier steps didn't exit
fps = 5
```

Choosing a scene `threshold`: `0.3` found both cuts of every spliced‑in clip in testing, while `0.4` missed some of the cuts back out. Keyframes (`iframes`) are cheap but are usually placed at a fixed interval by the encoder, not at scene changes, so they are no substitute for `scene`.

---

## `[models.<label>]` — a registered model

Models are keyed by a **label** (how requests and plans refer to them). `architecture` and a source, `repo` or `path`, are the essentials; nearly everything else is optional.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `architecture` | enum | *(required)* | Image models: `vit` (fixed‑head classifier), `siglip` (open‑vocabulary), or `pdq` (perceptual-hash block list; see [below](#perceptual-hash-block-lists-pdq)). Text models: `bert`, `distilbert`, `xlm_roberta` (also RoBERTa checkpoints; `roberta` is an alias), `modernbert`, `deberta_v2` (also DeBERTa-v3); see [text models](#text-models). Reading text in images: `paddleocr_vl`; see [reading text](#reading-text-in-images-paddleocr_vl). |
| `repo` | string | *(`repo` or `path` required, except for `pdq`)* | Hugging Face repo the files are downloaded from. Not with `path`. `pdq` has none. |
| `revision` | string | `"main"` | The `repo`'s branch, tag or commit. Pin a commit sha (see [Pinning the weights](#pinning-the-weights)): a branch can move between downloads, and neither the result cache nor a result's model revision can tell. Only with `repo`: with `path` it is a config error. |
| `path` | string | *(none)* | A local folder holding the model's files, used instead of `repo`; nothing is downloaded. Relative paths resolve from the config file's directory. Not for `pdq`. See [Local models](#local-models-path). |
| `device` | string | *(`[app].device`)* | The device this model runs on: `auto`, `cpu`, `metal`, `metal:N`, `cuda` or `cuda:N`. Not for `pdq`. Applies on reload. See [Devices](#devices). |
| `enabled` | bool | `true` | If `false`, the model is rejected at submit time. |
| `keep_in_memory` | bool | `false` | Load the weights at startup and keep them resident (skip idle‑unload). |
| `max_concurrent` | u32 | `8` | GPU **batch size** for this model's worker. |
| `timeout` | u32 (secs) | `30` | Max time for one classification — one image, or one sampled video frame — measured from when it is handed to the model's batch queue. Excludes waiting for an admission slot and loading a cold model (loading has its own 30‑minute limit). |
| `max_pending` | u32 | `0` | Most tasks that run this model at once on this instance. More of them wait, refusing nothing, until one ends or another instance has room; tasks of other models go on. The model works through its inputs one batch at a time, so this says how many it can keep busy. A task counts toward each model of its plan while it runs, including the steps a `stop_if` may skip. `0` = no limit of its own. Changing it keeps the loaded model. |
| `video_strategy` | string | *(none)* | Opts an image model into **video** input via the named strategy. |
| `trigger` | table | *(none)* | What counts as this model firing (see below): reported with each of its results, and what its video scans act on unless `scan` says otherwise. Not for a model that reads text. |
| `scan` | table | *(the `trigger`)* | What its video scans act on, when it differs from the `trigger` (see [below](#modelslabelscan)). Not for a model that reads text. |
| `labels` | list | *(empty)* | `siglip` only: its candidate labels. Mutually exclusive with `taxonomy_file`; a `siglip` model needs one of them. On any other architecture it is a config error: a `vit` or text model names its labels with `id2label` or `labels_file`. |
| `id2label` | table | *(none)* | `vit` and text models: the model's labels, by id, e.g. `{ 0 = "normal", 1 = "nsfw" }`. Overrides `labels_file` and the `config.json` of the repo or the `path` folder; see [Labels of `vit` and text models](#labels-of-vit-and-text-models). |
| `labels_file` | string | *(none)* | `vit` and text models: a JSON file with the model's labels, a map from id to name or a Hugging Face `config.json` (its `id2label` is read). Relative paths resolve from the config file's directory. Unused, and not read, when `id2label` is set. |
| `prompt_template` | string | *(none)* | Wraps each `siglip` label before encoding, e.g. `"a photo of a {}"` (a `{}` is substituted; otherwise it's a prefix). The bare label is what's returned. |
| `score_threshold` | f32 | `0.5` (taxonomy: none) | Keep `siglip` labels scoring at/above this: a number from 0 to 1 with at most 2 decimals. SigLIP scores are calibrated: a clear match scores about 0.5–0.9, noise below about 0.1 (see [Scores](#siglip-scores)). For video frame scans with `mean` aggregation, set it lower so labels seen in part of the video survive the average. A taxonomy with no threshold keeps every category. |
| `max_results` | usize | *(none)* | Cap on `siglip` labels or taxonomy categories returned (highest first). Omit to return every one above the threshold. |
| `taxonomy_file` | string | *(none)* | Path to a taxonomy TOML for a `siglip` model. Relative paths resolve from the config file's directory. Mutually exclusive with `labels`. |
| `hash_list` | string | *(required for `pdq` with a file list)* | `pdq`: the block list file. Relative paths resolve from the config file's directory. Not with `hash_source = "database"`. |
| `categories` | table | *(required for `pdq`)* | `pdq`: category names by id, e.g. `{ 1 = "known", 2 = "spam" }`. |
| `max_distance` | u32 | `31` | `pdq`: most differing bits (of 256) that still count as a match. |
| `min_quality` | u32 | `50` | `pdq`: images whose hash quality (0–100) is lower never match. |
| `match_rotations` | bool | `true` | `pdq`: also match rotated (90°/180°/270°) and mirrored copies. |
| `emit_hashes` | bool | `false` | `pdq`: also return the input's PDQ hashes with its result (`Value.hashes`); see [Returning hashes](#returning-hashes). |
| `hash_source` | string | `"file"` | `pdq`: where the list comes from: `"file"` (the `hash_list`) or `"database"` (the list named `list`, shared by every instance on the database, and changed while they run); see [Lists in the database](#lists-in-the-database). |
| `list` | string | *(none)* | `pdq`, with `hash_source = "database"` (required there): the list's name, 1 to 64 letters, digits, `.`, `_` or `-`. Models naming one list share it, and must have the same `categories`. |
| `max_tokens` | usize | `128` / `512` | Text models: tokens per window (at most the model's limit; default 128). `paddleocr_vl`: the most tokens read from one image or frame (default 512). |
| `multi_label` | bool | *(from `config.json`)* | Text models: score each label on its own (sigmoid) instead of as one choice among them (softmax). |
| `max_pixels` | u64 | `602112` | `paddleocr_vl`: images and video frames are read at up to this many pixels, larger ones scaled down keeping their shape (1008×560 for a 16:9 frame). Unlike `[limits].max_pixels`, nothing is refused. At least 147384, at most 2822400 (the model's range). |
| `min_confidence` | f32 | `0.2` | `paddleocr_vl`: keep a read only when its first token is at least this likely (0–1); see [reading text](#reading-text-in-images-paddleocr_vl). `0` keeps everything. |

### Pinning the weights

Each result records the model revision it was made under (`StepResult.mr1`, see [grpc-api.md → Revisions](./grpc-api.md#revisions)): a hash of the settings that change its output, so a client can find the results given under an older config. For a `repo` model the weights are part of it by the `revision` **as written** (`"main"` when unset), not by the commit it resolves to: Apollo resolves a branch or tag only when it downloads the weights (on a model's first use, once per cache), and never checks it again, so it cannot tell when the branch moved. Set `revision` to a full commit sha (`revision = "4d0f2a…"`) for the model revision, and the result cache, to change exactly when the weights do; with a branch such as the default `"main"`, updating the weights (clearing the Hub cache, or an instance downloading later than another) gives results under the same revision. A `path` model needs no pin: its files are part of both by their contents (see [Local models](#local-models-path)).

### Labels of `vit` and text models

A `vit` or text model (`bert`, `distilbert`, `xlm_roberta`, `modernbert`, `deberta_v2`) takes its labels from the first of these that is set, and only from it:

1. `id2label` in the model's config;
2. `labels_file`;
3. for a `path` model, the `id2label` of the folder's `config.json`, read when the config is applied;
4. for a `repo` model, the `id2label` of the repo's `config.json` on Hugging Face.

```toml
[models.nsfw]
architecture = "vit"
repo         = "Falconsai/nsfw_image_detection"
id2label     = { 0 = "normal", 1 = "nsfw" }
# or: labels_file = "labels/nsfw.json"   # {"0": "normal", "1": "nsfw"}, or a config.json
```

The ids run from 0 to one less than the number of labels, with none missing, in any order, each written as a plain number (`01` or `+1` is refused). Each name is non-empty text, and no two labels share a name. Configured names may differ from the repo's: they are what results and the `Catalog` report. A configured map is part of the model's revision (`mr1`) and cache key (`sr1`), the same whether it comes from `id2label`, `labels_file` or a `path` folder's `config.json` (for a `config.json`, only its `id2label` counts); labels from the repo are covered by `repo` and `revision`. The label ids of a `trigger`, a `scan` and a plan's `stop_if` must be ids of the configured labels. Labels from the repo are not known when the config is checked: a `trigger`'s or `scan`'s ids are then not checked, and a `stop_if`'s are checked when the labels arrive. A `stop_if` that fails that check disables its plan: `apollo status` names the plan and the reason, and requests for it fail with an error naming it.

With `id2label` set, `labels_file` is not read, and the log says so (``the model's `labels_file` is unused: its `id2label` is set``). Otherwise a `labels_file` that can't be read or doesn't follow the rules above is a config error, at start and on reload, and so is a `path` folder's `config.json` that is missing, can't be read, has no `id2label`, or has one that breaks the rules.

Loading the model checks the number of labels against its classifier head (the outputs of the head's weight in its weights file) and fails with an error that names the model and both numbers when they differ. With `id2label` or `labels_file`, the `config.json` need not have an `id2label`; it is still read for the model's other settings when the model loads.

**Labels from the repo.** For each configured `repo` model, enabled or not, whose labels come from the repo and whose `config.json` isn't cached yet, Apollo downloads only that `config.json`, in the background, at start and after a reload that gives a model a new `repo` or `revision` or makes the repo its source. Models on the same repo and revision share one download. Start and reload never wait for it; the weights still download on first use. A download has 30 seconds; when it fails, Apollo logs a warning naming the models, the repo, the revision and the reason, and tries again after 1 minute, doubling up to 1 hour. A `config.json` without a usable `id2label` (missing, or one that breaks the rules above) is logged as a warning and not tried again until a model's repo or revision changes; such a model fails to load. A download stops when no configured model needs it any more, when a load of the model gives its labels, and when Apollo stops.

Until the labels are known, the `Catalog` lists the model with no labels and `labels_pending` set, and the log says why. Only a model that reads text (`paddleocr_vl`) has no labels at all.

### `[models.<label>.trigger]`

What counts as this model **firing** on an input: any of `labels` scoring at or above `threshold`. Any model that gives scores may have one (an image model with or without a `video_strategy`, a text model, `pdq`); a model that reads text (`paddleocr_vl`) may not. This was `[models.<label>.early_exit]` before; that key is refused now, with a message naming the new one. (A strategy's own `early_exit = true`, which stops a scan when the trigger fires, keeps its name.)

Every completed result says on which labels the model fired (`StepResult.triggered`, see [grpc-api.md → Triggers](./grpc-api.md#triggers)): on an image or a text, its trigger labels scoring at or above the threshold; on a video, the labels of the scan's segments. This is worked out when the model runs, with the trigger it ran with, and stored with the result: changing the trigger later leaves results already given as they were. A model without a trigger never fires, except `pdq`, which fires on every match (see [below](#perceptual-hash-block-lists-pdq)).

In a **video** frame scan, the trigger defines the scan's **segments**: the stretches of the video where a trigger label reached the threshold (`StepResult.segments`). A model without a trigger gets no segments. Unless the model has a [`scan`](#modelslabelscan) table, the trigger also stops the scan early when the strategy's `early_exit` is on, and steers its `confirm` and `refine` steps. A text model's trigger also marks the segments of a video's text it classifies in a plan (a step whose [`from`](#plansname--staged-gated-model-execution) is an OCR step).

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `labels` | list of u32 | *(required, non‑empty)* | Category ids that fire (a class index for `vit` and text models; a label index or taxonomy child id for `siglip`; a category id for `pdq`). |
| `threshold` | f32 | `0.85` | The score a listed label must reach (on the input, or on a frame) to fire. |

Example:

```toml
[models.general]
architecture   = "vit"
repo           = "google/vit-base-patch16-224"
keep_in_memory = true
max_concurrent = 8
timeout        = 30
video_strategy = "representative"

[models.nsfw]
architecture   = "vit"
repo           = "Falconsai/nsfw_image_detection"
video_strategy = "progressive_scan"

[models.nsfw.trigger]
labels    = [1]
threshold = 0.85

[models.category]
architecture    = "siglip"
repo            = "google/siglip-base-patch16-224"
taxonomy_file   = "taxonomy.example.toml"
score_threshold = 0.1        # low, so frame‑scan peaks survive aggregation
```

### `[models.<label>.scan]`

What a **video scan** acts on, when it should differ from the `trigger`: the labels and threshold that stop the scan early (with the strategy's `early_exit`), and that its `confirm` and `refine` steps look at. Each key defaults to the `trigger`'s, so without a `scan` table the trigger does both jobs. The trigger keeps setting which labels fired and the segments.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `labels` | list of u32 | *(the trigger's `labels`)* | Category ids the scan acts on, as in `trigger`. With no `trigger`, required and non-empty. |
| `threshold` | f32 | *(the trigger's `threshold`, else `0.85`)* | The score a listed label must reach on a frame, from 0 to 1. |

```toml
[models.nsfw.trigger]
labels    = [1]
threshold = 0.85

[models.nsfw.scan]      # stop scanning earlier, at a lower score
threshold = 0.7
```

The scan's labels and threshold are part of the model's cache key and revision (`sr1`, `mr1`) when it has a `video_strategy`; the `trigger` is not. A strategy with `confirm` or a `refine` step still needs the model's `trigger`, and a `refine` step's `min_score` must be below the trigger's threshold.

---

## Local models (`path`)

A model with `path` loads its files from a local folder instead of a Hugging Face repo, and never makes a network request for them:

```toml
[models.nsfw]
architecture = "vit"
path         = "models/nsfw"    # relative to this config file's folder
```

- **The folder is flat:** it holds the files a Hub repo has at its top, under the same names (`config.json`, `model.safetensors`, `tokenizer.json`, `preprocessor_config.json`, …). Copying a repo's snapshot folder from a Hugging Face cache gives one. Symlinks are followed.
- **Weights** are one `model.safetensors`; a folder with only sharded or `.bin` weights fails the load, as such a repo does.
- **Missing files:** a file the model needs that the folder lacks fails the load, naming the model, the folder and the file. A file the model may do without counts as absent, as on the Hub; one that exists but can't be read fails the load.
- **Labels** of a `vit` or text model with neither `id2label` nor `labels_file` come from the folder's `config.json`, read when the config is applied, so they are known before the model loads (see [Labels](#labels-of-vit-and-text-models)).
- **`revision`** doesn't apply, and the `Catalog` reports an empty `repo` and `revision` for the model. `apollo status` shows the folder in place of the repo.

**The files are part of the model's identity.** When the config is applied (at startup and on each reload), Apollo hashes every file at the top of the folder with BLAKE3, and the model's cache key and revision (`sr1`, `mr1`) include each file's name and hash and the folder's labels, never the folder's own path: hosts holding the same files at different paths agree on them. A folder that can't be listed, or a file in it that can't be read, is a config error naming the model and the file, so the start exits 78 and a reload is refused.

The hashes are kept in `path-hashes.json` (in `[app].cache_dir`, else `apollo` in the per-user cache directory), by each file's path, size and modified time, so applying a config again re-reads only the files that changed. A missing or corrupt `path-hashes.json` is rebuilt; one that can't be written logs a warning and the model still loads. An edit that keeps a file's size and modified time is not seen until its entry is removed from `path-hashes.json`.

**Changing the files.** Each load of the model, the reload after an idle unload included, first checks that every file still has the size and modified time it was hashed at, and that none was added or removed. When one differs, the load fails, naming the model and the file, with a hint to reload the config, so no weights load under a revision that no longer describes them. A model already loaded keeps its weights. To change a local model, replace its files, then run `apollo reload`.

### Offline and local models

Apollo needs the network for a model only to download its files:

- A `path` model never downloads anything.
- A `repo` model loads from the Hugging Face cache (`[app].cache_dir`, else the Hugging Face default cache) once its files are there, with no network request. Its labels' `config.json` is downloaded in the background only when it isn't cached. To run a host offline, start it once with network access and let each model load (or copy a populated cache), or use `path` models.
- A `siglip` model's encoded prompts are cached only for `repo` models, in the Hub cache; a `path` model encodes them at every load.

---

## `[plans.<name>]` — staged, gated model execution

A plan runs its **stages** in order over a task's input. The steps of a stage run at the same time, each on its own model's device. A request names a plan (`plan_name = "moderation"`), or lists models (`models = ["nsfw", "category"]`), which run as a plan of one stage, each step named after its model.

```toml
[[plans.moderation.stages]]
steps = [{ model = "nsfw", stop_if = { labels = [1], threshold = 0.85 } }]

[[plans.moderation.stages]]          # runs only if nsfw did not fire
steps = [{ model = "category" }, { model = "general" }]
```

| Step field | Type | Default | Meaning |
|------------|------|---------|---------|
| `model` | string | *(required)* | The model the step runs, from `[models.*]`. |
| `name` | string | the model's name | How results, `from` and `gated_by` name the step: 1 to 64 letters, digits, `.`, `_` or `-`, unique in the plan, and not `input` or `input_audio`. Give one when two steps run the same model. |
| `from` | string | `"input"` | What the step reads: the task's input, or the output of a step of an earlier stage, by its name. |
| `stop_if` | table | *(none)* | A gate: `{ labels = [...], threshold = ... }` (threshold from 0 to 1, default `0.85`). |

**`stop_if`.** Once a stage has finished, the first of its steps whose `stop_if` fires (any listed label id of its model at or above the threshold) skips every later stage: their steps are `SKIPPED`, naming the gating step (`StepResult.gated_by`, and `Task.stopped_by`), and the task completes normally. For a video, the gate is checked on the scan's aggregated result. A `stop_if` is independent of the model's own `trigger` and `scan`, which say what its results report and what its video scans act on. A plan with a `stop_if` never takes the cache's URL shortcut (see [`[cache]`](#cache--result-cache)).

**Failures.** A transient failure (a download, a model timeout or load failure) is retried up to `[app].max_retries`, keeping the steps that finished. A step that still fails ends the run after its stage: the later stages don't run, and the task fails.

**Reading what an earlier step read.** A step `from` a `paddleocr_vl` step classifies the text it read, with a text model:

```toml
[[plans.read_and_check.stages]]
steps = [{ model = "ocr" }]

[[plans.read_and_check.stages]]
steps = [{ model = "toxicity", from = "ocr" }, { model = "injection", from = "ocr" }]
```

For an image, each text model classifies what `ocr` read (with no predictions when it read nothing). For a video, it classifies each part of the text (what was on screen from one time to another) and gives a scan of them: each label's highest score over the parts, and segments where its `trigger` labels fired. Such a plan takes what its first models take: an image or a video, not a text.

**Compiling.** Each plan is checked against the models when the config is applied, at startup and on reload, and a plan that fails refuses the config, naming the plan and the step:

```text
plan `read_and_check`: step `toxicity` takes Text, step `nsfw` gives Classification
```

A plan fails when it has no stages, a stage has no steps, two steps share a name, a step names a model that isn't configured, a `from` names no step or a step of the same or a later stage, a step's model can't take what its `from` gives (a text model reads only text an OCR step read), or a `stop_if` sets `model` (a step runs one model), lists no label, has a threshold outside 0 to 1, gates a model that reads text (it has no labels), or names a label id the model doesn't have. Each task stores the revision of the plan it runs (`Task.revision`), so a reload doesn't change a task already submitted.

---

## `[judges.<name>]` — judging a subject by a policy

A judge scores a whole subject, such as a profile with its posts, by the labels and rules of its policy file. A request names it in `Tasks.Judge`. [policy.md](./policy.md) says how to write, check and measure a policy, and [operations.md → Judges](./operations.md#judges) how to run a judge. The policy is checked at start and on reload, and `apollo status` and `Catalog.Get` list the judge. A server with a judge needs a subject secret and doesn't start without it: see [`[privacy]`](#privacy--the-secret-for-subject-hashes).

```toml
[judges.profiles]
policy = "policies/profiles.toml"
```

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `policy` | string | *(required)* | Path of the policy file, relative to the config file. It is read each time the config is loaded, so a reload takes its current text. |
| `max_queued` | u32 | `64` | The most unfinished tasks this judge may have over all instances sharing the database, running ones included. Each instance counts once a second. More are refused with `RESOURCE_EXHAUSTED`, tagged `apollo-overloaded: judge`. At least 1. |
| `default_deadline_seconds` | u32 | `600` | How long a request may take when it names no deadline. At least 1, and at most `max_deadline_seconds`. |
| `max_deadline_seconds` | u32 | `3600` | The longest deadline a request may ask for. At least 1. |

The name is 1 to 64 letters, digits, `.`, `_` or `-`. A reload applies a changed policy, `max_queued` and the deadlines; adding or removing a judge needs a restart.

---

## `[privacy]` — the secret for subject hashes

Apollo stores the key of a subject, and the content of a judge request, only as hashes. The hashes are keyed with a secret from a file, so someone who reads the database can't test guesses against them. A server with judges needs the file and doesn't start without it.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `subject_key_secret_file` | string | *(none)* | Path of the file with the secret, relative to the config file. Restart-only. |

Make the file once, and let only the server's OS user read it:

```bash
openssl rand -hex 32 > subject-key.secret
chmod 600 subject-key.secret
```

```toml
[privacy]
subject_key_secret_file = "subject-key.secret"
```

- **Content:** the file's bytes are the secret, exactly as they are; hex is not decoded. One final newline doesn't count. At least 32 bytes must be left without it.
- **Several instances on one database** need the same secret, so copy the file to each of them.
- **Keep a backup.** Without the secret, subjects stored with it can't be found by their key any more, and a new secret doesn't bring them back.
- **Permissions:** `apollo start` and `apollo accept-secret` warn when the file's group or everyone can read it.
- Validating the config doesn't open the file. When the file is read, one that is missing, unreadable or too short is a config error (exit status 78) that names the key and the path, never the content.
- **Reload:** a server started with a secret file keeps its secret. A reload checks the file that the new config names, and is refused when the next start couldn't use it. A server started without one accepts such a reload and warns that the next start will fail.

The database remembers which secret it accepts, by a key id that doesn't reveal the secret. The first server started with a secret stores it. While a server's secret is another one, its judges are unavailable; Classify goes on. After you change the secret on purpose, tell the database:

1. Put the new file on every instance.
2. Restart them.
3. Run `apollo accept-secret` once, on any of them.

The subjects of earlier judge tasks can then not be found by their key any more. To go back:

1. Restore the old file on every instance.
2. Restart them.
3. Run `apollo accept-secret` again.

Each task keeps the key id of the secret it was made with. So after going back the tasks made with the old secret are found again, and those made with the new one no longer are.

---

## Perceptual-hash block lists (`pdq`)

A `pdq` model matches images against a list of known images, by their [PDQ](https://github.com/facebook/ThreatExchange/tree/main/pdq) hashes: 256-bit perceptual hashes that stay close when an image is re-encoded, resized, recoloured or lightly edited. It needs no weights and runs on the CPU. Like any image model it works on images, on video (frame by frame, through a `video_strategy`), in plans like any model, and its `trigger` gives video **segments**. It runs on the CPU and takes no `device`.

A `pdq` model's results report every match as triggered, with or without a `trigger`: `triggered` holds the categories it matched (for a video, those matched on any sampled frame, also on a frame a `confirm` rule left unconfirmed). Its `trigger` acts on its video scans only (stopping early, `confirm`, `refine`, segments). An image whose hash quality is below `min_quality`, or a video none of whose sampled frames reached it, matches nothing because it could not be checked: its result says so (`low_quality`), so it is not taken for a clean one. Each match names the list entry it came from (`Value.matches`: the entry's hash, its category, the distance in bits and, for a video, the time of the first frame that came that close), so the entry's reference can be looked up (`Blocklist.GetHash`, for a list in the database); see [grpc-api.md → Results](./grpc-api.md#results).

```toml
[models.blocklist]
architecture   = "pdq"
hash_list      = "blocklist.txt"
categories     = { 1 = "known", 2 = "spam" }
max_distance   = 31                    # default
video_strategy = "every_second"
trigger        = { labels = [1, 2], threshold = 0.87 }
```

The list has one entry per line: a hash (64 hex digits, as other PDQ tools write them) and a category id. Blank lines and `#` comments are allowed:

```text
# known images
b2876d28d15e8657b8a56928c7ceb6570db1317b026ed881ad0145bf366ee993 1  # kyoto_1.jpg
339b33644e668c665b24233359b3c9b38d1918dbb0db661b66936ce1e3669a66 2
```

`apollo hash --category 1 DIR >> blocklist.txt` writes such lines for a folder of images. The list is read and checked at startup and on every reload: a malformed line or an unknown category rejects the config, and the running list stays. Editing the file has no effect until `apollo reload` (or a restart); a reload that finds it changed loads the model again.

An image is hashed and compared with every entry. With `match_rotations` (the default), its 8 dihedral hashes are compared: the hashes of its rotations by 90°, 180° and 270° and of its mirror images. They are derived from the same transform, as in Meta's reference. Each category with an entry within `max_distance` bits of any of them is predicted, with `score = 1 − distance / 256` for its closest entry, so an identical image scores 1. Any match scores at least `1 − max_distance / 256` (0.879 by default), so a `trigger` threshold of 0.87 fires on every match (in a video scan; its results report every match anyway). Results report the category ids and names from `categories`.

What matches, measured on photos:

- **Matches:** JPEG re-encoding and colour or brightness changes move a hash by a few bits. Rotated and mirrored copies match through the dihedral hashes (about 8–16 bits); with `match_rotations = false` they don't.
- **Usually matches:** downscaled copies stay close, but small thumbnails can drift past 31.
- **Doesn't match:** crops of more than a few percent.
- **Unrelated photos:** about 128 bits apart.

Flat or nearly blank images (hash quality below `min_quality`) never match, since they all look alike to PDQ.

**Compatibility with other PDQ tools.** Apollo's hashes match Meta's reference implementation ([ThreatExchange `pdq/cpp`](https://github.com/facebook/ThreatExchange/tree/main/pdq/cpp)) bit for bit: hash, quality and all 8 dihedral hashes. This was checked on photos and synthetic images of many sizes, against the reference built without fused multiply-add. Builds that fuse can differ in a bit or two on near-flat images. Like Meta's file hasher, Apollo first resizes images larger than 512 px on a side to 512×512 (nearest neighbour), so lists exchanged with other PDQ systems work.

**Orientation.** The server decodes images upright (EXIF orientation applied, as for every model), and `apollo hash` does the same by default, so its hashes equal the ones the server computes and returns. `apollo hash --as-stored` hashes the pixels as stored, ignoring EXIF orientation, as Meta's tools do. With `match_rotations`, a list made either way matches.

### Returning hashes

With `emit_hashes = true`, each result also carries the PDQ hash the model computed, in `Value.hashes` (see [grpc-api.md → Results](./grpc-api.md#results)), so a client can add the hash of an image it later finds abusive to a list without keeping the image. With a list in the database, `AddTaskHashes` ([grpc-api.md → Blocklist](./grpc-api.md#blocklist)) adds a finished task's returned hashes to it directly, without the client sending them back, and `RemoveByReference` takes them off again by their reference. Hashes come back whether or not anything matched, and in every result view, so webhooks get them too.

- **Images:** one hash, of the image upright (EXIF orientation applied), with its quality and `at = 0`. It is the hash `apollo hash` prints for the file (not `--as-stored`).
- **Videos:** the hashes of the sampled frames, in time order, with `at` the frame's time in seconds. A frame within 8 bits of the last hash returned is left out, so a still shot gives one hash. Frames are hashed like images (resized to 512×512 only when larger than 512 px on a side), one at a time, so these are not [vPDQ](https://github.com/facebook/ThreatExchange/tree/main/vpdq) hashes.
- Hashes below `min_quality` are not returned: they would match unreliably.

Only the hash of the image as it is comes back, not its rotations and mirror images; with `match_rotations` a list entry made from it still matches rotated copies. Turning `emit_hashes` on or off changes the model's [cache key](./database.md#result-cache), so results cached before are not reused.

### Lists in the database

With `hash_source = "database"`, the list lives in the database instead of a file, under the name `list`, and changes while the server runs: entries are added and removed one write at a time, and every instance sharing the database follows. Matching works as with a file: the same distances, scores and categories.

```toml
[models.blocklist]
architecture   = "pdq"
hash_source    = "database"
list           = "known"
categories     = { 1 = "known", 2 = "spam" }
video_strategy = "every_second"
trigger        = { labels = [1, 2], threshold = 0.87 }

[blocklist]
poll_secs = 2                          # default
```

- **Lists are edited through the [`Blocklist` service](./grpc-api.md#blocklist)**, by the token subjects in the `blocklist` scope of [`[auth.scopes]`](#authscopes--what-a-subject-may-do-besides-its-own-tasks) only (authentication must be on): `CreateList`, `AddHashes`, `RemoveHashes`, `RemoveByReference`, `AddTaskHashes`, `ListHashes`, `GetVersion` and `GetHash`, on an instance whose models name the list.
- **A list must be created** before an instance can use it, with a `CreateList` call to a running instance whose models name it; it is never made by a first write, and a list missing from the database is an error, never an empty list. An instance loads each list its models name in full at startup (`starting (loading blocklists)`), before it runs any task. A list it can't read (the database doesn't answer within `[database].timeout` per read, or 30 s when that is `0`) fails the start. A list not created yet doesn't: the instance starts with it unloaded, logs a warning and counts `apollo_blocklist_sync_failures_total` on each poll, and its models fail their inputs as unavailable until the list is created. So on a first deployment, start the instances, then call `CreateList` once on any of them: that instance loads the list at once, the others at their next poll.
- **Each instance matches against its own copy**, kept in step with the database: every `poll_secs` it reads each list's version, and reads the changes since its copy's version when there are some. Each of these reads waits at most `[database].timeout` (30 s when that is `0`). A write through an instance applies to its copy before the write returns, so its next tasks see it; other instances see it within a poll. The exception: when the instance can't bring its copy up after the write (the database stops answering right after committing it, or the list diverged, below), the write still stands and returns its version, but the copy doesn't have it yet. That counts in `apollo_blocklist_sync_failures_total`, and the copy catches up at the next poll that succeeds (never, for a diverged list). An input is matched against one copy for the whole of a model's run on it: every frame of a video scan uses the version the scan started with, even if the list changes meanwhile. The stored result records the version it was matched against (`list_version`, per frame for a video, so a scan resumed from the frames it saved, after a retry or a restart, may mix versions), and results return the oldest and newest of them (`Value.list_versions`).
- **A copy that can't follow stays as it is.** When a poll fails (the database doesn't answer), the instance keeps matching against the copy it has, counts `apollo_blocklist_sync_failures_total` and logs once until a poll succeeds. The same happens while the list is missing from the database. When the database's list has diverged from the one loaded (made again under the same name, so another epoch, or at a lower version than the copy, as after restoring a database), the instance logs an error and keeps the copy for good: every later poll and every write through it counts a failed sync, even once the database's version catches up with the copy's, since the history behind it differs, and writes are never merged into the copy. Restart the instance to load the list again. An instance sees a restore only while the database's version is behind its copy's (at a poll, or a write through it): one that the database's version catches up with between two polls goes unseen, so restart every instance after restoring a database. A model whose list never loaded (one not created yet, or one added by a reload, before its first poll) fails its inputs as unavailable instead of matching against nothing.
- **Not cached.** The [result cache](./database.md#result-cache) skips these models: a cached answer would not see the list's changes.
- **Categories:** writes must use ids from the models' `categories`. An entry whose category no model on an instance names (another instance has a newer config, say) still matches there, under its id with no name, and counts `apollo_blocklist_unknown_category_total`.
- Hashes are stored lowercase, so a hash written in uppercase is the same entry. Each list holds at most `[blocklist].max_entries`.

## `[blocklist]` — lists in the database

Optional. Settings for `pdq` models with `hash_source = "database"` ([above](#lists-in-the-database)). Both apply on reload.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `poll_secs` | u32 | `2` | Seconds between checks for other instances' changes, from 1 to 3600. A check reads one record per list, and the changes only when there are some. A reload that changes it applies within a second, even partway through a long wait. |
| `max_entries` | u64 | `5000000` | The most entries a list may hold: a write that would take the instance's copy past it is refused. Instances writing at once may pass it by a little. At least 1. |

---

## Text models

A text model classifies UTF-8 text sent in a request's `text` (or as `TEXT` media). Five families of Hugging Face sequence-classification checkpoints load, by `architecture`:

| `architecture` | Loads | Example |
|----------------|-------|---------|
| `bert` | `BertForSequenceClassification` | `unitary/toxic-bert` (toxicity in English, multi-label) |
| `distilbert` | `DistilBertForSequenceClassification` | `distilbert/distilbert-base-uncased-finetuned-sst-2-english` (sentiment) |
| `xlm_roberta` | `XLMRobertaForSequenceClassification`, `RobertaForSequenceClassification` | `papluca/xlm-roberta-base-language-detection` (20 languages) |
| `modernbert` | `ModernBertForSequenceClassification` | `abacusai/Smaug-Toxicity-Perspective` (insults and threats in 13 languages, multi-label) |
| `deberta_v2` | `DebertaV2ForSequenceClassification` (v2 and v3) | `protectai/deberta-v3-base-prompt-injection-v2` (prompt injection) |

```toml
[models.toxicity]
architecture = "modernbert"
repo         = "abacusai/Smaug-Toxicity-Perspective"
revision     = "7c413b7a5653f3921cd6b105e797efa5a2261223"
trigger      = { labels = [0], threshold = 0.5 }   # 0 is TOXICITY
```

The repo needs a `config.json` (with `id2label`, which gives the labels, unless the model sets them; see [Labels of `vit` and text models](#labels-of-vit-and-text-models)), `model.safetensors`, and a `tokenizer.json`, or a `vocab.txt` for BERT-style models that ship only that (the standard WordPiece tokenizer is built from it, lower-casing as `tokenizer_config.json` says).

A `modernbert` repo's `classifier_pooling` says what its classifier reads of a window: `"mean"`, the mean of all tokens, or `"cls"`, the first token, which is also what a missing one means. Any other value fails the load, with an error that names it.

**Insults and threats.** `abacusai/Smaug-Toxicity-Perspective`, the example above, scores seven labels: `TOXICITY` (0), `SEVERE_TOXICITY` (1), `IDENTITY_ATTACK` (2), `INSULT` (3), `PROFANITY` (4), `THREAT` (5) and `SEXUALLY_EXPLICIT` (6).

- **Languages:** 13 by its page: Amharic, Arabic, Chinese, Dutch, English, French, German, Italian, Japanese, Polish, Portuguese, Spanish and Swedish.
- **Size:** a 1.2 GB download, and about 1.3 GB of memory. On an M1 Max, 32 GB, it classified 70 short texts a second on the CPU and 536 on Metal, where `unitary/toxic-bert` did 102 and 781. A 3,000-word text took 2.7 s on the CPU (`unitary/toxic-bert`: 1.7 s).
- **A signal for review, not for removal.** It learned from a data set whose makers ask that models made with it are not used to remove posts automatically. Let a person decide.
- **The limit.** With `threshold = 0.5` on `TOXICITY`, it found 56% of the insults in our own test and flagged 10% of the clean texts: 2,166 real posts in 10 languages, from sets that no model in the test had learned from. By language the clean texts flagged went from 1% to 34%, and the insults found from 11% (Icelandic, which its page does not name) to 90%. `unitary/toxic-bert` found 18% and flagged 11% of the same posts. Set the limit on texts of your own, with [`apollo calibrate`](./operations.md#threshold-calibration).

**Scores.** A multi-label model (`problem_type = "multi_label_classification"` in its `config.json`, or `multi_label = true`) scores every label on its own with a sigmoid; otherwise the labels' scores are a softmax and sum to 1. Like image models, a result has the top 5 labels plus any above 0.90.

**Long text.** Text is split into overlapping windows of `max_tokens` tokens (128 by default, a quarter of it shared with the next window), each classified on its own; a label's score is its highest in any window, so a passage anywhere in the text counts. A window's score is about the whole window, so smaller windows find a short passage in a long text better, while larger ones give each window more context. Measured with `unitary/toxic-bert`, one toxic sentence in 3,000 words of neutral text scored:

| `max_tokens` | Sentence at the start | In the middle | At the end |
|---|---|---|---|
| 512 | 0.66 | 0.03 | 0.09 |
| 128 (default) | 0.89 | 0.46 | 0.88 |
| 64 | 0.95 | 0.80 | 0.96 |

The same text without it scored 0.001. `abacusai/Smaug-Toxicity-Perspective` follows the same line: with a mild insult in the same three places, its `TOXICITY` was 0.75, 0.28 and 0.44 at 512 tokens, 0.87, 0.61 and 0.83 at 128, and 0.91, 0.73 and 0.85 at 64 (0.04 without the sentence). Text shorter than a window is classified in one piece, so short texts are unaffected.

Text models take no `video_strategy` (they run no video scans), nor the `siglip` or `pdq` fields; their `trigger` says when their results fire, and marks segments when they classify text read from a video. They work in plans like any model; a plan's steps that read the input all need to accept it, while a step `from` an OCR step classifies the text that step read.

---

## Reading text in images (`paddleocr_vl`)

A `paddleocr_vl` model reads the text in images and video frames (OCR) with [PaddleOCR-VL](https://huggingface.co/PaddlePaddle/PaddleOCR-VL), a 0.9B vision-language model that reads 109 languages. It gives the text, not scores: chain it to [text models](#text-models) with a plan step's `from` to classify what it read (see [plans](#plansname--staged-gated-model-execution)).

```toml
[models.ocr]
architecture   = "paddleocr_vl"
repo           = "PaddlePaddle/PaddleOCR-VL"   # 1.9 GB download
video_strategy = "text_frames"
timeout        = 60                            # per image or frame
# max_pixels     = 602112                     # the defaults
# max_tokens     = 512
# min_confidence = 0.2

[strategies.text_frames]                       # a frame every 2 s
[[strategies.text_frames.sampling]]
step   = 1
method = "fps"
fps    = 0.5
```

**How an image is read.** The image keeps its shape and is scaled to at most `max_pixels`. The model is made to read text regions, not whole scenes: given a busy video frame, it missed a clear caption or made text up, where it read the caption at once from a strip holding it. So an image is read in three overlapping horizontal bands, each half its height and a quarter apart, so any line under a quarter of the image's height lies whole in one of them. Lines read twice where bands overlap are kept once, in their place (the lines two bands share end the one's reading and start the other's, in the same order, which tells copies from look-alike lines such as numbered items or repeated names); a line cut by a band's edge, read as a fragment or with garbled characters, gives way to the whole line from the next band. One case stays ambiguous: a short line just above a longer one that begins with it ("haha" above "hahaha") can merge into it, as a cut fragment would; its words stay in the text. Images under 448 pixels high (after scaling) are read whole, and so are images too small for half of them to keep their scale (a band is read at no fewer than the model's minimum of 147,384 pixels): with `max_pixels` under 294,768, images are read whole, except very thin strips that the model's minimum scales up. `max_tokens` counts the tokens of all of an image's bands together.

**No text.** Given an image without text, the model makes some up ("The quick brown fox…", "1", a note that the image holds no chart), unsure of it from the first token on. A read whose first token is less likely than `min_confidence` is dropped, and the model stops there, so images without text are also the quickest. Measured on whole images, made-up text started at 0.03–0.11 and real text at 0.57–1.00; read in bands, small text on a busy photo that the whole image gave at 0.10 started at 0.9.

**Video.** The model's `video_strategy` picks the frames, as for an image model; early exit, `confirm` and `refine` work from scores, so they do nothing here (the model may share a strategy that uses them). Frames are extracted upright (a phone video's rotation applied) at the size the model reads them at. Text read on consecutive frames is merged into one part (whitespace and line breaks aside), with the times of the first and last frame it was on; a frame without text ends a part. When a text model classifies the parts, the frames without text count as clear: a segment never spans one, and they bound the segments. An interrupted scan (a crash, a restart) reads its frames again on resume.

**Cost.** Reading is far slower than classifying, and best on a GPU. Measured on an Apple M1 Max, per image at the default `max_pixels`:

| | 0.6 MP image (e.g. a 1080p frame) | Small image (≤ 0.25 MP) |
|---|---|---|
| Metal | 1.6–2.0 s | 0.4–0.9 s |
| CPU (10 cores) | ~14 s | 3–4.5 s |

The weights take about 3.8 GB of memory (read as f32), so raise `[app].max_memory` (4 GB by default) to fit them next to your other models, or Apollo refuses new work once they are loaded. On a CPU, lower `max_pixels` (at 0.4 megapixels, digits and punctuation started to slip on the test images), sample video sparsely, and keep `timeout` above a frame's reading time. The model reads one image at a time (`max_concurrent` does not batch its reads), each image answered as soon as it is read; a video's frames are read one after another, each within `timeout`. Images of different tasks queue for the model, and as for any model, `timeout` counts from when an image joins that queue, so raise it when many images may wait at once. An image whose sides are more than 200 times apart cannot be read and fails at once. Results are cached like any model's: the same image or video is read once. With several instances, set the model's `max_pending` (e.g. `2`) so an instance takes only as many OCR tasks as it can keep busy, and leaves the others to an instance with room (see [operations.md → Several instances](./operations.md#several-instances-sending-work-to-a-less-busy-one)).

**What reads well.** Captions and memes, chat screenshots, watermarks, signs, documents, text in other scripts (Chinese read correctly), faint, rotated and script fonts. Text much smaller than the image (22-pixel print on a 1080p frame read correctly at 0.6 megapixels) depends on `max_pixels`.

---

## Taxonomy files (`siglip`)

A `taxonomy_file` defines grouped, prompt‑backed categories for a `siglip` model. It's a **two‑level tree**: top‑level tables are **parent** categories (each needs an integer `id`); nested tables are **child** categories (each needs an `id`, a list of `prompts`, an optional `aggregation`, and an optional `threshold`).

SigLIP scores each prompt independently against the image; a child's score is the **aggregation of its own prompts** — `mean` (default), `average` (alias for mean), or `max` — then calibrated (see [Scores](#siglip-scores)). Use `max` when the prompts are alternatives (any one matching should light the category); use `mean` when they're corroborating evidence for the same concept.

All prompts (taxonomy or `labels`) are encoded when the model loads. That's the slow part of loading — about 35 s for ~1,000 prompts on an 8‑core CPU — so the result is cached in an `apollo-prompt-embeds` folder inside the model's Hub cache directory and reused on later loads (well under a second). Changing a prompt, the model revision, or the tokenizer starts a new cache entry automatically; deleting the folder is always safe. A `path` model has no Hub cache directory, so its prompts are encoded at every load.

At inference, each child that scores at/above its threshold is returned as a flat `Prediction` whose `label` is the **child id**, highest first and capped by `max_results`. The threshold is the child's own `threshold` (a number from 0 to 1 with at most 2 decimals) when it sets one, else the model's `score_threshold`. Categories differ in how high SigLIP scores them, so a per-category threshold lets each be tuned on its own; `apollo calibrate --write` sets them from labelled examples (see [operations.md → Threshold calibration](./operations.md#threshold-calibration)). (Parent grouping is not carried on the wire — reconstruct parent→child from the taxonomy file if you need it.) Parent ids and child ids live in separate namespaces; ids are arbitrary unique `u32`s.

```toml
[scene]
id = 2

[scene.nature]
id = 2001
prompts = ["a nature landscape", "a forest", "mountains or hills", "a beach"]
aggregation = "max"      # alternatives, not a conjunction
threshold = 0.35         # this category's own cut-off (else score_threshold)
```

See [`taxonomy.example.toml`](../taxonomy.example.toml) for a full example.

### SigLIP scores

SigLIP's own sigmoid probabilities against short prompts are tiny: a clear match such as a dog photo against "dogs" scores about 0.006, and unrelated categories about 0.00001. Apollo therefore reports every SigLIP score (a label's, or a category's after aggregation) shifted by 7 on the logit scale: `sigmoid(logit(p) + 7)`. A clear match then scores about 0.5–0.9 and noise about 0.00–0.10, so thresholds of two decimals are enough. The shift is monotonic: the order of the labels is exactly SigLIP's. An old threshold maps to `sigmoid(logit(t) + 7)` on the new scale, rounded to two decimals: `0.00001` becomes about `0.01`. It was tuned on `google/siglip-base-patch16-224` with a 117-category taxonomy; on that set a `score_threshold` of 0.20 kept every clear and every weaker-but-correct top category (0.24 and up) and dropped nearly all noise.

---

## Validation

`apollo start` and `apollo reload` validate the config before using it and report **all** problems at once; at startup that exits with status 78, and a reload is refused, keeping the running config. Enforced rules include:

- **Strategies:** `confirm` at most 8 with `confirm_window` in (0.05, 5] s, and only for models that define `trigger`; at least one sampling step; unique `step` numbers; each method's required parameter present (`fps`→`fps`, `uniform`→`count`, `every_nth`→`nth`, `scene`→`threshold`, `refine`→`min_score` + `window` + `fps`); `min_gap` only on `scene` and ≥ 0; `refine` steps after all others, with `min_score` in 0..1, `window` in (0, 60] s and `fps` in (0, 60]. A model using a strategy with `refine` must define `trigger`, with a `threshold` above the step's `min_score`. A `paddleocr_vl` model is exempt from both rules: `confirm` and `refine` do nothing for it.
- **Models:** every architecture but `pdq` needs `repo` or `path`, not both; `revision` only with `repo`; a `path` must be a folder that exists and can be listed, and every file in it readable (they are hashed when the config is applied), and `path` is not for `pdq`; a `device` must parse (see [Devices](#devices)) and is not for `pdq`, and at startup and on reload it must open; a `scan` names at least one label, its own or the trigger's, and a threshold from 0 to 1; text models cannot set `video_strategy`; `multi_label` only applies to text models, and `max_tokens` to text models (at least 16) and `paddleocr_vl` (at least 1); `max_pixels` (at least 147384) and `min_confidence` (0 to 1) only apply to `paddleocr_vl`, which cannot set `trigger` or the `siglip` fields; a `pdq` model needs a `hash_list` whose lines parse and name its `categories`, or, with `hash_source = "database"`, a `list` name (and no `hash_list`); `list` only applies with `hash_source = "database"`, and models sharing a `list` must have the same `categories`; a `pdq` model cannot set `labels`, `taxonomy_file`, `prompt_template`, `score_threshold` or `max_results` (while the `pdq` fields are rejected on other architectures); `video_strategy` must name a defined strategy; `trigger` must list at least one label (and a model's `early_exit` is refused: it is `trigger` now), and with labels from `id2label`, `labels_file` or a `path` folder's `config.json` only ids of those labels (the same for `scan`); `labels` and `taxonomy_file` are mutually exclusive, and a `siglip` model needs one of them; a referenced `taxonomy_file` must exist on disk and parse; `labels` only applies to `siglip`, and `id2label` and `labels_file` only to `vit` and text models; an `id2label` has ids from 0 to one less than its number of labels with none missing, and non-empty, distinct names, and so does a `labels_file`, which must be readable, unless `id2label` is set (see [Labels of `vit` and text models](#labels-of-vit-and-text-models)). An error names the model and the key, e.g. ``model 'nsfw': `id2label` id 1 is missing (ids run from 0 to 2)``.
- **Plans:** each compiles against the models, as [Compiling](#plansname--staged-gated-model-execution) describes; the error names the plan and the step.
- **Judges:** the name is 1 to 64 letters, digits, `.`, `_` or `-`; the `policy` file can be read and is UTF-8; `max_queued`, `default_deadline_seconds` and `max_deadline_seconds` are at least 1, and the default deadline is at most the maximum. The error names the judge and the key. Every judge's policy is also checked against the models: its keys, the models, labels and triggers it names, and its own rules. Each problem is one line with the judge, the policy's file, the key and what is wrong, e.g. ``judges.profiles: /etc/apollo/profiles.toml: sets[0].labels[1].evidence[0].model: model `nsfw` is disabled``. Labels that come from a model's repo are not known here; they are checked once they are known.
- **Subject limits:** `max_subject_parts` is at least 1 and `max_subject_bytes` at least 1 byte. Only when the config has a judge, `max_subject_bytes` is also at least `max_text` and at most `max_request_bytes`, except where that one is `0`.
- **Taxonomies:** unknown fields in a category are refused; a category `threshold` must be a number from 0 to 1 with at most 2 decimals, as must a `siglip` model's `score_threshold`.
- **Listeners:** no port may be 0 (`[health].agent_port = 0` is off). The gRPC port, the health port and the agent port (when `[health]` is enabled) and the metrics port (when `[metrics]` is enabled) must differ wherever their addresses overlap: the same address, `0.0.0.0` and any IPv4 address, or `::` and any address. Validation compares the hosts as written (a hostname matches only itself and the wildcards); `apollo start` then compares the addresses they resolve to before anything binds, so a hostname that resolves to another listener's address fails the start too. `drain_delay_secs` and `drain_timeout_secs` are at most 3600, and `max_connection_age_grace_secs` is at least 300. `[health].degraded_at` is above 0 and at most 1.
- **App and models:** `max_concurrent` is at least 1; `max_concurrent_bulk`, when set, is at least 1 and at most `max_concurrent`; `log_level` is a known level; `[inference].cpu_threads`, when set, is at least 1; `max_memory`, `max_download`, `max_text`, `max_request_bytes` and `max_subject_bytes` are sizes; `[auth.scopes]` holds no empty subject; `[webhook].secret`, when set, is not empty.
- **Database:** selecting `surrealdb` requires `[database.surrealdb]`; `postgres` is refused, as it is not supported yet.
- **Blocklists:** `[blocklist].poll_secs` from 1 to 3600, `max_entries` at least 1.

---

## CLI reference

```text
apollo start [--config PATH] [--endpoint HOST] [--port N] [--webhook-url URL] [--health-port N]
             [--metrics-port N] [--daemon]
apollo stop  [...]                       # gracefully stop a running daemon
apollo status [--json] [--watch [-n SECONDS]]   # is it running, and what is it doing
apollo reload [--json]                   # apply the edited config without a restart
apollo drain [--undo]                    # take the server out of rotation, or back in
apollo calibrate --model NAME --data DIR|FILE.jsonl [--label L]... [--target-precision 0.95]
                 [--json] [--write] [--config PATH]
apollo config get    <key> [--config PATH]
apollo config set    <key> <value> [--config PATH]
apollo config remove <key> [--config PATH]
apollo policy check FILE [--config PATH] # check a judge's policy file against the config
apollo judge try --subjects FILE.jsonl (--judge NAME | --policy FILE) [--config PATH]   # judge subjects from a file
apollo hash PATH... [--category ID] [--min-quality 50] [--as-stored]   # PDQ hashes, for block lists
apollo keygen                            # print a PASETO v4 keypair (PASERK)
apollo token --subject NAME [--expires 30d] [--secret-key-file PATH]
apollo publish-key [--public-key KEY | --secret-key-file PATH] [--replace] [--config PATH]   # share the public key
apollo revoke (--id ID | --token TOKEN | --subject NAME) [--undo] [--config PATH]
apollo accept-secret [--config PATH]     # accept the changed subject secret
```

- **`start`** loads the config, applies **run‑only** overrides (`--endpoint`/`--port`/`--webhook-url`/`--health-port`/`--metrics-port` do **not** persist to the file), validates, and serves. `--webhook-url` replaces `[webhook].url` and turns delivery on (also over `enabled = false`), or enables delivery to that URL when the section is absent. `--health-port` and `--metrics-port` replace `[health].port` and `[metrics].port`; they don't turn those listeners on. The first `SIGTERM` or Ctrl-C drains and stops the server (see [operations.md → Stopping](./operations.md#stopping)); a second one stops it at once. `--daemon` re‑executes the binary detached, writing `apollo.pid` and logging to `apollo.log` in a private per‑user state directory (`~/.local/state/apollo` on Linux, `~/Library/Application Support/apollo` on macOS).
- **`status`** reports whether the server is running and its live state:
  - version, PID, uptime, phase (`starting` with its step, `serving`, `draining` or `stopping`, and `drained` after `apollo drain`), listen address, TLS/auth, config file (with its generation and when it was reloaded, after a reload), database, and log file;
  - the default device (`[app].device`), memory in use against `max_memory` (measured as for `max_memory`: physical footprint on macOS, resident set size elsewhere), and each memory budget with its footprint and limit (see [Devices](#devices));
  - the queue (the interactive tasks that run here, and those waiting in the database against `max_pending`), the bulk work (the same of bulk Classify tasks against `max_pending_bulk`, and the slots they and the judges hold), and the load: utilization, the weight for load balancers and any degraded reasons;
  - per place where tasks wait (`any` for Classify tasks, `main` for Judge tasks): how many wait in the database, interactive and bulk (Judge tasks are bulk), and how long ago the oldest was accepted, as [`apollo_place_waiting`](./operations.md#prometheus-metrics) has them;
  - with a shared database, whether its contact is `ok` or `stale` (see [database.md → Health checks and the database](./database.md#health-checks-and-the-database));
  - task counts by state, and pending webhook deliveries. These come from the database, which they wait for as long as `[database].timeout`, and never more than 5 s. If it doesn't answer in time, they show `database unavailable` (in `--json`, `tasks` and `webhook.pending` are `null`);
  - per [list in the database](#lists-in-the-database): the version and entries of the server's copy (or `not loaded`), the list's version in the database when it differs (read within the same limit), and failed syncs;
  - per judge: its state, with the reason when it is unavailable, its tasks that wait in the database (`queued`), its unfinished ones there against `max_queued`, those being judged here, missed deadlines, the start of its policy's revision, and its policy's warnings (see [operations.md → Judges](./operations.md#judges));
  - each plan a failed `stop_if` check disabled, with the reason;
  - per model: its source (repo or `path` folder), loaded or not, its device (with `auto` resolved), input size, queued requests, batch size, images classified, and last use.

  `--json` prints the same as JSON; memory in use is `memory.used_bytes` (earlier builds named it `memory.rss_bytes`). The exit status is `0` when running and `3` when not (like `systemctl status`).

  `--watch` (`-w`) keeps the view open and refreshes it in place every second (`-n 0.5` for twice a second; minimum 0.2) until Ctrl‑C, adding live throughput: images per second per model and in total. If the server stops or restarts, it shows that and waits for it. With `--json`, `--watch` prints one JSON object per line per refresh (`time`, `running`, `status`, `rates`, `error`); when the output is not a terminal, each refresh is printed in sequence instead of redrawn. The server answers on a Unix socket, `apollo.sock`, in its private per‑user state directory next to `apollo.pid` (`~/.local/state/apollo` on Linux, `~/Library/Application Support/apollo` on macOS), so only the same OS user can query it — run `apollo status` as that user and with its `HOME`, e.g. `sudo -H -u apollo apollo status` for a server running as `apollo`. The place follows `HOME` (and `XDG_STATE_HOME` on Linux), not the login session: systemd's `User=`, SSH, cron, `su -` and `sudo -H` all find it as long as they see the same `XDG_STATE_HOME` — unset by default; if you set it, set it in the unit's `Environment=` too, since one exported in a shell profile reaches only login shells. A command run with another user's `HOME` (plain `sudo` on macOS, `sudo -E`) or `XDG_STATE_HOME` (`sudo -E`, `su` or `runuser` without `-l`) looks in that user's directory. Where the state directory can't hold a socket (a socket path, the state directory plus `/apollo.sock`, over 107 bytes on Linux or 103 on macOS, or a home on a filesystem without sockets, such as sshfs), a Linux server that has `XDG_RUNTIME_DIR` (a login session) uses `$XDG_RUNTIME_DIR/apollo/apollo.sock` instead and logs a warning; only sessions with the same `XDG_RUNTIME_DIR` reach it there, not `sudo`, cron or systemd units. Otherwise (and always on macOS) the server runs without the socket and logs `status socket disabled`. `status`, `reload` and `drain` look in the runtime directory second, with the same limit. That also finds a server from an earlier build started in a login session: earlier builds put the socket in `$XDG_RUNTIME_DIR/apollo/` whenever the server had `XDG_RUNTIME_DIR`, and in the state directory otherwise. The socket answers once tasks are recovered, so the `starting` step it shows is `loading models`. Before that, until the gRPC port is bound (while the database opens and auth is set up), `apollo status` says the server isn't running (it has no PID file yet), and while the blocklists load or tasks are recovered, that it didn't answer on its socket; the health port shows those steps (`/readyz`, and `/readyz?verbose` from loopback).
- **`reload`** re-reads the config file and applies it to the running server, then reports which models were added, reloaded, kept or removed, and which changed settings need a restart. An invalid config is rejected and the running one stays. `SIGHUP` does the same. See [operations.md → Live config reload](./operations.md#live-config-reload).
- **`drain`** takes the running server out of load balancers' rotation without stopping it: its readiness checks fail and its weight is 0, while it still serves what it is sent and takes no work over from other instances. `--undo` takes it back. It prints what changed, and fails when no server answers on the status socket, as during startup until tasks are recovered. A restart starts undrained. See [operations.md → Taking an instance out of rotation](./operations.md#taking-an-instance-out-of-rotation).
- **`calibrate`** measures a model's precision, recall and F1 on labelled examples over a range of thresholds (0.05–0.95, and down to 0.0001 for low-scoring labels), and recommends the lowest threshold reaching `--target-precision`. `--write` stores it in `trigger.threshold`, or per category in the model's taxonomy file. See [operations.md → Threshold calibration](./operations.md#threshold-calibration).
- **`config get|set|remove`** edit the file by **dotted key** (e.g. `models.nsfw.repo`), format‑preserving. `set` creates missing tables — and a default `[app]`‑only file — as needed.
- **`policy check`** checks a policy file against the models and plans of the config. The file doesn't have to belong to a judge; its path is relative to the working directory. The command only reads local files: it uses no network and writes nothing. It prints, each only when there is something to say:
  - the errors, all of them, each with the file and the key;
  - the warnings: what is allowed but likely wrong, such as a plan that can stop before a model the policy requires, or one that gives a result the policy leaves out. They are only looked for in a policy without errors;
  - the labels without evidence, on which a judge without a language model abstains;
  - what was not checked: the labels of a model that the config doesn't give, such as those that come from its repo (also when the repo is in the cache), and the plans that don't compile;
  - the models whose video scan takes its labels or threshold from `trigger`: changing that trigger makes every earlier result of the model stale, those of images too.

  The last line gives the number of errors or warnings, or says that the policy is fine. The exit status is `0` without errors, also with warnings, and `78` when the policy has errors or when it or the config can't be read. Other problems in the config, such as another judge's wrong policy, don't change the result. See [policy.md → Checking a policy](./policy.md#checking-a-policy).
- **`judge try`** judges the subjects of a JSONL file in this process, without a server, by the policy of a configured judge (`--judge`) or of a file (`--policy`). It prints what the judge made of each, by line number, and with expected answers in the file the precision and recall of each label. It loads the models, downloads those that aren't cached, and stores nothing. The exit status is `0` when every subject was judged, also when an expected answer was wrong, `1` when one wasn't or on another failure, such as a bad line in the file, and `78` when the config or the policy can't be used. See [policy.md → Trying and measuring a policy](./policy.md#trying-and-measuring-a-policy).
- **`hash`** prints the PDQ hash of each image given (directories are searched recursively), upright (EXIF orientation applied, as the server decodes it), so the hashes equal those a `pdq` model with `emit_hashes` returns. `--as-stored` hashes the pixels as stored instead, so the hashes equal those of Meta's PDQ tools. With `--category`, each line is a block-list entry (`<hash> <category>  # file (quality N)`) ready to append to a `hash_list`. Images below `--min-quality` are skipped with a note on stderr.
- **`keygen`** prints a fresh public/secret PASERK keypair.
- **`token`** signs an API token with the secret key. The key is read from `--secret-key-file` (a bare PASERK or `keygen` output), else the `APOLLO_SECRET_KEY` env var, else the server's local keypair file (`auth.key` in the state directory). `--expires` accepts `s`/`m`/`h`/`d`/`w` suffixes; omit it for a non‑expiring key. The token goes to stdout (it goes in the client's `authorization` metadata) and its id to stderr.
- **`revoke`** adds a token id or a subject to the revocation file (see [Authentication](#auth--authentication)); running servers apply it within ~10 s.
- **`accept-secret`** makes the database accept the secret in the file of `[privacy].subject_key_secret_file`, after you changed it on purpose (see [`[privacy]`](#privacy--the-secret-for-subject-hashes) for the steps). It opens the configured database, SQLite or SurrealDB, and brings its schema up to date as a start does. It prints the key id accepted before and the new one, and how many judge tasks of all owners were made under other secrets. It never prints the secret. When the database accepts the secret already, it says so and changes nothing. The exit status is `78` when the config gives no usable secret, and `1` on another failure, such as a SQLite file that doesn't exist: the command never makes one.
