# Recorded model calls

Recording saves canonical Rook requests and visible replies for local debugging
and review of possible regression or training examples. It is disabled by
default. It adds no model request and performs no upload or training.

Enable it for a turn:

```text
rook run --record-model-calls "Inspect the example"
```

Chat accepts `/record-model-calls on`, `off`, or `config`. An explicit false
overrides configuration. Optional configuration is:

```toml
[telemetry.model_calls]
enabled = false
max_call_bytes = 262144
max_turn_bytes = 8388608
max_calls = 64
```

Limits are clamped to 4 KiB–1 MiB per call, 4 KiB–16 MiB per turn and
1–256 calls. Concurrent child calls share the turn budget. Request and response
share each call's reservation. A quota or size failure saves an omission reason,
never a fabricated empty response. Recording failures that prevent durable
request admission prevent that physical request from being sent.

The explicit turn choice follows delegated/checking/review turns and frozen
recipes. Managed conversation work stores its turn options and uses them again
when resumed, including an explicit false. `config` continues to use the current
configuration. A new ordinary turn or background queued follow-up uses its own
options/configuration; enabling one turn does not silently enable the session.
No persistent user configuration is changed by the turn flag.

Inspect metadata first:

```text
rook session model-calls SESSION
rook session model-calls SESSION --from 0 --through 140 --purpose main
rook session model-calls SESSION --format records --output calls.json
rook session model-calls SESSION --format dataset --output pairs.json
```

The reader freezes the saved prefix once, or uses an explicit inclusive range.
Use the returned `through` to repeat a selection while the session continues.
Calls crossing a selected boundary are incomplete in that selection. Nothing
outside it is fetched to complete them. Narrow the range if the reader refuses
more than 2,048 events, 128 attempts, 16 KiB event metadata, 8 MiB selected
source bodies, or 4 MiB output. Purpose filtering selects results after bounded
source admission. CLI and daemon use the same reader; the daemon accepts a
bounded POST to `/api/sessions/SESSION/model-calls` with the same request fields.
Publication happens on the CLI machine and never replaces an existing file.
An empty selection or dataset with no eligible pairs creates no file.

`preview` exposes identities, range, coverage and exclusion reasons without
prompt/reply text. `records` includes the admitted visible payloads, including
failed or partial attempts. Known-secret redaction is applied when recording,
including JSON keys. It is not complete anonymization: review exported content
before sharing it. Ordinary transcript and HTML exports omit these payloads.

On an attempt's saved ending, `request_shape` describes Rook's canonical
input and `wire_request` describes the first JSON body handed to the native
HTTP client. Both are available in the preview and session diagnostics with
content recording disabled. The wire record gives the API dialect and actual
serialized body size in bytes. Counts cover system entries with text, user
entries with text or images, assistant entries, calls, results and tool
definitions. Result-only blocks do not count as user input even when the API
puts them under the user role. The shape also gives the output-token limit in
the body. Adapter differences such as merging system messages can change the
counts. The records contain counts and settings only.

## Input allocation

Open the context meter in Flutter Desktop, use TUI `/context` or run
`rook --json session context ID`. New records include
`last_request.catalog.allocation`. Older records can omit this object.
The following estimates add up to `catalog.used_tokens`.

| Field | What it counts |
| --- | --- |
| `instructions` | System instructions and project sources |
| `schemas` | Native tool definitions and the catalog embedded in the prompt, counted once |
| `task` | Current request, live context notes and follow-up guidance |
| `memory` | Increase after inserting recalled facts |
| `results` | Tool outputs, including code, and evidence supplied to the goal checker |
| `history` | Earlier dialogue and prepared assistant messages |
| `overhead` | Remaining framing, rounding, wrappers and provider calibration |

Rook groups messages by role and position before folding them into a prompt.
Text uses an estimate of four bytes per token. Images have separate estimates.
The final provider payload can add encoding costs. Use the provider's usage
record to check measured consumption.

For each request, Rook subtracts `reserve_output`, instructions, schemas,
task and overhead from `window`. The remaining space funds `targets` in the
ratio 3 to 12 to 4 for memory, results and history. The configured recall cap
can reduce the memory share to zero. Results get three quarters of the space
left after the capped share, plus any rounding remainder. History gets the rest.
The targets guide selection and automatic compaction. Crossing a target alone
does not truncate the current task or a tool exchange.

For example, set `models.<alias>.compaction.reserve_output` to 6,000 for a
32,000-token window. With 2,000 tokens each for instructions and schemas,
3,000 for the task and zero overhead, 19,000 remain. With a memory cap of at
least 3,000 the targets are 3,000 for recall, 12,000 for results and 4,000 for
history. With recall disabled they become 0, 14,250 and 4,750 respectively.

## Inspecting automatic memory

