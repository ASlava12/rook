# Rook review, December 19, 2026

Baseline Rook 0.23.2 (`24b033d`). Numbers below refer to the 14 proposals
in the sibling `rook_improve` workspace. The comparison uses local source
and session diagnostics. Other products were not run for comparison.

## What users encountered

A long review failed in the chat-completions parser on an unclosed leading
`[thinking]` block. The subsequent submission succeeded. The failed attempt
has no raw response, so neither the provider's stop reason nor an exhausted
context window can be inferred. The new recovery is deliberately narrow.
For an output file, allow one more generation after a tool-free `stop`
with complete usage counters, subject to turn limits. Never promote the
discarded text into an answer or action. The fixture in
`rook-core/tests/unconfirmed_stream.rs` checks recovery and artifact safety.

A separate stateless request returned only `incomplete response`. Report the
route, stop reason, tool count and requested output limit without printing
the partial body. The stateless command also checks the terminal marker and visible content,
then rejects an empty answer even after a normal stop. Its per-call limit
can be raised explicitly. Every MCP round counts the updated messages and
tool schemas against the available context. See `rook-cli/tests/diagnostics.rs`.

## Decisions on the proposals

| ID | Finding and next acceptance test |
|---|---|
| 12 | Queue input defaults to 8192 UTF-8 bytes and /btw has a separate cap. The main composer has no such blanket limit. This iteration reports actual sizes and suggests /attach-context. Next, preview an explicit attachment before sending, preserving the original draft on cancellation. |
| 13, 14 | Prioritize a shared model picker backed by the existing model_catalog cache. TUI recheck currently redirects daemon users to the CLI. Test offline browsing, explicit refresh through the daemon, and selection without silently editing config. Keep unknown windows unknown. Auto metadata selection currently recognizes ollama and lmstudio prefixes in rook-llm/src/catalog.rs. |
| 02 | Add explainable argv rules alongside rook-tools/src/policy.rs. Start with a read-only decision preview. Test quoted paths, wrappers, and precedence of existing denials. |
| 03 | Domain enforcement already exists for macOS foreground commands. See [network policy](../domain-network-policy.md). Require a platform capability check and a denied child-process connection before claiming Windows or Linux support. |
| 01 | rook-core/src/hooks.rs defines seven events. Prioritize a failure observer with redacted input, bounded runtime and no ability to change execution. |
| 07 | Load nested AGENTS.md only for relevant paths with a cumulative size limit, source labels and trust checks. Verify sibling instructions stay isolated. |
| 06 | Initial command input differs from writing to a live job. Require job ownership, fresh approval, bounded writes and a closed-stdin test. |
| 05 | Start with advisory approval explanations using user intent and the proposed action. Never grant permissions based on tool output. |
| 04 | Test a thin editor client against existing ACP session, cancellation and diff support before adding protocol features. |
| 10 | Separate reversible archive from deletion. Check restoration preserves history and pending work. |
| 08, 09 | Defer marketplace and managed policy rollout until source verification, version pinning and policy precedence have independent tests. |
| 11 | Record source and sampling limits per review. The previous report's empty submodules were specific to its checkout. |

## Reference sample

Advanced the local Codex checkout from `1640c74f` to
`8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e`. Reviewed 40 recent subjects
from a shallow fetch. The intervening history remains unsurveyed.
For catalog refresh, #69310 distinguishes per-model freshness from catalog
freshness. A single model match should never renew unrelated cached entries.
For approval design, #69232 and #69238 suggest bounding evidence and keeping
user intent separate. #69247 motivates checking hook provenance before
execution. No source was copied. Plugin reconciliation, account-specific
warnings and unrelated UI changes were deferred.

## Follow-up on navigation and task continuity

Advanced the OpenCode checkout from `e2ffc9ea` to
`22691cd79e610249e5c3a2f1a971ea765c134dec`. This was a shallow sample
of 20 subjects on dev. #73484 suggested keeping remote work off the first
frame. Rook now performs explicit model probes on a separate worker against
the connected owner. #73468 highlighted the difference between catalog
entries and configured choices. Rook displays both separately. The selection
path accepts configured aliases. Desktop-specific rendering and
dependency changes were deferred.

The local session view now folds families and drains a bounded batch of
events per frame. See [terminal keys](../tui-keybindings.md). No measurement
of the original user's terminal latency was available.

