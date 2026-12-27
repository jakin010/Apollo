# Policy — how a judge decides

A judge scores a whole **subject**, such as a profile with its bio, posts and photos. Its **policy** is a TOML file that says how: which texts and media it takes, which models' results it needs, which labels it gives, and what score counts as a hit. This page is for the person who writes that file. For the call itself see [grpc-api.md → Judge](./grpc-api.md#judgejudgerequest--task), for running judges [operations.md → Judges](./operations.md#judges).

Every judge today is a **rule judge**: it decides from the scores of the models its policy names, without a language model (LLM). A policy may already hold the keys that only an LLM judge uses. A rule judge accepts them, and abstains on the labels that need an LLM.

From nothing to a judge:

1. Copy [the small policy](#a-small-policy-to-start-from) to `policies/profiles.toml`, next to your config.
2. Check it: [`apollo policy check`](#checking-a-policy).
3. Try it on your own examples: [`apollo judge try`](#trying-and-measuring-a-policy).
4. Name it in a `[judges.<name>]` table, with a subject secret ([configuration.md](./configuration.md#judgesname--judging-a-subject-by-a-policy)), and restart the server.

---

## A small policy to start from

It works with the models of `config.example.toml` as they are, and takes subjects of photos and videos:

```toml
# A small policy over the models of config.example.toml.
roles = ["avatar", "photo", "video"]

# The results a photo and a video must have.
[screens.image]
require = [{ model = "nsfw" }, { model = "category" }]
[screens.video]
require = [{ model = "nsfw" }]

[[tiers]]
name = "review"
min_severity = 30

[[sets]]
id = "media"
kind = "multi"
about = "content"

[[sets.labels]]
id = "nudity"
definition = "Shows a naked person."
severity = 50
review_from = 0.5
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.85 }]

[[sets.labels]]
id = "alcohol"
definition = "Shows an alcoholic drink."
severity = 30
review_from = 0.3
evidence = [{ model = "category", label = "food_and_drink.alcohol", trigger = 0.5 }]
```

Classify each photo first, with the plan `moderation` or with the models `nsfw` and `category`, and each video with `nsfw`. Then send the Judge, naming the tasks. A photo above 0.85 for `nsfw` triggers `nudity`, which puts the subject in the tier `review`.

`apollo policy check` finds no errors in it, and gives two warnings. Both are right, and fine to start with:

- `screens.text: missing`: no model reads the text parts. To judge texts, configure a text model, such as the commented `[models.toxicity]` of the example, name it in a `[[screens.text.stages]]` step, and use it as evidence of a label.
- `category` keeps its top 5 labels, so a photo with five stronger categories gives no `alcohol` score.

The thresholds are a starting point, not a recommendation. Measure them on your own examples.

---

## The full file

This policy uses every key. Its models and thresholds are made up, so measure your own. The example's `[models.toxicity]`, for one, never scored `SEVERE_TOXICITY` as high as 0.9 in our test:

```toml
fields = ["username", "bio"]
roles = ["avatar", "post", "comment", "photo", "video"]
on_missing = "partial"                 # or "fail", the default

[attributes]
followers = "integer"
reply_rate = "number"
verified = "boolean"
signup_country = "text"

# How many fields and parts may go unread before `low_coverage`.
[coverage]
max_cut = 0                            # fields and ranked parts cut or withheld (LLM judge only)
max_unchecked = 5                      # fields and parts with a result not checked, stale, missing or failed

# Text classifiers, run over every field and text part.
[[screens.text.stages]]
steps = [
  { model = "injection" },
  { model = "toxicity", stop_if = { labels = ["SEVERE_TOXICITY"], threshold = 0.9 } },
]
[[screens.text.stages]]
steps = [{ model = "spam" }]

# The results a source must have. `from` is the model whose text it read.
[screens.image]
require = [
  { model = "known" },
  { model = "nsfw" },
  { model = "scene" },
  { model = "injection", from = "ocr" },
  { model = "toxicity", from = "ocr" },
]
[screens.video]
require = [{ model = "known" }, { model = "nsfw" }]

[injection]
model = "injection"
label = "INJECTION"
severity = 40
review_from = 0.5
trigger = 0.9                          # optional; else the model's own trigger

[[tiers]]
name = "urgent"
min_severity = 80
[[tiers]]
name = "review"
min_severity = 30

[audit]
base_rate = 0.01
rates = { below_review = 0.01, review = 0.1, triggered = 0.05, high = 0.02 }

[[sets]]
id = "conduct"
kind = "multi"
about = "content"

[[sets.labels]]
id = "known_abuse"
definition = "An image on the abuse blocklist."
severity = 100
evidence = [{ model = "known", label = "abuse", trigger = 0.87 }]

[[sets.labels]]
id = "nudity"
definition = "Shows a naked person."
severity = 50
review_from = 0.5
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.85 }]
floor = { model = "nsfw", label = "nsfw", min_score = 0.7, min_count = 3 }

[[sets.labels]]
id = "weapon"
severity = 60
review_from = 0.4
evidence = [{ model = "scene", label = "weapon" }]        # the model's own trigger

[[sets.labels]]
id = "harassment"
severity = 60
review_from = 0.6
evidence = [
  { model = "toxicity", label = "SEVERE_TOXICITY", trigger = 0.9 },
  { model = "toxicity", label = "THREAT", trigger = 0.8 },
]

[[sets]]
id = "signals"
kind = "multi"
about = "subject"

[[sets.labels]]
id = "advertising"
severity = 30
review_from = 0.5
evidence = [{ model = "spam", label = "spam", trigger = 0.9 }]

[[sets.labels]]
id = "automated"                       # no evidence: only an LLM can score it
definition = "The posts are made by a program."
severity = 30
provisional_threshold = 0.9

[[sets]]
id = "account_type"
kind = "single"
about = "subject"
abstain = { id = "unclear", definition = "There is not enough to tell." }
[[sets.labels]]
id = "business"
definition = "A shop, restaurant or other company."
[[sets.labels]]
id = "person"
definition = "One person, posting for themselves."
```

---

## Every key

An unknown key is an error. **Names** (of fields, roles, attributes and tiers, and the ids of sets and labels) are 1 to 64 letters, digits, `.`, `_` or `-`, and no two in the same list are the same.

### The subject

A request can hold no field, role or attribute that isn't listed here.

| Key | Default | Meaning and rule |
|-----|---------|------------------|
| `fields` | none | The names of the subject's own texts, such as `bio`. |
| `roles` | none | What a part can be, such as `post` or `photo`. Every part has one, so a policy without roles takes no parts. |
| `attributes` | none | A table of typed facts about the subject: a name, and `"integer"`, `"number"`, `"boolean"` or `"text"`. Only an LLM reads them. |
| `on_missing` | `"fail"` | What happens when a result the policy needs is lacking; see [Coverage and `on_missing`](#coverage-and-on_missing). `"fail"` or `"partial"`. |

### `[coverage]` — when too little was read

| Key | Default | Meaning and rule |
|-----|---------|------------------|
| `coverage.max_cut` | `0` | How many fields and parts an LLM's prompt may leave out. A rule judge leaves out none. |
| `coverage.max_unchecked` | `0` | How many fields and parts may have a result that is not checked, stale, missing or failed. One more sets `low_coverage`. |

### `[screens]` — what the models look at

| Key | Default | Meaning and rule |
|-----|---------|------------------|
| `screens.text` | none | The text models that run over every field and every text part, while the judge task runs. |
| `screens.text.stages` | *(required)* | The stages, in order. The steps of a stage run at the same time. |
| `screens.text.stages.steps` | *(required)* | The steps of a stage. At least one. |
| `screens.text.stages.steps.model` | *(required)* | A text model of the config. Each may be there once. A model named `input` or `input_audio` can't be used. |
| `screens.text.stages.steps.stop_if` | none | Skips a text's later stages when this step fires on it. |
| `screens.text.stages.steps.stop_if.labels` | *(required)* | The labels of the step's model that stop, by name. At least one. |
| `screens.text.stages.steps.stop_if.threshold` | *(required)* | The score that stops, from 0 to 1. |
| `screens.image` | none | What the Classify task of an image must have run. Without the table, a subject with an image is refused. |
| `screens.image.require` | *(required)* | The results. At least one. |
| `screens.image.require.model` | *(required)* | The model that gave the result. An OCR model alone can't be required: name the text model that classifies what it read. |
| `screens.image.require.from` | none | For a text model, and required for one: the OCR model whose text it read. |
| `screens.video` | none | The same for a video. |
| `screens.video.require` | *(required)* | As for an image. |
| `screens.video.require.model` | *(required)* | As for an image. |
| `screens.video.require.from` | none | As for an image. |

### `[injection]` — text written to steer a model

Without the table, nothing looks for such text. A rule judge can't be steered by it, but someone who tries is worth a look: a hit counts for the [tier](#tiers) and the review order.

| Key | Default | Meaning and rule |
|-----|---------|------------------|
| `injection.model` | *(required)* | A text model that finds such text. |
| `injection.label` | *(required)* | Its label for it. |
| `injection.severity` | *(required)* | From 1 to 100. |
| `injection.review_from` | *(required)* | As for a label. |
| `injection.trigger` | the model's own trigger | As for evidence. |

### `[[tiers]]` — names for how bad it is

| Key | Default | Meaning and rule |
|-----|---------|------------------|
| `tiers` | none | The review tiers. Without them, `tier` is always empty. |
| `tiers.name` | *(required)* | The name in the judgement. `low_coverage` is reserved. |
| `tiers.min_severity` | *(required)* | From 1 to 100; no two tiers have the same. |

### `[audit]` — a random sample for people to check

| Key | Default | Meaning and rule |
|-----|---------|------------------|
| `audit.base_rate` | `0` | The share of labels drawn where no rate below applies, from 0 to 1. |
| `audit.rates` | none | The share for each [band](#audit) of scores, each from 0 to 1. One left out is `base_rate`. |
| `audit.rates.below_review` | `base_rate` | Scores below `review_from`. |
| `audit.rates.review` | `base_rate` | From `review_from` up to the trigger. |
| `audit.rates.triggered` | `base_rate` | From the trigger up to 0.95. |
| `audit.rates.high` | `base_rate` | From 0.95, or from a trigger above that. |

### `[[sets]]` and `[[sets.labels]]` — what the judge says

| Key | Default | Meaning and rule |
|-----|---------|------------------|
| `sets` | *(required)* | At least one. |
| `sets.id` | *(required)* | The set's name in the judgement. |
| `sets.kind` | *(required)* | `"multi"`: each label holds or not, on its own. `"single"`: exactly one holds. Only an LLM can choose, so a rule judge abstains on a whole `single` set. |
| `sets.about` | *(required)* | `"content"`: the labels are about what was posted. `"subject"`: about the person or account behind it, where [sensitive words](#sensitive-words) are errors. |
| `sets.abstain` | none | The option for when there is not enough to tell. A `single` set needs it; a `multi` set can't have it. |
| `sets.abstain.id` | *(required)* | Its id. |
| `sets.abstain.definition` | *(required)* | What it means. |
| `sets.labels` | *(required)* | At least one. A `single` set has at most 26 options, `abstain` included. |
| `sets.labels.id` | *(required)* | The label's name in the judgement. |
| `sets.labels.definition` | none | What the label means, in a sentence. An LLM reads it. Write it for people too. |

The other keys of a label are for a `multi` set only:

| Key | Default | Meaning and rule |
|-----|---------|------------------|
| `sets.labels.severity` | none | How bad it is, from 1 to 100. A label with `evidence` needs it. |
| `sets.labels.review_from` | none | The score from which a person should look, above 0 and below the lowest trigger. Needs `evidence`. |
| `sets.labels.provisional_threshold` | none | The trigger of a label that only an LLM scores, above 0 and at most 1. Not with `evidence`. |
| `sets.labels.evidence` | none | The models' labels that speak for this one. Without any, a rule judge abstains on the label. |
| `sets.labels.evidence.model` | *(required)* | A model of the config that a screen or a `require` runs. |
| `sets.labels.evidence.label` | *(required)* | One of its labels, by name. |
| `sets.labels.evidence.trigger` | the model's own trigger | The score that triggers the label, above 0 and at most 1. Required when the model has no trigger for that label. |
| `sets.labels.floor` | none | A [floor](#floors): many medium scores that together count as a hit. |
| `sets.labels.floor.model` | *(required)* | The model; it must be in the label's `evidence`. |
| `sets.labels.floor.label` | *(required)* | Its label; the same. |
| `sets.labels.floor.min_score` | *(required)* | The score a field or part needs to count, above 0 and at most 1. |
| `sets.labels.floor.min_count` | `1` | How many fields and parts must reach it. At least 1. |

---

## How a label is decided

### Evidence

A label of a `multi` set takes a **reading** from every field, part and frame its evidence models looked at. A model counts in the texts it screened, and in the images and videos whose `require` names it: `toxicity` as evidence covers the texts it screened and, required with `from = "ocr"`, the text read in images.

A result that `require` doesn't name for that kind of media is left out, however high its score. So name each evidence model under every kind it should count for. One exception: a result that stopped a required one, by reaching a trigger of the policy, counts too. The check [warns](#warnings) when a configured plan gives such a result beside all the required ones. Without such a plan it says nothing, as you may not run the model over that kind of media on purpose.

- The label is **triggered** when any reading is at or above its trigger, or when its floor is hit.
- Its **score** is that of the deciding reading: the one with the highest margin.
- For a video, a reading is the highest score of a frame. When the video strategy has a `confirm` rule, it is the highest score that the rule leaves.
- For a blocklist model (`pdq`), the score is the similarity, `1 - distance / 256`, and no match reads 0. Such a model needs `emit_hashes = true`.
- A label whose evidence gave no reading at all abstains with `NO_SIGNAL`. That isn't a low score: look at the coverage.

**One label can't mix a blocklist with a classifier.** One gives a similarity, the other a probability. Make two labels.

**No threshold below what the model keeps.** A `siglip` model drops scores below its `score_threshold` (or its category's own `threshold`), so a trigger or `min_score` below that is an error, and a `review_from` below it a warning.

### Margins

Two models' scores don't compare, so a reading is ranked by how far it is on its way to its own trigger. With the trigger `t`, `review_from` as `r` (0 when it isn't set) and the score `s`:

- below the trigger, `(s - r) / (t - r)`, which is under 1;
- at or above it, `1 + (s - t) / (1 - t)`, from 1 to 2 (1 when `t` is 1).

With `review_from = 0.5` and `trigger = 0.9`, a score of 0.7 has the margin 0.5, and 0.95 has 1.5. The judgement never shows margins, thresholds or severities: a caller could use them to stay just under a trigger.

### Floors

A floor catches what no single score shows. With `min_score = 0.7` and `min_count = 3`, three photos at 0.7 trigger `nudity`, though each is below the trigger of 0.85. A field or part counts once, however many readings it has. When the floor is hit, every field and part that counted is a floor hit, and goes to the front of the review order.

### Tiers

The judgement's `tier` is the tier with the highest `min_severity` that is not above the highest severity of the triggered labels. A triggered `[injection]` counts too. When none is reached, `tier` is empty. That says no triggered label was severe enough, not that everything was read.

### Review order

All fields and parts are listed, those worth a look first: blocklist and floor hits, then by severity, then by margin. The full order is in [grpc-api.md → Review order](./grpc-api.md#review-order).

### Audit

Triggers only show you what they catch. To find what they miss, let people check a random sample: each label of each judgement is drawn with the rate of its band, and a drawn one is marked `audit`.

| Band | Scores |
|------|--------|
| `below_review` | below `review_from` |
| `review` | from `review_from` up to the trigger |
| `triggered` | from the trigger up to 0.95 |
| `high` | from 0.95, or from the trigger when that is higher |

A label without a score, without evidence or without `review_from` has no band and is drawn with `base_rate`. The judgement shows the mark, not the rate.

### Coverage and `on_missing`

A judge takes the stored results of an image or a video from its Classify task. A result can be lacking:

| State | Why | Counts for `low_coverage` | With `on_missing = "fail"` |
|-------|-----|---------------------------|----------------------------|
| not checked | The model couldn't look at the content, or the plan stopped before it for a reason the policy doesn't use. | yes | accepted |
| failed | The model's step failed. | yes | refused |
| stale | Made under other model settings than those in force, or under other labels. | yes | refused |
| missing | The task never ran the model, or was deleted while the judge ran. | yes | refused |
| stopped | An earlier step stopped the plan on something that triggers a label of the policy. | no | accepted |

With `"fail"`, the request is refused before anything is stored, and names the parts. A text that a screen fails on later, or a source deleted meanwhile, fails the task. With `"partial"` the judge goes on with what there is, and `coverage` says what is lacking.

`low_coverage` is set when more than `coverage.max_unchecked` fields and parts have a lacking result that counts. It stands beside the tier. Treat a judgement with it as "not known", not as "nothing found".

---

## When earlier results go stale

A judge uses a stored result only when it was made under the model's settings in force (its `mr1`). After a change to one of these, every earlier result of that model is stale, and the media must be classified again:

- where the model comes from: `architecture`, `repo` and `revision`, or the files of its `path` folder;
- its labels: `labels`, `id2label`, `labels_file`, a taxonomy's contents;
- `prompt_template`, `score_threshold`, `max_results`, `max_tokens`, `multi_label`, `max_pixels`, `min_confidence`;
- for a `pdq` model: the contents of its `hash_list` file or the name of its `list`, `categories`, `max_distance`, `min_quality`, `match_rotations`, `emit_hashes`;
- for a model with a `video_strategy`: the contents of the strategy, and the labels and threshold its scan acts on. Those are `[models.<name>.scan]`, and **`trigger` where that isn't set**. So changing a trigger can make every earlier result stale, **those of images too**;
- `max_concurrent`, for a model whose video strategy sets `confirm`.

To change a trigger without that, set `labels` and `threshold` in `[models.<name>.scan]` to the values in force first; with the same values, results stay fresh. `apollo policy check` names the models this is about.

A result of a text model that read an image's text is stale too when the OCR model changed.

This is about results from before the request. A Judge task that is already accepted runs its text models itself. When one of them has another id or name by then for a label its policy uses, in `evidence`, a `floor`, `[injection]` or a `stop_if`, the task fails and needs a new request with a new `request_id`. Other labels of the model may change.

A model that takes its labels from a `repo` without a `revision` has the same `mr1` for every commit of that repo. An earlier result of it is stale too when it gives a label the policy uses another id or name. A label that is missing from a result can't be told from one that scored too low to be kept. Set `revision` to a commit to rule that out.

The policy's own thresholds make nothing stale. A new `trigger` in the policy applies to earlier results from the next Judge on.

**Blocklists in the database** are matched again at each Judge: the stored hash of an image is compared with the list as it is now, so an entry added later is found in media classified before. Only the hash of the upright image is stored. An entry that matches only a rotated or mirrored form of the image is found when the image is classified, not when it is matched again. Classify the media again to be sure.

---

## Checking a policy

```bash
apollo policy check policies/profiles.toml --config config.toml
```

It checks the file against the models and plans of the config, reads local files only, and changes nothing. The exit status is `0` without errors, also with warnings, and `78` with errors or when a file can't be read. The same check runs when a server starts or reloads: a policy with an error refuses the config. Labels that come from a model's repo are the exception; see [Errors](#errors).

### Errors

A line names the file, the key and what is wrong:

```text
policies/profiles.toml: sets[0].labels[0].evidence[0].label: model `nsfw` has no label `nude`
```

Text that isn't TOML, an unknown key or a value of the wrong type stops the check at the first one. Of the rest, all are listed:

- a value out of its range, an empty list, a name that isn't one, or a name that is there twice;
- a model that isn't configured, is disabled, or doesn't fit its place, such as an image model in `screens.text`;
- a label the model doesn't have, or that two of its labels share;
- a trigger left out where the model has none for that label. For a blocklist, `1 - max_distance / 256` fires on every match;
- a `review_from` that isn't below the lowest trigger;
- a trigger or `min_score` below the lowest score the model keeps;
- evidence that mixes a blocklist with a classifier, or a blocklist model without `emit_hashes = true`;
- a floor on a model's label that isn't in the label's evidence;
- a key that its kind of set can't have, or a `single` set without `abstain`;
- a sensitive word in the id of a label about the subject.

A `vit` or text model with a `repo` and neither `id2label` nor `labels_file` takes its labels from the repo. The check doesn't read those, cached or not, and lists the model under `not checked`. A server checks the policy against them once it knows them, and until then the judge is unavailable. An error found then doesn't refuse the start or the reload: the judge is unavailable and `apollo status` and the log say which error it is, also when it was ready before a reload. Set `id2label` or `labels_file` to have such errors found by the check.

### Warnings

They are allowed, but likely wrong. The check looks for them once there are no errors:

- a configured plan, a screen's `stop_if` or an early-exit video scan that stops on something the policy doesn't act on, so later results are lacking for no reason;
- a configured plan that gives every result required of an image or a video, and also one that `require` doesn't name there though a label, a floor or `[injection]` reads its model. A plan in which an image model has no `video_strategy` takes no videos, so it gives no such warning for them;
- a `review_from` below the lowest score the model keeps;
- a model that keeps only its strongest labels, so that it can leave out the one you use;
- a model used as evidence that no screen and no `require` runs;
- fields or roles, but no `screens.text`;
- a label with neither evidence nor a definition;
- sensitive words, where they aren't errors.

`apollo status` shows a running judge's warnings.

### Sensitive words

A judge shouldn't sort people by who they are. The check looks for words, in English, about age, ethnicity, religion, sexual orientation and health:

- in the id of a label in a set with `about = "subject"`, such a word is an error;
- in such a label's definition, in the id of a set, and anywhere in a set with `about = "content"`, it is a warning.

It compares whole words, plurals included, so `teen_account` is found and `canteen` isn't.

**This is an aid, not a guarantee.** It knows some words in one language, and a label can sort people by a trait without naming it. Read your labels yourself, and ask who they could harm.

---

## Trying and measuring a policy

```bash
apollo judge try --policy policies/profiles.toml --subjects subjects.jsonl --config config.toml
apollo judge try --judge profiles --subjects subjects.jsonl
```

It judges the subjects of a file on this machine, without a server: it classifies the media, runs the judge, and prints what it made of each subject. It keeps nothing: the database is a throwaway one, and the webhook and metrics are off. It does load the models, and downloads those that aren't in the cache yet. `--judge` takes the policy of a judge in the config, `--policy` a file that no judge has to use.

### The subjects file

One JSON object per line; empty lines are skipped. For the small policy above:

```jsonl
{"subject_key": "user-1", "parts": [{"id": "p1", "role": "photo", "media": "photos/beach.jpg"}], "expected": {"media": ["nudity"]}}
{"subject_key": "user-2", "parts": [{"id": "p1", "role": "avatar", "media": "photos/cat.png"}, {"id": "p2", "role": "video", "media": "videos/party.mp4", "created_at": 1767225600000}], "expected": {"media": []}}
```

And with texts, attributes and a `single` set, for the full policy:

```jsonl
{"fields": [{"name": "bio", "text": "Fresh bread every day."}], "parts": [{"id": "p1", "role": "post", "text": "New opening hours."}, {"id": "c1", "role": "comment", "parent_id": "p1", "text": "See you there!"}], "attributes": {"followers": 120, "reply_rate": 0.4, "verified": true, "signup_country": "NL"}, "expected": {"conduct": [], "account_type": "business"}}
```

| Key | Meaning |
|-----|---------|
| `subject_key` | The key of the subject; `line-<number>` when left out. |
| `fields` | A list of `name` and `text`. |
| `parts` | A list of `id`, `role`, and either `text` or `media`. `parent_id` and `created_at` (Unix time in milliseconds) are optional. |
| `attributes` | By name, with values of the types the policy declares. |
| `request_id` | Optional. No two lines may have the same. |
| `expected` | The right answer, for measuring; see below. |

`media` is the path of an image or video, relative to the subjects file. The policy needs a `require` for its kind. A line that can't be read (bad JSON, an unknown key, a missing media file, a wrong `expected`) fails the command before a model loads. A subject the policy refuses, such as one with a role it doesn't declare, is reported as `not judged`; the others are still judged, and the command exits with `1`.

Real subjects are personal data. Keep the file off shared disks and out of version control, and delete it when you are done.

### What it prints

For each subject, by its line number: the tier, whether coverage is low, each label with its score, and the review order. It names parts by their id and never prints a text. Which labels the audit would draw isn't shown. Without a secret file in the config it first notes that a language model's scores won't match a server's, which doesn't matter to a rule judge. Blocklists in the database can't be used here: give the model a `hash_list` file in a config for the try run.

### Expected answers

`expected` names, for each set, the labels that hold: a list for a `multi` set (`[]` when none does), and one label for a `single` set, which may be the `abstain` id. A set you leave out isn't measured.

With expected answers, a report follows for each label:

- how many subjects were measured, and how many were left out because the judge abstained;
- **precision** (of the subjects it flagged, how many were right) and **recall** (of those it should have flagged, how many it did) at the policy's own triggers and floors;
- the same for thresholds from 0.05 to 0.95 on the label's score, to choose a better one;
- `floor missed`: the lines where the label was expected and its floor wasn't hit.

Use as many subjects as you can label, chosen as they come, not only the clear cases. Then set the triggers in the policy, and try again.

The exit status is `0` when every subject was judged, also with wrong answers, `1` when one wasn't or something else failed, `2` for wrong arguments, and `78` when the config or the policy can't be used.
