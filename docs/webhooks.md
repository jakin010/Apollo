# Webhooks — the `Webhook` service

Apollo can push task updates to a receiver instead of (or in addition to) clients polling `GetTask`. The direction is inverted from the main API: here **Apollo is the gRPC client** and **you implement the server**.

The contract is `apollo.v1.Webhook`, defined in `proto/webhook.proto` (sharing message types with `common.proto`). Enable it by configuring `[webhook].url`; omit the section, or set `enabled = false`, to disable delivery and rely on polling or `WatchTask`.

---

## The service you implement

```protobuf
service Webhook {
  rpc Notify (TaskEvent) returns (Ack);
}

message TaskEvent {
  TaskEventType type = 1;                   // PROGRESS or FINISHED
  Task task = 2;                            // the task as it is now (summary view)
  uint32 attempt = 3;                       // delivery attempt, from 1
  google.protobuf.Timestamp sent_at = 4;
}

enum TaskEventType {
  TASK_EVENT_TYPE_UNSPECIFIED = 0;
  TASK_EVENT_TYPE_PROGRESS    = 1;          // moved on but not finished (processing, retrying)
  TASK_EVENT_TYPE_FINISHED    = 2;          // COMPLETED, FAILED or CANCELLED
}

message Ack {}   // empty acknowledgement
```

`Notify` takes a `TaskEvent` and returns an empty `Ack`. Return a successful gRPC response (an `Ack`) to acknowledge; return an error status to signal a delivery failure (Apollo will retry; see below).

| Event | Sent when |
|-------|-----------|
| `PROGRESS` | The task starts processing, or a retry begins after a transient failure. Best‑effort: not retried. |
| `FINISHED` | The task is `COMPLETED`, `FAILED` or `CANCELLED`. Retried until delivered. |

`task` is the same `Task` message `GetTask` returns, in its summary view (scans without per‑sample results): its `state`, per‑model `results` (each completed one with whether the model fired and on which labels, [`triggered` and `triggered_labels`](grpc-api.md#triggers), and a `pdq` model's `low_quality`; each completed result, and each failed one whose model ran, with the model's [`config_revision`](grpc-api.md#config-revisions); with a `pdq` model's `hashes` when [`emit_hashes`](configuration.md#returning-hashes) is on, the `list_versions` it was matched against when its [list is in the database](configuration.md#lists-in-the-database), and the list entries it matched, `matches`), `error`, the model whose pipeline gate fired (`stopped_by`) and the pipeline revision its run followed (`pipeline_revision`), and the client's `metadata` and `request_id` from the request, so you can match it to your own records without a lookup.

---

## Delivery semantics

- **One `FINISHED` event per task**, plus progress events on the way. Every `Classify` submits a single input, so a task finishes once.
- **Nothing for a deleted task.** [`DeleteTask`](./grpc-api.md#deletetaskdeletetaskrequest--task) drops the task's pending deliveries, and no event is sent once it is deleted, not even for the stop of a running task. An event already being sent at that moment may still arrive.
- **At‑least‑once.** Apollo persists a "delivered" flag and only sets it after a successful call, but a crash between finishing and the flag being set causes a redelivery. **Receivers must dedupe on `task.id`** (with `task.created_at` if clients reuse a `request_id` for longer than `[database].retention`: a key reused once its task is purged makes a new task with the same id). A `FINISHED` event always carries a finished task: if writing the task's final state failed (e.g. the database dropped the connection just then), the delivery writes it first, and the event waits for redelivery until it can.
- **Retries on failure.** A failed `FINISHED` delivery is retried right away (three attempts in a few seconds), then by a background loop every `[webhook].redelivery_secs` seconds (default 60; `0` disables periodic retry), and on server **restart**, recovered from the persisted flag. `attempt` counts the attempts of the current round, so it starts again at 1 for each redelivery pass.
- **Several instances on one database.** The instance that finishes an item sends its `FINISHED` event, under a delivery claim on the database's clock that lasts `[database].lease_secs` and is renewed while it delivers, so no other instance sends it meanwhile. A delivery that fails all three attempts hands the claim back, to the next redelivery round of any instance with the same webhook `url`. After a crash, another instance sends it once the claim has lapsed: at its next redelivery round, or one lease after it starts when `redelivery_secs = 0`. An instance with a different `url` sends only the events of items it finished itself; one with webhooks off sends nothing and keeps nothing to send. Duplicates are still possible (a delivery that outlives its claim, say during a database outage), so keep deduping on `task.id`.
- **Progress events are best‑effort** and may arrive after the task has finished; a progress event is dropped when the task has already finished by the time it is sent. Go by `task.state` (or `type`), not by arrival order.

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

If your gRPC framework only gives you the decoded message, re‑encode it with **deterministic** serialization (fields in number order, map entries sorted by key — e.g. Go `proto.MarshalOptions{Deterministic: true}`, Java `CodedOutputStream.useDeterministicSerialization()`). Apollo encodes that way, so the bytes match as long as both sides were generated from the same schema version: a receiver built from an older schema whose library drops unknown fields on decode (prost does) re-encodes without them, so its check fails once Apollo sends a newer field, such as `ModelResult.hashes` from a model with `emit_hashes`, `ModelResult.list_versions`, `ModelResult.triggered_labels`, `ModelResult.config_revision`, `ModelResult.matches`, `Task.stopped_by` or `Task.pipeline_revision`. Verifying raw bytes avoids that caveat.

The Rust SDK does all of this for you: `apollo_client::WebhookReceiver::new(handler).secret(WebhookSecret::new("…")?)` verifies the raw bytes before your handler runs (tolerance adjustable with `.signature_tolerance(…)`), and `apollo_client::webhook_signature::SignedHeaders::parse` with `WebhookSecret::verify` is available for custom receivers.

The signature authenticates the sender and protects the payload's integrity; it does **not** encrypt it. Pair it with a TLS `https://` webhook URL for confidentiality.

> **Changed from the original scheme:** the signature used to be HMAC‑SHA256 of the task id only, which let anyone holding one captured delivery forge any payload for that task. Receivers written against the old scheme reject `v1` deliveries (which Apollo then retries) until they are updated.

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
- `enabled = false` turns delivery off but keeps the settings, like leaving the section out. While it's off nothing is sent, and nothing is kept to send later: turning it back on (with `apollo reload` or a restart) sends events only for tasks that finish from then on.
- For a quick local override during `start`, use `--webhook-url http://127.0.0.1:9090` (run‑only; it does not persist to the file). It also enables delivery when the config has no `[webhook]` section, or has `enabled = false`.
- Each delivery has a 10 s connect timeout and a 30 s request timeout; a call that exceeds them counts as a failed delivery and is retried.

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
      task = event.task
      if event.type != FINISHED:
          return Ack()                      # optional: show progress
      if already_processed(task.id):        # idempotency / dedupe
          return Ack()
      switch task.state:
          case COMPLETED: record each of task.results (check every result's state;
                          act on result.triggered / result.triggered_labels)
          case FAILED:    record task.error
          case CANCELLED: record the cancellation
      return Ack()
```

Return `Ack{}` (success) to acknowledge. Returning a gRPC error causes Apollo to keep the task marked undelivered and retry it later.

With the Rust SDK, implement `apollo_client::WebhookHandler::on_event` and serve it with `apollo_client::WebhookReceiver`.
