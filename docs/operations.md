# Operations — exit codes, devices, metrics, health checks, judges, live reload, calibration

This page covers running Apollo day to day: what its exit codes mean, where its models run and the memory each device holds, scraping its metrics, health checks for load balancers, how a stop drains and how to take an instance out of rotation, running judges, changing its config without a restart, choosing thresholds from labelled examples, and the memory allocator its builds use. For the server's live state at a glance, see `apollo status` in [configuration.md → CLI reference](./configuration.md#cli-reference).

---

## Exit codes

| Status | When |
|--------|------|
| `0` | A clean stop, or a command that succeeded. |
| `78` (`EX_CONFIG`) | The config can't be used: it doesn't load or validate, a plan doesn't compile, a `path` folder can't be read, or a model's device can't be opened. `apollo start` checks all of this before any model loads, and before it binds the gRPC port. Other commands that read the config (`calibrate`, `config`, …) exit 78 for a bad config too, `judge try` also for a policy that can't be used. `policy check` exits 78 for a policy with errors, and `accept-secret` for a config that gives no usable secret. |
| `1` | Any other fatal error: a database that can't be opened, a port already in use, a config without models, a subject that `judge try` couldn't judge, … |
| `2` | Wrong arguments on the command line. |
| `3` | `apollo status` only: no server is running. |
| `75` | Reserved for a later startup check; nothing exits with it yet. |

The message on stderr names what is wrong, e.g. ``model `ocr`: device `cuda:1` from `[models.ocr].device` does not exist: this machine has 1 CUDA device; use …``. A process manager should not restart a server that exited 78 in a loop: the next start fails the same way until the config is fixed. On systemd, `RestartPreventExitStatus=78` does that.

---

## Devices and memory budgets