The execution journal now retains a reference to the original admitted
request across explicit continuations. A bounded reminder near the end of
the request survives compaction. Completion checks use the original task.
An independent new prompt starts a new chain. This does not reconstruct
missing attachments or recover arbitrary instructions absent from the log.

For long multi-step requests enable `turn_checklist = true` under `[agent]`.
It takes precedence over the session-wide `todo_tool` and defaults to off.
The existing plan tool stores up to 32 items and 3800 UTF-8 bytes with the
execution. An open checklist gets one reminder before a proposed finish.
Remaining unchecked items lead to an incomplete result. A model can still
omit a step or mark it done incorrectly. The checklist is a progress record,
not independent proof of task completion.

For the proposed MCP integration, use the same execution identity for reads
and updates. Require the caller's observed revision, return only changed
items, and verify that an old caller cannot close a new task. A Code Mode
adapter should expose the same operations through bounded, cancellable
dispatch. Compare tokens and completion on long tasks with direct tool
calls using the [previous experiment](code-mode-20261011.md) as a baseline.

## Pi picker follow-up

Advanced the Pi checkout from `3e74f9e9` to
`ce1b6e8d3df950e02325a71d091b20811edb9942` after sampling the latest 16
subjects. In `19f9eae1` the group label could scroll away from its selected
model. Each Rook discovery row now names its endpoint. The remaining Pi
desktop, localization, and extension interface changes were deferred.

For proposals 13 and 14, the picker can now stage an alias from a named
endpoint, save it after explicit confirmation and select it separately.
Discovery never writes credentials or changes permissions. Selection uses
the session revision observed when the picker opened. A stale selection
fails even if the second window picked a different model while the user
was reviewing an alias. Inline endpoint migration remains open.

## Offline catalog and rates

Advanced OpenCode from 22691cd7 to 0323b0ee97c424d967a60d34eae5024c35a9a23e.
The two additional changes concern desktop quit handling and a dependency
pin. Neither changed the switcher design. Revisited 77695a65 for deferred
data loading. In Rook an explicit offline read runs on the same worker path
as refresh and reads a single bounded catalog snapshot. The picker shows
age per source and configured prices per alias. Live refresh and offline
inspection are separate operations. Public price lookup, automatic price
matching and automatic alias migration are outside this change.

## Goose task progress follow-up

