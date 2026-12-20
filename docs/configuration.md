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

The server **exits at startup if no `[models.<label>]` section is defined** — there would be nothing to serve. Unknown keys are rejected (`deny_unknown_fields`), so a typo fails fast rather than being silently ignored.

Relative `taxonomy_file` paths inside a model are resolved against the **config file's directory**.

A running server picks up an edited file with `apollo reload` (or `SIGHUP`), without a restart; a few settings (the listen address, TLS, auth, the database, the device, …) still need one. See [operations.md → Live config reload](./operations.md#live-config-reload).

### Units

- **Sizes** are a bare byte count or a number with a binary suffix: `kb`/`kib`/`k`, `mb`/`mib`/`m`, `gb`/`gib`/`g`, `tb`/`tib`/`t` (all powers of 1024), or `b`. Case and spaces don't matter, and decimals such as `1.5gb` work. Zero in any spelling (`0`, `0mb`) means "no limit / off". A value that is not a size, or an empty one, fails config validation with an error naming the key.
- **Durations** in `retention` and cache TTLs use compact forms like `30d`, `12h`, `90m`, `3600s`: a whole number and one unit, `s`, `m`, `h`, `d` or `w`.

---

## `[app]` — application‑wide settings

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `endpoint` | string | `"0.0.0.0"` | Bind host/IP. (The example uses `127.0.0.1` for local‑only.) |
| `port` | u16 | `8080` | Bind port. |
| `cache_dir` | string | *(none)* | Optional directory for model/download caches and staged uploads (`uploads/`; without it, a per-user cache directory). Servers with different databases must not share it: each removes, when it starts, uploads over an hour old that no unfinished task in its own database reads. |
| `max_concurrent` | u32 | `20` | Most tasks this instance runs at once, whatever their models: fetching their input and running their models (your VRAM and memory budget). A task past it waits queued, its claim kept, until a running one ends; a cancel ends it at once. Restart-only. |
| `idle_timeout` | u32 (secs) | `300` | How long a model stays resident while idle before its weights are unloaded, unless it sets `keep_in_memory`. |
| `log_level` | string | `"info"` | `trace`/`debug`/`info`/`warn`/`error`. The `RUST_LOG` env var overrides this at startup. |
| `max_memory` | size | `"4gb"` | Soft ceiling on the server process's memory. New work is rejected with `RESOURCE_EXHAUSTED` while usage is above it (`0` = off). On macOS usage is the process's physical footprint (what Activity Monitor and `footprint` show), which includes Metal GPU buffers; on Apple Silicon these hold the model weights and activations and are not part of the resident set size. Elsewhere it is the resident set size, so CUDA device memory is not counted. |
| `max_pending` | u32 | `1024` | Max items queued or in‑flight before submissions are rejected with `RESOURCE_EXHAUSTED`, tagged `apollo-overloaded: queue` (backpressure). `0` = off. A model can have its own limit too (`[models.<label>].max_pending`). |
| `max_retries` | u32 | `3` | Times a step is retried after a **transient** failure (network error, HTTP 5xx/408/429, model timeout or load failure, inference error, a short ffmpeg step timing out or ffmpeg briefly failing to start): a failed fetch is re‑fetched, a failed step re‑runs while finished ones are kept. A fetch's retries count toward each step that reads its content. Retries wait 1 s, 2 s, 4 s, … up to 30 s; a cancel ends the wait. Permanent failures (refused URL, HTTP 4xx, undecodable or over‑limit input) are not retried. `0` = no retries. |
| `node_id` | string | *(kept in the state dir)* | This instance's name among instances sharing one database: its uploads and local-file inputs stay with this name, and other instances fail them only once their lease has lapsed for ten leases. 1 to 64 letters, digits, `.`, `_` or `-`. Without it, an id is made on first start and kept in the state directory (one per upload directory). Set it where the state directory doesn't survive a restart (containers). Restart-only. |
| `device` | string | `"auto"` | Compute backend for the models. `auto` picks the first that initializes: CUDA (only in `cuda` builds), then Metal (macOS), then CPU. `cpu` always uses the CPU, even on a GPU machine. `metal` / `cuda` pin that backend and fall back to CPU, with a warning, if it can't be used. |
| `drain_delay_secs` | u32 (s) | `0` | How long a stop keeps serving after `SIGTERM` or Ctrl-C, while it reports itself unready so load balancers stop sending it work. At most 3600. Applies on reload. See [operations.md → Health checks and load balancers](./operations.md#health-checks-and-load-balancers). |
| `drain_timeout_secs` | u32 (s) | `15` | How long a stop then waits for the calls still open (an upload or a `ClassifyStream`, say) and the tasks running on this instance before it cuts the calls and hands the unfinished tasks back. A `Classify` waiting in `wait_seconds` doesn't hold it: it returns the task as it is, unfinished, when this wait begins (after the drain delay). At most 3600; `0` = no limit: a stop then waits until every call has closed and every running task has finished, which for a long video can take hours, unless a second `SIGTERM` or Ctrl-C forces it. Applies on reload. |
| `max_connection_age_secs` | u32 (s) | `0` (off) | How long a gRPC connection stays open before it is told to finish (`GOAWAY`), give or take 10% so connections opened together don't all go at once. Its client then opens a new one, which an L4 or DNS balancer may send to another instance. Restart-only. See [operations.md → Several instances](./operations.md#several-instances-sending-work-to-a-less-busy-one). |
| `max_connection_age_grace_secs` | u32 (s) | `300` | How long the calls still open on such a connection then get before it is cut. At least 300, the longest `wait_seconds`. Restart-only. |

**CPU threads.** Inference on the CPU uses one thread per physical core the server may run on: the performance cores on Apple silicon, and on Linux no more than its CPU affinity (`taskset`) and container CPU limit allow. The count is logged at startup (`CPU threads for inference`). To use fewer, for example when other heavy processes share the machine, set `CANDLE_NUM_THREADS` (or `RAYON_NUM_THREADS`) in the server's environment.

**CPU speed features.** Three build features make inference on the CPU faster, at the cost of bit-for-bit reproducible scores: they move in the last digits (at most 1e-5; no label changed in testing). They are off by default; enable them with `cargo build -p apollo --release --features <name>[,<name>]`. A build with any of them (or a model on another device) keeps result-cache entries of its own.

| Feature | Where | Effect (measured) |
|---|---|---|
| `accelerate` | macOS | Matmuls on Apple's BLAS (the AMX units on Apple silicon): 1.7–3.7× faster CPU inference. |
| `avx512` | x86-64 CPUs with AVX-512 (AMD Zen 4/5, Intel Xeon) | `gemm`'s AVX-512 matmul kernels: images, video and long texts 1.2–1.7× faster, batched short texts 1.2–1.3×. Small matmuls (a few tokens) stay on the AVX2 kernels, so single short texts are not slower. |
| `fast-gelu` | any CPU | Vectorized GELU: 1.1–1.2× on BERT and ViT models. `CANDLE_FAST_GELU=0` turns it off at run time. |

---

## `[webhook]` — outbound delivery

Optional. Omit the whole section, or set `enabled = false`, to disable delivery and let clients poll. See [webhooks.md](./webhooks.md) for semantics. Instances sharing one database need the same `url` (and `secret`): each sends only the pending events of its own receiver.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `enabled` | bool | `true` | Send webhooks. `false` turns delivery off but keeps the settings: nothing is sent, nor kept to send once it's on again. `--webhook-url` turns it on for a run. |
| `url` | string | *(required if section present)* | gRPC receiver target. Scheme selects transport: `https` = TLS, `http` = plaintext. Path is ignored. |
| `secret` | string | *(none)* | Shared secret. When set, each delivery is signed: `x-apollo-webhook-signature` = `v1=` + hex HMAC‑SHA256 over the delivery timestamp and the exact payload bytes (see [webhooks.md → Signing](./webhooks.md#signing-and-authenticity)). |
| `redelivery_secs` | u32 | `60` | Background retry interval for failed deliveries. `0` disables periodic retry (still retried on restart). |

---

## `[auth]` — authentication

**On by default.** Every `Inference` and `Blocklist` RPC must carry a valid PASETO v4 token (health and reflection stay open). The section is optional: with no `[auth]` at all, authentication is still enabled.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `enabled` | bool | `true` | Require a token on every `Inference` and `Blocklist` RPC. Set `false` only on a trusted network — anyone who can reach the port can then submit work and read results (the server logs a warning at startup). `Blocklist` then refuses every call. |
| `public_key` | string | *(none)* | PASERK‑encoded v4 **public** key (`k4.public.…`) used to verify tokens. When unset, the server uses a **local keypair** (below). On a shared SurrealDB it is also stored in the database if none is; a different stored key refuses the start. |
| `admin_subjects` | list | `[]` | Token subjects that may read, cancel and delete **every** task. Everyone else only sees tasks created by their own subject. |
| `blocklist_subjects` | list | `[]` | Token subjects that may use the `Blocklist` service: create the [lists in the database](#lists-in-the-database), add and remove their hashes, and read them. Nobody else may, admins included, and nobody may with authentication disabled. Being listed gives no access to other subjects' tasks. Give every instance sharing a database the same list. |
| `revocation_file` | string | `<state dir>/revoked_tokens` | Revoked token ids / subjects, written by `apollo revoke` and re‑read by running servers within ~10 s. Relative paths resolve from the config file's directory. On a shared database `apollo revoke` also stores the revocation there, and servers apply both lists. |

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

**Task ownership.** Every task records the subject (`sub`) of the token that submitted it. `GetTask`, `WatchTask`, `CancelTask` and `DeleteTask` from any other subject return `NOT_FOUND` — the same answer as for an id that does not exist — unless the caller's subject is in `admin_subjects`. Tasks submitted while authentication was disabled have no owner and are visible only to admins once it is on. Give each client (or tenant) its own subject.

**Revoking tokens.** `apollo token` gives every token a random id and prints it on stderr. To revoke without rotating the keypair:

```bash
apollo revoke --id 3f9c…             # one token, by the id `apollo token` printed
apollo revoke --token "v4.public.…"  # one token, reading its id from the token
apollo revoke --subject ci-runner    # every token of a subject (incl. tokens minted before ids existed)
```

Each command appends a line (`id <id>` or `subject <name>`) to the revocation file; running servers pick it up within about 10 seconds. On a database instances share, it also stores the revocation there, so every instance applies it. `apollo revoke --undo …` takes a revocation back, from this host's file and the database (an instance whose own revocation file lists it keeps refusing it). The file is plain text: deleting a line also un‑revokes, unless the database revokes it too. Run `apollo revoke` as the server's OS user, with `--config <the servers' config>` whenever the servers don't use the standard config path: that config's `[database]` is where instances sharing a database read revocations, and its `revocation_file` the file it writes. Without a config it changes only this host's file, and says so. If the file becomes unreadable, the server keeps the last list it loaded.

Clients send the token in the **`authorization`** metadata header (with or without a `Bearer ` prefix). See [grpc-api.md → Authentication](./grpc-api.md#authentication).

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
| `max_download` | size | `"512mb"` | Per‑input download cap (also the upload cap for `ClassifyStream` and inline `media.data`; an `expected_size` over it is refused before the content is accepted, and on `ClassifyStream` before any is sent). `0` = unlimited. |
| `connect_timeout` | u32 | `10` | Seconds a download may take to connect: the DNS lookup, TCP and TLS together. `0` = no limit of its own (`read_timeout` then covers connecting too). |
| `read_timeout` | u32 | `30` | Seconds a download may wait for the next piece of its content. The first answer may take `connect_timeout` and `read_timeout` together (40 s with the defaults). `0` = no limit. |
| `download_timeout` | u32 | `600` | Seconds one download may take altogether, so a server that sends a few bytes at a time can't hold an item forever. Raise it for large files on slow links. `0` = no limit. |
| `upload_idle_timeout` | u32 | `60` | Seconds a `ClassifyStream` upload may go without content (the first message counts too), so a client that stalls can't keep a half-sent file open. The call then ends with `DEADLINE_EXCEEDED` and its file is removed. Empty messages don't count as content, and a message counts once it has arrived whole: on slow links, send small pieces. `0` = no limit. |
| `max_video_seconds` | u32 | `3600` | Reject videos longer than this. `0` = unlimited. |
| `block_private_ips` | bool | `true` | Refuse hosts resolving to private / loopback / link‑local addresses (SSRF guard). |
| `allowed_schemes` | list | `["http", "https"]` | URL schemes permitted for remote fetches. |
| `allow_local_files` | bool | `false` | Allow `file://` and bare local‑path inputs. Off by default; even when on, a path must resolve inside one of `local_roots`. |
| `local_roots` | list | `[]` | Directories a local‑file input may resolve inside (checked after canonicalization, so `..`/symlinks can't escape). Empty means no local path is permitted, even with `allow_local_files = true`. |
| `max_pixels` | u64 | `50000000` | Max decoded image pixels (width × height), rejecting decompression bombs before the pixel buffer is allocated. `0` = unlimited. Applies to still images and to sampled video frames. |
| `max_text` | size | `"100kb"` | Max size of a text input. Inline text over it is rejected at submit; uploaded text fails the task. `0` = unlimited. |

> The three timeouts apply to each source on its own: after `main` times out, `fallback` gets its full time. A download that times out fails with an error naming the setting, and is retried like any network error (`[app].max_retries`). Each attempt counts anew. Cancelling or deleting a task stops its download at once.

> Video inputs are probed and decoded by ffmpeg restricted to the local `file` protocol, so a crafted container or playlist cannot make ffmpeg open network URLs. Downloads are stored under a fixed name (keeping only a known media extension), and frame dimensions are checked against `max_pixels` before any frame is decoded.
>
> If `HTTP_PROXY`/`HTTPS_PROXY` are set, remote fetches go through that proxy and the proxy resolves hostnames, so `block_private_ips` can only vet what Apollo itself resolves — enforce egress rules on the proxy too.

> `max_download` caps the *encoded* bytes; `max_pixels` caps the *decoded* resolution — a small, highly compressible image can blow past memory even under the download cap, so both matter. Local‑file inputs (`file://` / bare paths) are refused unless you explicitly opt in via `allow_local_files` **and** list `local_roots`; this keeps an untrusted request from reading arbitrary files off the server.

---

## `[cache]` — result cache

Optional. A bare `[cache]` section turns it on (`enabled` defaults to `true`). When enabled, model outputs are cached by **content hash** (with a URL→content‑hash hint) so identical inputs skip inference. The URL hint assumes a URL's content does not change within `ttl_secs` (forever, without a TTL); set a TTL if your URLs can serve different content over time. The hint is only recorded when the content came from `main`, not from `fallback`, and never for local files, which are read each time. Results are keyed by each model's output fingerprint: its output settings, the contents of its taxonomy or hash list, its video strategy, the device and CPU speed features. Instances sharing a database share results only where those match. See [database.md → Result cache](./database.md#result-cache).

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `enabled` | bool | `true` | Master switch (so `[cache]` alone enables caching). |
| `ttl_secs` | u64 | *(none)* | Freshness window in seconds; older entries are ignored and deleted by an hourly purge. Omit for entries that never expire. |

---

## `[metrics]` — Prometheus metrics

Optional, off by default. When enabled, `GET /metrics` serves Prometheus metrics (queue, slots, memory, per-model inferences, batch sizes and latency, loads, scans, fetches, webhooks, …) on a separate listener. The endpoint is not authenticated, so it binds to loopback unless you change it, and `allow` can limit who may connect. `allow` applies on reload; `enabled`, `endpoint` and `port` need a restart. A scrape answers even while the database is down: it waits at most `[database].timeout`, and never more than 5 s, then leaves out the database counts. See [operations.md → Prometheus metrics](./operations.md#prometheus-metrics) for every metric.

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
| `lease_secs` | u32 | `30` | Seconds a task's claim lasts unless its runner renews it (every third of this); 1 to 3600. With instances sharing one database (SurrealDB), another instance takes a task over once its lease has lapsed this long. A runner whose last confirmed renewal was sent 5/6 of this ago stops its tasks and hands them back once the database answers: a database outage of a third to 5/6 of this can stop them, depending on when it starts. Also how long a finished webhook's delivery claim lasts unless renewed. Keep it the same on every instance. Restart-only. |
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
| `early_exit` | bool | `false` | Stop the scan as soon as a model's trigger fires (requires the model to define `trigger.labels`, else no effect). |
| `confirm` | u32 | `0` | Don't trust a single frame. A frame reaching the model's `trigger.threshold` only counts as a trigger if at least this many **other** frames within `confirm_window` seconds of it reach it too; when the scan has no frames there, it samples `confirm` frames either side of it. An unconfirmed frame doesn't stop the scan, and in the video's aggregated result it counts as its surroundings (the highest score below the threshold around it), so a lone spike can't flag the video. Per‑frame results are reported as classified. Needs the model's `trigger`; at most `8`. `0` trusts single frames. |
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
| `refine` | `min_score` (0..1), `window` (s), `fps` | **Look closer.** After every other step has run without a trigger, sample at `fps` within `window` seconds either side of each frame whose trigger score was ambiguous — from `min_score` up to the model's `trigger.threshold`. Needs the model's `trigger` labels, and must be the last step(s). Clean, confidently scored video gets no extra frames. |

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

Models are keyed by a **label** (how requests refer to them). `architecture` and `repo` are the essentials; nearly everything else is optional.

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `architecture` | enum | *(required)* | Image models: `vit` (fixed‑head classifier), `siglip` (open‑vocabulary), or `pdq` (perceptual-hash block list; see [below](#perceptual-hash-block-lists-pdq)). Text models: `bert`, `distilbert`, `xlm_roberta` (also RoBERTa checkpoints; `roberta` is an alias), `modernbert`, `deberta_v2` (also DeBERTa-v3); see [text models](#text-models). Reading text in images: `paddleocr_vl`; see [reading text](#reading-text-in-images-paddleocr_vl). |
| `repo` | string | *(required, except for `pdq`)* | Hugging Face repo. `pdq` has none. |
| `revision` | string | `"main"` | Repo revision/branch/tag. Pin a commit sha (see [Pinning the weights](#pinning-the-weights)): a branch can move between downloads, and neither the result cache nor a result's config revision can tell. |
| `enabled` | bool | `true` | If `false`, the model is rejected at submit time. |
| `keep_in_memory` | bool | `false` | Load the weights at startup and keep them resident (skip idle‑unload). |
| `max_concurrent` | u32 | `8` | GPU **batch size** for this model's worker. |
| `timeout` | u32 (secs) | `30` | Max time for one classification — one image, or one sampled video frame — measured from when it is handed to the model's batch queue. Excludes waiting for an admission slot and loading a cold model (loading has its own 30‑minute limit). |
| `max_pending` | u32 | `0` | Most accepted, unfinished inputs that run this model; more are refused as overloaded (`RESOURCE_EXHAUSTED`, tagged `apollo-overloaded: model`), like `[app].max_pending` but for one model. The model works through its inputs one batch at a time, so this says how many it can start soon; with several instances, a refused request goes to another one (see [operations.md → Several instances](./operations.md#several-instances-sending-work-to-a-less-busy-one)). An input counts toward each model it runs, from when it's accepted until it finishes; a pipeline input counts toward every model in the pipeline, including later steps and ones a `stop_if` may skip. `0` = no limit of its own. Changing it keeps the loaded model. |
| `video_strategy` | string | *(none)* | Opts an image model into **video** input via the named strategy. |
| `trigger` | table | *(none)* | What counts as this model firing (see below): reported with each of its results, and what acts on its video scans. Not for a model that reads text. |
| `labels` | list | *(empty)* | `siglip` only: its candidate labels. Mutually exclusive with `taxonomy_file`; a `siglip` model needs one of them. On any other architecture it is a config error: a `vit` or text model names its labels with `id2label` or `labels_file`. |
| `id2label` | table | *(none)* | `vit` and text models: the model's labels, by id, e.g. `{ 0 = "normal", 1 = "nsfw" }`. Overrides `labels_file` and the repo's `config.json`; see [Labels of `vit` and text models](#labels-of-vit-and-text-models). |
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
| `emit_hashes` | bool | `false` | `pdq`: also return the input's PDQ hashes with its result (`ModelResult.hashes`); see [Returning hashes](#returning-hashes). |
| `hash_source` | string | `"file"` | `pdq`: where the list comes from: `"file"` (the `hash_list`) or `"database"` (the list named `list`, shared by every instance on the database, and changed while they run); see [Lists in the database](#lists-in-the-database). |
| `list` | string | *(none)* | `pdq`, with `hash_source = "database"` (required there): the list's name, 1 to 64 letters, digits, `.`, `_` or `-`. Models naming one list share it, and must have the same `categories`. |
| `max_tokens` | usize | `128` / `512` | Text models: tokens per window (at most the model's limit; default 128). `paddleocr_vl`: the most tokens read from one image or frame (default 512). |
| `multi_label` | bool | *(from `config.json`)* | Text models: score each label on its own (sigmoid) instead of as one choice among them (softmax). |
| `max_pixels` | u64 | `602112` | `paddleocr_vl`: images and video frames are read at up to this many pixels, larger ones scaled down keeping their shape (1008×560 for a 16:9 frame). Unlike `[limits].max_pixels`, nothing is refused. At least 147384, at most 2822400 (the model's range). |
| `min_confidence` | f32 | `0.2` | `paddleocr_vl`: keep a read only when its first token is at least this likely (0–1); see [reading text](#reading-text-in-images-paddleocr_vl). `0` keeps everything. |

### Pinning the weights

Each result records the model's [config revision](./grpc-api.md#config-revisions) (`ModelResult.config_revision`), a hash of the settings that change its output, and `ListModels` reports the current one, so a client can find the results given under an older config. The weights are part of it by the `revision` **as written**, not by the commit it resolves to: Apollo resolves a branch or tag only when it downloads the weights (on a model's first use, once per cache), and never checks it again, so it cannot tell when the branch moved. Set `revision` to a full commit sha (`revision = "4d0f2a…"`) for the config revision, and the result cache, to change exactly when the weights do; with a branch such as the default `"main"`, updating the weights (clearing the Hub cache, or an instance downloading later than another) gives results under the same revision.

### Labels of `vit` and text models

A `vit` or text model (`bert`, `distilbert`, `xlm_roberta`, `modernbert`, `deberta_v2`) takes its labels from the first of these that is set, and only from it:

1. `id2label` in the model's config;
2. `labels_file`;
3. the `id2label` of the repo's `config.json` on Hugging Face.

```toml
[models.nsfw]
architecture = "vit"
repo         = "Falconsai/nsfw_image_detection"
id2label     = { 0 = "normal", 1 = "nsfw" }
# or: labels_file = "labels/nsfw.json"   # {"0": "normal", "1": "nsfw"}, or a config.json
```

The ids run from 0 to one less than the number of labels, with none missing, in any order, each written as a plain number (`01` or `+1` is refused). Each name is non-empty text, and no two labels share a name. Configured names may differ from the repo's: they are what results and `ListModels` report. A configured map is part of the model's [config revision](./grpc-api.md#config-revisions), the same whether it comes from `id2label` or `labels_file` (for a `config.json`, only its `id2label` counts); labels from the repo are covered by `repo` and `revision`. A trigger's labels and a pipeline `stop_if`'s labels must be ids of the configured labels; labels from the repo are not known when the config is checked, so those ids are not checked.

With `id2label` set, `labels_file` is not read, and the log says so (``the model's `labels_file` is unused: its `id2label` is set``). Otherwise a `labels_file` that can't be read or doesn't follow the rules above is a config error, at start and on reload.

Loading the model checks the number of labels against its classifier head (the outputs of the head's weight in its weights file) and fails with an error that names the model and both numbers when they differ. With configured labels, the repo's `config.json` need not have an `id2label`.

**Labels from the repo.** For each configured model, enabled or not, whose labels come from the repo and whose `config.json` isn't cached yet, Apollo downloads only that `config.json`, in the background, at start and after a reload that gives a model a new `repo` or `revision` or makes the repo its source. Models on the same repo and revision share one download. Start and reload never wait for it; the weights still download on first use. A download has 30 seconds; when it fails, Apollo logs a warning naming the models, the repo, the revision and the reason, and tries again after 1 minute, doubling up to 1 hour. A `config.json` without a usable `id2label` (missing, or one that breaks the rules above) is logged as a warning and not tried again until a model's repo or revision changes; such a model fails to load. A download stops when no configured model needs it any more, when a load of the model gives its labels, and when Apollo stops.

Until the labels are known, [`ListModels`](./grpc-api.md#listmodelslistmodelsrequest--listmodelsresponse) lists the model with no labels: on a model that outputs a classification, an empty list means "not known yet", and the log says why. Only a model that reads text (`paddleocr_vl`) has no labels at all.

### `[models.<label>.trigger]`

What counts as this model **firing** on an input: any of `labels` scoring at or above `threshold`. Any model that gives scores may have one (an image model with or without a `video_strategy`, a text model, `pdq`); a model that reads text (`paddleocr_vl`) may not. This was `[models.<label>.early_exit]` before; that key is refused now, with a message naming the new one. (A strategy's own `early_exit = true`, which stops a scan when the trigger fires, keeps its name.)

Every completed result says whether the model fired, and on which labels (`ModelResult.triggered` and `triggered_labels`, see [gRPC API → Triggers](./grpc-api.md#triggers)): on an image or a text, its trigger labels scoring at or above the threshold; on a video, the labels of the scan's segments. This is worked out when the model runs, with the trigger it ran with, and stored with the result: changing the trigger later leaves results already given as they were. A model without a trigger never fires, except `pdq`, which fires on every match (see [below](#perceptual-hash-block-lists-pdq)).

In a **video** frame scan, the trigger also stops the scan early when the strategy's `early_exit` is on, steers its `confirm` and `refine` steps, and defines the scan's **segments**: the stretches of the video where a trigger label reached the threshold (see [gRPC API → Segments](./grpc-api.md#segments)). A model without a trigger gets no segments. A text model's trigger also marks the segments of a video's text it classifies in a pipeline (a step's [`input`](#pipelinesname--ordered-gated-model-execution)).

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

---

## `[pipelines.<name>]` — ordered, gated model execution

A pipeline runs its steps in ascending `order` for one input, instead of running `models` as one parallel set. A step runs one model or several **concurrently**. When the whole step has finished and its optional `stop_if` gate fires (any listed category id at/above the threshold on the gating model's output), the pipeline **early‑exits**: every model of the later steps is marked `SKIPPED` and the task completes normally (firing the task webhook). A model **failure** instead fails the whole pipeline: a transient one is retried up to `[app].max_retries` (models that finished are kept), then the task is marked failed.

A request opts in by setting `pipeline = "<name>"` instead of `models`. Results come back in step order.

```toml
[pipelines.moderation]
steps = [
  { model = "nsfw", order = 1, stop_if = { labels = [1], threshold = 0.85 } },
  # Runs only if nsfw did not fire; both models at once.
  { model = ["category", "general"], order = 2 },
]
```

A multi‑model step can gate too; `stop_if.model` then names whose output is checked:

```toml
{ model = ["nsfw", "violence"], order = 1, stop_if = { model = "nsfw", labels = [1] } }
```

**`stop_if`** uses the `trigger` shape (`labels` + `threshold`, default `0.85`) but is **independent** of a model's own `[models.<l>.trigger]` (which says what its results report as triggered and acts on its video frame scans, not on pipeline gating). For a video, it is checked on the scan's aggregated result. A task whose gate fired names the gating model (`Task.stopped_by`).

| Step field | Type | Meaning |
|------------|------|---------|
| `model` | string or list | The model to run, or models to run concurrently (each must exist under `[models.*]`). |
| `order` | u32 | Execution position; unique within the pipeline. |
| `stop_if` | table | Optional gate: `{ model = "...", labels = [...], threshold = ... }`. `model` may be left out when the step runs one model. |
| `input` | string | Optional: classify the text this earlier model read (a `paddleocr_vl` model of an earlier step) instead of the task's input. The step's models must be text models. |

A step with an `input` reads its text from the earlier step's result, so OCR and a text classifier chain:

```toml
[pipelines.read_and_check]
steps = [
  { model = "ocr", order = 1 },
  { model = ["toxicity", "injection"], order = 2, input = "ocr" },
]
```

For an image, each text model classifies what `ocr` read (with no predictions when it read nothing). For a video, it classifies each part of the text (what was on screen from one time to another) and gives a scan of them: each label's highest score over the parts, and segments where its `trigger` labels fired. Such a pipeline takes what its first models take: an image or a video, not a text.

Validation rejects a step with no models, an unknown model, a model that appears in more than one step, a `stop_if.model` that is not one of its step's models, a multi‑model step whose `stop_if` names no model, a `stop_if` on a model that reads text (it has no labels), and an `input` that is not a text-reading model of an earlier step or whose step runs a model that is not a text model.

---

## Perceptual-hash block lists (`pdq`)

A `pdq` model matches images against a list of known images, by their [PDQ](https://github.com/facebook/ThreatExchange/tree/main/pdq) hashes: 256-bit perceptual hashes that stay close when an image is re-encoded, resized, recoloured or lightly edited. It needs no weights and runs on the CPU. Like any image model it works on images, on video (frame by frame, through a `video_strategy`), in sets and in pipelines, and its `trigger` gives video **segments**.

A `pdq` model's results report every match as triggered, with or without a `trigger`: `triggered_labels` are the categories it matched (for a video, those matched on any sampled frame, also on a frame a `confirm` rule left unconfirmed). Its `trigger` acts on its video scans only (stopping early, `confirm`, `refine`, segments). An image whose hash quality is below `min_quality`, or a video none of whose sampled frames reached it, matches nothing because it could not be checked: its result says so (`low_quality`), so it is not taken for a clean one. Each match names the list entry it came from (`ModelResult.matches`: the entry's hash, its category, the distance in bits and, for a video, the time of the first frame that came that close), so the entry's reference can be looked up (`Blocklist.GetHash`, for a list in the database); see [grpc-api.md → Results](./grpc-api.md#results).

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

With `emit_hashes = true`, each result also carries the PDQ hash the model computed, in `ModelResult.hashes` (see [grpc-api.md → Results](./grpc-api.md#results)), so a client can add the hash of an image it later finds abusive to a list without keeping the image. With a list in the database, `AddTaskHashes` ([grpc-api.md → Blocklist](./grpc-api.md#blocklist)) adds a finished task's returned hashes to it directly, without the client sending them back, and `RemoveByReference` takes them off again by their reference. Hashes come back whether or not anything matched, and in every result view, so webhooks get them too.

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

- **Lists are edited through the [`Blocklist` service](./grpc-api.md#blocklist)**, by the token subjects in `[auth].blocklist_subjects` only (authentication must be on): `CreateList`, `AddHashes`, `RemoveHashes`, `RemoveByReference`, `AddTaskHashes`, `ListHashes`, `GetVersion` and `GetHash`, on an instance whose models name the list.
- **A list must be created** before an instance can use it, with a `CreateList` call to a running instance whose models name it; it is never made by a first write, and a list missing from the database is an error, never an empty list. An instance loads each list its models name in full at startup (`starting (loading blocklists)`), before it runs any task. A list it can't read (the database doesn't answer within `[database].timeout` per read, or 30 s when that is `0`) fails the start. A list not created yet doesn't: the instance starts with it unloaded, logs a warning and counts `apollo_blocklist_sync_failures_total` on each poll, and its models fail their inputs as unavailable until the list is created. So on a first deployment, start the instances, then call `CreateList` once on any of them: that instance loads the list at once, the others at their next poll.
- **Each instance matches against its own copy**, kept in step with the database: every `poll_secs` it reads each list's version, and reads the changes since its copy's version when there are some. Each of these reads waits at most `[database].timeout` (30 s when that is `0`). A write through an instance applies to its copy before the write returns, so its next tasks see it; other instances see it within a poll. The exception: when the instance can't bring its copy up after the write (the database stops answering right after committing it, or the list diverged, below), the write still stands and returns its version, but the copy doesn't have it yet. That counts in `apollo_blocklist_sync_failures_total`, and the copy catches up at the next poll that succeeds (never, for a diverged list). An input is matched against one copy for the whole of a model's run on it: every frame of a video scan uses the version the scan started with, even if the list changes meanwhile. The stored result records the version it was matched against (`list_version`, per frame for a video, so a scan resumed from the frames it saved, after a retry or a restart, may mix versions), and results return the oldest and newest of them (`ModelResult.list_versions`).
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
| `bert` | `BertForSequenceClassification` | `unitary/toxic-bert` (toxicity, multi-label) |
| `distilbert` | `DistilBertForSequenceClassification` | `distilbert/distilbert-base-uncased-finetuned-sst-2-english` (sentiment) |
| `xlm_roberta` | `XLMRobertaForSequenceClassification`, `RobertaForSequenceClassification` | `papluca/xlm-roberta-base-language-detection` (20 languages) |
| `modernbert` | `ModernBertForSequenceClassification` | `cirimus/modernbert-base-go-emotions` (28 emotions, multi-label) |
| `deberta_v2` | `DebertaV2ForSequenceClassification` (v2 and v3) | `protectai/deberta-v3-base-prompt-injection-v2` (prompt injection) |

```toml
[models.toxicity]
architecture = "bert"
repo         = "unitary/toxic-bert"
```

The repo needs a `config.json` (with `id2label`, which gives the labels, unless the model sets them; see [Labels of `vit` and text models](#labels-of-vit-and-text-models)), `model.safetensors`, and a `tokenizer.json`, or a `vocab.txt` for BERT-style models that ship only that (the standard WordPiece tokenizer is built from it, lower-casing as `tokenizer_config.json` says).

**Scores.** A multi-label model (`problem_type = "multi_label_classification"` in its `config.json`, or `multi_label = true`) scores every label on its own with a sigmoid; otherwise the labels' scores are a softmax and sum to 1. Like image models, a result has the top 5 labels plus any above 0.90.

**Long text.** Text is split into overlapping windows of `max_tokens` tokens (128 by default, a quarter of it shared with the next window), each classified on its own; a label's score is its highest in any window, so a passage anywhere in the text counts. A window's score is about the whole window, so smaller windows find a short passage in a long text better, while larger ones give each window more context. Measured with `unitary/toxic-bert`, one toxic sentence in 3,000 words of neutral text scored:

| `max_tokens` | Sentence at the start | In the middle | At the end |
|---|---|---|---|
| 512 | 0.66 | 0.03 | 0.09 |
| 128 (default) | 0.89 | 0.46 | 0.88 |
| 64 | 0.95 | 0.80 | 0.96 |

The same text without it scored 0.001. Text shorter than a window is classified in one piece, so short texts are unaffected.

Text models take no `video_strategy` (they run no video scans), nor the `siglip` or `pdq` fields; their `trigger` says when their results fire, and marks segments when they classify text read from a video. They work in sets and pipelines like any model; a pipeline's models all need to accept the input, except those of a step that classifies text an earlier step read (its `input`).

---

## Reading text in images (`paddleocr_vl`)

A `paddleocr_vl` model reads the text in images and video frames (OCR) with [PaddleOCR-VL](https://huggingface.co/PaddlePaddle/PaddleOCR-VL), a 0.9B vision-language model that reads 109 languages. It gives the text, not scores: chain it to [text models](#text-models) with a pipeline step's `input` to classify what it read.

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

The weights take about 3.8 GB of memory (read as f32), so raise `[app].max_memory` (4 GB by default) to fit them next to your other models, or Apollo refuses new work once they are loaded. On a CPU, lower `max_pixels` (at 0.4 megapixels, digits and punctuation started to slip on the test images), sample video sparsely, and keep `timeout` above a frame's reading time. The model reads one image at a time (`max_concurrent` does not batch its reads), each image answered as soon as it is read; a video's frames are read one after another, each within `timeout`. Images of different tasks queue for the model, and as for any model, `timeout` counts from when an image joins that queue, so raise it when many images may wait at once. An image whose sides are more than 200 times apart cannot be read and fails at once. Results are cached like any model's: the same image or video is read once. With several instances, set the model's `max_pending` (e.g. `2`) so an instance with OCR work waiting refuses more and a proxy sends it to another one (see [operations.md → Several instances](./operations.md#several-instances-sending-work-to-a-less-busy-one)).

**What reads well.** Captions and memes, chat screenshots, watermarks, signs, documents, text in other scripts (Chinese read correctly), faint, rotated and script fonts. Text much smaller than the image (22-pixel print on a 1080p frame read correctly at 0.6 megapixels) depends on `max_pixels`.

---

## Taxonomy files (`siglip`)

A `taxonomy_file` defines grouped, prompt‑backed categories for a `siglip` model. It's a **two‑level tree**: top‑level tables are **parent** categories (each needs an integer `id`); nested tables are **child** categories (each needs an `id`, a list of `prompts`, an optional `aggregation`, and an optional `threshold`).

SigLIP scores each prompt independently against the image; a child's score is the **aggregation of its own prompts** — `mean` (default), `average` (alias for mean), or `max` — then calibrated (see [Scores](#siglip-scores)). Use `max` when the prompts are alternatives (any one matching should light the category); use `mean` when they're corroborating evidence for the same concept.

All prompts (taxonomy or `labels`) are encoded when the model loads. That's the slow part of loading — about 35 s for ~1,000 prompts on an 8‑core CPU — so the result is cached in an `apollo-prompt-embeds` folder inside the model's Hub cache directory and reused on later loads (well under a second). Changing a prompt, the model revision, or the tokenizer starts a new cache entry automatically; deleting the folder is always safe.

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

`apollo start` validates the config before serving and reports **all** problems at once. Enforced rules include:

- **Strategies:** `confirm` at most 8 with `confirm_window` in (0.05, 5] s, and only for models that define `trigger`; at least one sampling step; unique `step` numbers; each method's required parameter present (`fps`→`fps`, `uniform`→`count`, `every_nth`→`nth`, `scene`→`threshold`, `refine`→`min_score` + `window` + `fps`); `min_gap` only on `scene` and ≥ 0; `refine` steps after all others, with `min_score` in 0..1, `window` in (0, 60] s and `fps` in (0, 60]. A model using a strategy with `refine` must define `trigger`, with a `threshold` above the step's `min_score`. A `paddleocr_vl` model is exempt from both rules: `confirm` and `refine` do nothing for it.
- **Models:** `repo` is required, except for `pdq`; text models cannot set `video_strategy`; `multi_label` only applies to text models, and `max_tokens` to text models (at least 16) and `paddleocr_vl` (at least 1); `max_pixels` (at least 147384) and `min_confidence` (0 to 1) only apply to `paddleocr_vl`, which cannot set `trigger` or the `siglip` fields; a `pdq` model needs a `hash_list` whose lines parse and name its `categories`, or, with `hash_source = "database"`, a `list` name (and no `hash_list`); `list` only applies with `hash_source = "database"`, and models sharing a `list` must have the same `categories`; a `pdq` model cannot set `labels`, `taxonomy_file`, `prompt_template`, `score_threshold` or `max_results` (while the `pdq` fields are rejected on other architectures); `video_strategy` must name a defined strategy; `trigger` must list at least one label (and a model's `early_exit` is refused: it is `trigger` now), and with labels from `id2label` or `labels_file` only ids of those labels; `labels` and `taxonomy_file` are mutually exclusive, and a `siglip` model needs one of them; a referenced `taxonomy_file` must exist on disk and parse; `labels` only applies to `siglip`, and `id2label` and `labels_file` only to `vit` and text models; an `id2label` has ids from 0 to one less than its number of labels with none missing, and non-empty, distinct names, and so does a `labels_file`, which must be readable, unless `id2label` is set (see [Labels of `vit` and text models](#labels-of-vit-and-text-models)). An error names the model and the key, e.g. ``model 'nsfw': `id2label` id 1 is missing (ids run from 0 to 2)``.
- **Pipelines:** at least one step; no empty step; every `model` must be defined, and in at most one step; unique `order`s; a `stop_if` must list at least one label id, name its step's model (`stop_if.model`) when the step runs several, and not check a `paddleocr_vl` model (it has no labels); when that model's labels come from `id2label` or `labels_file`, its ids must be ids of those labels; a step's `input` must be a `paddleocr_vl` model of an earlier step, and the step's models text models.
- **Taxonomies:** unknown fields in a category are refused; a category `threshold` must be a number from 0 to 1 with at most 2 decimals, as must a `siglip` model's `score_threshold`.
- **Listeners:** no port may be 0 (`[health].agent_port = 0` is off). The gRPC port, the health port and the agent port (when `[health]` is enabled) and the metrics port (when `[metrics]` is enabled) must differ wherever their addresses overlap: the same address, `0.0.0.0` and any IPv4 address, or `::` and any address. Validation compares the hosts as written (a hostname matches only itself and the wildcards); `apollo start` then compares the addresses they resolve to before anything binds, so a hostname that resolves to another listener's address fails the start too. `drain_delay_secs` and `drain_timeout_secs` are at most 3600, and `max_connection_age_grace_secs` is at least 300. `[health].degraded_at` is above 0 and at most 1.
- **App and models:** `max_concurrent` is at least 1; `log_level` is a known level; `[webhook].secret`, when set, is not empty.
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
apollo hash PATH... [--category ID] [--min-quality 50] [--as-stored]   # PDQ hashes, for block lists
apollo keygen                            # print a PASETO v4 keypair (PASERK)
apollo token --subject NAME [--expires 30d] [--secret-key-file PATH]
apollo revoke (--id ID | --token TOKEN | --subject NAME) [--config PATH]
```

- **`start`** loads the config, applies **run‑only** overrides (`--endpoint`/`--port`/`--webhook-url`/`--health-port`/`--metrics-port` do **not** persist to the file), validates, and serves. `--webhook-url` replaces `[webhook].url` and turns delivery on (also over `enabled = false`), or enables delivery to that URL when the section is absent. `--health-port` and `--metrics-port` replace `[health].port` and `[metrics].port`; they don't turn those listeners on. The first `SIGTERM` or Ctrl-C drains and stops the server (see [operations.md → Stopping](./operations.md#stopping)); a second one stops it at once. `--daemon` re‑executes the binary detached, writing `apollo.pid` and logging to `apollo.log` in a private per‑user state directory (`~/.local/state/apollo` on Linux, `~/Library/Application Support/apollo` on macOS).
- **`status`** reports whether the server is running and its live state:
  - version, PID, uptime, phase (`starting` with its step, `serving`, `draining` or `stopping`, and `drained` after `apollo drain`), listen address, TLS/auth, config file (with its generation and when it was reloaded, after a reload), database, and log file;
  - memory in use against `max_memory` (measured as for `max_memory`: physical footprint on macOS, resident set size elsewhere);
  - the queue (items in flight, busy/waiting concurrency slots), and the load: utilization, the weight for load balancers and any degraded reasons;
  - with a shared database, whether its contact is `ok` or `stale` (see [database.md → Health checks and the database](./database.md#health-checks-and-the-database));
  - task counts by state, and pending webhook deliveries. These come from the database, which they wait for as long as `[database].timeout`, and never more than 5 s. If it doesn't answer in time, they show `database unavailable` (in `--json`, `tasks` and `webhook.pending` are `null`);
  - per [list in the database](#lists-in-the-database): the version and entries of the server's copy (or `not loaded`), the list's version in the database when it differs (read within the same limit), and failed syncs;
  - per model: loaded or not, input size, queued requests, batch size, images classified, and last use.

  `--json` prints the same as JSON; memory in use is `memory.used_bytes` (earlier builds named it `memory.rss_bytes`). The exit status is `0` when running and `3` when not (like `systemctl status`).

  `--watch` (`-w`) keeps the view open and refreshes it in place every second (`-n 0.5` for twice a second; minimum 0.2) until Ctrl‑C, adding live throughput: images per second per model and in total. If the server stops or restarts, it shows that and waits for it. With `--json`, `--watch` prints one JSON object per line per refresh (`time`, `running`, `status`, `rates`, `error`); when the output is not a terminal, each refresh is printed in sequence instead of redrawn. The server answers on a Unix socket, `apollo.sock`, in its private per‑user state directory next to `apollo.pid` (`~/.local/state/apollo` on Linux, `~/Library/Application Support/apollo` on macOS), so only the same OS user can query it — run `apollo status` as that user and with its `HOME`, e.g. `sudo -H -u apollo apollo status` for a server running as `apollo`. The place follows `HOME` (and `XDG_STATE_HOME` on Linux), not the login session: systemd's `User=`, SSH, cron, `su -` and `sudo -H` all find it as long as they see the same `XDG_STATE_HOME` — unset by default; if you set it, set it in the unit's `Environment=` too, since one exported in a shell profile reaches only login shells. A command run with another user's `HOME` (plain `sudo` on macOS, `sudo -E`) or `XDG_STATE_HOME` (`sudo -E`, `su` or `runuser` without `-l`) looks in that user's directory. Where the state directory can't hold a socket (a socket path, the state directory plus `/apollo.sock`, over 107 bytes on Linux or 103 on macOS, or a home on a filesystem without sockets, such as sshfs), a Linux server that has `XDG_RUNTIME_DIR` (a login session) uses `$XDG_RUNTIME_DIR/apollo/apollo.sock` instead and logs a warning; only sessions with the same `XDG_RUNTIME_DIR` reach it there, not `sudo`, cron or systemd units. Otherwise (and always on macOS) the server runs without the socket and logs `status socket disabled`. `status`, `reload` and `drain` look in the runtime directory second, with the same limit. That also finds a server from an earlier build started in a login session: earlier builds put the socket in `$XDG_RUNTIME_DIR/apollo/` whenever the server had `XDG_RUNTIME_DIR`, and in the state directory otherwise. The socket answers once tasks are recovered, so the `starting` step it shows is `loading models`. Before that, until the gRPC port is bound (while the database opens and auth is set up), `apollo status` says the server isn't running (it has no PID file yet), and while the blocklists load or tasks are recovered, that it didn't answer on its socket; the health port shows those steps (`/readyz`, and `/readyz?verbose` from loopback).
- **`reload`** re-reads the config file and applies it to the running server, then reports which models were added, reloaded, kept or removed, and which changed settings need a restart. An invalid config is rejected and the running one stays. `SIGHUP` does the same. See [operations.md → Live config reload](./operations.md#live-config-reload).
- **`drain`** takes the running server out of load balancers' rotation without stopping it: its readiness checks fail and its weight is 0, while it still serves what it is sent and takes no work over from other instances. `--undo` takes it back. It prints what changed, and fails when no server answers on the status socket, as during startup until tasks are recovered. A restart starts undrained. See [operations.md → Taking an instance out of rotation](./operations.md#taking-an-instance-out-of-rotation).
- **`calibrate`** measures a model's precision, recall and F1 on labelled examples over a range of thresholds (0.05–0.95, and down to 0.0001 for low-scoring labels), and recommends the lowest threshold reaching `--target-precision`. `--write` stores it in `trigger.threshold`, or per category in the model's taxonomy file. See [operations.md → Threshold calibration](./operations.md#threshold-calibration).
- **`config get|set|remove`** edit the file by **dotted key** (e.g. `models.nsfw.repo`), format‑preserving. `set` creates missing tables — and a default `[app]`‑only file — as needed.
- **`hash`** prints the PDQ hash of each image given (directories are searched recursively), upright (EXIF orientation applied, as the server decodes it), so the hashes equal those a `pdq` model with `emit_hashes` returns. `--as-stored` hashes the pixels as stored instead, so the hashes equal those of Meta's PDQ tools. With `--category`, each line is a block-list entry (`<hash> <category>  # file (quality N)`) ready to append to a `hash_list`. Images below `--min-quality` are skipped with a note on stderr.
- **`keygen`** prints a fresh public/secret PASERK keypair.
- **`token`** signs an API token with the secret key. The key is read from `--secret-key-file` (a bare PASERK or `keygen` output), else the `APOLLO_SECRET_KEY` env var, else the server's local keypair file (`auth.key` in the state directory). `--expires` accepts `s`/`m`/`h`/`d`/`w` suffixes; omit it for a non‑expiring key. The token goes to stdout (it goes in the client's `authorization` metadata) and its id to stderr.
- **`revoke`** adds a token id or a subject to the revocation file (see [Authentication](#auth--authentication)); running servers apply it within ~10 s.