Each model runs on its own device: its `[models.<label>].device`, else `[app].device` (see [configuration.md → Devices](./configuration.md#devices)). Nothing falls back: a device that doesn't open is a config error (exit 78 at startup; a refused reload). `apollo status` shows the default device and each model's device with `auto` resolved, as do the `Catalog` reply and `apollo_model_device`.

**Memory budgets.** The memory the models use comes from one or more budgets, which `apollo status` (`memory.budgets` in `--json`) and the `apollo_memory_budget_*` metrics show, each with its limit, its footprint and the models whose memory comes from it:

| Host | Budget | Limit | Footprint |
|------|--------|-------|-----------|
| Apple silicon | `unified`: every model, on the CPU or Metal | `min([app].max_memory, RAM)`; the RAM with `max_memory = 0` | the process's `phys_footprint` (what Activity Monitor shows), Metal buffers included |
| | its Metal part, while a model has Metal open | the GPU's `recommendedMaxWorkingSetSize` | what the Metal device has allocated |
| Linux, Intel Mac | `cpu`: the models on the CPU | `[app].max_memory`; the RAM with `max_memory = 0` | the resident set size on Linux, `phys_footprint` on an Intel Mac |
| | `cuda:N`: the models on that GPU, one budget per GPU in use | the GPU's total memory, whatever `max_memory` says | total minus free memory, which counts other processes on the GPU too |

Models on Metal on an Intel Mac have no budget. A figure that can't be read shows as `unknown` in `apollo status` and is left out of the metrics.

The budgets are shown only. No load or task is refused on them: `[app].max_memory` is what refuses new work, measured as the process's whole footprint (see [configuration.md → `[app]`](./configuration.md#app--applicationwide-settings)). On a GPU, watch the `cuda:N` footprint against its limit and lower the models' batch sizes (`max_concurrent`) or move a model to another device when it nears it.

---

## Prometheus metrics

Turn on the scrape endpoint in the config:

```toml
[metrics]
enabled  = true
endpoint = "127.0.0.1"   # default; the endpoint has no authentication
port     = 9464          # default
```

Apollo then serves `GET /metrics` on that address in the Prometheus text format, on its own listener separate from the gRPC port. `enabled`, `endpoint` and `port` are read at startup; changing them needs a restart. Binding to a non-loopback address without `allow` logs a warning, since anyone who can reach it can read the metrics. To choose who may connect, see [Who may connect](#who-may-connect).

```bash
curl -s http://127.0.0.1:9464/metrics
```

All metrics are prefixed `apollo_`. Counters start at zero when the server starts. Per-model metrics are kept by model name, so they keep counting when a reload replaces a model's worker.

Two metrics come from the database: `apollo_tasks` and `apollo_webhooks_pending`. A scrape waits for them as long as `[database].timeout`, and never more than 5 s (also when `timeout` is 0). If the database fails or doesn't answer in time, that scrape leaves them out and sets `apollo_metrics_database_ok` to 0. It still answers 200 with every other metric. `apollo status` shows `database unavailable` for the same counts.

What waits (`apollo_place_waiting`, `apollo_place_oldest_waiting_seconds`, `apollo_judge_queued`) is counted in the database once a second, and a scrape takes the last count without asking. It shows 0 until the first count, and while the database doesn't answer the last numbers stand.

| Metric | Type | Labels | Meaning |
|--------|------|--------|---------|
| `apollo_build_info` | gauge | `version` | Always 1. |
| `apollo_config_generation` | gauge | | Configs applied since start: 1 for the startup config, then one more per reload. |
| `apollo_config_loaded_timestamp_seconds` | gauge | | When the running config was applied. |
| `apollo_ready` | gauge | | 1 while the server is ready for work (what `/readyz` answers). |
| `apollo_lifecycle_phase` | gauge | `phase` | 1 for the phase the server is in: `starting`, `serving`, `draining` or `stopping`. See [Health checks and load balancers](#health-checks-and-load-balancers). |
| `apollo_drained` | gauge | | 1 while taken out of rotation with [`apollo drain`](#taking-an-instance-out-of-rotation). |
| `apollo_ready_strict` | gauge | | 1 while ready and in touch with the database, or it isn't shared (what `/readyz/strict` answers). |
| `apollo_utilization` | gauge | | How close the server is to refusing work, from 0 to 1 (the `utilization` of [`/load`](#the-load-figure)): of the interactive tasks that run here or wait in the shared line, or the memory. |
| `apollo_lb_weight` | gauge | | The weight for load balancers: 1 to 100, 1 while the database is stale, 0 when not ready. |
| `apollo_degraded` | gauge | `reason` | 1 while degraded for that reason: `load` or `database`. See [Degraded](#degraded). |
| `apollo_database_up` | gauge | | 1 while in touch with a shared database, 0 while contact is stale. Only with a shared database (SurrealDB). |
| `apollo_database_last_contact_seconds` | gauge | | Seconds since a shared database last answered. It grows to about a third of a lease between the calls of an idle instance, so alert on it above a lease or so. Only with a shared database. |
| `apollo_submissions_total` | counter | `outcome` | Submissions: `accepted`, `existing` (a repeated `request_id`), `invalid` (with it, a repeat whose task was deleted while the request came in; one whose task was deleted before is refused earlier, and isn't counted), `overloaded` (backpressure), `error`. |
| `apollo_submissions_overloaded_total` | counter | `reason` | Overloaded submissions by the limit that refused them: `queue` (`[app].max_pending`), `memory` (`[app].max_memory`), `bulk` (`[app].max_pending_bulk`), `judge` (a judge's `max_queued`). |
| `apollo_metrics_database_ok` | gauge | | 1 when the database answered this scrape's counts in time; 0 when `apollo_tasks` and `apollo_webhooks_pending` are left out. |
| `apollo_tasks` | gauge | `state` | Tasks in the database by state: `queued`, `processing`, `completed`, `failed`, `cancelled`, `deleted` (the tombstones `Tasks.Delete` leaves), until [retention](./database.md#retention) purges them. Left out when the database doesn't answer in time. |
| `apollo_items_in_flight` | gauge | | Interactive tasks that run on this instance. Those that wait are in `items.waiting` of [`/load`](#the-load-figure). |
| `apollo_max_pending` | gauge | | `[app].max_pending`, the most interactive tasks that may wait in the database (0 = no limit). |
| `apollo_bulk_in_flight` | gauge | | Bulk Classify tasks that run on this instance. Judge tasks are in `apollo_judge_queued` and `apollo_judge_running`. |
| `apollo_max_pending_bulk` | gauge | | `[app].max_pending_bulk`, the most bulk Classify tasks that may wait in the database (0 = no limit). |
| `apollo_place_waiting` | gauge | `place`, `class` | Tasks that wait in the database, whichever instance accepted them. `place` is `any` (Classify tasks) or `main` (Judge tasks); both are always there, with 0 when nothing waits. `other` shows up only for a task at a place this config doesn't name. `class` is `interactive` or `bulk`, and Judge tasks are bulk. Instances sharing a database show the same number, so don't add them up. Classify tasks are counted up to one more than the higher of `max_pending` and `max_pending_bulk`, where 0 counts as 10,000. Judge tasks of a place are counted apart, just as far. |
| `apollo_place_oldest_waiting_seconds` | gauge | `place` | How long ago the oldest task that waits there was accepted; 0 when none waits. A task that goes back into the line keeps the time it was accepted. |
| `apollo_tasks_expired_total` | counter | `place` | Tasks this instance failed because their end time passed, by the place they waited or ran at: Classify tasks past `[app].max_wait`, and Judge tasks past their deadline (also in `apollo_judge_deadline_misses_total`). Add the instances up. A task whose failure was stored while the database's answer got lost isn't counted. |
| `apollo_memory_bytes` / `apollo_memory_limit_bytes` | gauge | | Memory in use (as for `max_memory`) and the cap, when known / set. |
| `apollo_memory_budget_limit_bytes` / `apollo_memory_budget_footprint_bytes` | gauge | `budget` | Each [memory budget](#devices-and-memory-budgets)'s limit and what it holds now: `unified`, `cpu` or `cuda:N`. A figure that can't be read is left out. |
| `apollo_memory_budget_metal_bytes` / `apollo_memory_budget_metal_limit_bytes` | gauge | `budget` | The `unified` budget's Metal part: what the Metal device has allocated, and its `recommendedMaxWorkingSetSize`. Only while a model has Metal open. |
| `apollo_fetch_bytes_total` | counter | | Bytes fetched for URL and local-file inputs (uploads are not fetches). |
| `apollo_fetch_seconds` | histogram | | Time to fetch an input. |
| `apollo_fetch_failures_total` | counter | `kind` | Failed fetches: `transient` (retried) or `permanent`. |
| `apollo_cache_hits_total` | counter | | Model results served from the result cache. |
| `apollo_webhooks_pending` | gauge | | Finished tasks whose webhook event is not delivered yet (with a webhook configured). Left out when the database doesn't answer in time. |
| `apollo_webhook_deliveries_total` | counter | `event`, `result` | Delivery attempts: `progress` / `finished`, `ok` / `error`. |
| `apollo_listener_refused_total` | counter | `listener` | Peers a listener's `allow` list refused, at connect or with a 403: `metrics`, `health` or `agent`. Each has a series from the start, at 0. |
| `apollo_model_device` | gauge | `model`, `device` | 1 for the device the model's worker has open, with `auto` resolved (`cpu`, `metal`, `cuda:1`, …). |
| `apollo_model_loaded` | gauge | `model` | 1 while the model's weights are in memory. |
| `apollo_model_queued_jobs` | gauge | `model` | Requests waiting for the model's worker. |
| `apollo_model_items_admitted` | gauge | `model` | Interactive tasks that run on this instance and use the model. |
| `apollo_model_utilization` | gauge | `model` | `apollo_model_items_admitted` over the model's `max_pending`, for models with one. |
| `apollo_model_inferences_total` | counter | `model` | Images (and video frames) classified. |
| `apollo_model_failures_total` | counter | `model` | Images whose forward pass failed. |
| `apollo_model_batch_size` | histogram | `model` | Images per forward pass. |
| `apollo_model_batch_seconds` | histogram | `model` | Duration of a forward pass. |
| `apollo_model_loads_total` | counter | `model` | Weight loads (an idle unload followed by use counts again). |
| `apollo_model_load_seconds` | histogram | `model` | Duration of a load, including download and warm-up. |
| `apollo_scans_total` | counter | `model` | Video scans finished. |
| `apollo_scan_frames_total` | counter | `model` | Video frames classified by scans. |
| `apollo_scan_early_exits_total` | counter | `model` | Scans that stopped early on a trigger. |
| `apollo_blocklist_applied_version` | gauge | `list` | The version of the instance's copy of a [list in the database](./configuration.md#lists-in-the-database); absent until it loads. Compare it across instances, or with the list's version, to see one falling behind. |
| `apollo_blocklist_entries` | gauge | `list` | Entries in the instance's copy of the list. |
| `apollo_blocklist_sync_failures_total` | counter | `list` | Syncs with the database that failed, polls and writes through the instance that couldn't bring its copy up alike: the copy stayed as it was. A rising count means the instance matches against an older version of the list (or, after a diverged list is logged, one it no longer follows until a restart). |
| `apollo_blocklist_unknown_category_total` | counter | `list` | Entries loaded with a category none of the instance's models names, each counted when it is read (a full load reads them all again); they still match, under their id. |
| `apollo_judge_state` | gauge | `judge`, `state` | 1 for the state the [judge](#judges) is in: `ready`, `loading` or `unavailable`. |
| `apollo_judge_queued` | gauge | `judge` | Judge tasks that wait in the database, whichever instance accepted them, counted once a second. Instances sharing a database show the same number, so don't add them up. One whose texts are being screened doesn't wait any more, and isn't in `apollo_judge_running` yet. |
| `apollo_judge_running` | gauge | `judge` | Judge tasks being judged by this instance, or whose judgement is being stored. |
| `apollo_judge_deadline_misses_total` | counter | `judge` | Judge tasks that failed because their deadline passed. |
| `apollo_judgements_total` | counter | `judge`, `outcome` | Judge tasks this instance finished: `done`, `failed` or `cancelled`. It can miss a finish whose answer from the database was lost. |

Some useful queries:

```promql
# Images per second, per model.
rate(apollo_model_inferences_total[5m])
# 95th-percentile forward-pass time.
histogram_quantile(0.95, sum by (le, model) (rate(apollo_model_batch_seconds_bucket[5m])))
# Average batch fill: low values on a busy server mean the batch size could be smaller.
rate(apollo_model_batch_size_sum[5m]) / rate(apollo_model_batch_size_count[5m])
# Share of submissions shed by backpressure.
rate(apollo_submissions_total{outcome="overloaded"}[5m]) / rate(apollo_submissions_total[5m])
# Judges that can't take work: alert when it lasts.
apollo_judge_state{state="unavailable"} == 1
# Work that waits too long: alert when it lasts. Keep the limit well below
# [app].max_wait, after which waiting tasks fail.
max by (place) (apollo_place_oldest_waiting_seconds) > 3600
# Tasks that failed because their end time passed.
sum by (place) (increase(apollo_tasks_expired_total[1h])) > 0
```

---

## Health checks and load balancers

Turn on the health port in the config:

```toml
[app]
drain_delay_secs   = 5    # a stop keeps serving this long, unready (default 0)
drain_timeout_secs = 15   # then waits this long for open calls and running tasks (default; 0 = no limit)

[health]
enabled = true
port    = 9465            # default; binds where [app].endpoint does unless endpoint is set
```

Apollo then answers plaintext HTTP/1.1 on that port, from right after it starts (before the database opens) until the process exits:

| Path | 200 | 503 | Body |
|------|-----|-----|------|
| `/livez` | always | never | `ok` |
| `/readyz` (and `/`) | ready for work | otherwise | `ok`, or why not: `not ready: starting (recovering tasks, 41s)`, `not ready: drained`, `not ready: draining`, `not ready: stopping` |
| `/readyz/strict` | `/readyz` passes and the server is in touch with a shared database (or it isn't shared) | otherwise | as `/readyz`, or `not ready: database (no contact 47s)` |
| `/load` | always | never | the load figure as JSON (see [The load figure](#the-load-figure)) |

A ready server that is [degraded](#degraded) answers `200 ok degraded: load,database` on `/readyz` and `/readyz/strict`, naming the reasons that apply, with the header `x-envoy-degraded: 1`.

- `GET`, `HEAD` and `OPTIONS` work. Other methods get `405` with `Allow`, and unknown paths `404`. The `Host` header is ignored, and so is the query except `?verbose` (see [Details for local tools](#details-for-local-tools)). HTTP/1.0 works.
- Every answer has `cache-control: no-store`. `/load` and `?verbose` answer `application/json`; the others `text/plain; charset=utf-8`, whose first word is meant for matching. There are no redirects and no `429`.
- The answers come from the server's state in memory, and the load figure from a sample taken every second. A probe never waits on the database, a model or a busy server, so a probe that times out means the process (or the network) is stuck, or the connection cap below is full. The time in `starting (…, 41s)` is how long the current step has run.
- There is no authentication and no TLS. To limit who may connect, see [Who may connect](#who-may-connect).
- Each connection carries one request: the connection closes after the answer (an HTTP/1.1 answer says `connection: close`), so a checker that keeps its connections open holds none between checks. A client that shuts down its side after sending the request still gets the answer. At most 256 connections are open at once; more wait until one closes. A connection that sends no complete request head within 10 s is closed.

gRPC health on the gRPC port follows the same states: the names `""`, `apollo.v1.Tasks` and `readiness` answer like `/readyz`, `readiness-strict` like `/readyz/strict`, and `liveness` like `/livez`, until the stop removes them all. gRPC health has no degraded state: a degraded server is `SERVING` (see [grpc-api.md → Health checking](./grpc-api.md#health-checking)). Prefer the health port: it speaks HTTP/1.1, needs no client certificate under mutual TLS, and answers before tasks are recovered.

**The rules:**

1. Liveness (`/livez`) means the process answers. Nothing else.
2. Readiness (`/readyz`) follows the server's own state only. The database is never part of it: an outage of a shared database would take every instance out at once (see [database.md → Health checks and the database](./database.md#health-checks-and-the-database)). `/readyz/strict` adds the server's own contact with a shared database, for a balancer that should drop an instance cut off from it, at the price of dropping every instance when the database is out.
3. Overload never makes a server unready. Its weight drops as it fills, near its limits it is [degraded](#degraded), and at them it refuses work with `RESOURCE_EXHAUSTED` and `apollo-overloaded`, as before (see [Several instances](#several-instances-sending-work-to-a-less-busy-one)).

**What each check answers:**

| State | `/livez` | `/readyz`, gRPC readiness | `/readyz/strict`, `readiness-strict` | Weight | gRPC port |
|-------|----------|---------------------------|--------------------------------------|--------|-----------|
| Opening the database (and migrating) | 200 | 503 starting | 503 starting | 0 | not bound |
| Configuring auth | 200 | 503 starting | 503 starting | 0 | not bound |
| Recovering tasks | 200 | 503 starting | 503 starting | 0 | bound, but answers nothing (a TCP check passes) |
| Loading the models with `keep_in_memory` | 200 | 503 starting | 503 starting | 0 | serves; a Classify waits for its model |
| Serving | 200 | 200 | 200 | 100 × (1 − utilization) | serves |
| Overloaded | 200 | 200 degraded | 200 degraded | low, down to 1 | refuses new work with `apollo-overloaded` |
| This instance is cut off from a shared database | 200 | 200 degraded | 503 database | 1 | calls that need it fail with `UNAVAILABLE` after `[database].timeout` |
| A shared database is out for every instance | 200 | 200 degraded on every instance | 503 database on every instance | 1 on every instance | as above |
| SQLite fails | 200 | 200 | 200 | as when serving | as above |
| Reloading the config | 200 | 200, with no dip | 200, with no dip | unchanged | serves |
| Drained with [`apollo drain`](#taking-an-instance-out-of-rotation) | 200 | 503 drained | 503 drained | 0 | answers calls as usual, but starts no task: new ones wait in the database |
| Draining (`drain_delay_secs`) | 200 | 503 draining | 503 draining | 0 | answers calls as usual, but starts no task: new ones wait in the database |
| Stopping (up to `drain_timeout_secs`) | 200 | 503 stopping | 503 stopping | 0 | closed: open calls finish, `Watch` ends with `UNAVAILABLE`, waits return |
| Handing tasks back (up to 5 s) | 200 | 503 stopping | 503 stopping | 0 | closed |
| The process is stuck | no answer | no answer | no answer | no answer | no answer |

gRPC health answers `SERVING` where the table says 200 (degraded or not), and `NOT_SERVING` for 503. The weight is the one `/load` and `apollo_lb_weight` give. The [HAProxy agent](#the-haproxy-agent) sends it where it is above 0, `drain` where it is 0, and closes its port once stopping.

Starting ends once every model with `keep_in_memory` has tried its first load, whether it loaded or not; a model that failed to load shows in the log and `apollo status`. A model download can take long, and `/livez` passes meanwhile.

### Degraded

A ready server can be degraded, for either reason or both:

- `load`: its [utilization](#the-load-figure) reached `[health].degraded_at` (default 0.9). It stays degraded until utilization falls below `degraded_at − 0.15` (0.75 by default; half of `degraded_at` when that is under 0.3). After each change the new state holds at least 10 s, so a server near the line doesn't flap.
- `database`: its contact with a shared database is stale (see [database.md → Health checks and the database](./database.md#health-checks-and-the-database)). Its weight is then 1, and `/readyz/strict` fails.

A degraded server stays in rotation. `/readyz` and `/readyz/strict` (when it passes) answer `200 ok degraded: load,database`, naming the reasons that apply, with the header `x-envoy-degraded: 1`: Envoy's active health checks then mark the host degraded and send it traffic only when the healthy hosts aren't enough. To other balancers it is a 200. `apollo_degraded{reason}` and `apollo status` show the reasons.

### The load figure

`/load` answers `200` in every phase, until the process exits, with the server's load as JSON:

```json
{"phase":"serving","ready":true,"ready_strict":true,"drained":false,"degraded":[],
 "utilization":0.42,"weight":60,
 "items":{"in_flight":6,"waiting":15,"max_pending":50,"free":29},
 "slots":{"total":8,"busy":6,"waiting":15},
 "bulk":{"in_flight":1,"waiting":39,"max_pending":1024,"slots_busy":2,"slots_waiting":42},
 "judges":{"queued":3,"running":1,"deadline_misses":0},
 "memory":{"utilization":0.31},"database":"ok","sampled_ms_ago":412}
```

- `utilization`: how close the server is to refusing work, from 0 to 1. It is the larger of `(items.in_flight + items.waiting) / [app].max_pending` and the memory in use over `[app].max_memory`; with no `max_pending`, the interactive tasks running here or waiting are taken over `[app].max_concurrent`. A server at or past its limit counts as 1. It rises at once and falls over about 5 s (an exponential decay, τ = 5 s), so a burst that just ended still counts for a moment.
- `weight`: `5 × round(20 × (1 − utilization))`, from 100 when idle down to 1 in steps of 5; 1 while the database contact is stale, and 0 when not ready. For a balancer that takes weights.
- `ready`, `ready_strict`: what `/readyz` and `/readyz/strict` answer. `drained`: taken out of rotation with [`apollo drain`](#taking-an-instance-out-of-rotation). `degraded`: the [reasons](#degraded), `[]` when none.
- `items`: the interactive tasks that run here (`in_flight`), those that wait in the database and that this instance may run, whichever instance accepted them (`waiting`), `[app].max_pending` (0 = no limit), and `free`, which is `max_pending` less both (`null` with no limit). `slots`: `[app].max_concurrent`, the slots that interactive tasks hold here, and the interactive tasks waiting for one.
- **What waits is counted once a second,** for each place no further than one past the limit. The last count stands while the database doesn't answer; `database` then says `stale`. Within that second a task that was just taken can count as waiting and running.
- `bulk`: the bulk Classify tasks that run here, those that wait in the database, and `[app].max_pending_bulk` (0 = no limit). `slots_busy` and `slots_waiting` count all bulk work, Judge tasks included.
- `judges`: the Judge tasks that wait in the database, those being judged here, and the deadlines missed since the start, over all judges.
- **Bulk work and judges don't lower the weight,** and don't raise `utilization`, except through the memory they use. They wait behind interactive work, so an instance full of them still has room for it.
- `memory.utilization`: memory in use over `[app].max_memory`; `null` with no cap, or when memory use can't be read.
- `database`: `ok` or `stale` for a shared database, `n/a` for SQLite (or before the database opens).
- `sampled_ms_ago`: the age of the sample, taken every second; `null` before the first one.

The figure covers the whole server. It names no models, no judges and no node; the load of each is in [Details for local tools](#details-for-local-tools) and `apollo_model_utilization`.

### The HAProxy agent

For HAProxy's `agent-check`, Apollo can report its weight and state on a TCP port of its own:

```toml
[health]
enabled    = true
agent_port = 9466   # 0 (the default) is off; same address as the health port
```

On each connection Apollo sends one line, ending in a newline, and closes the connection. It ignores what HAProxy sends (`agent-send`).

| State | Line | What HAProxy does |
|-------|------|-------------------|
| Serving | `up ready 60%` | `up` marks the server up again if HAProxy's own health check passes too, `ready` ends a drain, and `60%` sets the weight to that share of the server's configured `weight`. The figure is the [weight](#the-load-figure): 1 to 100, and 1 while out of touch with a shared database. |
| Starting, drained, draining | `drain` | Sends it no new connections, except persistent ones. |
| Stopping | the port is closed | HAProxy doesn't count an agent it can't reach as an error, and keeps the agent's last line: the server stays in `drain` if the agent sent `drain` before the port closed (a `drain_delay_secs` above `agent-inter`, or `apollo drain` beforehand), and otherwise keeps its last `ready` weight. Either way its health check (503 since the drain began) marks it down after `fall` checks. |

Apollo never sends `down` or `maint`: whether the server is up stays with HAProxy's own health check. A backend might look like this:

```text
backend apollo
    mode http
    balance roundrobin
    option httpchk GET /readyz
    default-server check port 9465 check-proto h1 rise 2 fall 3 agent-check agent-port 9466 weight 100 slowstart 30s
    server apollo1 10.0.0.11:8080 proto h2
    server apollo2 10.0.0.12:8080 proto h2
```

- `weight 100` matters. HAProxy's default weight is 1, and it rounds a percentage of it down: with weight 1, any line under `100%` gives weight 0.
- Use a dynamic `balance` such as `roundrobin` or `leastconn`. With `static-rr` HAProxy takes only 0 and 100%.
- `slowstart 30s` gives a server that comes back up its full weight over 30 s, not at once.
- `check-proto h1`: the health port speaks HTTP/1.1, while `proto h2` would make the checks speak HTTP/2 too.
- `drain` takes effect at the next agent check (`agent-inter`, 2 s by default), without waiting for `fall` failed health checks. With the agent, a `drain_delay_secs` a little above `agent-inter` lets HAProxy see the drain before the gRPC port closes.
- `ready` also ends a drain or maintenance set by hand in HAProxy. To take a server out by hand, use [`apollo drain`](#taking-an-instance-out-of-rotation) on it, so the agent sends `drain`; or first stop its agent checks on HAProxy's runtime API (`disable agent apollo/apollo1`).
- `[health].allow`, when set, covers the agent port too, and a refused peer is reset as on the health port.

### Details for local tools

`/readyz?verbose` and `/readyz/strict?verbose` answer the same status as JSON, with the details behind it:

```json
{"phase":"starting","step":"loading models","since_secs":41,"reasons":["starting (loading models, 41s)"],
 "models":[{"model":"nsfw","pinned":true,"preload":"loading","admitted":0,"max_pending":4}],
 "judges":[{"judge":"profiles","state":"unavailable","reason":"the policy waits for the labels of `toxicity`",
            "policy_revision":null,"queued":0,"unfinished":0,"max_queued":64,"running":0,"deadline_misses":0,"warnings":[]}],
 "database":{"state":"n/a","last_contact_secs":null},"load":{…},
 "config_generation":1,"restart_required":[]}
```

- `step` is `null` outside `starting`, and `since_secs` is how long the phase (or the step) has run. `reasons` says why the server isn't ready, and why `/readyz/strict` fails when it does.
- For each model: whether it has `keep_in_memory` (`pinned`), its first load (`lazy` without `keep_in_memory`, else `loading`, `loaded` or `failed`), the interactive tasks that run here and use it (`admitted`), and its `max_pending` (`null` without one).
- For each judge: its [state](#states-of-a-judge) and the `reason` when it is unavailable, the revision of its policy (`null` while it has none), its tasks, and its policy's warnings. `queued` tasks wait, and `unfinished` ones wait or run: both count the whole database. `max_queued` limits `unfinished`. `running` tasks are being judged here.
- `load` is the `/load` body. `config_generation` counts configs applied since start (as `apollo_config_generation`), and `restart_required` lists the settings the last reload left at their running values until a restart (such as `app.port`).

Only local tools get them. `?verbose` is honoured when the peer is exactly `127.0.0.1` or `::1` (an IPv4-mapped `::ffff:127.0.0.1` counts as `127.0.0.1`), the request has none of the headers `Forwarded`, `X-Forwarded-For`, `X-Real-IP` and `Via`, and `[health].allow`, when set, admits the peer. Anyone else gets the plain answer, as if the query weren't there. A proxy on the same host connects from loopback too, so make it add one of those headers.

### Stopping

The first `SIGTERM` or Ctrl-C (`apollo stop` sends `SIGTERM`) starts the stop:

1. **Draining**, for `[app].drain_delay_secs`: `/readyz` answers 503 and gRPC readiness `NOT_SERVING`, so load balancers stop sending work here. Every call is still answered, new ones included, but the server starts no task: a new one waits in the database for an instance that isn't stopping. It takes no webhook deliveries over either.
2. **Stopping**, for at most `[app].drain_timeout_secs`: the gRPC port closes, so new connections are refused at once, and open connections are told to finish. An open `Watch` ends with `UNAVAILABLE`, and a `Classify` waiting in `wait_seconds` returns the task as it is. The stop waits for the calls still running (an upload, say) and the tasks running on this instance, and when the timeout passes cuts the calls and hands the tasks still running back (step 3); `0` waits as long as they take, a long video's task included, until a second signal.
3. **Handing back**, for at most 5 s: unfinished tasks are handed back, so another instance (or the next start) takes them at once, with no crash counted. For a task that the database gave no answer about, the stop asks again for about 4 s, as it may still arrive there. If the database doesn't answer in time, Apollo logs a warning and exits. Those claims then lapse after `[database].lease_secs`, which counts a crash of each task that had finished no step.

A second signal stops at once: it skips the rest of the drain delay and cuts the open calls, then hands the tasks back (up to 5 s). A signal before the gRPC port serves (while the database opens, auth is set up or tasks are recovered) ends the start instead: that step is dropped (recovery stops at its next step, once a claim already sent is answered), the tasks it had already taken are handed back (up to 5 s), and the process exits with status 0. A second one then exits without handing them back. The health port answers all along, until the process exits.

`apollo stop` finds the server by its PID file, which is written once the gRPC port is bound. Before that (while the database opens and auth and TLS are set up) it says apollo is not running: send the `SIGTERM` yourself (`kill <pid>`; `apollo start --daemon` prints the PID) or press Ctrl-C.

Both drain settings apply on reload. The delay in force when the signal arrives counts, and the timeout in force when stopping begins. At startup Apollo logs the longest a stop can take:

```text
a stop takes at most 25s (drain delay 5s + drain timeout 15s for the open calls and running tasks + 5s to hand tasks back): give it that long, e.g. terminationGracePeriodSeconds >= 25
```

**Choosing the values:**

- Give the process manager at least `drain_delay_secs + drain_timeout_secs + 5` seconds before it kills the process: Kubernetes `terminationGracePeriodSeconds`, systemd `TimeoutStopSec`.
- Make `drain_delay_secs` at least the balancer's check `interval × unhealthy threshold + timeout` (add the jitter to the interval if it has one), so every balancer sees the instance unready before its port closes. A balancer that checks every 10 s, takes 3 failures and waits 2 s for each needs at least 32 s.
- Use either `drain_delay_secs` or a Kubernetes `preStop` hook that sleeps, not both: they add up.

**On Kubernetes** that rule doesn't apply to the pod's own `readinessProbe`: a Service stops sending new connections to a pod as soon as its deletion begins, whatever the probe says. The delay only has to cover the few seconds that takes to reach every node (and an Ingress controller), so the example assumes `drain_delay_secs = 5`:

```yaml
spec:
  terminationGracePeriodSeconds: 30   # >= drain_delay_secs (5) + drain_timeout_secs (15) + 5 = 25
  containers:
    - name: apollo
      ports:
        - { name: grpc, containerPort: 8080 }
        - { name: health, containerPort: 9465 }
      readinessProbe:
        httpGet: { path: /readyz, port: health }
        periodSeconds: 5
        failureThreshold: 2
      livenessProbe:
        httpGet: { path: /livez, port: health }
        periodSeconds: 10
        timeoutSeconds: 5
        failureThreshold: 6
```

`[app].endpoint` must then be `0.0.0.0` (or `::`), so the kubelet reaches both ports. Liveness passes while the server starts, so a long model download doesn't restart the pod. A `startupProbe` on `/readyz` is optional; give it longer than the slowest model download.

**Warnings:**

- A TCP check on the gRPC port passes while tasks are recovered, before the port answers anything. Check `/readyz` instead.
- Never make liveness depend on the database: an outage would restart every instance at once. `/livez` doesn't look at it.
- Don't point a Kubernetes `readinessProbe` at `/readyz/strict`: an outage of a shared database would take every pod out of the Service at once. Use `/readyz`.
- `/metrics`, the PID file and `apollo start --daemon` returning are not readiness signals: all of them come before the server is ready.

### Taking an instance out of rotation

`apollo drain` takes a running server out of rotation without stopping it, for maintenance or a look at it while load balancers send it no new work. `apollo drain --undo` takes it back:

```bash
apollo drain          # out of rotation
apollo drain --undo   # back in
```

While drained:

- `/readyz`, `/` and `/readyz/strict` answer `503 not ready: drained`, and the gRPC readiness names (`""`, `apollo.v1.Tasks`, `readiness`, `readiness-strict`) `NOT_SERVING`. The weight is 0, and the [HAProxy agent](#the-haproxy-agent) sends `drain`. `/livez` and gRPC `liveness` still pass.
- Every call is still answered, new ones included, as while a stop drains. Balancers stop sending work here at their next check; a client that connects directly can still send it.
- The server starts no task, not even a new one it is sent or one with its own upload or local file. They wait in the database, for another instance that may run them or until it isn't drained any more. The redelivery of failed webhooks waits: the background one (`[webhook].redelivery_secs`) and, on a shared database, the one after a start for the webhooks a crash left. Tasks it runs go on, and their webhooks are sent.
- `apollo status` shows `drained` next to the phase, `/load` has `"drained": true`, and `apollo_drained` is 1.

What it doesn't do:

- It closes no port and stops nothing. A stop (`SIGTERM`, Ctrl-C, `apollo stop`) drains and stops as usual, drained or not.
- It isn't kept: a restart starts the server undrained.
- `--undo` makes the server ready again only while it serves. During startup it is ready once startup ends; during a stop it stays unready.

`apollo drain` prints what changed. It goes over the same owner-only local socket as `apollo status`, so only the OS user running the server can drain it: run it as that user and with its `HOME`, e.g. `sudo -H -u apollo apollo drain` for a systemd unit with `User=apollo`. It finds the server through the PID file and socket in that user's state directory, from any session; [the `status` command](./configuration.md#cli-reference) says where the socket goes when the state directory can't hold one. When no server answers there, it fails and nothing changes. The socket answers from the end of task recovery on, so during the startup steps before the models load, `apollo drain` fails too.

### Load balancer recipes

Point the checks at the health port (9465 here) wherever the balancer allows, and give the process manager the stop budget, `drain_delay_secs + drain_timeout_secs + 5` seconds:

| Balancer | What to configure |
|----------|-------------------|
| Kubernetes | A `readinessProbe` on `/readyz` (period 5 s, failure threshold 2) and a `livenessProbe` on `/livez` (period 10 s, timeout 5 s, failure threshold 6), as in the [example above](#stopping). A `startupProbe` on `/readyz` is optional; give it longer than the slowest model download. `terminationGracePeriodSeconds` at least the stop budget. |
| Envoy | An HTTP health check on `/readyz` (or `/readyz/strict`) through `health_check_config: { port_value: 9465 }`, every 2 s with 1 s of jitter, healthy and unhealthy thresholds of 2, a panic threshold of 50%, and outlier detection with `consecutive_5xx: 5` and `max_ejection_percent` at about 100 / instances. See the [cluster sketch](#several-instances-sending-work-to-a-less-busy-one). Envoy also reads [`x-envoy-degraded`](#degraded). |
| HAProxy | `option httpchk GET /readyz` with `check port 9465 check-proto h1 rise 2 fall 3`, `agent-check agent-port 9466 weight 100` for the weight, and `slowstart 30s`. See [The HAProxy agent](#the-haproxy-agent). |
| AWS NLB | An HTTP health check on `/readyz/strict`, port 9465, every 5 or 10 s. Turn off `target_health_state.unhealthy.connection_termination.enabled` on the target group: otherwise the NLB cuts the open connections of a target as soon as it fails its check, a draining one included. When every target fails, an NLB sends traffic to all of them, so an outage of a shared database doesn't empty it. An NLB keeps each connection on one target, so also set [`max_connection_age_secs`](#several-instances-sending-work-to-a-less-busy-one). |
| AWS ALB (gRPC target group) | A check that only finds a process that doesn't answer: see below. |
| Google Cloud | An HTTP health check on `/readyz`, port 9465; or, while the gRPC port is plaintext, a gRPC health check with the service name `readiness`. On GKE, set the check with a `HealthCheckPolicy` (Gateway) or a `BackendConfig` (Ingress). |
| Azure Load Balancer, NGINX Plus, Traefik, Consul | An HTTP check on `/readyz`, port 9465. |

**AWS ALB with a gRPC target group.** Its health check speaks gRPC on the gRPC port and looks only at the gRPC status code, and Apollo has no call whose status follows readiness: `grpc.health.v1.Health/Check` answers `OK` (code 0) for `NOT_SERVING` too. Set the health check path to `/grpc.health.v1.Health/Check` and the success code to `0`. That finds an instance that doesn't answer (stuck, or not serving gRPC yet), not one that is draining. If that check fails on a healthy instance, use the default path `/AWS.ALB/healthcheck` with success code `12` (`UNIMPLEMENTED`), which finds the same. Draining then relies on the target group: the instance must be deregistered before it stops, as ECS and the AWS Load Balancer Controller do, and the deregistration delay (`deregistration_delay.timeout_seconds`) lets the calls in progress finish. On Kubernetes the controller deregisters the pod while it stops, so make `drain_delay_secs` long enough for the ALB to stop sending it requests.

---

## Who may connect

Two lists choose, by IP or CIDR, who may connect to the monitoring ports: `[metrics].allow` for the metrics port, and `[health].allow` for the health port and the [agent port](#the-haproxy-agent). Each covers only its own ports; neither falls back to the other.

`[metrics].allow` lists the peers that may scrape:

```toml
[metrics]
enabled  = true
endpoint = "0.0.0.0"
allow    = ["10.0.0.0/8", "127.0.0.1"]   # the Prometheus servers, and local tools
```

Unset, anyone who can reach the port may scrape it. A peer that isn't listed is reset as soon as it connects, without an HTTP answer. The list applies on reload, to new connections and to the next request on open ones: a scraper the new list leaves out gets a `403` with `connection: close`, and is reset when it reconnects. The other `[metrics]` fields need a restart. At startup and on each reload, Apollo logs the list in force:

```text
metrics 0.0.0.0:9464 allows 10.0.0.0/8 (loopback refused)
```

`(loopback refused)` means a local client is refused, such as `curl http://127.0.0.1:9464/metrics`. Add `127.0.0.1` (and `::1`) to allow it. On `::`, which IPv4 clients usually reach too, a list that admits only one of the two names the other: `(127.0.0.1 refused)`, or `(::1 refused)`, which also refuses `curl http://localhost:9464/metrics` where `localhost` is `::1`. A list that can't match the bound address is an error (see [configuration.md → `[metrics]`](./configuration.md#metrics--prometheus-metrics)).

`[health].allow` lists the peers that may connect to the health port and the agent port, by the same rules:

```toml
[health]
enabled = true
allow   = ["10.20.0.0/16", "127.0.0.1"]   # the load balancers' subnet, and local tools
```

Unlike `[metrics].allow`, it needs a restart. A list that misses the checkers fails liveness as well as readiness, so an orchestrator restarts the instance; applied by one reload across a fleet, it would hit every instance at once. A list with no entry that can match on the bound address fails the start. A reload that changes the list but not `endpoint` or `port` checks it against the running health port, logs a warning and has `apollo reload` say `warning: the next start will fail: …` when it would. Unset, anyone who can reach the port may connect, and Apollo logs `health 0.0.0.0:9465 allows everyone` at info.

**What it checks:** the address of the TCP peer, nothing else. Apollo never reads `X-Forwarded-For`, `Forwarded` or the PROXY protocol.

- It is not a firewall. The kernel completes the TCP handshake before Apollo sees the peer, so a TCP health check still passes and a port scan still finds the port open. Use security groups, a NetworkPolicy or nftables as the main control.
- A proxy, SNAT or a service mesh connects with its own address for every client it forwards (an Istio sidecar uses `127.0.0.6` or `::6`). Listing that address admits everyone behind it.
- The gRPC port is not covered. Its gRPC health and reflection services answer anyone who can connect there, whatever either list says.

**A refused scraper or checker** reports "connection reset by peer" or an EOF; a Kubernetes probe shows that error text, not a status code. Apollo logs a warning that names the peer, the port and the field to change:

```text
refused 192.0.2.7 on the metrics port 0.0.0.0:9464 (not in [metrics].allow)
```

Each listener logs a source at most once a minute (IPv6 sources by /64), and at most 10 lines a minute. The metrics, health and agent ports count apart, so a checker refused on both the health and the agent port is logged on each. The rest go into one summary a minute per listener, which counts up to 256 sources: `refused 3412 connections from 256 or more sources on the metrics port 0.0.0.0:9464 (not in [metrics].allow); latest: …`. `apollo_listener_refused_total` counts every refusal by `listener` (`metrics`, `health` or `agent`), so `increase(apollo_listener_refused_total[10m]) > 0` works as an alert. Change a list on one instance first, and check its log before changing the others.

**Lists for common load balancers.** Check the provider's page before you copy a range: they change without notice.

- **Kubernetes:** leave `[health].allow` unset and limit the port with a [NetworkPolicy](https://kubernetes.io/docs/concepts/services-networking/network-policies/) instead; traffic from the node, where the kubelet's probes come from, is always allowed there. If you set it anyway, the kubelet's source address depends on the network plugin, so read it from the refusal log. A list that misses the kubelet makes Kubernetes restart the pods.
- **Istio sidecar:** probes and mesh traffic arrive from `127.0.0.6` or `::6` ([Istio's health checks](https://istio.io/latest/docs/ops/configuration/mesh/app-health-check/)), so listing them admits everyone behind the sidecar. Use an [AuthorizationPolicy](https://istio.io/latest/docs/reference/config/security/authorization-policy/) instead.
- **AWS ALB and NLB:** checks come from the load balancer's private IPs, which change. List the load balancer's subnet CIDRs (IPv4 and IPv6) or, as AWS's [network ACL table](https://docs.aws.amazon.com/elasticloadbalancing/latest/network/target-group-register-targets.html) does, the VPC CIDR. With NodePort targets, where kube-proxy forwards the traffic, list the node CIDRs. Without client IP preservation, or behind PrivateLink, every client arrives from the load balancer's IPs, so listing them admits all its clients.
- **Google Cloud** ([health check ranges](https://docs.cloud.google.com/load-balancing/docs/health-check-concepts)): most load balancers check from `35.191.0.0/16` and `2600:2d00:1:b029::/64`. Regional external passthrough load balancers add `209.85.152.0/22`, `209.85.204.0/22` and `2600:1901:8001::/48`. Global external passthrough ones use `136.124.104.0/22`, `136.124.108.0/22`, `2600:1904:7::/48` and `2600:1904:8::/48`. Target pools may check from `169.254.169.254`, and hybrid or internet NEGs from the proxy-only subnet.
- **Azure Load Balancer** ([probes](https://learn.microsoft.com/en-us/azure/load-balancer/load-balancer-custom-probe-overview)): `168.63.129.16` and `fe80::1234:5678:9abc`. The link-local entry logs a warning at startup, which is expected.
- **HAProxy or Envoy on other hosts:** each proxy host's own address, not the VIP.
- **Local agents** (a sidecar, `curl` on the host): `127.0.0.1` and `::1`.

---

## Several instances: sending work to a less busy one

With Apollo on several servers, a request that an instance refuses can be sent to another one, by a proxy or by the client. Instances with their own databases each have their own line of waiting work. Those sharing one database share that line: `[app].max_pending`, `[app].max_pending_bulk` and `max_queued` count the whole of it, so sending a request refused by one of them to another instance doesn't help. It helps against `memory`, which each instance has its own of. The [weight](#the-load-figure) counts the shared line too, beside what the instance runs itself.

**What "busy" means.** A refusal is `RESOURCE_EXHAUSTED` with metadata `apollo-overloaded`, whose value says which limit was reached:

- `queue`: `[app].max_pending` interactive tasks wait;
- `memory`: the process is over `[app].max_memory`;
- `bulk`: `[app].max_pending_bulk` bulk Classify tasks wait;
- `judge`: the judge has `max_queued` unfinished tasks.

`queue` counts interactive tasks only, and refuses only those. `memory` refuses every kind.

Nothing is kept when a request is refused as overloaded, so the same request can be sent again elsewhere. It's usually refused before any content arrives (at a `ClassifyStream` init frame, or before inline content is written to disk). But if the instance fills up while an upload is arriving, the refusal comes after it, and the received bytes are discarded. Size limits are different: every instance would refuse them, so they carry `grpc-retry-pushback-ms: -1` and no tag.

Free slots alone don't show how busy a server is. Each model works through its inputs one batch at a time, and OCR reads one image at a time. So set `max_pending` on heavy models: for OCR on a CPU, `max_pending = 2` runs two OCR tasks at once (one being read, one ready), and the slots of the server stay free for other models. A third OCR task waits. Keep `[app].max_pending` at about 3–4× `[app].max_concurrent`, so a full server refuses early rather than queueing minutes of work. `apollo_model_items_admitted` and `apollo_model_queued_jobs` show which model is the bottleneck.

**A proxy.** Balance every request separately with an HTTP/2-aware proxy. With an L4 or DNS balancer, one client's connection stays on one server. Classify returns at once, so open-request counts say little about load; retrying refusals is what moves the work. An Envoy route might look like this (a sketch: the `apollo` cluster needs HTTP/2, and TLS when the servers are on other hosts):

```yaml
routes:
  - match: { prefix: "/apollo.v1.Tasks/Classify" }   # Classify and ClassifyStream
    request_body_buffer_limit: 5242880 # so a refused inline Classify can be resent
    route:
      cluster: apollo
      timeout: 0s                      # wait_seconds may hold a call for up to 300 s,
      idle_timeout: 0s                 # silent until it answers (Envoy's default is 5 min)
      retry_policy:
        retry_on: retriable-headers,connect-failure,refused-stream
        retriable_headers:
          - name: apollo-overloaded
            present_match: true
        num_retries: 2                 # instances − 1
        retry_host_predicate:
          - name: envoy.retry_host_predicates.previous_hosts
            typed_config:
              "@type": type.googleapis.com/envoy.extensions.retry.host.previous_hosts.v3.PreviousHostsPredicate
        host_selection_retry_max_attempts: 3
  - match: { prefix: "/" }
    route: { cluster: apollo, timeout: 0s, idle_timeout: 0s }   # Watch streams can be quiet
```

Give the `apollo` cluster health checks on the health port, so a stopping instance leaves before its port closes, and outlier detection for one that fails calls:

```yaml
clusters:
  - name: apollo
    health_checks:
      - timeout: 1s
        interval: 2s
        interval_jitter: 1s
        unhealthy_threshold: 2
        healthy_threshold: 2
        http_health_check: { path: /readyz }   # over HTTP/1.1, which the health port speaks
    common_lb_config:
      healthy_panic_threshold: { value: 50 }
    outlier_detection:
      consecutive_5xx: 5               # overload (RESOURCE_EXHAUSTED) doesn't count
      max_ejection_percent: 34         # about 100 / instances
    load_assignment:
      cluster_name: apollo
      endpoints:
        - lb_endpoints:
            - endpoint:
                address: { socket_address: { address: 10.0.0.11, port_value: 8080 } }
                health_check_config: { port_value: 9465 }
```

With those numbers Envoy sees a draining instance unready within about 6 s (two checks, each up to 3 s apart), so `drain_delay_secs = 7` covers it.

Envoy resends only a request that still fits its buffer: `request_body_buffer_limit` above covers inline content up to `[limits].max_request_bytes` (4 MiB by default); raise it with that setting. On an Envoy without that field, raise the listener's `per_connection_buffer_limit_bytes` (1 MiB by default) together with the route's `per_request_buffer_limit_bytes`. Resend large `ClassifyStream` uploads from the client. Also raise the cluster's `circuit_breakers` `max_retries` above its default of 3, or bursts aren't retried.

**An L4 or DNS balancer** (an AWS NLB, a Kubernetes Service without a mesh, DNS round robin) picks an instance for each connection, and a gRPC client keeps its connection as long as it can, so an instance that starts later gets no share of the work. Set `[app].max_connection_age_secs` (a few minutes, such as 300): a connection that old, give or take 10% so they don't all go at once, is told to finish (`GOAWAY`), and the client opens a new one, which the balancer may send elsewhere. The calls still running on it go on for up to `[app].max_connection_age_grace_secs` (300 s by default, the longest `wait_seconds`) and are then cut; a `Watch` cut that way should watch again. Both settings need a restart.

**In the client.** Keep a connection to each instance. When a `Classify` or `ClassifyStream` is refused with `apollo-overloaded`, or the connection fails, send it to the next instance. Don't resend after an ambiguous error (a reset or a deadline): the first instance may have taken it.

**A shared database.** Instances sharing one SurrealDB database share its tasks: a waiting task is held by nobody, and an instance takes one only when it has a free slot. It then holds a claim under a lease it renews (`[database].lease_secs`, 30 s by default; keep it the same everywhere). When an instance stops, its running tasks wait again, in their old position: at once after a graceful stop, which hands them back, or once their leases lapse after a crash. A database outage of more than a third of `lease_secs` can stop running tasks everywhere (depending on when it starts; one longer than 5/6 always does); they resume within about two thirds of the lease once it is back, without counting a crash. A longer lease rides out longer outages (to ride out D seconds, use `lease_secs` ≥ 3·D), with a shorter one a crashed instance's tasks run again sooner. An instance takes only tasks whose models it has, and an upload or local-file input stays with the node that accepted it (`[app].node_id`; give each instance its own), which runs it after a restart; it fails once that instance hasn't been seen for 5 minutes. A task whose model or judge no instance has is failed within about 6 minutes, saying why. A cancel through any instance ends a waiting task at once. A cancel or a delete of a running one reaches the runner at its next renewal (the instance holding the task's upload removes it then; if the task wasn't running, within about two hours, or at a later start when that instance was down then and the file was less than an hour old as it started again); a `request_id` deduplicates across all of them; `Watch` and `wait_seconds` see changes another instance makes (within about 2 seconds); and a finished task or step keeps its state, whoever writes later. Run the same version everywhere: older instances don't take part in leases. Give every instance the same `[webhook]` `url` and `secret`: each sends only the pending events for its own receiver, so after a fleet-wide `url` change, events that had already failed against the old one stay pending (see `apollo_webhooks_pending`). Cached results are shared only between instances whose models have the same cache key (`sr1`): the same output settings and files, on devices that compute alike (see [configuration.md → `[cache]`](./configuration.md#cache--result-cache)). They verify tokens with one public key, stored in the database: the first instance to start publishes its own, and one configured with a different `[auth].public_key` refuses to start. Upgrading a fleet whose instances each made their own keypair: the first to start publishes its key, and tokens minted on the others stop working there once each restarts (it logs a warning), so pick the host to mint on and start it first, or publish its key with `apollo publish-key` before the restarts. Revocations go to the database too (`apollo revoke`), and `apollo publish-key --replace` plus a restart of each instance rotates the key. Not covered yet: an instance with `[auth] enabled = false`, or with other `[auth.scopes]`, shows tasks the others keep apart, so give every instance the same `[auth]`. To keep instances apart instead, give each its own database (`[database.surrealdb].database`). Each instance then knows only its own tasks:

- `Tasks.Get`, `Watch`, `Cancel`, `Delete` and `List` must reach the instance that accepted the task. A proxy that balances every request sends them anywhere, so behind one, get results with `wait_seconds` or a webhook, or make those calls from a client that keeps one connection per instance.
- On one host, give each its own `app.cache_dir`: uploads are staged there (without it, in a directory all servers of one user share), and a server that starts removes uploads over an hour old that no unfinished task in its own database reads.
- A `request_id` only deduplicates within one instance. Don't resend through the proxy after an ambiguous error: another instance would run the request again.

---

## Judges

A judge scores a whole subject by a policy. [policy.md](./policy.md) is about writing the policy, [configuration.md → `[judges.<name>]`](./configuration.md#judgesname--judging-a-subject-by-a-policy) about its settings. This section is about running it.

### Before the first Judge

- **Upgrade every instance first.** An older Apollo can't read Judge tasks, so one that shares the database fails on them. There is no way back either: once the database holds Judge tasks, don't start an older version on it. If you may need to go back, keep a copy of the database from before.
- **Make the subject secret,** and put the same file on every instance on the database (see [The subject secret](#the-subject-secret)).
- **Give the result cache an end.** Cached results are kept by content and don't know their task. With a judge and `[cache]` on, Apollo warns at start and on reload when `[cache].ttl_secs` is unset or longer than `[database].retention`: results of a subject's media can then stay after its tasks are deleted or have expired. It refuses nothing. Set `ttl_secs` to at most the retention.
- **Put the judge in the config** and restart. Judges are added at a start, not by a reload.

### States of a judge

`apollo status`, `/readyz?verbose`, `Catalog.Get` and `apollo_judge_state` show each judge's state. A judge that isn't `ready` refuses new requests with `UNAVAILABLE`, saying why. For a policy error the caller reads only `its policy doesn't fit its models' labels`; `apollo status` and the log have the full error, with the file, key and label. It doesn't make the server unready: Classify goes on.

| State | Reason | What to do |
|-------|--------|------------|
| `ready` | | It takes work. |
| `loading` | | Its language model loads again. No judge has one yet, so this doesn't occur. |
| `unavailable` | `the subject secret hasn't been compared with the database yet` | Wait for the database. |
| | ``the subject secret (key id `…`) isn't the one the database remembers (key id `…`); run `apollo accept-secret` to accept it`` | Put the right file on this instance and restart it, or accept the new secret if you changed it on purpose. |
| | ``the policy waits for the labels of `toxicity` `` | Nothing, usually: the labels come with the repo's `config.json`. If it stays, look in the log for the failed download, or set `id2label`. |
| | a policy error, such as ``… model `toxicity` has no label `spam` ``. A caller reads `its policy doesn't fit its models' labels` | The labels arrived and the policy doesn't fit them. Correct it and reload. |
| | ``blocklist `known` isn't loaded`` | Wait for the next poll, or create the list. |

### The subject secret

Judge tasks store the subject's key and the request only as hashes, keyed with a secret from a file. A server with a judge doesn't start without it. The database remembers which secret it accepts, by a key id that says nothing of the secret. [configuration.md → `[privacy]`](./configuration.md#privacy--the-secret-for-subject-hashes) has the rules for the file.

**Making it.** Once, for all instances on one database. Keep a backup:

```bash
openssl rand -hex 32 > subject-key.secret
chmod 600 subject-key.secret
```

**Changing it:**

1. Put the new file on every instance.
2. Restart them all. Their judges are unavailable now, and Classify goes on.
3. Run this once, on any of them:

   ```bash
   apollo accept-secret
   ```

The instances see it within a third of `[database].lease_secs` (10 s by default), or at their next Judge, and their judges are ready again without another restart. An instance that still has the old file refuses `Judge` and `DeleteSubject` until it gets the new one and is restarted.

**What is lost.** Judge tasks made under the old secret stay readable by their ids, but:

- `DeleteSubject` can't find them by their key any more. Its reply counts them in `earlier_secret_tasks`. Delete the subjects that asked for it before you change the secret, and the rest by their ids.
- A repeat of one of their requests is refused. Send it with a new `request_id`.

`apollo accept-secret` prints how many such tasks there are.

**Going back.** Put the old file on every instance, restart them, and run `apollo accept-secret` again. The tasks of the old secret are found again, and those made under the new one no longer are.

### Judges and reload

- **A changed policy file** applies on reload, as do `max_queued` and the deadlines. An error in a policy refuses the reload, and the running policy stays, with one exception (next point). A task already accepted keeps the policy it was accepted with.
- **An error against labels from a repo** doesn't refuse the reload, even when the labels are cached: the new policy replaces the running one, and the judge becomes `unavailable` with the error as its reason. This concerns a `vit` or text model with a `repo` and neither `id2label` nor `labels_file`; `apollo policy check` lists it under `not checked`. Set one of the two to have the check and the reload find such errors, or look at `apollo status` after a reload.
- **An added or removed judge** waits for a restart. The reload reports it as `judges.<name>`, and a removed one goes on with its running policy until then. The other changes apply.
- **Removing a judge together with a model.** A reload that drops a model the running judge still uses is refused. Remove the judge and the model from the config and restart, without a reload. Or remove the judge first, restart, and then remove the model with a reload.
- **A changed model setting** can make earlier results stale, so that Judge requests over media classified before are refused or have low coverage: see [policy.md → When earlier results go stale](./policy.md#when-earlier-results-go-stale).
- **The subject secret** stays as it is until a restart. The reload checks the file the new config names, and is refused when the next start couldn't use it.

A Judge task whose judge is on no instance any more fails with `ERROR_TYPE_MODEL_UNAVAILABLE`: on a shared database within about 6 minutes, once it is sure that no instance there has it.

**Changed labels.** A Judge task keeps the policy it was accepted with, which holds each label as id and name. When the task runs on an instance whose text model has another name or id for a label that policy uses, for example after a restart with another `id2label` or a load of another commit of its repo, the task fails with `ERROR_TYPE_MODEL_UNAVAILABLE` and needs a new request. The caller reads only the model's name. The log has a warning with the model, the label's id, and its name then and now. To avoid it, let the Judge tasks finish before you change the labels of a text model, and change them on every instance that shares the database. For a model that takes its labels from a `repo`, set `revision` to a commit. If a running instance loads such a model anew from another commit, its judges keep the labels known before, and each request fails this way until a reload or a restart.

**A blocklist that was deleted and created again** is another list to a running instance. It keeps matching with its old copy, for Classify and judges alike, and logs that it no longer follows the list, until it is restarted.

---

## Live config reload

Edit the config file, then apply it to the running server:

```bash
apollo reload
```

or send the server process `SIGHUP` (`kill -HUP $(cat …/apollo.pid)`), which does the same without reporting back. `apollo reload` prints what changed:

```text
config reloaded (generation 3)
  models added: violence
  models reloaded (loads on next use): category
  models kept: general, nsfw
  restart to apply: app.port (the running values stay until then)
```

The new config is read the way `start` read it, with the same file and the same `--endpoint` / `--port` / `--webhook-url` / `--health-port` / `--metrics-port` overrides. It is validated first; an invalid config (or one without models) is rejected with its errors, and **the running config stays**. `apollo status` shows the generation and when the running config was applied.

**What applies at once:** thresholds and `trigger` (for results from then on: a result keeps what it fired on when it ran), `scan`, strategies, plans, model `timeout` and `max_pending`, each model's `device`, `[auth.scopes]`, a judge's policy file, `max_queued` and deadlines (see [Judges and reload](#judges-and-reload)), `[limits]` except `max_request_bytes`, `[cache]`, `max_retries`, `max_pending`, `max_pending_bulk`, `max_memory`, `idle_timeout`, `drain_delay_secs`, `drain_timeout_secs`, `database.retention`, `database.timeout` (for calls from then on), `metrics.allow`, `health.degraded_at`, and `log_level` (unless `RUST_LOG` is set, which keeps winning). A `metrics.allow` that can't match the running listener's address rejects the reload, and so does a plan that doesn't compile, a device that can't open, or a `path` folder that can't be read.

**Models:** each model's worker is kept, loaded weights and device included, while nothing but its `timeout`, `max_pending`, `video_strategy` and `trigger` changed, and the files it loads from are the same (a taxonomy's or hash list's contents, a `path` folder's files). Any other change, its `device` included, gives it a new worker, which opens its device, and loads on first use (or at once with `keep_in_memory`); the other models' workers are kept. Added or newly enabled models get a worker. Removed or disabled models are rejected for new requests at once; their workers finish the work they have, then unload. A change to any setting that changes outputs (including the video strategy, `scan` and a list's contents) starts new result-cache entries, even when the worker is kept.

**Model revisions:** the settings that change a model's output give it a new model revision (`mr1`), which the results given from then on record (`StepResult.mr1`): `architecture`, the source (`repo` and `revision` as written, or a `path` folder's files by content), labels (`labels`, `id2label`, `labels_file` or the folder's `config.json`), `prompt_template`, `score_threshold`, `max_results`, `max_tokens`, `multi_label`, `max_pixels`, `min_confidence`, a `pdq` model's `categories`, `max_distance`, `min_quality`, `match_rotations` and `emit_hashes`, the contents of its video strategy, with a strategy its `scan` (by default the trigger's labels and threshold), and `max_concurrent` with a strategy whose `confirm` is set, the contents of its taxonomy or hash list, and a database list's name (`list`). The `trigger` (except where it stands in for a missing `scan`), scheduling settings (`enabled`, `keep_in_memory`, `timeout`, `max_pending`, `max_concurrent` otherwise), the `device`, renaming a strategy or moving a file without changing its contents, and changes to a database list's entries (results say which `list_versions` they saw) keep it. A plan's stages, steps, `from` and `stop_if` make its revision, which a task records when it is submitted (`Task.revision`). Results already given keep the revisions they were given under.

**Files a model reads** — a SigLIP taxonomy, a PDQ hash list, a `labels_file`, the files of a `path` folder — are read (or hashed) when the config is applied, at startup or on a reload. A model loads from that copy (also after an idle unload), so editing a file takes effect on the next reload, and a broken file is rejected with the config. A `path` model whose files changed since then fails its next load until a reload hashes them again (see [configuration.md → Local models](./configuration.md#local-models-path)).

**Lists in the database** (`hash_source = "database"`) don't need a reload: instances follow their changes every `[blocklist].poll_secs`, and `[blocklist]` itself applies on reload. A model added by a reload, or pointed at another `list`, gets its list at the next poll; until then its inputs fail as unavailable (and are retried, with `max_retries`).

**Tasks already running** finish on the config they started with, so a scan is not switched to a different strategy halfway, and a task runs the plan revision it was submitted with. New submissions use the new config.

**Restart-only:** `app.endpoint`, `app.port`, `app.device`, `app.cache_dir`, `app.max_concurrent`, `app.max_concurrent_bulk`, `app.node_id`, `app.max_connection_age_secs`, `app.max_connection_age_grace_secs`, `inference.cpu_threads`, `limits.max_request_bytes`, `privacy.subject_key_secret_file`, added and removed judges (reported as `judges.<name>`), `[webhook]`, `[tls]`, `[auth]` except `[auth.scopes]` (reported as `auth`), `[database]` except `retention` and `timeout` (`backend`, `lease_secs` and the backend's own section), `metrics.enabled`, `metrics.endpoint`, `metrics.port`, and `[health]` except `degraded_at` (`enabled`, `endpoint`, `port`, `allow`, `agent_port`). A reload reports these and keeps their running values until the next restart; `/readyz?verbose` lists them too. Uploads are read only from the current `app.cache_dir`, so uploaded inputs still waiting when it changes fail: let them finish first.

The request goes over the same owner-only local socket as `apollo status`, so only the OS user running the server can reload it.

---

## Threshold calibration

`apollo calibrate` runs a model over labelled examples and reports its precision, recall, F1 and false-positive rate for each label at thresholds 0.05, 0.10, … 0.95. When a label's positive examples score below 0.05, the table also covers 0.0001 to 0.02. It shows the threshold with the best F1, and the lowest threshold that reaches a target precision (the most recall for that precision). Both are searched over the table's thresholds and every example's own score, so the cut-off between examples is found exactly rather than rounded to the table. For a `siglip` model, whose thresholds have at most 2 decimals, both are searched over every hundredth (0.01 … 0.99) instead, so a recommendation can always be written as it is.

```bash
apollo calibrate --model nsfw --data ./labelled --target-precision 0.95
apollo calibrate --model category --data ./set.jsonl --label food_and_drink.drinks --json
apollo calibrate --model nsfw --data ./labelled --write   # then: apollo reload
```

**Examples** come as a directory or a manifest:

- **A directory with one subdirectory per label**, named after the label (`nsfw`, `food_and_drink.drinks`) or its id. A subdirectory named `negative` (or `none` / `clean`) holds examples with none of the labels. Subdirectories inside a label's directory belong to it; other files are skipped.

  ```text
  labelled/
    nsfw/      a.jpg b.mp4 …
    negative/  c.jpg d.webm …
  ```

- **A JSONL manifest:** one `{"path": "...", "labels": [...]}` per line, labels as names or ids, an empty or missing list for a negative. Relative paths resolve from the manifest's directory. Blank lines and `#` comments are ignored.

Images (`jpg`, `png`, `webp`, `gif`, `bmp`, `tiff`), videos (`mp4`, `m4v`, `mov`, `mkv`, `webm`, `avi`) and texts (`txt`, UTF-8, for text models) are recognised by extension. A model that reads text (`paddleocr_vl`) has no thresholds to calibrate; calibrate the text model that classifies what it reads, on texts. A `pdq` model matching against a [list in the database](./configuration.md#lists-in-the-database) is refused, since calibration runs on a scratch database: calibrate a copy of it with `hash_list` set to a file of the list.

By default every label that appears in the data is reported, or the model's `trigger` labels if the data has only negatives. `--label` (repeatable) picks labels instead. An example counts as positive for a label when it is listed under it; every other example is a negative for it.

**How it runs.** Calibration starts an engine in the same process, with a throwaway database, the model from your config and nothing else, the webhook and metrics off. Each example is a Classify with the **calibration run profile**, classified as the server would classify it: a video through the model's strategy, its score being the scan's aggregated result. The profile changes a few settings, so that every score is seen, and reads and writes no cached result. A client can run the same profile against a running server, as a subject in the `calibrator` scope of [`[auth.scopes]`](./configuration.md#authscopes--what-a-subject-may-do-besides-its-own-tasks):

- **Video scans run to the end:** the strategy's `early_exit` is turned off, since a scan stopping at the current threshold would hide higher scores. `confirm` and `refine` still use the model's current scan threshold.
- **Every SigLIP label is kept:** `score_threshold` is 0 and `max_results` is off, and a taxonomy's per-category thresholds are left out.
- **Labels the model doesn't return count as 0:** a ViT model returns its top five labels plus any above 0.90, so another label it scored lower counts as 0. This only matters when you calibrate a label outside a model's usual top five.

Failed examples (unreadable, too large, …) are listed and left out of the counts.

**`--write`** stores the recommended thresholds, keeping the files' comments and formatting:

- **Trigger labels:** for the model's `trigger` labels, the highest of their recommended thresholds becomes `[models.<name>.trigger].threshold`. One threshold covers all of a model's trigger labels, so the highest keeps each of them at the target precision. If any trigger label reaches no threshold at the target precision, nothing is written.
- **Taxonomy categories:** for a model with a `taxonomy_file`, each evaluated category with a recommendation gets its own `threshold` in the taxonomy file (see [taxonomy files](./configuration.md#taxonomy-files-siglip)).

Run `apollo reload` (or restart) to apply them. Results given before keep what they fired on.

Calibration loads the model on the machine you run it on, on the model's device (its own `device`, else `[app].device`) and with the config's `cache_dir`, so run it where the weights are already cached to avoid a download.

---

## Memory allocator

Linux and macOS builds use [mimalloc](https://github.com/microsoft/mimalloc) as the allocator. glibc's malloc, and macOS's, hand candle's large, short-lived tensor buffers back to the kernel, and every forward pass then faults them in again: 1.9 million page faults in one 18 s video scan on a Linux test server. mimalloc keeps the memory, which made CPU video scans 1.2–1.3× faster there, with unchanged scores. The cost is about 120 MB more resident memory.
