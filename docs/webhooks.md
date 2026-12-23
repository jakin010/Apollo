# Webhooks — the `Webhook` service

Apollo can push task events to a receiver instead of (or in addition to) clients polling `Tasks.Get` or following `Tasks.Watch`. The direction is inverted from the main API: here **Apollo is the gRPC client** and **you implement the server**.

The contract is `apollo.v1.Webhook`, defined in `proto/webhook.proto` (sharing the `Task` and its messages with `common.proto`). Enable it by configuring `[webhook].url`; omit the section, or set `enabled = false`, to disable delivery and rely on polling or `Watch`.

---

## The service you implement

```protobuf
service Webhook {
  rpc Notify (TaskEvent) returns (Ack);
}

message TaskEvent {
  TaskEventType type = 1;                   // PROGRESS or FINISHED
  Task task = 2;                            // the task as it is now (DEFAULT view), metadata included
  uint32 attempt = 3;                       // delivery attempt, from 1
  google.protobuf.Timestamp sent_at = 4;
  map<string, string> passthrough = 5;      // a Judge request's, in its FINISHED event only
}

enum TaskEventType {
  TASK_EVENT_TYPE_UNSPECIFIED = 0;
  TASK_EVENT_TYPE_PROGRESS    = 1;          // moved on but not finished
  TASK_EVENT_TYPE_FINISHED    = 2;          // COMPLETED, FAILED or CANCELLED
}

message Ack {}   // empty acknowledgement
```

`Notify` takes a `TaskEvent` and returns an empty `Ack`. Return a successful gRPC response (an `Ack`) to acknowledge; return an error status to signal a delivery failure (Apollo will retry a FINISHED event; see below).

| Event | Sent when |
|-------|-----------|
| `PROGRESS` | The task moves on without finishing: it starts processing, a stage starts, a step finishes. Best‑effort: not stored, not retried. For a Judge task, a group of its texts has been read. |
| `FINISHED` | The task is `COMPLETED`, `FAILED` or `CANCELLED`. Stored in the outbox and retried until delivered. |