Use `rook session context ID`, TUI `/context` or the context meter in Flutter
Desktop. In `rook --json session context ID` the saved decision is
`last_request.catalog.recall_budget`. An older record or a request that
skipped automatic recall can omit it. The snapshot describes the attempted
request even if the configured model has since changed.

All values are token estimates. Rook reserves output before setting the
compaction threshold. It charges the assembled messages, native schemas and
the larger of observed input overhead and estimated message quoting overhead.
Prompt-encoded schemas are already in the messages. Memory can take at most
its capped target, one seventh of the threshold and the remaining room
below that threshold, whichever is smallest. Selection counts both JSON
encodings of a quoted fact. `included` measures the selected source after
escaping. The snapshot contains counts only.

A smaller model window or a growing tool result can displace a large pinned
fact while smaller facts still fit. Explicit recall remains available under
the active tool policy.

## Recent evidence after compaction

Automatic compaction recalculates the shares at the compaction boundary.
The recent dialogue target includes the current task and the history share,
up to one third of the threshold left after native tool definitions.
Rook can keep a longer continuous stretch
of history when that stretch includes tool results, such as a file just read.
Before expanding, Rook deducts fixed instructions, project sources, current
context notes, response constraints and observed overhead. The extra space is bounded
by the results share. The expanded target uses at most three quarters of the remaining space. This leaves room
for a summary and continuity information. Dialogue alone cannot expand the
target, and a large file beyond the target cannot displace intervening turns.

These are retention targets. Unseen instructions, unread results and complete
tool exchanges have their own boundary checks. The usual per-result replay
limit still applies. An explicit `models.<alias>.compaction.keep_recent_tokens`
or manual compaction bypasses this expansion. Original results remain in the
journal and can be retrieved with `read_result`.

## Provider limits

The output limit in `wire_request.shape.max_output_tokens` can be smaller
than the canonical limit. Before HTTP transmission the Chat Completions,
Responses, Anthropic and Google adapters measure the encoded JSON against
the active window. The estimate uses four bytes per token, with image
dimensions charged separately in place of base64 bytes. JSON escaping, tool
schemas and replay fields count towards that estimate. If the reply no longer
fits, Rook encodes a smaller output ceiling and checks the resulting body
again. A prompt that leaves no room fails locally. A local rejection has
no HTTP handoff. Provider tokenizers and chat templates can produce different
counts, so use the provider's usage record for accounting.

The agent supplies its current window, including any learned reduction.
A smaller known endpoint limit wins. For direct library clients, set
`Request.context_limit` when the endpoint has no confirmed window. A raw
adapter's unconfirmed default alone does not override an explicit positive
generation limit. The host-only field is excluded from serialization.

Each retry and fallback gets its own evidence. A failed or interrupted attempt
can have wire facts without any response. If there is no ending or the adapter
never prepared an HTTP body, wire facts are unavailable. Older records omit
these fields. The wire record describes Rook's side of the HTTP handoff.

A failed, incomplete or interrupted attempt can carry `observed_usage` in
its ending. Diagnostics and model-call previews show the latest received value
for each counter. Omitted counters stay absent and an explicit zero is shown.
These observations describe partial evidence. Completion, billing and dataset
eligibility still depend on the attempt's existing terminal evidence.

When a provider gives exact input and window counts and the input fits, Rook
can retry an early output refusal with the remaining tokens. This limit applies
to that request. An explicit model output ceiling applies to later requests
while the same provider instance is active. A numeric parameter bound without
model scope also applies to the current request. A limit reported to the user after
generation comes from the completed attempt's request, including any reduction
during a retry.

`dataset` emits **one physical call per example** in
`rook-canonical-visible-pair-v1` format. Each example retains the exact captured
system/messages/tool schemas, request settings, physical dispatch, event/object
provenance, and its own response. Only `response` is a target; historical
assistant messages are prompt context. No histories are joined or deduplicated.
This is a Rook review format, not a ready-made trainer or raw HTTP wire format.
Provider credentials and headers are outside the representation. ACP calls are
outside this provider capture.

Request `temperature: null` means the caller left sampling to the server, not
that the server used zero. Numeric values, including zero, are explicit caller
overrides; an adapter may still omit an unsupported parameter. The capture does
not report the server's effective sampling settings.

Eligible pairs need a confirmed completed physical attempt, both snapshots,
supported content and complete visible context. Redacted content, omitted
images, signed provider state, hidden reasoning, incomplete/max-token replies,
invalid tool arguments, missing tool results and unadvertised response tools
are excluded with reasons. Retries and failover retain distinct attempts.
`review_required: true` and `quality: "unlabelled"` remain on every example:
completion is evidence of completion, not evidence that an answer is correct.
Compaction and later tool/model changes do not rewrite the saved snapshots.