Advanced Goose from 8c075f5 to d7dcf763dfddd8e2fe123320fcee593c555406e6
after sampling 24 subjects and reading its platform todo extension. The
upstream history was rewritten. The intervening range was not audited.
Goose keeps notes in session extension state across compaction and returns
a short write receipt. Rook uses its own execution receipt for a request
and its explicit continuations. Versioned marks preserve other steps.
The complete snapshot remains available for ACP and the compact change
travels to the model. The MCP [session observer](../agent-api.md#follow-one-session-over-stdio)
has no mutation tools by default. See the follow-up below.

Goose #14207 also prompted a review of empty compaction results. Rook
rejects an empty summary after checking its reasoning fallback. Its
reasoning-only case has an explicit compatibility test in agent_loop.

## Hermes and scoped task edits

Advanced Hermes from a6d60eda2a to 8bd598e61082fe27bb44a5fe72422c446426a424.
Sampled the latest subjects and inspected the goal identity checks in
761b8d5a9d. The upstream history changed and this is not a full range audit.
Rook checks the execution identity and checklist revision under the same
lock used by turn admission. A new task may reuse a revision number.
The turn ID prevents applying a delayed preview to that new task.

[Task Code Mode](../agent-api.md#task-code-mode) uses Rhai with only scalar
task functions and bounded output. The host can apply the proposed batch
separately. This scope leaves general tool execution outside the interpreter.
The previous QuickJS experiment remains unadopted. The new implementation
has not been benchmarked for model quality or average token savings.

Windows check on the built CLI through MCP stdio with a synthetic daemon
response, 32 items and every fourth item open. The UTF-8 size of the
returned content text was 3262 bytes for task_progress, 940 bytes with
open_only and 170 bytes for a task_code loop emitting only the first open
step. The three responses answer different questions. This excludes the
request, schema and JSON-RPC envelope.

A second check used the built CLI and rookd with a temporary home and a
loopback model fixture. The script selected step 2. A loop exceeding the
operation budget discarded its preview. Writing while disabled failed.
Enabling edits advanced revision 2 to 3 once. Repeating the stale preview
or retrying with a fresh revision after revocation failed. The execution
remained incomplete.

## Missing plans and answer selection

Reviewed pi ce1b6e8d..8227aaf8 and opencode 0323b0ee..72d4a096. Left the
plugin diagnostics and desktop decoding and frame recycling changes upstream.
The earlier pi tool description review (ce1b6e8d) prompted a check of the
actual lazy catalog. Rook sent the array keys but omitted the required
properties of individual steps and marks. The plan tool now keeps both
schemas. Following the criteria retry in Hermes 46489a8c4732, an open list
retains its step numbers. An absent list gets its own bounded reminder.

A Windows CLI and daemon test with a loopback provider verified the schemas
on the wire, a rejected first answer, the retry without that draft, and two
completed steps at revision 2 through MCP. The completion classifier gets
an explicit hint when only planning occurred on a fresh task. It can still
misjudge a claimed result. Neither a plan nor its marks prove a file exists.

## Evidence and delayed model selection

The completion request distinguishes an empty or plan-only turn from one
containing inspection calls. A file read, directory listing or project graph
query can be sufficient for a review. They cannot substantiate a claim of
an applied edit. The classifier receives a fixed description of that limit.
The harness sends no read payload as evidence. Unknown tools, commands,
delegation, continuation and automatic output writes suppress the hint.
This is advisory and does not establish that a reported change exists.

Reviewed Hermes 8bd598e610..ed4f0e502b. Skipped subscription and desktop
notification features. The identity check for delayed answers in 051b6c17d0
also applies to Rook's model selector. A socket settings event used to wait
for an HTTP selection lookup on the input thread. A background panel read now
keeps one in-flight request plus the latest replacement. A stale connection,
session change or later manual choice invalidates the response. The operator
can type before the loopback server responds in the picker regression test.
This identifies a blocking path without attributing all scroll lag to it.

## Saving the next model

Reviewed opencode 72d4a096..7bac30e1. Its update-restart storage handoff
is desktop-specific. No storage change was ported. Rook also had a redundant
input risk during a slow save. The picker now keeps one outstanding selection
write and validates its acknowledgement. Enter uses the revision shown when
browsing began. A direct model command reads the current revision in the
background before submitting. Loopback tests hold the reply while the user
dismisses the picker, types and tries to submit. A second Enter cannot send
another write. A receipt with the wrong request ID cannot switch the model.

## Checklist visibility after reconnect

Moved the OpenHands review cursor from 26696249 to b6296364. Sampled the
intervening history and inspected the backend-aware persistence change in
use-sidebar-onboarding-checklist-dismissed.ts. That UI tracks onboarding.
Rook uses its own execution receipts for per-session work, including the
status and step numbers already exposed through MCP. The terminal reads one
snapshot at a time and rejects responses from an earlier connection or session.

The terminal test reopens a temporary store with an incomplete execution,
renders a 100 by 24 terminal, filters out the completed item and verifies
that the draft survives. A loopback test checks the session-specific GET.
No extra model request or second checklist store is involved.

## Context panel recovery

Advanced OpenHands from b6296364 to f21a48ed. Its project view separates
failed loads from active requests and makes retry explicit. Rook applies
that distinction to the context panel. The local path replays history and
walks saved events. The daemon path waits for the session context API.
Both now prepare their reports off the input thread. A replacement read
supersedes the previous result, including after a session or window change.

A loopback test returns HTTP 503, retries with the same window, then holds
a read across 50 refreshes and a session change. Only the newest request
follows the held read. The scroll regression clamps the offset to the
rendered height and checks that reversing direction moves immediately.

## Chat scroll timing

Advanced OpenHands from f21a48ed to 9d8f1d80 after scanning chat and scroll
changes. Its settings switch fix positions a browser label. The Rook issue
was in terminal rendering. Every scroll parsed Markdown, wrapped messages
and measured the entire retained chat. The new layout cache stores one
width per chat, compares content and highlighting, and indexes wrapped row
ends. The terminal receives only the intersecting logical lines. Changed
entries are measured again. Eviction removes the corresponding cache prefix.

Windows debug build, Ratatui TestBackend 120 by 40, 512 alternating text
and thinking messages, 527872 bytes. One run per version. Times include
rendering to the memory backend and exclude physical terminal output.

| Draw | Original | With cached layout |
| --- | ---: | ---: |
| First frame | 57.87 ms | 20.61 ms |
| Six individual wheel redraws, range | 57.24–61.29 ms | 0.30–0.40 ms |

Repeat with `cargo test --locked -p rook-cli --bin rook long_chat_scroll_probe -- --ignored --nocapture`.
These observations do not establish the duration of a user's input queue.
A single very long logical line still requires Ratatui to wrap that line.
The buffer comparison test checks every viewport offset after resizing,
selection changes, streaming and removal of the oldest message.

## Corrections on explicit continuation

The initial regression lost USER_CORRECTION_A on the first /continue after
a summary replaced the conversation with "Earlier progress." The root
prompt was intact. Earlier code retained only the last item in a batch for
completion checks, then started the next turn with no correction.

Hermes 802f8bcbb1 distinguishes accepted input from unread corrections.
Rook uses the existing user events committed by its local, session-queue
and managed-work paths. Only user messages labelled "while running" after
the original prompt and before this turn qualify. The reverse scan reads
metadata in pages of 128 and fetches at most eight correction bodies,
with 4096 bytes reserved for text. It scans earlier metadata for the last result and first
accepted correction even after the text allowance runs out. A long correction preserves its beginning and
end, with a reference to the original event. This adds no second store
of user input and sends no tool output as a correction.

Advanced OpenHands to 820efc5d. Its profile picker ignores inactive
conversation state when returning to a new chat. Rook likewise scopes
the continuation reminder to an explicit chain and tests a new unrelated
request separately. No picker UI code was imported.

Advanced OpenHands from 820efc5d to 73d5cea9. Its startup failure summary
distinguishes configuration errors from connectivity problems. Rook validates
bootstrap policy offline and reports network failures per target only on
an explicit probe. The loopback test also checks project config isolation.

Advanced Cline from d92f939 to c45776b. Its shared workspace trust list
checks the target directory before a client starts. Rook uses the operator's
existing inbound routes instead of a new trust file. Compare the configured
canonical path with the saved path before preparing a worker and again at
dispatch. Recheck the vault entry name and transport permissions too.

Advanced Cline from c45776b to 571f041. Its chat view handles keyboard
scroll-up and End alongside wheel input. Rook uses the existing terminal
actions and the last measured page bounds. The row index preserves a
surviving top entry through prefix eviction and layout changes. The history,
sessions, calls and help panels share the visible-row renderer. The tests
compare rendered buffers and reverse a wheel burst before another frame.

Advanced Cline from 571f041 to 271201e. Its CLI restores the intended model
after refreshing a provider. Rook keeps the highlighted alias and advertised
model ID through reordering. When the target disappears, Enter cannot select
its replacement without navigation. Local search retains the original
provider row indices for metadata and alias creation. Tests cover Unicode,
paste, empty matches, settings changes, deletion and refresh.

Advanced Pi from 8227aaf8 to 14b2f72c. Its summary viewer uses records
already held by the conversation before asking the worker. Rook reuses
the goal checker's frozen history scan for bounded dispatch attribution.
Cline 6e5075d also highlighted structured results omitted from summaries.
Rook already retains result text, but its goal checker dropped the saved
dispatch status. The checker now renders that flag without passing through
timing payloads or display-only tool details. The shared excerpt renderer
also retains a bounded user instruction when recent results would crowd
it out.

Advanced OpenHands from 73d5cea9 to 71c9bdf4. Its chat menu checks the
active conversation identity before using data retained by the event store.
Rook uses the verified objective of an explicit continuation to scope the
goal checker's earlier evidence. Other turns keep their own lower bound.

Advanced Cline from 271201e to df56020. Its model picker clears a carried
thinking level for models that explicitly lack support. Rook keeps a session
preference across providers. The picker now checks pending changes against
the destination alias at preview and save time. An expired catalog can
still be browsed without restricting selection.

Following the Cline model switching review, a loopback LM Studio test
reproduced a separate issue in generation. A fresh allocation updated the
window while effort still used the initial snapshot. The winning probe now
updates both together. The test captures consecutive HTTP requests with
disk caching disabled and the same allocation size across reloads.

Advanced Cline from df56020 to 9989d14. Reviewed the provider retirement
checks in schedule selection and the provider picker. These target Cline's
hosted service. Rook has no corresponding managed provider lifecycle.
The other changes cover migration notices, documentation and releases.

Advanced Pi from 14b2f72c to 15d78848. The two macOS packaging changes do
not apply to Rook. The transcript marker opens its matching saved context
entry. Rook uses the same idea for a model reading a shortened reminder.
The reminder points to a specific user event. A scoped read_request tool
pages the original text and accepted updates without expanding every
prompt or letting the caller choose a different session.

Advanced Pi from 15d78848 to b26feb74. The provisional model filter and
its revert have an empty net diff. Reviewed inbox-actions.tsx and
inbox-declines.tsx. The phone inbox and cross-device response checks
are recorded in the roadmap pending controller pairing.

## Recovering user instructions during goal review

Advanced OpenHands from 71c9bdf4 to 4efdeeda. The automation cards,
integration counts and GitLab link handling are specific to their web UI.
The feedback button only appears while the underlying action is available.
Rook uses one eligibility check for the read_request schema and dispatch.
A goal checker receives a reference to the parent task only when its
criteria match that task and the parent can offer the reader. Ordinary
verification calls have no such reference. The tool uses the parent's
masking context and fixed session boundary. Reading instructions supplies
criteria, so that call alone cannot justify a verdict or clear a rejected
draft.

## Inspecting a saved compaction

The Pi 15d78848 context marker also informed the TUI. The context pane
links to the compaction event used for the displayed replay estimate.
Its event number differs from the end of the summarized span. A later
compaction cannot redirect that link. The paged history viewer displays
summary text and file activity, while the bulk transcript retains the
original JSON for existing consumers.

Advanced OpenHands from 4efdeeda to f56aa38f. Reviewed the MCP badge styles
and menu geometry tests. Both changes concern CSS variables and web layout
guards and need no terminal equivalent.

Advanced OpenHands from f56aa38f to e996d773. The profile chooser and
resizable conversation panels moved viewport limits and transitions to
CSS utilities. These changes do not affect terminal model selection.

Rook now checks that a stored summary has visible text and covers only
earlier events. On a stale or damaged checkpoint, replay searches backwards
in pages of 128 records. The clipboard keeps its independent 512-event and
64 KiB limits. A tool request cannot complete a summary generation.

Advanced OpenHands from e996d773 to 0211617b. Reviewed the verification
map updates and GitLab link selection. The web composer checks both provider
and repository before reusing a remote host. Rook has no corresponding
GitLab chips. In the TUI the analogous source of stale state was the window's
previous selection. On local resume we now read the destination session's
persisted model and effort and render the requested alias in the footer.
The regression covers a switch through three sessions, a slash command and
an 80-column terminal without sending any model requests.

Advanced OpenHands from 0211617b through 81aeb84a. These five dependency
updates affect JavaScript linting, animations, analytics and translations.
There is no matching dependency in the Rust picker.

The local picker and the daemon now share the initial selection encoding.
Session metadata and the revision-one selection are committed together.
For an identified first socket prompt the same transaction includes the
prompt receipt. An existing receipt wins even after a later model switch.

Advanced OpenHands from 81aeb84a to b71ea393. Reviewed scoped animations,
syntax theme ownership, menu and tab sizing, CSS lint rules and subscription
model IDs. The last change retains a custom ID when a catalog omits it.
Rook keeps the requested alias when reopening F10 and requires an explicit
move to select a replacement. A socket rejection also blocks pipelined
prompts before session creation. Verified with two loopback model routes
and a retry using the original prompt ID.

Advanced OpenHands from b71ea393 to def03559. Reviewed the conversation
limits feature map, TypeScript tooling, ACP discovery and default run budget.
ACP discovery keys include provider, command, arguments and secret scope.
Rook's current retry work binds retained submissions to a conversation.
A disconnect invalidates evidence from the old attempt while preserving the
owner and original submission frame. Catalog scoping for custom ACP launchers
and monetary budgets for new conversations are tracked in the roadmap.

Advanced OpenHands from def03559 to 74ae11df. The server and Canvas release
manifests, JavaScript dependency upgrades and version checks do not change
the terminal event loop. Rook now yields to input after 128 stream events
or 8 ms. Remote chat history and extension snapshots load independently.
A delayed HTTP fixture holds both responses until the client has accepted
input and live tool events. The saved prefix preserves live result links.

Advanced OpenHands from 74ae11df to 6b22a88a. Reviewed isolated Vitest
runner reuse, consolidated fixtures and suite splitting under a 1024 MB
VM limit. Rook uses Rust tests. Reused the existing daemon panel fixture
for successful session lookup and a separate gated HTTP response for
cancellation. Neither requires changes to the test runner.

Advanced OpenHands from 6b22a88a to cfae46fe. Reviewed DigitalOcean
session-key authentication (8a946851) and Canvas pairing (cfae46fe).
A shared session key would make individual phone revocation difficult.
Adopted short-lived single-use offers with digest storage. Rook retains
the operator-selected route and requires local verification of a second
device pin. No backend key is returned by the exchange.

Advanced OpenHands from cfae46fe through 8dbabd14. Reviewed measured
popover positioning, contrast on a modal backdrop and the browser test
harness for keyboard focus. The DOM hit tests and CSS rules are specific
to Canvas. Rook's current controller interface uses local CLI subcommands
and process-level tests with a separate operator home and workspace.

Advanced OpenHands from 8dbabd14 to def96f30. Reviewed the exact lint
exceptions for measured layout and the team-only share toggle in the
conversation list. Rook has no corresponding organization sharing model.
No share actions or remote transcript access were added to the controller.

Advanced OpenHands from def96f30 to 4080350d. Reviewed the shared
conversation layout and explicit sandbox reuse fallback in startup
activity. Neither changes how a controller is admitted. No shared
conversation view or sandbox reuse policy was imported.

Advanced OpenHands from 4080350d to ac6aaa08. Reviewed the factory
automation menu and template setup flow, including how integration fields
refer to existing secret names. Controller identity initialization stays
in the operator CLI. Its private key never enters a project template,
an automation parameter or a model-visible tool result.

Advanced OpenHands from ac6aaa08 to c5441415. Reviewed the sticky profile
save action and the Projects feature toggles. Enabling related features as
a group would expand authority for a controller. Kept the probe-only
server and task-enabled channel separate.

Advanced OpenHands from c5441415 to 8d0015e8. Reviewed the two server
dependency bumps and the PR metadata workflow changes in dd147589.
Rook has no corresponding pull_request_target workflow. These commits
required no changes to Rook's task transport or CI.

Advanced OpenHands from 8d0015e8 to 005e852f. Reviewed the combined agent
and model picker, filtered choices, effort flyout and Escape focus return.
Rook already supports model search and effort selection in the TUI.
The Canvas profile flyout and composer chips depend on a different
interaction model. No browser UI was imported.

Advanced OpenHands from 005e852f to acdce69c. Reviewed the TanStack and
lint-staged bumps and Canvas application storage. Its per-scope backend
and key bounds support hosted browser apps. Rook uses an operator-owned
registry with capped records and local route authorization. There is no
Canvas application store to migrate.

Advanced OpenHands from acdce69c to c79b841a. Reviewed the Canvas conversation
watcher in 66da9e94 and the following two frontend dependency bumps.
The watcher separates replay from current status using a sequence cursor.
Rook can reconstruct continuation activity from its own verified objective
and event range. This avoids a second history fetch and keeps prior tasks
out of the completion classifier. No Canvas dependencies were added.

Advanced OpenHands from c79b841a to f5796b52. Reviewed the PostHog update
and preservation of model references on refused deletion. Rook's editor
checks the saved model aliases against the final draft for the main,
compaction and errand routes. This also handles the last alias disappearing
and a name becoming a provider shorthand.

The optional live completion probe in crates/rook-core/tests/live_completion.rs
uses ROOK_LIVE_MODEL and consumes provider quota. Run it explicitly with
`cargo test -p rook-core --test live_completion -- --ignored --nocapture`.
It injects a read, a step-limit summary and an incorrect write claim.
The provider supplies the verdicts and recovery actions. The test inspects
the resulting file and counts the write calls.

Advanced OpenHands from f5796b52 to 484c5984. Reviewed launch options for
cloud profiles, conditional project navigation and retaining a usable
editor after a partial profile update. A Rook selection receipt can be
lost after the daemon has committed a change. The TUI keeps the affected
draft until a new explicit choice succeeds. Model admission also checks
the available main fallback order and the implementation source.

Advanced OpenHands from 484c5984 to 9d955886. Reviewed the factory
description view and five frontend dependency updates. Rook already
shows the selected session's goal and transcript beside its list.
The compact TUI now exposes current input counts from the existing
attention index and can jump to the next waiting session.

Advanced OpenHands from 9d955886 to fe69a363. Reviewed the composer
test and cleanup changes, numeric launch parameter handling and
preserving template answers when asking for help. Rook has no matching
launch form. Reviewed pending operations in the history viewer and
separated cancellable reads from submitted edits and model work.

Advanced OpenHands from fe69a363 to 039097bf. Reviewed tooltip wrapping,
mention routes, two frontend dependency updates and bottom pinning on resize.
Rook covers resize in reflow_preserves_top_item_across_eviction_resize_and_tail_pin.
Checked which chat owns delayed history replies and edits to the composer.

Advanced OpenHands from 039097bf to 4da43bb7. Its project picker resets
folder selection on backend or organization changes. Rook keeps remote
workspaces under host route policy. The client binds a result download
to the selected host certificate and receipt across reconnects.

Advanced OpenHands from 4da43bb7 to 600819f5. The range covers frontend
lint rules for raw colors, legacy aliases and arbitrary values. The last
commit has no tree delta here. No matching CSS pipeline in Rook's TUI.

Advanced OpenHands from 600819f5 to 62f5a577. Reviewed menu and help
link styling guards, scoped diff selectors, the extension pill overlay
and stable settings scroll gutters. The Rook terminal uses fixed cells
and has no browser stylesheet to port these checks to.

Advanced OpenHands from 62f5a577 to c4c494a0. Reviewed two dependency
bumps, preformatted text and tab style constraints, and named geometry
variables for virtual rows. The virtual list retains a full-height shell.
Rook uses cached terminal row offsets and does not use CSS layout.

Advanced OpenHands from c4c494a0 to 3532ba7c. Its automation dashboard
uses server-side pending counts and falls back to counting a page only
when that page covers the entire result set. Keep this distinction for
Rook's bounded attention panel and any future remote queue summaries.

Advanced OpenHands from 3532ba7c through 421f5d0c. Reviewed three server,
automation and extensions version bumps with Python constraints and
developer tooling updates. Rook has no dependency on these packages.

Advanced OpenHands from 421f5d0c to aad1b9be. Reviewed the 1.55.0
release changes and removal of the experimental flag for message
reactions. Rook has no corresponding reactions setting.

Advanced OpenHands from aad1b9be through 9089fe57. Reviewed the budget
meter width, corrective nudge offset, removal of an unreachable exit
dialog and color tokens for high-risk alerts. Rook uses terminal cells
for its meter and has no corresponding stylesheet or exit dialog.

Advanced OpenHands from 9089fe57 through 47d2e699. Reviewed heading
variants in device verification screens and three dependency updates
covering tests, Downshift and import linting. These changes apply to
the web frontend and have no corresponding dependency in Rook's CLI.

Advanced OpenHands from 47d2e699 through 9dd00ba5. Reviewed the TanStack
virtual list update and isolation of the automation event fetch mock.
Rook's discovery recovery test runs a separate publisher process against
a loopback UDP peer in an isolated operator profile. The peer drops the
first request and can delay a token reply until after device revocation.

Advanced OpenHands from 9dd00ba5 through 09d1e6b7. Its managed session
menu moved height and sidebar width rules into named CSS utilities.
Rook uses terminal cells. No corresponding CSS changes apply here.

Advanced OpenHands from 09d1e6b7 through 0f6e4f00. Reviewed the separate
theme roles for Markdown quotes, failed tools and successful tools.
This change preserves existing web colors and does not affect the
agent's completion checks or the terminal color palette.

Advanced OpenHands from 0f6e4f00 through 00a0d4d2. Reviewed dropdown
trigger variants and mobile input text sizing. Both changes concern
browser rendering. Rook handles input and model selection in a TUI.

Advanced OpenHands from 00a0d4d2 through b7e6d02e. Reviewed the Canvas
extension's button and error panel color roles. Its DOM tests concern
the web client. For Rook, checked the structured ACP checklist separately
from its abbreviated text preview.

Advanced OpenHands from b7e6d02e through 231273fa. Reviewed the measured
reaction picker offset and named loading and activity styles. Rook uses
terminal row counts. Its context and checklist panes now apply input
against the wrapped rows of the frame that will display the result.

Advanced OpenHands from 231273fa through 0710c572. Reviewed lint guidance,
desktop navigation mocks and event picker sizing. Rook tests cover model
picker updates arriving after reconnect, alias removal and effort preview.