`task` is the same `Task` message `Tasks.Get` returns in its `DEFAULT` view, read from the database when the event is sent (scans without per‑sample results; see [grpc-api.md → Results](./grpc-api.md#results)): its `state`, its plan `revision`, its step `results` (each `DONE` one with its `value`, the label ids it fired on in [`triggered`](grpc-api.md#triggers), its scan's `segments`, its model revision [`mr1`](grpc-api.md#revisions), a `pdq` model's `low_quality`, `hashes` when [`emit_hashes`](configuration.md#returning-hashes) is on, the `list_versions` it was matched against when its [list is in the database](configuration.md#lists-in-the-database), and the list entries it matched, `matches`), `error`, the step whose gate fired (`stopped_by`), `threshold_version`, and the client's `request_id` from the request.

The event of a **Judge** task carries its [`judgement`](./grpc-api.md#judgement) once it is `COMPLETED`, and no `results`: read those with `Tasks.Get` in the `FULL` view. It never carries the subject's texts, attributes or `subject_key`. Switch on `task.kind` when your receiver gets both kinds.

Its `PROGRESS` events come as its texts are read, in groups rather than one by one, and changes close together make one event. Texts whose results come from the cache count at once.

### The `metadata` echo

`task.metadata` is the `metadata` map of the `Classify`, `ClassifyStream` or `Judge` request, unchanged (at most 16 entries; keys up to 64 bytes, values up to 512). Put your own record id, batch name or callback context there, and every event of the task carries it back, so you can match an event to your own records without a lookup. `Tasks.Get`, `Watch` and `List` return it too. A deleted task has none: `Delete` clears it with the rest of the task's data.

### The `passthrough` echo

`TaskEvent.passthrough` is the `passthrough` map of the `Judge` request, unchanged, with the same limits as `metadata`. Only the FINISHED event carries it: PROGRESS events and the events of a Classify task have it empty, and no other call returns it. Use it for what only your receiver needs. It is stored with the task until the task is deleted or [retention](./database.md#retention) removes it.

---

## Delivery semantics

- **One `FINISHED` event per task**, plus progress events on the way. The event is written to the database's **outbox** in the same transaction that finishes the task, and only the first finish writes one, so a task has exactly one FINISHED event however many instances or runs were involved (a takeover, a stale runner, a cancel at the same moment). See [database.md → `outbox`](./database.md#outbox).
- **Nothing for a deleted task.** [`Delete`](./grpc-api.md#deletedeletetaskrequest--task) and [`DeleteSubject`](./grpc-api.md#deletesubjectdeletesubjectrequest--deletesubjectreply) remove the task's outbox row, and no event is sent once it is deleted, not even for the stop of a running task. An event already being sent at that moment may still arrive.
- **At‑least‑once.** An event is marked delivered only after the receiver acknowledged it, so a crash in between sends it again. **Receivers must dedupe on `task.id`.** A FINISHED event always carries a finished task, as stored when it is sent; one whose results can't be read (a database error, say) is not sent and counts as a failed attempt.
- **Retries on failure.** A failed `FINISHED` delivery is tried three times in a few seconds (at once, then after 1 s and 3 s), then by a background round every `[webhook].redelivery_secs` seconds (default 60; `0` turns the periodic rounds off), and at the next **start**, which sends the events a crash left unsent. `attempt` counts the attempts of the current round, so it starts again at 1 for each round. Each call has a 10 s connect timeout and a 30 s request timeout.
- **Several instances on one database.** The instance that finishes a task sends its `FINISHED` event, under a delivery claim on the database's clock that lasts `[database].lease_secs` and is renewed while it delivers, so no other instance sends it meanwhile. A delivery that fails all three attempts hands the claim back, to the next round of any instance with the same webhook receiver (`scheme://host:port` of its `url`). After a crash, another instance sends it once the claim has lapsed: at its next round, or one lease after its next start even with `redelivery_secs = 0`. An instance with a different receiver sends only the events of tasks it finished itself; one with webhooks off writes its tasks' events as delivered, so it sends nothing and keeps nothing to send. An instance that is draining or stopping claims no events. Duplicates are still possible (a delivery that outlives its claim, say during a database outage), so keep deduping on `task.id`.
- **Progress events are best‑effort** and may arrive after the task has finished; a progress event is dropped when the task has already finished by the time it is sent, and one the receiver refuses is not sent again. Go by `task.state` (or `type`), not by arrival order.

Because delivery is at‑least‑once and unordered across retries, treat each event as "here is the current state of this task" rather than "here is a single change."

---

## Signing and authenticity

When `[webhook].secret` is set, every delivery is signed (scheme `v1`) with two gRPC metadata headers:

| Header | Value |
|--------|-------|
| `x-apollo-webhook-timestamp` | Unix seconds when the delivery was sent (fresh on every retry). |
| `x-apollo-webhook-signature` | `v1=` + lowercase‑hex **HMAC‑SHA256**(secret, `"<timestamp>."` ‖ `payload`) |

`payload` is the protobuf‑encoded `TaskEvent` **exactly as sent** — the gRPC message bytes, without gRPC's 5‑byte frame header. So the signature covers the whole delivery: a captured delivery cannot be altered (any change to the payload or timestamp breaks the signature), and an old one cannot be replayed later (the receiver rejects stale timestamps).

**To verify on the receiver:**

1. Read both headers; reject the call if either is missing.
2. Reject it if the timestamp is more than your tolerance (5 minutes recommended) away from your clock.
3. Compute `HMAC-SHA256(secret, timestamp + "." + payload)` over the **raw message bytes**, hex‑encode it, and compare it to the header (after `v1=`) in constant time.

If your gRPC framework only gives you the decoded message, re‑encode it with **deterministic** serialization (fields in number order, map entries sorted by key — e.g. Go `proto.MarshalOptions{Deterministic: true}`, Java `CodedOutputStream.useDeterministicSerialization()`). Apollo encodes that way, so the bytes match as long as both sides were generated from the same schema version: a receiver built from an older schema whose library drops unknown fields on decode (prost does) re-encodes without them, so its check fails once Apollo sends a newer field, such as a field a later Apollo version adds to `Task`, `StepResult` or `Value`. Verifying raw bytes avoids that caveat.

The Rust SDK does all of this for you: `apollo_client::WebhookReceiver::new(handler).secret(WebhookSecret::new("…")?)` verifies the raw bytes before your handler runs (tolerance adjustable with `.signature_tolerance(…)`), and `apollo_client::webhook_signature::SignedHeaders::parse` with `WebhookSecret::verify` is available for custom receivers.

The signature authenticates the sender and protects the payload's integrity; it does **not** encrypt it. Pair it with a TLS `https://` webhook URL for confidentiality.

---

## Configuration

```toml
[webhook]
# enabled       = true                               # false = no delivery; keeps the settings below
url             = "https://hooks.example.com:443"   # gRPC target; scheme selects TLS (https) vs plaintext (http)
secret          = "change-me"                        # optional; signs every delivery (payload + timestamp)
redelivery_secs = 60                                 # background retry interval for failed deliveries (0 = off)
```

- `url` is a gRPC endpoint. The **scheme selects transport**: `https://` uses TLS, `http://` is plaintext. Any path component is ignored — the gRPC method path is fixed by the service definition.
- The channel connects **lazily and reconnects automatically**, so the receiver need not be reachable when Apollo starts.
- `enabled = false` turns delivery off but keeps the settings, like leaving the section out. While it's off nothing is sent, and nothing is kept to send later (the tasks' outbox rows are written as delivered): turning it back on (with `apollo reload` or a restart) sends events only for tasks that finish from then on.
- For a quick local override during `start`, use `--webhook-url http://127.0.0.1:9090` (run‑only; it does not persist to the file). It also enables delivery when the config has no `[webhook]` section, or has `enabled = false`.
- Each delivery has a 10 s connect timeout and a 30 s request timeout; a call that exceeds them counts as a failed attempt.

See [configuration.md → Webhook](./configuration.md#webhook--outbound-delivery) for field details.

---

## Implementing a receiver

Generate server stubs from `proto/webhook.proto` (which imports `common.proto`) in your language of choice, then implement `Notify`. A minimal sketch:

```text
service Webhook:
  rpc Notify(event):
      if a secret is set:                   # over the raw message bytes, see "Signing"
          ts  = header x-apollo-webhook-timestamp;  reject if |now - ts| > 300s
          sig = header x-apollo-webhook-signature
          reject unless sig == "v1=" + hex(HMAC_SHA256(secret, ts + "." + raw_payload))
      task = event.task                     # task.metadata: your own fields, echoed
      if event.type != FINISHED:
          return Ack()                      # optional: show progress
      if already_processed(task.id):        # idempotency / dedupe
          return Ack()
      switch task.state:
          case COMPLETED: if task.kind == JUDGE: record task.judgement (tier, review order)
                          else: record each of task.results (act on result.triggered;
                          SKIPPED steps were gated by task.stopped_by)
          case FAILED:    record task.error (a failed step's result has its own)
          case CANCELLED: record the cancellation
      return Ack()
```

Return `Ack{}` (success) to acknowledge. Returning a gRPC error leaves a FINISHED event undelivered in the outbox, and Apollo retries it later.

With the Rust SDK, implement `apollo_client::WebhookHandler::on_event` and serve it with `apollo_client::WebhookReceiver`.
