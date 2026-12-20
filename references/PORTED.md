# Ported ideas

What Rook took from where, and at which upstream commit it was read. An entry is
an *idea* that was reimplemented, not code that was copied — see
[README.md](README.md#the-rule).

Add a row when you implement something after reading a reference. Add it to
[docs/roadmap.md](../docs/roadmap.md) instead when you decide *not* to yet.

| what | from | read at | where it landed |
|---|---|---|---|
| Bounded symbol impact and documentation paths with explicit evidence quality | CodeGraph and Graphify user skills | rook_improve snapshot 2026-12-19, upstream revisions unavailable | skills/repository-investigation and optional-skills/codegraph, graphify |
| Resumable plan steps, controlled reproduction, test-first feedback and delivery checks | Superpowers writing-plans, systematic-debugging, test-driven-development, verification-before-completion | rook_improve snapshot 2026-12-19, upstream revisions unavailable | skills/planning-and-decomposition, root-cause-analysis, testing, verification |
| Recover model selection after an ambiguous save | Keep a profile editable after a partial update | OpenHands 484c5984 in agent-profiles-local-view.tsx | rook-cli/src/tui/picker.rs refreshes the revision before explicit retry and tui.rs keeps the prompt in the affected session |
| Preserve selected models on failed deletion | Keep the default profile intact after a refused delete | OpenHands f5796b52 in use-delete-llm-profile.ts | rook-core/src/config/edit.rs validates the complete draft before replacing the original file |
| Single-use invitation with a short deadline and a stored digest | Canvas device pairing | OpenHands cfae46fe in scripts/mars-web-bridge.mjs | rook-core/src/remote_agents/pairing.rs adds independent phone confirmation and keeps the route local |
| Preserve an explicit model missing from the list | Keep a custom ID instead of substituting the first option | OpenHands b71ea393 in llm-profile-form.ts | rook-cli/src/tui/picker.rs requires navigation before replacing a missing alias |
| Open a saved summary from the context pane | Context marker links to the saved entry | Pi 15d78848 in marker-row.tsx | rook-cli/src/tui/context.rs and rook-core/src/service.rs pin the compaction event used by replay |
| Only offer an action when its source is available | Feedback button checks current availability | OpenHands 4efdeeda in feedback-button.tsx | rook-core/src/agent/request_reader.rs uses the same scoped source for reviewer tool discovery and reads |
| Retrieve details from a compact context marker | Open a saved summary or note from its transcript entry | Pi 15d78848 in marker-row.tsx | rook-core/src/agent/request_reader.rs links continuation excerpts to the original instructions and accepted updates |
| Check reasoning support when changing models | Filter pending effort against the destination alias before saving | Cline df56020 in chat-input-bar.tsx | rook-cli/src/tui/picker.rs preserves the session preference when adjustment is unavailable |
| Scope retained evidence to the current request | Check the active conversation before using retained events | OpenHands 71c9bdf4 in use-conversation-name-context-menu.ts | rook-core/src/agent/checks.rs uses a verified task boundary for explicit continuations |
| Reuse captured transcript records for dispatch evidence | Conversation-backed summary reader and structured result preservation | Pi 14b2f72c and Cline 6e5075d | rook-core/src/agent/checker_history.rs matches timing notes in the existing reverse scan and renders only dispatch_failed |
| Preserve a model choice across provider refresh | Restore the intended model after refreshing the provider | Cline 271201e in use-model-selector.tsx | rook-cli/src/tui/picker.rs follows model IDs through filtering and catalog reordering and blocks implicit replacement |
| Preserve reading position during streaming | Keyboard and wheel scroll intent | Cline 571f041 in useScrollBehavior.ts | rook-cli/src/tui/scrollback.rs restores the visible entry and row during reflow and drops overshoot before input reversal |
| Recheck workspace trust before opening a worker | Shared workspace trust list | Cline c45776b in sdk/packages/shared/src/storage/workspace-trust.ts | rook-core/src/inbound/mod.rs checks configured routes against retained receipts before worker selection and dispatch |
| Separate invalid settings from connectivity failures | Startup failure summary | OpenHands 73d5cea9 in startup-failure-summary.mjs | rook discovery validates operator settings before optional per-host probes |
| Distinguish accepted user corrections from pending queue entries | Retain input origin through steering | Hermes 802f8bcbb1 in gateway/session_queued_controls.py | rook-core/src/execution.rs restores accepted user messages for the current continuation chain |
| Recover failed context panel reads | Expose errors and retry on the active backend | OpenHands f21a48ed in src/routes/project.tsx | rook-cli/src/tui/context.rs handles retries and rejects superseded reads |
| Show current checklist state after reconnect | Scope persisted checklist UI to the active backend | OpenHands b6296364 in use-sidebar-onboarding-checklist-dismissed.ts | rook-cli/src/tui/checklist.rs reads the current session execution and discards late results |
| Scope delayed model settings to the active connection and session | Discard answers that arrive for an old identity | Hermes 051b6c17d0 in mobile-app-notice.ts | rook-cli/src/tui/picker.rs and the delayed settings test |
| Retry missing checklist work | Keep the original step numbers when reminding the model of missing criteria | Hermes 46489a8c4732 | rook-core/src/agent/checks.rs and agent.rs distinguish omitted and open lists |
| Reject delayed task edits after the execution changes | Hermes verifies goal state before saving a slow check | Hermes 761b8d5a9d in hermes_cli/goals/manager.py | rook-core/src/execution.rs checks turn, revision and idle state during task_apply |
| Keep checklist state through compaction and send short change receipts | Goose todo extension stores notes in session metadata | Goose d7dcf763dfdd in crates/goose/src/agents/platform_extensions/todo.rs | rook-core/src/execution.rs and results.rs keep versioned per-request steps with compact model feedback |
| Keep provider identity visible when a grouped model list scrolls | Pi model picker renders the provider alongside each entry | Pi 19f9eae1 in apps/p4/plugins/providers/model-picker.tsx | rook-cli/src/tui/picker.rs shows the configured endpoint on every advertised row |
| Keep catalog work off the first frame | OpenCode switcher defers expensive remote data loading | OpenCode 77695a65 in packages/desktop/features/switcher/src/servers.rs | rook-cli/src/tui/picker.rs uses an explicit background worker for offline and live catalogs |
| Keep unfinished text tool calls out of completed turns | Hermes retains interrupted output with an explicit unfinished outcome. Rook names a truncated text invocation, asks once for a complete call, and preserves both drafts in the transcript if the retry is also incomplete. | Hermes `a6d60eda2aa6` in `agent/turn_finalizer.py` | `rook-llm/src/prompted.rs`, `rook-core/src/agent.rs`, and the repeated incomplete edit regression |
| Review the goal after the reply can end the turn | Hermes orders stop checks and keeps interim answers when another action is needed. Rook classifies completion before asking its goal checker, so progress-only replies do not consume the review of the eventual answer and tool effects. | Hermes `528686d6a882` in `agent/turn_stop_gates.py` | `rook-core/src/agent.rs` and the retried edit regression |
| Size recovery pages before recording the result | Pi bounds read output by encoded bytes and retains continuation information. Rook measures the quoted result against the active model window, keeps each page contiguous, and computes the next offset from bytes actually returned. | Pi `3e74f9e9a45b` in `packages/coding-agent/src/core/tools/truncate.ts` | `rook-core/src/{results,agent/tools,agent/tool_catalog}.rs` and the small-window paging regression |
| Give omitted tool results a concrete recovery call | Pi includes the exact continuation offset in truncated reads. Rook includes the saved result ID and a small first page in the recovery call, and identifies saved transcript events separately when quoting another session. | Pi `f316e1743c49` in `packages/coding-agent/src/core/tools/read.ts` | `rook-core/src/{results,context,agent/compaction,agent/tool_catalog}.rs` and replay and paging regressions |
| Reject an unsupported memory scope before saving | Hermes validates the requested memory target before a write or replay. Rook rejects unsupported explicit scopes, keeps the project default for omitted or null scope, and directs session-only notes to the conversation. | Hermes `06904eeb9a91` in `tools/memory_tool.py` | `rook-core/src/agent/tools.rs` and the memory scope regression |
| Record rejected memory operations as failures | Hermes reports rejected memory operations as tool errors and passes their status to observers. Rook records failed writes and removals, limits suggestions and model-driven removal to visible facts, and leaves disjoint project facts intact. | Hermes `c81362cc594a` in `tools/{calls,memory_tool}.py` | `rook-core/src/{agent/tools,memory,service}.rs` and the memory tool regressions |
| Ground a continuation retry in the user's request | Hermes gives stalled turns corrective guidance and identifies memory as persistent across sessions. Rook retries a tool-free draft from the existing request, keeps the draft in the transcript, and points explicit requests to save a fact to `remember`. | Hermes `f398febd545d` in `agent/tool_guardrails.py` and `tools/memory_tool.py` | `rook-core/src/{agent.rs,completion.rs,agent/prompt.rs,agent/tool_catalog.rs}` and the continuation regression |
| Guide retries when child worktree setup is unavailable | OpenHands gives corrective guidance when child launch parameters fail. Rook advertises worktree isolation where the workspace can support it and returns a conditional shared-workspace retry when setup fails before a child starts. | OpenHands `2669624901fb` in `src/api/launch-child-conversation-client-tool.ts` | `rook-core/src/agent/{tool_catalog,delegation}.rs` and the non-Git delegation regression |
| Distinguish targeted edits from full file replacements | Pi assigns targeted edits and whole-file writes separate guidance. Rook makes the same distinction and gives goal reviewers bounded diffs already recorded for recent writes, including removed lines. | Pi `2e77cf4e4116` in `packages/coding-agent/src/core/tools/{edit,write}.ts` | `rook-tools/src/files.rs`, `rook-core/src/agent/{prompt,checker_history}.rs`, and the overwrite regression |
| Recheck a turn after user steering supersedes a verdict | Codex distinguishes pending user steering from other queue activity. Hermes stops relying on background reviews when live input takes over. Rook records a superseded verdict and checks the answer against the accepted correction. | Codex `1640c74f1f68` in `codex-rs/core/src/session/input_queue.rs` and Hermes `d9aca636b65f` in `agent/background_review.py` | `rook-core/src/agent.rs` and the regression for input arriving during goal review |
| Review the user's actual goal and current request | Hermes passes a candidate response and measured paths separately to its verification hook. Rook quotes the goal, the active request, the latest clarification and the candidate reply separately, and keeps a goal review's verdict as evidence during revision. | Hermes `d9aca636b65f` in `agent/{turn_stop_gates,verification_evidence}.py` | `rook-core/src/agent{.rs,/checks.rs}` and the steering regression |
| Fit completion checks to the configured context window | Codex budgets a review against its complete request. Rook uses the active turn window for the completion classifier, quotes an unchanged task once, and counts the escaped JSON before allocating the verdict. | Codex `80d0a67185fa` in `codex-rs/guardian-context/src/{budget.rs,preparation/mod.rs}` | `rook-core/src/completion.rs`, `rook-core/src/agent/checks.rs`, and the configured-window regression |
| Preserve the requested action through completion checks | Hermes uses recorded terminal results to establish that verification ran. Rook tells the model when a requested command is part of the task and keeps the user's latest instruction in completion checks after harness reminders. | Hermes `7eb3a848ba` in `agent/verification_evidence.py` | `rook-core/src/agent{.rs,/prompt.rs,/lifecycle.rs,/checks.rs}`, `rook-tools/src/exec.rs`, and command request and completion regressions |
| Keep a failed goal check open through an unfinished revision | Hermes carries a verification-pending answer into finalization explicitly. Rook uses the recorded rejection when revision is empty, cut off, or merely repeats the answer before new evidence or user input. | Hermes `62f4c9ac01c9` in `agent/{turn_final_response,turn_finalizer}.py` | `rook-core/src/agent{.rs,/checks.rs,/lifecycle.rs}` and the goal revision regressions |
| Keep a rejected answer out of the stopped turn's result | Hermes keeps the candidate answer as an interim message when verification continues the turn. Rook retains the attempt in history and reports the failed check if a turn limit interrupts revision. | Hermes `9cec4acdd87c` in `agent/turn_stop_gates.py` | `rook-core/src/agent.rs` and the goal-check step-limit regression |
| Require an observed tool result before accepting a checker verdict | Hermes records measured command exits as verification evidence, including nonzero exits. Rook checks the dispatch result or recorded exit before accepting `holds` or `fails`. | Hermes `0fe1e1d474e2` in `agent/verification_evidence.py` | `rook-core/src/agent/checks.rs` and the checker observation regression |
| Budget the first request before Ollama allocates a local model | Hermes distinguishes the configured runtime default from the trained context. Rook uses a provisional estimate for an unloaded local model when runtime metadata is absent. An explicit setting or confirmed allocation takes precedence. | Hermes `0974637ce8b2` in `agent/model_metadata.py` and [Ollama context defaults](https://docs.ollama.com/context-length) | `rook-llm/src/openai{.rs,/native.rs}`, `rook-core/src/model_catalog/runtime.rs`, and the Ollama catalog and wire regressions |
| Fit goal-check evidence after building the checker request | Codex budgets optional context sections with the complete reviewer request in view. Rook measures the checker messages and schemas before adding bounded transcript evidence and keeps a pointer to the saved parent history. | Codex `84b853b217c6` in `codex-rs/guardian-context/src/{budget.rs,preparation/mod.rs}` | `rook-core/src/agent{.rs,/checks.rs,/history.rs}` and the small-window goal check regression |
| Preserve recorded file dispatch outcomes during compaction | Hermes asks summaries to retain concrete outcomes and errors. Rook attaches measured outcomes and their result event numbers to saved file requests and tells the summarizer to keep failed work open. | Hermes `1b52d0aef646` in `agent/context_compressor.py` | `rook-core/src/compaction_files.rs`, `rook-core/src/agent/compaction.rs`, and compaction regressions |
| Keep both replacement inputs visible in compact edit descriptions | Pi supplies two explicit strings for a targeted replacement. Rook names both in the compact catalog and validates both in its short single-edit form. An explicitly empty replacement deletes the match. | Pi `8dfd53c83547` in `packages/coding-agent/src/core/tools/edit.ts` | `rook-tools/src/files.rs` and edit and default catalog regressions |
| Verify the answer proposed at the end of the turn | Hermes gives its verification hook the candidate answer. Rook quotes its proposed reply as source data and asks the checker to compare that reply with the evidence it gathered. | Hermes `f25bd9dac006` in `agent/turn_stop_gates.py` | `rook-core/src/agent{.rs,/checks.rs}` and an agent-loop regression |
| Budget against the llama.cpp slot window | Pi distinguishes the runtime window from the context read offline. Rook uses the per-request slot window when available and lets the trained context lower the initial assumption for an unloaded model. A named llama.cpp connection can refresh the slot before new requests. | Pi `7fd39454b4e2` in `packages/coding-agent/src/extensions/llama/provider.ts` and the [llama.cpp server source](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/server-context.cpp) | `rook-llm/src/openai{.rs,/native.rs}`, `rook-core/src/model_catalog/runtime.rs`, and catalog and agent HTTP regressions |
| Guide retries for optional command output settings | Pi treats a null value for an optional non-nullable tool argument as omission. Rook uses automatic capture for omitted or null `run_command.output`, keeps the available modes in compact catalogs, and gives a correction when another value is rejected. | Pi `0b251093e152` in `packages/ai/src/utils/validation.ts` and `packages/ai/test/validation.test.ts` | `rook-tools/src/exec.rs` and command capture and default catalog regressions |
| Preserve Gemini prompt refusals | Gemini can reject the prompt before producing any candidate. Rook records the block code and any reported token counts, including when a complete rejection arrives without the SSE separator. | [Gemini API prompt feedback](https://aistudio.google.com/api-reference/generate-content#Resource:GenerateContentResponse) | `rook-llm/src/google.rs` and HTTP and persisted-attempt regressions |
| Require an explicit Gemini stop before releasing pending tools | The Google wire contract distinguishes an empty or unspecified finish reason, a continuation requiring a token, and a normal stop. Rook retains partial output and usage and releases validated calls only after `STOP`. | [Gemini API finish reasons](https://aistudio.google.com/api-reference/generate-content#Resource:Candidate), alongside Goose `8c075f52d514` in `crates/oi-kit-provider-types/src/formats/google.rs` | `rook-llm/src/google.rs` and buffered and streaming HTTP regressions |
| Count Gemini's reasoning alongside candidate output | Goose treats `thoughtsTokenCount` as output even when there is no visible candidate text. Rook combines the two counts and keeps their most recent values independently across stream frames, including on failed attempts. | Goose `8c075f52d514` in `crates/oi-kit-provider-types/src/formats/google.rs` and the [Gemini API usage fields](https://aistudio.google.com/api-reference/generate-content#Resource:GenerateContentResponse) | `rook-llm/src/google.rs` and HTTP and persisted-attempt regressions |
| Preserve Gemini text and usage when the output limit interrupts a tool call | Goose holds Google function parts until the finish reason and keeps an observed output limit. Rook validates pending calls as a batch only when the end permits tools, and discards truncated calls and replay state while retaining visible text and usage. | Goose `8c075f52d514` in `crates/oi-kit-provider-types/src/formats/google.rs` | `rook-llm/src/google.rs` and buffered and streaming HTTP regressions |
| Fit side questions with recent intact exchanges | Hermes handles side questions separately from the active turn, and Codex checks that tool outputs have matching calls. Rook trims older context at user message boundaries when the aside would exceed the model window. It keeps the system prompt and question and tells the model about the omission. | Hermes `67ee613dc305` in `agent/side_question.py` and Codex `848d7ffbe3c0` in `codex-rs/core/src/context_manager/normalize.rs` | `rook-core/src/agent{.rs,/budget.rs}` and native/prompted replay regressions |
| Build the Intel macOS archive on an Intel runner | Codex assigns the Intel release target a native macOS runner. Rook uses the same standard runner label so the Intel archive can start independently of the ARM runner queue. | Codex `51957a2da59d` in `.github/workflows/rust-release-provisioned-macos.yml` | `.github/workflows/release.yml` |
| Check the saved prerequisite before testing a later session | Hermes tests the exact recorded proof for each release candidate. Rook uses the CLI's recorded skill and memory outcomes to verify that smoke tests enter a second session with the expected prerequisite. | Hermes `67ee613dc3` in `tests/scripts/test_windows_autoupdate_promotion.py` | `xtask/src/smoke.rs` |
| Fit completion checks in the current local model window | Hermes budgets advisory requests against the model that will receive them and reserves room to answer. Rook prices the escaped quote, shortens the middle of the proposed reply and keeps the original task and any later instruction in the check. | Hermes `8cb24a3bf48f` in `agent/moa_loop.py` | `rook-core/src/{completion.rs,agent/checks.rs}` and an LM Studio reload regression |
| Keep task and mode constraints in the compact tool catalog | Hermes advertises a nonempty array of delegated tasks, and Codex requires the initial message when spawning an agent. Rook keeps the task array constraints and the allowed isolation and command output values within the default catalog budget. | Hermes `8fc633cee5b3` in `tools/delegate_task_tool.py` and Codex `51957a2da59d` in `codex-rs/core/src/tools/handlers/multi_agents_spec.rs` | `rook-core/src/agent/tool_catalog.rs`, `rook-llm/src/types.rs`, and a default-request regression |
| Count compactions only when a new history boundary is saved | Hermes returns the intact history when there is no eligible span to summarize. Rook treats an empty automatic plan as a normal result and counts only saved compactions. Explicit compaction still reports insufficient history. | Hermes `b61a87383163` in `agent/context_compressor.py` | `rook-core/src/agent{.rs,/compaction.rs}` and a first-request regression |
| Record delegation refusals as failed tool calls | Codex returns a failure with a model-visible message when a new agent cannot start. Rook carries delegation errors into the dispatch status and keeps the original response linked to the saved result, including reports from partially successful batches. | Codex `51957a2da59d` in `codex-rs/core/src/tools/handlers/multi_agents/spawn.rs` | `rook-core/src/agent/{delegation,tools}.rs` and a dispatch receipt regression |
| Check the running context before classifying a reply | Hermes distinguishes the runtime allocation of a local model from its training window. Rook refreshes the runtime limit before its completion check after tools or resumption, and shares the lower limit with any further work in the turn. | Hermes `3d9c472076c3` in `agent/model_metadata.py` | `rook-core/src/agent/{budget,checks}.rs` and an LM Studio HTTP regression |
| Fit generation in the physical context window after compaction | Hermes bases compaction on the input budget left by the requested output. Rook uses the default reserve to plan compaction and result shortening, then caps generation to the actual room when the remaining prompt fits. Configured reserves still constrain input. | Hermes `f402eb462aed` in `agent/context_compressor.py` | `rook-core/src/agent.rs` and a live-window HTTP regression |
| Keep estimated context reductions within the turn | Hermes adopts reported context lengths and treats unmeasured overflow as a reason to compact. Rook uses a provisional smaller budget for the current route's retry, and keeps its cross-turn cache for reported windows. | Hermes `f402eb462aed` in `agent/turn_overflow.py` | `rook-core/src/agent.rs` and a two-turn live-metadata regression |
| Let a completed CI run request an overdue release | Codex resolves a completed build before selecting a release source. Goose requests a release workflow through GitHub Actions. Rook accepts a successful push CI for the current main branch, checks the publication interval and active releases, and rechecks the revision and interval when planning the requested release. | Codex `494c43b0c53d` in `.github/workflows/python-sdk-cli-release.yml` and Goose `f9c5a498baa3` in `.github/workflows/close-release-pr-on-tag.yaml` | `.github/workflows/{release-fallback,periodic-release}.yml` and `xtask/periodic-release/{prepare,check}.py` |
| Keep buffered provider errors when a stream stops making progress | Goose recognizes structured Responses failures before lifecycle decoding. Rook checks for a buffered structured error on either a read failure or a generation timeout. Partial text stays visible, and tool calls require confirmed completion. | Goose `f9c5a498baa3` in `crates/oi-kit-provider-types/src/formats/openai_responses.rs` | `rook-llm/src/{lib,stream}.rs`, the four SSE adapters, and unfinished-body regressions |
| Keep structured error diagnostics when an HTTP body is interrupted | Goose treats a structured Responses failure as provider evidence. Rook also inspects a complete error payload already buffered when the HTTP read fails and keeps the failed exchange distinct from ordinary completion. | Goose `d7c357e31ae5` in `crates/oi-kit-provider-types/src/formats/openai_responses.rs` and [RFC 9112 §8](https://www.rfc-editor.org/rfc/rfc9112.html#section-8) | `rook-llm/src/lib.rs`, the four SSE adapters, and interrupted-body regressions |
| Preserve Responses error envelopes before decoding lifecycle events | Goose extracts gateway errors and the nested error in `response.failed` before parsing typed events. Rook uses the same error conversion for complete and trailing failed events and records the last reported usage without confirming a reply. | Goose `d7c357e31ae5` in `crates/oi-kit-provider-types/src/formats/openai_responses.rs` | `rook-llm/src/openai/responses.rs` and HTTP regressions |
| Tie generated release notes to the selected source | Codex derives published notes from the commit resolved by the release tag. Rook refreshes generated notes before selecting the source of an untagged retry, preserves manually edited notes, and keeps the tagged source when resuming a draft. | Codex `494c43b0c53d` in `.github/workflows/rust-release.yml` | `xtask/periodic-release/{prepare,check}.py` |
| Keep checks for a pinned release out of the branch CI group | Hermes groups installer checks with a supplied commit by run ID. Rook uses a run ID for release checks and explicit reruns, and lets ordinary checks for each branch or pull request supersede their earlier runs. | Hermes `c0f880c84a66` in `.github/workflows/bootstrap-installer.yml` | `.github/workflows/ci.yml` and the scheduled release caller |
| Apply numeric output bounds from compatible gateways | Hermes parses token parameter ranges and a Scaleway completion limit. Rook verifies the requested allowance against the reported upper bound, keeps unscoped gateway and range errors local to the request, and remembers an explicit model limit from Scaleway's HTTP 416. | Hermes `c0f880c84a66` in `agent/model_metadata.py` and `tests/agent/test_output_cap_parsing.py`. [Scaleway documentation](https://www.scaleway.com/en/docs/generative-apis/troubleshooting/fixing-common-issues/) | `rook-llm/src/retry.rs` and HTTP retry regressions |
| Distinguish an output-limit refusal from other validation errors | Hermes checks for language describing an output cap and separates it from prompt overflow. Rook retries only when the error describes an upper bound and remembers only an explicit model-wide limit. | Hermes `c0f880c84a66` in `agent/model_metadata.py` | `rook-llm/src/retry.rs` and HTTP retry regressions |
| Read a complete HTTP request in ACP generation tests | Codex's Responses fixtures receive complete request bodies before serving a scripted response. Rook drains the declared body before replying, so Windows and macOS can receive the scripted stream even when the request arrives in fragments. | Codex `494c43b0c53d` in `codex-rs/core/tests/common/responses.rs` | `rook-acp/tests/server.rs` and a split-request regression |
| Include structured tools in the first-token wait | Hermes estimates complete tool schemas and call history while estimating image cost independently. Rook includes tool metadata and historical arguments in the prefill allowance with a byte count that avoids copying large JSON values. | Hermes `8fe94adb87` in `agent/model_metadata.py` | `rook-llm/src/{lib,types}.rs` and socket regressions |
| Preserve a learned context refusal across live probes | Hermes distinguishes durable context constraints from provider observations. Rook combines the context limit learned from a refusal with the current live allocation, keeping the temporary allocation separate from the learned value. | Hermes `86e3fb61be7e` in `agent/context_pin.py` | `rook-core/src/{service,agent}.rs`, alongside budget and compaction request paths and a two-turn HTTP fallback regression |
| Measure idle time by model generation | Hermes tracks protocol events and meaningful model progress separately. Rook uses a shared generation clock for all four SSE dialects, preserves the first-token allowance during lifecycle events, and renews the clock for generated text, reasoning and tool arguments. | Hermes `1f5788484afd` in `agent/chat_completion_nonstream.py` | `rook-llm/src/stream.rs`, the provider adapters, and socket regressions |
| Release tool calls only after confirming the reply | Goose emits buffered Chat Completions calls at the actual `[DONE]` marker. Rook distinguishes a protocol terminator from EOF or an unrelated SSE event, applies the equivalent check to Anthropic messages, and leaves partial text and reported usage available. | Goose `61d77abc2ff9` in `crates/oi-kit-provider-types/src/formats/openai.rs`, included in the existing pin | `rook-llm/src/{anthropic,openai,stream}.rs` and provider HTTP regressions |
| Preserve the original HTTP refusal when diagnosing a missing model | OpenCode classifies provider failures using structured error codes and the provider's message. Rook checks for an explicit missing-model error before reading the compatible model index, confirms that the selected model is absent, and retains the original response with the hint. | OpenCode `e2ffc9ea76f2` in `packages/ai/src/provider-error.ts` | `rook-llm/src/{lib,openai}.rs` and HTTP refusal regressions |
| Check the running Ollama context directly | Hermes uses a targeted native probe for local context before catalog fallbacks. Rook checks `/api/ps` for the active allocation, consults `/api/show` for the selected model's default when needed, and preserves the allocation independently of the full listing. | Hermes `1f5788484afd` in `agent/model_metadata.py` | `rook-llm/src/openai/native.rs`, `rook-core/src/model_catalog{.rs,/runtime.rs}`, and bounded probe and cache regressions |
| Revalidate Ollama's active context when budgeting a turn | Hermes distinguishes the Modelfile default from the GGUF maximum. Rook uses the running allocation from `/api/ps`, recognizes Ollama's `:latest` alias in retained observations, and accounts for a smaller configured default after unload. | Hermes `58fc2922b064` in `agent/model_metadata.py` | `rook-llm/src/openai{.rs,/native.rs}`, `rook-core/src/model_catalog{.rs,/runtime.rs}`, and HTTP budget regressions |
| Detect command edits through a bounded content comparison | Codex compares the current file hashes with a saved baseline and bounds its reads. Rook compares transient content maps around the command, keeps only the paths in the session journal, and marks timestamp observations as incomplete when the snapshots exceed their limits. | Codex `494c43b0c53d` in `codex-rs/git-utils/src/baseline.rs` | `rook-core/src/agent/effects.rs`, `rook-core/src/fileset.rs`, and command tracking regressions |
| Fit the complete request when retained tool output takes too much space | Hermes shortens unread result bodies under context pressure and leaves a way to page the original. Codex counts serialization when truncating tool output in context. Rook applies the remaining request budget after schema and provider overhead, preserves the saved result ID, and measures the shaped request again. | Hermes `68a579f098e5` in `agent/context_compressor_prune.py` and Codex `410b21c0036f` in `codex-rs/core/src/context_manager/history.rs` | `rook-core/src/{agent.rs,agent/budget.rs,results.rs}` and native and prompted retry regressions |
| Carry unread tool output through compaction when it fits | Hermes protects unread tool output and leaves retrieval guidance when it must demote it. Codex recognizes tool outputs that should survive a replacement context window. Rook uses confirmed replies as the boundary, keeps the full replayable tool exchange when there is room, and adds saved result IDs to the summary when an unread output must leave. | Hermes `68a579f098e5` in `agent/context_compressor_prune.py` and Codex `c1eee5132155` in `codex-rs/core/src/compact_remote_v2.rs` | `rook-core/src/agent/compaction.rs` and bounded-tail and overflow regressions |
| Size the retained compaction tail from replayed messages | Pi estimates tokens from the context projection of each session entry. OpenCode budgets sendable messages after applying image and capability limits. Rook associates replayed messages with their source events and charges the retained version once, including pruned results and image limits. | Pi `459edb38d6e2` in `packages/coding-agent/src/core/compaction/compaction.ts` and OpenCode `e9eccb881cd4` in `packages/core/src/session/compaction.ts` | `rook-core/src/agent/{history,compaction}.rs` and a parallel-batch compaction regression |
| Keep unsigned parallel tool batches intact across restarts | OpenResearch correlates ACP tool updates by call ID. Pi keeps the IDs through provider conversion and replies to unfinished calls with a placeholder. Rook journals the complete parallel assistant response before dispatch and binds each saved result to its original ID. | OpenResearch `5d30411938eb` in `src/local/harness/acp.rs` and Pi `459edb38d6e2` in `packages/ai/src/api/transform-messages.ts` | `rook-core/src/{agent.rs,agent/history.rs,provider_history.rs}` and Chat Completions-to-Gemini HTTP regression |
| Replay a loaded skill as its tool result and retain the whole exchange | ACP's resume proposal replays the same updates as live delivery. Pi's compaction keeps tool results with their calls. Rook restores successful skill loads through the original tool channel, rechecks their trust, and keeps the call when a compaction cut reaches the skill or result event. | ACP `927e31867b31` in `docs/rfds/v2/session-resume-replay.mdx` and Pi `459edb38d6e2` in `packages/coding-agent/src/core/compaction/compaction.ts` | `rook-core/src/agent/{history,compaction}.rs` and agent-loop regressions |
| Keep consecutive tool-only replies separate in saved history | Pi uses assistant messages as compaction boundaries and keeps their tool results with them. Rook uses the saved usage marker as the response boundary when the assistant reply has no visible text. Replay and compaction use the same boundary. | Pi `459edb38d6e2` in `packages/coding-agent/src/core/compaction/compaction.ts` | `rook-core/src/{provider_history.rs,agent/history.rs}` |
| Replay signed Gemini parts on the original route | Pi keeps Gemini signatures on their source parts and associates them with the provider and model. Codex distinguishes encrypted reasoning items when it prepares replay. Rook uses its existing scoped assistant-state journal to preserve Gemini parts and native call IDs across tool execution and session resume. | Pi `cb4589849c01` in `packages/ai/src/api/google-shared.ts` and Codex `092fc09d9a5c` in `codex-rs/core/src/client.rs` | `rook-llm/src/google.rs` and a persisted-session HTTP regression |
| Keep Gemini tool results separate from the next user message | OpenCode groups parallel Gemini function responses and puts legacy media after the batch. Rook also restores call order from canonical IDs and keeps supported images on their matching function response. | OpenCode `484289a4e84d` in `packages/ai/src/protocols/gemini.ts` | `rook-llm/src/{google,images}.rs` and OpenAI-to-Gemini HTTP regression |
| Apply published context limits when a fallback scan expires | Codex bounds its best-effort model-catalog refresh separately from reading published model observations. Rook cancels network probes at the shared deadline, then consults the local route cache for smaller confirmed windows. | Codex `bbfa6761531e` in `codex-rs/models-manager/src/manager.rs` | `rook-llm/src/failover.rs`, `rook-core/src/model_catalog/runtime.rs`, and a deadline regression |
| Keep published context limits available during refresh failures | Codex tests that a contended OAuth store preserves the previous snapshot for the same endpoint. Rook can read its last published, credential-matched catalog during a blocked write or an incomplete LM Studio probe, then apply the established probe ordering. | Codex `333bcaa7` in `codex-rs/rmcp-client/src/oauth/tests/store_lock_tests.rs` | `rook-core/src/model_catalog{,/runtime}.rs`, cache and concurrency regressions |
| Keep overlapping context probes in request order | OpenCode's language loader associates each result with the attempt that issued it. Rook uses probe start order for live LM Studio windows and preserves the newer catalog listing even when a delayed probe contributes the only confirmed window. | OpenCode `4f1b1661c9e0` in `packages/app/src/runtime/i18n/{machine,machine.test}.ts` | `rook-core/src/model_catalog{,/runtime}.rs`, concurrency and cache regressions |
| Keep a loaded context observation across catalog updates | Hermes uses a short-lived cache for positive local context probes and reads LM Studio's allocation from loaded instances. Rook preserves the last confirmed allocation under its original timestamp when a catalog refresh reports the model unloaded or cannot confirm the loaded window. | Hermes `68a579f098e5` in `agent/model_metadata.py` | `rook-core/src/model_catalog{,/runtime}.rs`, cache migration and HTTP regressions |
| Revalidate the live fallback window after tool execution | Pi's llama.cpp provider prefers the runtime allocation and retains a configured or cached limit when available. Rook rechecks the route chain after tool execution and uses a smaller confirmed allocation to budget both continuation and final-answer requests. | Pi `cb4589849c01` in `packages/coding-agent/src/extensions/llama/provider.ts` | `rook-core/src/agent{,/budget}.rs` and a configured LM Studio HTTP regression |
| Attribute native reasoning refusals to the wire field | OpenCode separates structured provider evidence from message text when classifying failures. Rook checks the attempted reasoning field against explicit validation locations before using prose, including Google's `BadRequest` field paths. | OpenCode `0edead793ce2` in `packages/ai/src/provider-error.ts` | `rook-llm/src/retry.rs` and provider HTTP/SSE regressions |
| Attribute a custom reasoning refusal to the attempted field | Hermes recognizes explicitly named parameters in provider validation failures before removing a control. Rook uses the configured field selected for each physical attempt to interpret HTTP and SSE errors, including structured validation paths. | Hermes `ad4ab00265c4` in `agent/error_classifier.py` and `agent/auxiliary_client.py` | `rook-llm/src/retry.rs` and configured-route HTTP regressions |
| Keep earlier failures when a replacement stream ends unconfirmed | OpenHands gives an interrupted stream item an explicit reason alongside its attempt number. Rook carries earlier retry and failover causes into the incomplete-response diagnostic while preserving the last stream's partial text and usage. | OpenHands `9aa6c2c3643b` in `src/types/agent-server/session-frames.ts` and `src/utils/handle-event-for-ui.ts` | `rook-llm/src/{stream,retry,failover}.rs`, `rook-core/src/agent/stream.rs`, and an HTTP regression |
| Fit overflow recovery to a reported total context window | Hermes distinguishes the total context window from available output tokens in a refusal. OpenResearch classifies maximum-context responses as context exhaustion. Rook uses the exact total for recovery and sizes the same-route summarization request against it. | Hermes `231f45b0325b` in `agent/model_metadata.py` and OpenResearch `ad5b012dfa9b` in `src/local/harness/mod.rs` | `rook-llm/src/retry.rs`, `rook-core/src/agent.rs`, and HTTP regressions |
| Keep prior retry failures and describe the accepted stream attempt | Hermes keeps the refusal that triggered a parameter repair. Cline buffers the initial stream events until the attempt is accepted. Rook retains distinct failure reasons when recovery fails and publishes dispatch and effort metadata for the attempt that produced a response. | Hermes `231f45b0325b` in `agent/auxiliary_client.py` and Cline `d92f9393acec` in `sdk/packages/llms/src/providers/middleware/retry-empty-response.ts` | `rook-llm/src/retry.rs` and provider/agent regressions |
| Apply observed context windows from the first request | Pi publishes stored llama.cpp model limits before refreshing the catalog. Rook carries fresh window facts into its initial and fallback budgets, and uses confirmed LM Studio allocations when a live refresh is unavailable. | Pi `e44181f237a1` in `packages/coding-agent/src/extensions/llama/provider.ts` | `rook-core/src/model_catalog/runtime.rs`, `rook-llm/src/failover.rs` and HTTP regressions |
| Keep provider details through stream failover | Codex preserves HTTP status and original details in stream-error events. Hermes retains the primary failure through an exhausted auxiliary fallback chain. Rook uses its endpoint selection policy for early SSE refusals and keeps earlier route reasons alongside the typed terminal error. | Codex `8c04e2529c77` in `codex-rs/core/src/session/mod.rs` and Hermes `231f45b0325b` in `agent/auxiliary_client.py` | `rook-llm/src/failover.rs` and HTTP regressions |
| Budget the prepared prompt in prompted tool mode | OpenCode estimates prepared messages after provider-specific shaping. Rook estimates the same JSON-wrapped tool history it sends and uses that estimate to decide when to compact. | OpenCode `b605335893b9` in `packages/core/src/session/compaction.ts` | `rook-core/src/agent.rs`, `rook-core/src/agent/budget.rs` and agent-loop regressions |
| Count native tool schemas in the input budget from the first request | OpenCode adds provider-visible tool definitions to the message estimate before fitting output. Rook includes schemas across routes and budgets the default retained history after the native declarations. | OpenCode `cf64dc5da4d9` in `packages/core/src/session/compaction.ts` | `rook-core/src/agent.rs`, `rook-core/src/agent/compaction.rs` and HTTP regressions |
| Fit native Gemini thinking budgets to the actual output limit | OpenCode leaves output room when encoding numeric Gemini thinking controls. Rook uses its existing visible-output reserve when the model minimum permits it, and shares the calculation with accepted effort reports. | OpenCode `8ab661f6f28e` in `packages/ai/src/protocols/{gemini,shared}.ts` | `rook-llm/src/google.rs` and HTTP regressions |
| Apply advertised model output limits before generation | Hermes reads compatible output metadata separately from context, including OpenRouter's `top_provider`. Rook stores the limit in its normal catalog and applies it on each physical route before thinking parameters and retries. | Hermes `231f45b0325b` in `agent/model_metadata.py` | `rook-llm/src/{catalog,retry}.rs`, the native adapters and `rook-core/src/model_catalog/runtime.rs` |
| Retry an exact output refusal with the remaining context, and report the accepted attempt's limit | Hermes extracts numeric output room from vLLM refusals. OpenCode budgets the model's output ceiling separately from context room. Rook uses a measured remainder for the current request and retains a model ceiling on its physical route. | Hermes `46cb99c7c24c` in `agent/model_metadata.py` and OpenCode `9e65f320a08c` in `packages/core/src/session/model-request.ts` | `rook-llm/src/retry.rs`, `rook-core/src/model_attempt.rs` and HTTP regressions |
| Keep received usage counters on failed and interrupted HTTP attempts | Goose's inference telemetry records each present counter separately. Rook retains the last valid value for each field on its existing attempt trace so the original error and retry contract survive. | Goose `d7c357e31ae5` in `crates/goose/src/agents/gen_ai_telemetry.rs` | `rook-llm/src/{attempt,trace}.rs`, the native adapters and [model-call previews](../docs/model-call-recording.md#recorded-model-calls) |
| Include separately reported cache tokens in context estimates | Pi counts cache reads and writes in its context estimate from assistant usage. Rook uses the answering dispatch to interpret the counters and assembles cumulative Anthropic usage before applying that estimate. | Pi `d4d827d1da7a` in `packages/coding-agent/src/core/compaction/compaction.ts` and [Claude streaming docs](https://platform.claude.com/docs/en/build-with-claude/streaming) | `rook-core/src/agent/budget.rs`, `rook-llm/src/anthropic.rs` and HTTP regressions |
| Keep smaller context limits when a fallback catalog times out | Codex isolates parallel MCP tool catalog reads by server and retains available model information when an optional gateway catalog fails. Rook applies the same isolation to per-route context observations under a shared deadline. | Codex `6b599f7a8e86` in `codex-rs/codex-mcp/src/connection_manager/tool_catalog.rs` and `07963a34f282` in `codex-rs/models-manager/src/manager.rs` | `rook-llm/src/failover.rs` and HTTP regressions in `rook-llm/tests/context_windows.rs` and `rook-core/tests/runtime_metadata.rs` |
| Record canonical input and serialized HTTP shape per physical attempt | Hermes resets delivery evidence when a physical stream attempt is replaced. Rook keeps wire metadata on the attempt guard that owns the corresponding request and ending. | Hermes `46cb99c7c24c` in `agent/stream_delivery.py` | `rook-llm/src/{wire_shape,trace,attempt}.rs` and [model-call previews](../docs/model-call-recording.md#recorded-model-calls) |
| Restore the admitted user message when compaction splits an active turn | OpenCode's suspend/resume rule keeps durable IDs across restarts. Pi explicitly identifies the turn prefix when a compaction splits it. Rook uses the admission's saved event number to reload the original user message. | OpenCode `8d60674467df` in `packages/codemode/AGENTS.md` and Pi `adabe9580e50` in `packages/coding-agent/src/core/compaction/compaction.ts` | `rook-core/src/agent/history.rs` and [the replay contract](../docs/long-task-compaction.md#active-requests-across-the-compaction-boundary) |
| Expose output limits before tool admission and report the effective request budget | Goose distinguishes visible, reasoning-only and empty output at the token limit. Rook uses that distinction in the turn report and preserves terminal stop reasons when decoding tool batches. | Goose `3f455b0fc2ef`, `crates/goose/src/output_token_limit.rs` | `rook-core/src/agent.rs`, the provider adapters, and live HTTP fixtures |
| Complete an OpenAI Chat stream when its final `[DONE]` line lacks a blank separator | Goose's fix for buffered calls on `[DONE]` prompted an audit of Rook's stream at EOF. Rook recognizes the complete Chat sentinel at clean EOF and preserves trailing provider errors across dialects. | Goose `61d77abc2ff9`, `crates/oi-kit-provider-types/src/formats/openai.rs` | `rook-llm/src/{lib,openai,google}.rs`, socket fixtures and `rook-core/tests/unconfirmed_stream.rs` |
| Route terminal side questions beside an active turn | Hermes resolves inline commands before the busy input queue and gives auxiliary commands their own lifetime. Codex distinguishes explicit window overrides from saved session settings. | Hermes `22063fc099ec`, `65ccc571083e`, `f476899bbdf9`; reviewed `hermes_cli/cli_tui/inline_commands.py` at `1c995639c17d`. Codex `4e6aae20fa30`, `codex-rs/tui/src/app_server_session/launch_overrides.rs` | [TUI side questions](../docs/tui-side-questions.md) |
| Publish each terminal MCP catalog as its initial connection completes | Pi's MCP startup informed Rook's independent session-owned connection worker. | Pi `482c1381a00d`, `packages/coding-agent/src/extensions/mcp/runtime.ts` | [MCP startup](../docs/mcp-startup.md) |
| Classify gateway SSE failures and request-size refusals before retry | Pi's reported gateway SSE wording and OpenCode Go body-size refusal informed Rook's shared SSE error handling and context recovery. | Pi `e67240c1fb63`, `e2e8a4fb23c7` (`packages/ai/src/utils/{retry,overflow}.ts`), reviewed at `adabe9580e50` | `rook-llm` SSE adapters and `retry.rs`, with agent-loop compaction for early context refusals |
| Full Unicode caseless global/transcript search with original byte coordinates, bounded query state and hit-centered long-line previews | Codex Unicode search and excerpt-before-normalization fixes, independently implemented; Unicode tables supplied by the MIT-licensed `caseless` 0.2.2 dependency | `95dcd1e83780`, `367c67560251`; refreshed tip `392ced7d3a91`; [review](../docs/research/reference-review-20261112.md) | `rook-core/src/{text_match,search,transcript}.rs`; [contract](../docs/history-search.md) |
| Registered-secret masking before compaction excerpts and before saving generated/fallback prose and file-request companions | OpenClaw quoted-summary credential masking, independently adapted to Rook's bounded registered-value/escaped-form vault masking | `4a47d02c6da1`; refreshed tip `9c2e60f7d003`; [review](../docs/research/reference-review-20261112.md) | `agent/compaction.rs`, `compaction_files.rs`, actual-loop request/record/expansion controls; [contract](../docs/long-task-compaction.md) |
| Bounded file-request metadata carried independently through summaries, plus per-result summary/checker shortening with whole-span JSON admission | Pi separate file-operation metadata and bounded tool-result serialization, independently adapted to Rook's saved event positions and request/outcome distinction | `482c1381a00d`, `packages/coding-agent/src/core/compaction/{compaction,utils}.ts`; [review](../docs/research/reference-review-20261111.md) | `rook-core/src/compaction_files.rs`, `agent/compaction.rs`, shared saved-summary replay; [contract](../docs/long-task-compaction.md) |
| Failed later summaries preserve bounded previously committed context and separately identify the unsummarized span | Independent Rook fallback correction prompted by reading Cline's owned read/compact/persist coordinator, alongside Pi compaction continuity | Cline `a42df8c8d5fd`, `apps/vscode/src/sdk/sdk-compaction-coordinator.ts`; Pi `482c1381a00d`; [review](../docs/research/reference-review-20261111.md) | Shared core compaction fallback and actual-loop/restart/fork regressions; [contract](../docs/long-task-compaction.md) |
| Cross-computer native A2A with authenticated requests/replies, durable scoped tasks/messages, paged results and cancellation | Independent extension requested by the user, building on Rook's existing inbound HMAC, source receipts and managed work; consistent with the reviewed ownership and context boundaries | Rook source and explicit November 9 cross-computer requirement; [review](../docs/research/reference-review-20261109.md) | `remote_agents/`, `inbound/peer.rs`, `rookd/src/a2a.rs`, shared `remote_agent` tool and original-generation controls; [setup](../docs/remote-agents.md) |
| Native family agent-to-agent messages, bounded discovery and queued/delivered/closed receipts | Codex queued inter-agent messages and OpenClaw delivery ownership, independently adapted to Rook step boundaries and source-data history | Codex `8c076942cb70`, `multi_agents_v2/{message_tool,send_message}.rs`; OpenClaw `e1e4a0dffa2b`, `sessions-send-tool.{input,a2a}.ts` | `rook-core/src/agent/messaging.rs`, ordinary engine/catalog/replay/checker paths; [usage](../docs/agent-messaging.md), [review](../docs/research/reference-review-20261109.md) |
| Per-task child tool allowlists intersected with inherited equipment | Hermes child toolset intersection, independently implemented through existing Rook recipe equipment | `22063fc099ec`, `tools/delegate_tool_toolsets.py` | `rook-core/src/agent/delegation.rs`, blocking/background/worktree child setup and catalog/dispatch enforcement; [usage](../docs/agent-messaging.md) |
| Background TUI panel reads with stale-response protection | Pi's cancellable session-scope loaders and current-load checks prompted a complete reload audit; independently extended to Rook's panel reads and selected details | `482c1381a00d8d00bc81697e4a980c593db6803e`, `packages/coding-agent/src/cli/session-picker.ts`, `packages/coding-agent/src/modes/interactive/components/session-selector.ts` | `rook-cli/src/tui/refresh.rs`, bounded coalescing worker, per-panel failure retention and [read limits](../docs/tui-panel-refresh.md) |
| Open the TUI with a selected saved session | Pi exposes startup session selection; independently adapted to Rook's existing `id`/`last` selectors, workspace ownership and daemon Attach | `482c1381a00d8d00bc81697e4a980c593db6803e`, `packages/coding-agent/src/cli/args.ts` | TUI `--session`, bounded exact metadata reads and reuse of transcript/live-turn continuation; [workspace behavior](../docs/tui-sessions.md) |
| Native Gemini JSON Schema declarations and schema-scoped scalar constant conversion | Pi's Gemini declaration correction and literal-data follow-up prompted an independent audit against Google's FunctionDeclaration API | `7314819f0fe30fa616f32fa3a1fc8d1a856a1446`, `a7b94a03f09f20f4937fa1a76339014c60d261ad`, `packages/ai/src/api/google-shared.ts` | `rook-llm/src/google/schema.rs`, complete/streaming socket controls and [contract and limits](../docs/gemini-tool-schemas.md) |
| Known-secret matching through JSON/debug quoting and overlapping registrations | Hermes processes registered values longest first; independently extended after reproducing Rook's serialization bypass in actual tool history | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `agent/redact.py::redact_registered_vault_values` | Shared ordinary/bounded known-value masking, input-length-bounded escaped patterns and actual AgentLoop call/result/request regression; [contract](../docs/adr/0013-secrets-are-named-never-valued.md) |
| No summary request for an empty new compaction span | Pi declines compaction preparation with no messages to summarize; independently closes Rook's previous-summary bypass | `482c1381a00d8d00bc81697e4a980c593db6803e`, `packages/coding-agent/src/core/compaction/compaction.ts::prepareCompaction` | Preserve the carried summary and boundary when the remaining tail is wholly retained; actual AgentLoop regression and [contract](../docs/long-task-compaction.md#a-retained-tail-is-not-a-new-summary-span) |
| Z.ai balance refusal distinguished from temporary throttling | Hermes separates payment failures from rate limits; adapted narrowly to the actual `1113` response and Z.ai's published contract | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `agent/auxiliary_client.py`; [Z.ai errors](https://docs.z.ai/api-reference/api-code) | Shared retry/fallback credit classification requires HTTP 429, structured business code and explicit balance message; [contract and verification](../docs/zai-account-errors.md) |
| Skill-source diagnostics alongside partial search results | Pi keeps resource diagnostics with successfully loaded skills; independently adapted to Rook's existing source-error results | `482c1381a00d8d00bc81697e4a980c593db6803e`, `packages/coding-agent/src/core/skills.ts` and `diagnostics.ts` | Opt-in CLI JSON `{items, errors}` and bounded model-facing source failure notes; [behavior and limits](../docs/skills.md) |
| Linear traversal of long TUI words | Pi's rendering-cost correction prompted an independent audit of Rook's different plain-text wrapping algorithm | `8a2ebd38549c3521a02db0e5d758a24320e97f94`, `packages/tui/src/components/markdown.ts` | Cached scalar counts and one traversal of split boundaries, with existing layout preserved; [behavior and measurement scope](../docs/tui-wrapping.md) |
| UTF-8 characters across background pipe reads | Pi's command-output decoding fix prompted an independent correction to Rook's background job drain | `36be9c612e64082a4f0d4d0a94706c38ecbc20a1`, `packages/coding-agent/src/core/exec.ts` | Per-pipe bounded partial-character state, existing invalid-byte fallback, cancellation flush and raw activity accounting; [behavior and checks](../docs/background-work.md#background-command-text) |
| Opt-in canonical model-call snapshots | Haico's per-caller trace capture prompted an independent implementation using Rook's existing purpose and physical-attempt identities | `5b352f3c7e3b608e68ec49af65a66feb098e07d4`, `src/trace.rs` and `scripts/trace_to_dataset.py` | Borrowed request/reply observation, bounded local input/outcome notes, explicit turn overrides, inherited child/checker selection and frozen per-call inspection/export; [format, review rules and limits](../docs/model-call-recording.md) |
| Compiler-checked maintained Rust examples | Haico's curated library checker prompted an independent indexed checker, including stricter artifact and diagnostic validation | `5b352f3c7e3b608e68ec49af65a66feb098e07d4`, `scripts/check_library.py` | `cargo xtask check-docs`, pinned offline manifests/locks, typed expected errors, separate main/test builds, opt-in execution and three-OS CI receipts; [contract and limits](../docs/examples/README.md) |
| Local error-aware build notes and bounded offline docs | Haico build-note routing prompted an independent integration with Rook's command receipts and kept docs | `5b352f3c7e3b608e68ec49af65a66feb098e07d4`, `src/tools/build_notes.rs` | Advisory cited Rust error passages after completed Cargo failures; bounded local-only cache reads, explicit omissions and per-turn deduplication; [contract](../docs/cargo-output-condensation.md#local-build-notes) |
| Explicit documentation versions during neighboring-topic fallback | Follow-up to Haico error-aware documentation hints prompted a separate audit of Rook's existing cached-doc dispatch; independent correction | `5b352f3c7e3b608e68ec49af65a66feb098e07d4`, `src/tools/build_notes.rs` | `AgentLoop::documentation` filters neighbors by an explicitly requested version, preserving unversioned reuse and source citations; actual scripted agent-loop regression and matching/unversioned controls |
| Cargo-aware foreground output condensation | Haico Cargo output filtering prompted an independent bounded streaming adapter; no upstream implementation copied | `5b352f3c7e3b608e68ec49af65a66feb098e07d4`, `src/tools/cargo_output.rs` | Progress/test-line filtering before display bounds, original capture and raw override, truthful completeness/activity and owned CLI/daemon controls; [contract and limits](../docs/cargo-output-condensation.md) |
| Unambiguous locked package identity before local API lookup | Reading Haico's error-aware documentation hints prompted an audit of Rook's existing crate API selector; independent prerequisite fix, not a port of automatic hints | `5b352f3c7e3b608e68ec49af65a66feb098e07d4`, `src/tools/build_notes.rs` | Explicit version selection, same-version source ambiguity refusal, local archive digest matching, bounded signature scans and owned tool/CLI/daemon controls; [contract](../docs/crate-api-identity.md) |
| Bounded parallel language-server discovery | Hermes fixed connectivity-probe pool with submission-order results; independently adapted through Rook's existing environment pool pattern | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `hermes_cli/doctor_connectivity.py::run_probes` | Four-worker LSP discovery with stable result slots, caller participation, preserved admission/ownership and actual five-pending-command CLI controls; [contract and limits](../docs/lsp-discovery-pool.md) |
| Anthropic image-only blocks and image cache boundaries | Pi blank-block filtering prompted an independent narrow compatibility correction; no generic empty-tool placeholder or upstream code copied | `482c1381a00d8d00bc81697e4a980c593db6803e`, `packages/ai/src/api/anthropic-messages.ts::convertMessages` and `openai-responses-shared.ts::convertToolResultOutput` | Native user/tool image blocks, exact nonblank and plain-output bytes, both cache TTLs, owned HTTP tests and actual CLI/daemon legacy replay; [contract and limits](../docs/anthropic-image-only.md) |
| Support report metadata admission and frozen recoverable event tails | Follow-up to Pi committed context bounds and Rook transcript admission; independent support session/ancestry/event limits, not an upstream diagnostic API port | `482c1381a00d8d00bc81697e4a980c593db6803e`, `packages/durable/src/harness/context.ts::captureContextBounds` | Core and HTTP metadata readers, explicit-ID listing bypass and refusal/neighbor/activity controls; [contract and limits](../docs/diagnostic-metadata-admission.md) |
| Workspace admission before automatic language-server probes | Reading Hermes bounded doctor discovery and its fixed probe pool prompted an independent audit; no upstream workspace filter ported | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `hermes_cli/doctor_tools.py` and `doctor_connectivity.py::run_probes` | Shared metadata-first `for_workspace`/`missing_here`, preserved explicit/full inventory behavior and six-case actual CLI fixture; [contract](../docs/lsp-workspace-admission.md) |
| Exact remote skill-source identity across caches, installation and updates | Reading Hermes tap cache keys prompted a Rook collision audit; independent exact-address SHA256 key, without adopting upstream punctuation replacement | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `tools/skills_hub_github.py::_tap_cache_key`; owned published CLI negative control | Bounded readable labels and full address digest, exact install/update origin selection, preserved legacy caches and actual smart-HTTP discovery/install/update fixture; [contract](../docs/catalog-source-identity.md) |
| Owned PATH language-server discovery with status distinct from cleanup | Extends the Hermes short discovery deadline idea after observing Rook leave a descendant alive after a normal version reply; independent status/ownership implementation | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `hermes_cli/doctor_tools.py::_run_ok`; published Rook CLI negative control | `rook-contain::probed_within`, preserved exit/timeout admission and cleanup on every outcome; [contract and limits](../docs/lsp-detection-lifetime.md) |
| Version-probe deadlines covering pipe EOF and bounded combined output | Extends the existing Hermes doctor subprocess deadline idea after reproducing Rook's parent-exit/inherited-pipe gap; independent ready-read implementation | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `hermes_cli/doctor_tools.py::_run_ok`; owned Rook doctor diagnostic | `rook-contain::captured_within`, combined64KiB version capture, ready-pipe polling and bounded failure cleanup; [contract and limits](../docs/version-probe-capture.md) |
| Bounded parallel environment-version probing | Hermes connectivity doctor runs independent HTTP probes in a fixed pool while retaining submission order; independently adapted to Rook's local process inventory and existing command deadlines | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `hermes_cli/doctor_connectivity.py::run_probes` | Four-slot `rook-skills::Environment::detect`, caller fallback, stable result slots and deterministic concurrency/order tests; [contract and limits](../docs/environment-probes.md) |
| Provider backoff status distinct from substantive model progress | Hermes auxiliary hooks distinguish dispatch from usable response progress; this prompted an independent typed Rook retry observer, not a port of an upstream retry-status API | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `agent/auxiliary_client.py::_create_with_progress_once` | LLM wait notices, session-scoped core observations, bounded local status, additive activity data and all frontend views; [contract](../docs/provider-retry-observation.md), [owned runtime probe](../xtask/probes/provider-wait/README.md) |
| Bounded positive jitter for concurrent provider retries | Hermes decorrelates retry windows with positive random delay; independently adapted to Rook's four-attempt policy, provider-advice floors and existing 120-second advice ceiling | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `agent/retry_utils.py::jittered_backoff` | Shared `rook-llm/src/retry.rs`; deterministic sampler tests exercise complete/open-stream/first-delta retries and preserve partial/completed response guards |
| Metadata admission throughout navigable transcript and recall reads | Follow-up to Pi's committed-range review; independently extend Rook's own reader limits to page/search/entry records, existence probes and optional UI neighbors | `482c1381a00d8d00bc81697e4a980c593db6803e`, `packages/durable/src/harness/context.ts` | `transcript.rs`, range-bound forward store reads, bounded timing/change/detail helpers and [contract and limits](../docs/transcript-admission.md); original history and large-body recovery preserved |
| HTTP-date Retry-After values with bounded receipt-clock conversion | Hermes accepts both numeric and date headers; independently adapted under Rook's existing 120-second ceiling and RFC 9110 section 10.2.3 | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `agent/retry_utils.py` and retry-utils tests | Shared `rook-llm::retry_after`, existing locked `httpdate` parser, deterministic clock/boundary tests and [actual CLI timing probe](../xtask/probes/retry-after-date/README.md) |
| Frozen bounded checker-history acquisition with explicit omissions | Pi captures a committed head/tail context range and scans it in pages; Rook independently adds metadata admission, event/body limits and explicit partial coverage | `482c1381a00d8d00bc81697e4a980c593db6803e`, `packages/durable/src/harness/context.ts` | `rook-core/src/agent/checker_history.rs`, bounded reverse store reader, browser companion metadata admission and actual CLI history/recall probe |
| One request-local retry for a credit-limited output refusal | Hermes distinguishes an affordable smaller response from exhausted credit; independently implemented in the shared provider wrapper | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `agent/auxiliary_client.py`, `agent/turn_recovery.py` and affordable-402 tests | `rook-llm/src/retry.rs`; strict integer budget admission, one retry, no cross-request balance cache and no partial stream replay; HTTP and stream fixtures in `rook-llm/tests/retry.rs` |
| Independent ACP editor file capabilities | ACP client schema advertises readTextFile and writeTextFile independently; Rook previously created its bridge only for readers | `2c8270462725d07d9d7cd845beb21dc99c9eae68`, `agent-client-protocol-schema/src/v1/client.rs` | Write-only clients receive editor writes; unsupported operations retain the original bounded filesystem context; [contract](../docs/acp.md), [native matrix](../xtask/probes/acp-null/README.md) |
| ACP defaultable null payloads without losing JSON-RPC result presence | ACP schema's explicit default-on-null inventory, independently implemented at Rook's raw envelope and method boundaries | `2c8270462725d07d9d7cd845beb21dc99c9eae68`, `agent-client-protocol-schema/src/serde_util.rs` and `src/v1/client.rs` | Editor null acknowledgements, default list requests and confirmed terminal output/wait status; unproven write/terminal effects retain existing durable recovery; [contract](../docs/acp.md), [actual CLI probe](../xtask/probes/acp-null/README.md) |
| Cross-process cache mutation leases, extending in-process overlap ownership | Independent extension prompted by owned Windows two-CLI sharing-error repro; Rust standard-library file-lock contract, not an upstream cross-process implementation claim | Historical OpenCode idea audited at `55ecb0674846ad9f914fd852c53ad8e8deab7da4`; [Rust File::try_lock](https://doc.rust-lang.org/std/fs/struct.File.html#method.try_lock), stable 1.89 | Cooperating cache writers serialize after digest verification (or before package builds); [contract and native proof](../docs/lsp-install-publication.md) |
| Process-wide ownership of overlapping language-server installation | OpenCode's shared Roslyn install promise and retirement after completion, independently adapted with profile/destination identity, weak ownership, cancellation and bounded admission | `55ecb0674846ad9f914fd852c53ad8e8deab7da4`, `packages/opencode/src/lsp/server.ts` | Independent installer values share one physical operation; [contract and verification scope](../docs/lsp-install-concurrency.md) |
| Confirmed stream completion before model-derived effects | Pi's finish-reason check before its terminal done event, independently adapted to Rook's existing completion metadata and accounting | `482c1381a00d8d00bc81697e4a980c593db6803e`, `packages/ai/src/api/openai-completions.ts` | Core stream admission, retained partial text/usage and no unconfirmed native or prompted calls; [contract and verification scope](../docs/model-terminal-admission.md) |
| Independent language-server startup, coalesced warming and shutdown admission | OpenCode's per-root/server in-flight startup promise, independently adapted to bounded Rust per-language gates and pool lifecycle | Historical `55ecb0674846ad9f914fd852c53ad8e8deab7da4`, `packages/opencode/src/lsp/lsp.ts`; current reference pointer unchanged | `rook-core/src/lsp.rs`, controlled native initialization/failure/shutdown regressions; [behavior and verification scope](../docs/lsp-startup-concurrency.md) |
| Darwin process-group liveness excludes confirmed zombies while retaining live descendants and unknown inspections | OpenClaw native-owner liveness distinction, checked against Apple's BSD process query; independently adapted to owned process groups | `e1e4a0dffa2bdb930f8fa2ea65e425ba0fd9c354`, `src/shared/pid-alive.ts`; Apple XNU `proc_info.c` | `rook-contain/src/process.rs`, bounded native group inspection and retained-zombie/live-descendant regressions; [behavior and validation scope](../docs/macos-process-groups.md) |
| Execution-slot release and atomic readmission during ordinary retries | Pi durable scheduler's distinction between active invocations and future sleeps; independently adapted to Rook live controls and watchdogs | `482c1381a00d8d00bc81697e4a980c593db6803e`, `packages/durable/src/harness/scheduler.ts` | Daemon slot accounting, due schedule eligibility and preserved observation; [contract and verification scope](../docs/managed-retry-capacity.md) |
| Grapheme-preserving skill previews and terminal-cell table alignment | Goose CLI skill listing, independently adapted without its preliminary scalar truncation | `34a222e3f2b95d8b4a43482b53c2cc957ecce26d`, `crates/goose-cli/src/commands/skills.rs` | Shared CLI preview for installed/offered/chat skills; whole graphemes, cell budgets and whitespace folding; [verification scope](../docs/research/skill-unicode-20261021.md) |
| Explicit native browser dialog responses | Hermes response-only dialog workflow; independently adapted through Rook's existing Playwright MCP context and policy | `22063fc099ec9ad8357d7f8f6e6248a0400680d3`, `tools/browser_dialog_tool.py` and supervisor dialogs | `browser` dialog action, fresh response contexts, bounded prompt text and capability admission; [verification scope](../docs/research/browser-dialogs-20261021.md) |
| Explicit human-blocker checkpoints and classifier-only recovery | Pi committed task states and parked-task recovery, independently adapted to a model-callable Rook root-stage checkpoint | `482c1381a00d8d00bc81697e4a980c593db6803e`, durable types/scheduler/ownership tests | `block_work`, atomic blocked-state/result receipts, same-transcript explicit resume and bounded classifier retries; [contract and verification scope](../docs/managed-blockers.md) |
| Durable deferred continuation of a managed stage | Pi sleeping checkpoint and due-pass scheduling; independently adapted to Rook execution receipts and stage ownership | `f75b324`, `ec1be23`, `00bf719`, frozen `482c1381a00d` | Atomic result/execution/wait transaction, same-session scheduling and CLI/API/shared chat visibility; [behavior and checks](../docs/deferred-work.md). See the [published 0.20.0 verification](../docs/releases/0.20.0.md). |
| Session-specific tool availability and absence reasons | OpenClaw capability inspection, independently adapted to the installed request catalog | `f427a05291`, `6913563f69d9` snapshot | `agent/capabilities.rs`, exact MCP direct/deferred names and source-bound pages; [contracts](../docs/reference-followup-20261018.md) |
| Committed-compaction and explicit-deletion observers | Hermes lifecycle hook commit seams and callback isolation | `35948f22a`, `ed9fb3cf5`, `a31975222`, `ee3ce9a4d`, `627ce0355` | `hooks.rs`, compaction commit, atomic deletion claim, CLI/daemon/browser deletion; [contracts](../docs/reference-followup-20261018.md) |
| Bounded skill discovery and resource enumeration | OpenCode bounded discovery; Rook retains its flat/versioned layouts | `49e9786b`, `da9d436c36e0` snapshot | `rook-skills/src/index.rs`, prioritized admission and explicit limit errors |
| Persistent interrupted-stage recovery guard | Pi durable crash-loop guard; independently implemented for Rook managed stages | `a30c2a8`, `440a5fc`, `482c1381a00d` snapshot | `work/managed.rs`, optional JSON run state, generation-safe explicit resume, CLI/API/shared frontend blocked reasons |
| Opt-in live MCP catalogs at safe request boundaries | Codex live catalog notifications | `0df4aa67781ae45a3c97befa4db48b734afe46d9`, October 18 review | `rook-mcp` clocks/cache/listeners, ToolBox and agent refresh, Apps and frontend status; [contracts](../docs/mcp-catalog-refresh.md) |
| Atomic durable model/effort pairs | Hermes combined busy-session settings | `b9a86d07e74e`, R17 pinned source review | `rook-core/src/model_selection.rs`, root admission and CLI/API/TUI/browser; [delivery](../docs/reference-r17-adoption.md) |
| Drain before daemon replacement while preserving pending human input | Hermes reachable drain plan | `da76391fdc7f`, R17 pinned source review | Shared `drain` state, daemon fence/controller and operator frontends; [delivery](../docs/reference-r17-adoption.md) |
| Independent compaction cancellation/deadlines | OpenClaw bounded summary phase, Hermes cancellation | `d942bc5b1fb3`, R17 pinned source review | `rook-core/src/agent/compaction.rs`, retained source markers and cancellation checks |
| Purpose-specific fallback chains | OpenClaw separate auxiliary failover | `6861671cda97`, R17 pinned source review | `rook-core/src/models.rs`, independent main/compaction/errand providers and typed settings |
| Typed redacted delegated results with saved-source receipts | Hermes delegated result contracts | `9ed387ce2301`, R17 pinned source review | `rook-core/src/delegated_results.rs`, child admission/validation, CLI/API/TUI/browser |
| Explicit copy of the last saved assistant answer | OpenCode answer copy action | `b0d762154c31`, R17 pinned source review | `rook-core/src/last_answer.rs`, frontend clipboard helpers and saved-answer API |
| Configured reasoning capabilities with provenance and actual wire mapping | OpenCode reasoning declarations | `d889cb20447f`, R17 pinned source review | `rook-llm/src/reasoning.rs`, model catalog/config/doctor and native API adapters |
| Bounded recovery of malformed Gemini generations without replaying partial output | OpenCode explicit malformed-finish failure; independently implemented shared retry/attempt handling | `180fd9d622c6855ef6ea36fd81314de6406af054`, October 18 review | `rook-llm/src/{google,retry,attempt}.rs`, HTTP and actual-engine regressions; [cycle evidence](../docs/reference-cycle-20261018.md) |
| Durable session model selection with queued/effective status and idempotent retained receipts | Hermes deferred busy-session picks and mutation receipts; independently implemented transactional KV/CAS and root-boundary application | Hermes `34e8635cb9cf`; incoming `51357f428393`, `4dcad0e701a9`, route binding `c473d338dc33` | `rook-core/src/model_selection.rs`, store transaction, ordinary CLI/REPL/TUI/API/browser model controls; [contracts and checks](../docs/reference-r16-adoption.md) |
| Cross-session attention inbox with current-owner counts and parent/child navigation | OpenResearch branch waiting indicators; shared bounded projection, no saved answer authority | OpenResearch `8fc90cf355cd`; incoming `0165a286d81a` | `rook-core/src/attention.rs`, daemon live registry and CLI/REPL/TUI/browser |
| Optional scheduler, admission and blocking-work observations | OpenClaw bounded synchronous-stall observations; adapted to Tokio with an independent coalescing probe | OpenClaw `51042e8c1a27`; incoming `8e234e5a43b3` | `rook-core/src/runtime_diagnostics.rs`, daemon boundary instrumentation and existing diagnostics views |
| Share-export profiles, bounded preview and omission manifest | OpenCode explicit sanitized export policy; independently implemented shared core rendering | OpenCode `50d4280dbdb2`; incoming `706a688994c2` | `rook-core/src/conversation_export.rs`, CLI/TUI/API and browser prepared-artifact preview/download |
| Configured-model compaction overrides | Pi durable harness field-wise model policy, adapted to Rook provider source and dynamic window bounds | Pi `0fbdbd3f8ab1`, `packages/durable/src/harness/compaction.ts`; aggregate reviewed range | `rook-core/src/compaction_policy.rs`, agent budgets, routing, overflow recovery and context inspection |
| Recipe equipment requirements and inherited intersections | Goose caller-restricted recipe extensions; independently implemented preflight and dispatch enforcement | Goose `ea4ad800d12c`; incoming `21d873eec92a` | `rook-core/src/recipes.rs`, ordinary child execution and scoped MCP catalog helpers |
| Opt-in terminal lifecycle and waiting states | Goose OSC 7501 status idea; literal frames and current root/input events | Goose `ea4ad800d12c`; incoming `5eca486214c8` | `rook-cli/src/notify.rs`, terminal CLI/chat/TUI inputs and root outcomes |
| Chunked source-certified SSH file transfer with staged publication | Codex streaming filesystem idea; adapted to Rook owned resources, bounded framing and recovery | Codex `6ae8b8aa7c60`; incoming `a45b8ccb016f` | `rook-tools/src/environments/{sync,transport,ssh}.rs`, embedded worker and filesystem failure probes; live SSH verification limit in [adoption record](../docs/reference-r16-adoption.md) |
| Practical workflow skills: GitHub, native browser QA, skill authoring; optional XLSX, DOCX, PPTX, PDF, diagrams, source-cited actions and experiment reporting | OpenClaw GitHub/skill-creator/diagram-maker; Hermes dogfood, office and document-action-items; OpenResearch results/figures. Independently written self-contained Rook instructions and executable recipes, not copied upstream helpers | OpenClaw `4ba08fadfd`; Hermes `525dbcad8d`; OpenResearch `c28897716b`; pinned local `skills/` and `agent-skills/` sources | `skills/{github-workflow,browser-qa,skill-authoring}` and `optional-skills/`; existing discovery/install/load path; [collection and dependencies](../optional-skills/README.md) |
| Additional operator workflows from observed local tasks: cache cleanup, model API setup and long-document translation | Rook user's concrete cleanup, Z.ai setup and LPIC translation scenarios; independent workflows, no automatic prompt translation or model downloads | Session requirements, October 15, 2026 | `optional-skills/{workspace-cleanup,provider-setup,document-translation}` |
| SSH-native file authority with direct remote reads/edits/search/list/foreground execution, session-owned preimages, exact-source undo and no ambiguous replay | Hermes SSH environment selection and remote file-access ideas; independently extended with Rook session receipts | Hermes `525dbcad8d7`, `tools/environments/ssh.py`; selected snapshot above | `rook-tools/src/environments/native.rs`, `native_worker.py`, `native/receipts.rs`, ordinary engine and explicit session environment controls; [configuration and limits](../docs/ssh-native-workspaces.md) |
| Opt-in domain admission with attributable allow/deny decisions and mandatory OS egress containment | Codex network-policy audit and authority split; independently implemented bounded HTTP/CONNECT broker with Seatbelt and explicit unsupported behavior | Codex `bb64b894fd`, `codex-rs/network-proxy/src/network_policy.rs`; primary sandbox-runtime OS/profile comparison linked in guide | `rook-tools/src/network.rs`, `isolate.rs`, managed foreground launcher and durable `rook:network-policy:v1` tool-call notes; [supported scope and checks](../docs/domain-network-policy.md) |
| Explicit MCP resource/template discovery and source-addressed text/image reads, resource-only connections, bounded continuation and ordinary external-call policy | OpenCode resource tools and Codex resource client; independently implemented with Rook transports and shared equipment | OpenCode `37df62f4a1`, `packages/core/src/tool/plugin/mcp-resource.ts`; Codex `bb64b894fd`, `codex-rs/codex-mcp/src/resource_client.rs` | `rook-mcp/src/resources.rs`, `rook-tools/src/mcp/resources.rs`, shared connection/equipment and status views; native transport, engine, frontend and complete integrated gate pass; evidence in [adoption tracker](../docs/reference-functional-adoption.md) |
| Named frozen subrecipes with sequential/parallel child contexts, bounded output handoff and source-pinned stage receipts | Goose subrecipe and parallel composition ideas; independently implemented with existing Rook child execution and ordinary journals | Goose `50666ae0b9a51e260b52b7efbab2e4e020346e94`, recipe subrecipes and parallel tutorial | `rook-core/src/composite_recipes/`, ordinary agent/recipe path, CLI/API/TUI/browser; [composite guide](../docs/composite-recipes.md) |
| Persistent Telegram chat/topic routing, authorized human inputs and live approval callbacks, owned polling and reviewed uncertain sends | OpenClaw session-routing and Hermes Telegram callback/timeout ideas; independently implemented with Rook ordinary chats and transactional bounded receipts | OpenClaw `bcd05342c0c1831498648f3fee28f2c5a553b60a`; Hermes `f364c19775617acb6c16140b790cda9fb05e1906`, `plugins/platforms/telegram/adapter.py`; Bot API protocol docs | `rook-core/src/telegram/`, daemon chat bridge, CLI/API/TUI/browser; [Telegram guide](../docs/telegram.md) |
| Authenticated inbound JSON events with durable source/deduplication receipts, fixed operator tasks and ordinary work dispatch | Hermes webhook authentication, replay-window, payload-cap and delivery ideas; independently implemented with Rook store transactions, source envelopes and managed work | Pinned local `hermes/gateway/platforms/webhook.py` | `rook-core/src/inbound/`, `rookd/src/inbound.rs`, CLI/chat/TUI/browser; [event guide](../docs/inbound-events.md) |
| Trusted execution profiles with retained container/SSH ownership, bounded workspace transfer and foreground/background transports, explicit orphan stop/recovery/release | Hermes terminal-environment selection idea; independently implemented using Rook command policy, journals, jobs and conflict-checked state | Pinned local `hermes/tools/environments/`; native Docker/OpenSSH evidence and contingent LAN check in the adoption tracker | `rook-tools/src/environments/`, `rook-core/src/environments.rs`, CLI/API/TUI/browser; [execution guide](../docs/execution-environments.md) |
| Evidence-bound post-task memory/skill proposals with explicit review, revision lineage and conflict-checked inverses | Hermes background review and consolidation ideas; independently implemented with Rook turn results and versioned knowledge | Pinned `hermes/agent/background_review.py`; draft integration evidence in the adoption tracker | `rook-core/src/learning/`, shared CLI/API/TUI/browser; [learning guide](../docs/learning.md) |
| Source-addressed experiment trees with fixed evaluation contracts, frozen measured nodes, sibling comparisons and explicit winner selection | OpenResearch experiment-tree workflow; independently implemented using Rook sessions, bounded content snapshots and ordinary command journals | Pinned local `openresearch/agent-skills/orx-experiment-tree/SKILL.md` | `rook-core/src/experiments.rs`, CLI/API/TUI/browser; [experiment guide](../docs/experiments.md) |
| Optional shell preimages and selected conflict-checked restore, including foreground cancellation, background ownership and per-file recovery receipts | OpenCode snapshot/restoration idea; independently implemented with Rook content objects and capability filesystem operations | Pinned local `opencode/packages/opencode/src/snapshot/index.ts`; exact scope in [adoption tracker](../docs/reference-functional-adoption.md) | `rook-core/src/shell_undo.rs`, ordinary dispatch, CLI/API/TUI/browser; [shell undo guide](../docs/shell-undo.md) |
| Optional browser navigation, snapshots, actions and retained screenshots with conversation-owned contexts | OpenClaw browser interaction ideas; pinned Apache-2.0 Playwright MCP dependency, independently implemented adaptor | OpenClaw `bcd05342c0c1831498648f3fee28f2c5a553b60a`, browser agent-tools; `@playwright/mcp@0.0.83` | `rook-core/src/browser.rs`, ordinary tool engine and result views, bounded MCP process cleanup; [browser guide](../docs/browser.md) |
| Model-visible conversation recall with workspace scope, anchored reading and lineage deduplication | Hermes `tools/session_search_tool.py`; independently bounded using Rook's existing transcript reader and source-data envelopes | `f364c19775617acb6c16140b790cda9fb05e1906` | `rook-core/src/session_recall.rs`, `session_recall`, CLI/API/TUI/browser; [delivery scope and LAN receipts](../docs/reference-functional-adoption.md) |
| Daemon-owned inactivity observations, capacity queues, real foreground/background output, standalone managed owners and generation-scoped persistence | Hermes `gateway/run_watchers.py`; independent watchdog using typed progress and live input channels | `f364c19775617acb6c16140b790cda9fb05e1906` | `rook-core/src/activity.rs`, `rookd/src/chat/activity.rs`, Activity transport and diagnostics; [remaining scope](../docs/reference-functional-adoption.md) |
| Bounded paged ACP list/resume, complete root conversation load, session-owned close and scoped mode/config selections and canonical workspace/requested MCP readiness; trusted named external ACP subprocess errands now have native write/permission/progress/cancellation and recovery paths; bounded raw reads and native terminal lifecycle are implemented; Rook-to-Rook, CLI/API/restart, live TUI and browser checks pass; final combined gate remains pending | ACP session lifecycle and capability specifications | `c849ac2f0c3e4a9f69fdd76a1bdbc659e3f5979d` | `rook-acp/src/sessions.rs`, session-owned runtime equipment, cancellation/terminal cleanup, initialize capabilities and native editor/process checks; [editor contract](../docs/acp.md) |
| Named terminal actions and bounded prompt undo | Pi keybinding registry and editor undo; independently implemented shared config/help/dispatch and byte-bounded edit deltas | `ee602414c703be8da722ec56de7f2399e62581ac`, `packages/coding-agent/docs/keybindings.md` and editor sources in the [review](../docs/research/pi-reference-review-20260930.md) | `rook-core/src/keybindings.rs`, `rook-cli/src/tui/draft.rs`, action palette and [configuration guide](../docs/tui-keybindings.md) |
| Bounded live delivery and snapshot recovery | Pi durable observation queues prompted the audit; independently implemented byte/event admission through socket and terminal processing, bounded replay, atomic joins and current pending-input recovery | `ee602414c703be8da722ec56de7f2399e62581ac`, `packages/durable/src/session/observation.ts` | `rook-core/src/delivery.rs`, `rookd/src/chat/replay.rs`, pending input state and CLI/TUI/browser snapshot handling; [adoption scope](../docs/research/pi-adoption-20260930.md) |
| Managed MCP connections and public-client OAuth onboarding | Codex MCP login work and MCP authorization/transport specifications; adapted to shared CLI/API/TUI/browser equipment, private bounded grants, PKCE and safe refresh | `c4017a87aacc7558002b7cb510025e967c1d765e`, `rmcp-client/src/perform_oauth_login.rs` and `oauth/refresh_transaction.rs`; protocol sources recorded in the [adoption audit](../docs/research/reference-adoption-20260929.md) | `rook-core/src/mcp_connections.rs`, `mcp_auth`, daemon OAuth API, TUI/browser consent and per-request reflected-credential protection |
| Dedicated transcript navigation independent of the composer | Codex transcript overlay; adapted to durable paged events, bounded literal search, jump and attributed quotes across front ends | `c4017a87aacc7558002b7cb510025e967c1d765e` (`tui/src/pager_overlay.rs`) | `rook-core/src/transcript.rs`, store range/tail reads, session history API/CLI, TUI Ctrl+F and browser history panel |
| Bounded MCP advertisements with discoverable, callable overflow | Codex external-tool exposure budgets, adapted to a stable catalog with full schemas and paged discovery | `c4017a87aacc7558002b7cb510025e967c1d765e` (`core/src/mcp_tool_exposure.rs`) | `rook-tools/src/mcp/catalog.rs`, `[mcp_catalog]`, shared agent equipment and normal target approvals/hooks |
| Bounded local model metadata cache with explicit offline fallback and observation provenance | Goose live metadata/catalog fallback work, adapted to endpoint-owned observations; no global catalog requests or credential helpers offline | `4dea9b483efbd2541d43500b8ed3c044c65e6d2f` | `rook-core/src/model_catalog.rs`, `models --offline/--refresh/--json --metadata`, private atomic filesystem writes and bounded eviction |
| Bounded endpoint metadata and explicit unknown capabilities | Goose live model metadata work; adapted to endpoint-owned API fields with configurable response bytes, count and total timeout, authenticated LM Studio/Ollama native metadata with active versus maximum context and explicit metadata API selection | `4dea9b483efbd2541d43500b8ed3c044c65e6d2f` | `rook-llm/src/catalog.rs`, `openai/native.rs`, three provider adapters, `[model_catalog]`, CLI JSON model listings |
| Separate requested thinking effort from the parameter actually sent, including retry refusal and fallback routes | Goose model metadata and thinking capability work prompted the audit; Rook reports accepted request parameters across front ends, with bounded discovery and offline caching implemented separately | `4dea9b483efbd2541d43500b8ed3c044c65e6d2f`, `07396897cda7ec916ce793b6f1c829750d363ab0` | `rook-llm/src/effort.rs`, model-specific provider mappings (current API docs), retry reporting, `ModelRequest` events and front ends |
| Explicit local diagnostic export with selected metadata, bounded log tails and credential/path redaction | Cline desktop diagnostics export; adapted to CLI/TUI/browser with private payloads excluded by default, optional logs and measured execution durations | `104f3dc8a4461682a5a123ece3c6d45725914cbf` | `rook-core/src/diagnostics.rs`, agent request/dispatch timers, session diagnostics API and front ends |
| MCP images with every batched tool reply before synthetic image messages | Goose tool image ordering fix; adapted with native Anthropic tool images, bounded admission and atomic durable companions | `6d5eba9b14f5fade13e29d43eab2ea9329f1a3a6` | `rook-llm/src/images.rs`, provider encoders, `rook-tools/src/mcp.rs`, `rook-core/src/tool_images.rs`, `read_result` |
| Current context usage distinct from cumulative spend, across ACP, TUI and browser | ACP v1 `usage_update` schema and prompt lifecycle; includes decreases after compaction, omits unknown cost | `c849ac2f0c3e4a9f69fdd76a1bdbc659e3f5979d` | `Progress::Context`, `ChatEvent::Context`, `rook-acp/src/protocol.rs`, TUI footer and browser settings |
| Offline config checks shared with runtime model resolution, also used before saving an interactive draft | Hermes shared validation/resolver idea; adapted without executing credential helpers | `361dc5cf69fb9b2677e8b2c1e1ac95a92e40cfd1` | `rook-core/src/config/validate.rs`, `models::checked_address`, `rook config check --offline`; compaction limits share runtime bounds |
| Inline images and embedded source context across front ends, provider dialects and durable replay | ACP `docs/protocol/v1/content.mdx`; bounded inline data, source trust and explicit compaction notices | `c849ac2f0c3e4a9f69fdd76a1bdbc659e3f5979d` | `rook-core/src/attachments.rs`, `Message.images`, CLI/TUI/browser/ACP; OpenAI, Anthropic and Google wire formats |
| Explicit parameterized run recipes, selected skill/model, bounded settings and output contract | Goose `documentation/docs/guides/recipes/recipe-reference.md`; adapted as local TOML with single-pass substitution, existing skills and no permission widening | `50666ae0b9a51e260b52b7efbab2e4e020346e94` | `rook-core/src/recipes.rs`, `TurnOptions.recipe`, `run --recipe`, `/recipe`, browser controls |
| Durable execution ownership, interrupted-operation receipts and conservative recovery | OpenClaw `src/cron/service/run-recovery.ts`, exact receipt identity and stale-owner reconciliation; adapted to Rook's single writer and arbitrary tool effects, with no automatic replay | `bcd05342c0c1831498648f3fee28f2c5a553b60a` | `rook-core/src/execution.rs`, `work.rs`, CLI/API/TUI recovery inspection |
| Optional worktrees for delegated alternatives | OpenResearch `325eb509dc8e4ca7074568cf0ae1f0f98704eac0`, `src/local/git.rs`, `src/local/experiments.rs`; OpenCode `95daf90670b7c039c436c85537da5fbfe2205b41`, `packages/opencode/src/worktree/index.ts` — opt-in detached trees, retained for review; require clean HEAD and bounded count, keep merging explicit | local pinned source | `rook-core/src/worktrees.rs`, `delegate.isolation`, `worktree` |
| Pruning old tool results with recoverable originals | OpenCode `95daf90670b7c039c436c85537da5fbfe2205b41`, `packages/opencode/src/session/compaction.ts` — protect recent results and prune only when savings justify changing the cached prefix; retain source data, persist a watermark and offer paged retrieval rather than clearing output permanently | local pinned source | `rook-core/src/results.rs`, `read_result`, `[agent] prune_tool_results_*`; streaming redacted command spills in `rook-tools/src/exec.rs` |

| Session rewind that restores files as well as conversation | codex `/rewind` ([#11626](https://github.com/openai/codex/issues/11626)), `/undo` ([#9203](https://github.com/openai/codex/issues/9203)) | issues, not source | `Rook::rewind`, `rook session rewind` |
| Context-usage visibility | opencode `/context` ([#6152](https://github.com/anomalyco/opencode/issues/6152)) | issues, not source | `Rook::context_usage`, `rook session context` |
| Lazy tool/skill schemas | hermes ([#6839](https://github.com/NousResearch/hermes-agent/issues/6839)) | issues, not source | `ToolBox::stubs`, `SkillCard`, `load_skill` |
| `SKILL.md` format | Agent Skills specification | spec | `rook-skills` |
| Budgeted, content-addressed checkpoints | opencode's `git add .` failure ([#3176](https://github.com/anomalyco/opencode/issues/3176)) | issues, not source | `FileSet::capture`, `CaptureLimits` |
| Summarised compaction with a fallback ladder | goose `goose-context-management/src/summarize.rs` — took the structured summary and the "must not fail when needed most" framing, left the template engine | source | `AgentLoop::compact`, `Rook::last_compaction` |
| Three-way approval with per-command rules | goose `permission_inspector.rs` (AlwaysAllow/AskBefore/NeverAllow, defaults to asking) and its regex allow/ask/deny request; codex `approval_policy` | source | `rook-tools/src/policy.rs`, [ADR-0009](../docs/adr/0009-ask-before-acting.md) |
| Approval scope outliving a single turn | codex `a57b398` *require approval for input to escalated terminals* — the fix does not apply (no persistent terminals here), but its subject, approval scope across turns, exposed the opposite defect in ours | source, via `refs advance` | `agent::policy_for`, [ADR-0009](../docs/adr/0009-ask-before-acting.md) |
| A budget on advertised tool schemas | hermes `3fd70ad1` cutting one tool from 924 to 518 tokens a call — ours are already lean, so the value was the lesson that schemas drift unmeasured | source, via `refs advance` | `the_advertised_tool_schemas_stay_within_a_budget` |
| Planning without a checklist tool | goose [#11172](https://github.com/aaif-goose/goose/issues/11172) — a benchmarked A/B showing the tool is not the active ingredient; adopted its V2 variant and skipped the tool every reference ships | issues, not source | [ADR-0010](../docs/adr/0010-no-todo-tool.md) |
| Code intelligence from a language server | codex [#8745](https://github.com/openai/codex/issues/8745) *LSP integration (auto-detect + auto-install)* (564 reactions) — took detection, left installation | issues, not source | `rook-lsp`, `rook-core/src/lsp.rs`, `rook lsp` |
| An aside that does not clutter the conversation | opencode [#16992](https://github.com/anomalyco/opencode/issues/16992) *add /btw command* (376 reactions), asking for what Claude Code shipped | issues, not source | `AgentLoop::aside`, `/btw` |
| Discovering models from the endpoint | opencode [#6231](https://github.com/anomalyco/opencode/issues/6231) *Auto-discover models from OpenAI-compatible provider endpoints* (234 reactions) | issues, not source | `Provider::models`, `rook models`, `rook doctor` |
| OpenAI Responses transport and durable replay | OpenAI Responses migration/reasoning/streaming guides; Codex `codex-rs/codex-api/src/sse/responses.rs` at `c4017a87aacc7558002b7cb510025e967c1d765e`, response events and cache usage fields | primary docs and source | `rook-llm/src/openai/responses.rs`, `rook-core/src/provider_history.rs`; local HTTP reopen/fork/compaction checks |
| MCP over streamable HTTP | codex `rmcp-client/src/bin/test_streamable_http_server.rs` — confirmed the `mcp-session-id` header and that a POST may be answered as JSON or as an event stream | source | `rook-mcp/src/http.rs` |
| Bounded scanning of a stream with no separator | goose 8a1b836 "bound HTML comment scanning" — the same shape (rescan-from-the-start over unbounded input) was in our SSE parser | source, via `refs advance` | `rook-llm/src/openai.rs` |
| Bounded parallel sub-agents | codex `max_concurrent_threads_per_session` — took the per-session cap, kept delegation synchronous rather than adopting spawn/wait | source | `AgentLoop::delegate` |
| Hooks at points in a turn | codex `codex-rs/hooks/schema/generated` — took the allow/ask/deny decision and added-context ideas, left twelve events and a schema each for five events and one reply shape | source | `rook-core/src/hooks.rs` |
| Speaking ACP to editors | `references/acp` schema v1 — read the JSON schema for exact field names and enum values rather than the prose | source | `rook-acp`, `rook acp` |
| Delegating a sub-task to a fresh context | codex `codex_delegate.rs`, `session/multi_agents.rs` — took the `fork_turns` idea (how much parent context a child inherits), left the async spawn/wait protocol | source | `AgentLoop::delegate`, `rook session ls` |
| Asking the user structured questions | hermes `7d6c6ae4` *clarify: schema diet + single questions[] interface (880 → 335 tok/call)* — took the one-questions[]-shape and the rule that options must never be written into the question text, and cut further: no per-question id, and the answer's own text is the "Other" row | source, via `refs advance` | `rook-tools/src/ask.rs`, `AgentLoop::ask_via` |
| A workspace boundary that a symlink cannot cross | codex `2926014` *make filesystem policy matching URI-native* — their case was encoded and case-variant paths, ours was a symlink out of the workspace that lexical containment could not see | source, via `refs advance` | `ToolContext::resolve`, `through_symlinks`, `sandbox.allow_outside_workspace` |
| Widening a fact's scope instead of keeping the first | hermes `3b672a68` *delete-path drops every scope of a removed id* — the fix does not apply (identity here is the text, not an id per scope), but its subject exposed the same hazard in ours | source, via `refs advance` | `MemoryBook::learn`, `Scope::within` |
| Editing a record without undoing what landed beside it | codex `0b45b17` *preserve permissions when updating session metadata* — naming a session read it, changed the title and wrote it back, putting the turn's own event counters back to the stale read | source, via `refs advance` | `Store::update_session`, `Rook::name_session_from` |
| Reading a reply whose text arrives as parts | hermes `23bae43cf` *normalize list-shaped streaming content deltas* — one field typed as a string made the frame unparseable, and an unparseable frame is skipped, so the text vanished without a word | source, via `refs advance` | `rook-llm/src/openai.rs`, `Text` |
| A layering that fails the build instead of describing itself | goose `a9060fd` *stop enumerating crates in AGENTS.md* — the opposite conclusion: the list here is a rule, so what it needed was enforcement, not deletion. It found the table already drifted | source, via `refs advance` | `crates/rook-core/tests/layering.rs` |
| Measuring context by what the provider counted | hermes `d3a1c4651` *context size anchors on provider-reported usage* — ours estimated the messages and not the tool schemas, so the budget was short by the size of the tool list on every request | source, via `refs advance` | `measured`, `AgentLoop::run_with` |
| Naming the shell the model actually has | codex `5ed294d` *match Windows shell guidance to the executor platform* — the environment block named the OS and not the shell, and `;` chaining sent to `cmd.exe` fails as silently as GNU flags sent to BSD | source, via `refs advance` | `AgentLoop::system_prompt`, `rook_core::SHELL` |
| Telling the model what day it is | codex `430d26b` *classify clock tools as built-in control tools* — taken as a fact beside the prompt rather than a tool, since a date needs no round trip and must not sit in a prefix that is supposed to cache | source, via `refs advance` | `AgentLoop::request_messages`, `rook_store::today` |
| Resuming a session where it belongs | codex `f5636bb` *restore thread cwd from owned settings snapshots* — ours took whatever directory the command was run from, so the conversation was one project's and the edits another's | source, via `refs advance` | `Rook::following`, `rook run --session`, `rook chat --resume` |
| A tool name a model will accept | codex `94cbbdd` *support package-style MCP server names* — theirs widens what a server may be called; ours already took such a name and sanitised it, but a namespaced name over sixty-four characters makes the provider reject every request | source, via `refs advance` | `mcp::namespaced` |
| A sub-task that did not finish, said as such | hermes' five delegation commits — theirs reported a failed child as completed; ours reported an unfinished one in the same shape as a finished one | source, via `refs advance` | `AgentLoop::delegate`, `finished` |
| Knowing a conversation was paused, not continuous | openclaw's per-message timestamps — theirs stamps every line, ours marks a gap of an hour or more, which is the part that changes an answer | source, via `refs advance` | `AgentLoop::history`, `gap_before` |
| Choosing how long a cached prefix lives | goose `fb15d4e` *configurable Anthropic prompt-cache TTL* — ours wrote the five-minute default, so a pause longer than that paid to reprocess the whole prefix | source, via `refs advance` | `[agent] prompt_cache_ttl`, `CacheTtl` |
| A rollback whose undo point is real | hermes `1315e65a5`, `154fd10af` *failed rollback keeps the skill and the snapshots* / *name the preserved snapshot path* — ours captured first and discarded the result, then claimed undoability either way | source, via `refs advance` | `Rook::rollback_skill`, `Rollback::undo` |
| The effort the user asked for reaching the wire | hermes `b954547e7` *hand-rolled effort map inverted the ladder* — theirs was inverted, ours was absent: the OpenAI dialect sent no `reasoning_effort` at all | source, via `refs advance` | `rook-llm/src/openai.rs`, `crates/rook-llm/tests/openai.rs` |
| Waiting out a provider that said "later" | codex `a73bf25` *decouple HTTP retry backoff from overload integration testing* — theirs refines a retry; here there was none at all, and a 429 ended a turn that had run for minutes | source, via `refs advance` | `rook-llm/src/retry.rs`, `from_spec_with` |
| A limit that says what to do instead of only what it took | hermes `585723126` *limits line teaches spillover instead of a bare 50KB cap* — the mechanism does not fit a capture that never holds the middle, the lesson does | source, via `refs advance` | `elide_middle` |
| A sub-agent's budget being its parent's, not its own | codex `4761851` *account subagent token usage toward root goals* — ours already charged the tokens; what it did not bound was the step budget the model writes into the call, or how many sub-agents one turn may start | source, via `refs advance` | `AgentLoop::delegate`, `agent.max_subagents_per_turn` |
| Auxiliary work billed at the turn's thinking budget | hermes `213ae08e7` *guarded fast summary lane* — they routed summarisation to a cheaper lane; here it was one request that had never been given an effort at all | source, via `refs advance` | `AgentLoop::ask_for_summary` |
| Keeping what a restore is about to overwrite | cline `89c2efa` *refuse checkpoint workspace restore when HEAD moved past the checkpoint* — they refuse where a store that cannot keep the current state has no better option; ours can keep it, so a rewind became reversible instead of merely safe | source, via `refs advance` | `Rook::rewind`, `Rewind::files_kept` |
| Reporting a search hit inside a captured file | codex `57e2edc` *encrypt sensitive history and notes tool arguments* — encryption does not fit a store whose point is that it is readable, but the question behind it exposed a search that scanned files and could not report them | source, via `refs advance` | `Rook::captured_as`, `Hit::file` |
| Summarising only what the model was shown | hermes `1341dfbd` *exclude operational notifications from the tail anchor* — the same mismatch: their notifications, our checkpoint manifests and asides | source, via `refs advance` | `AgentLoop::summarise_span`, `replayed` |
| A deny list anchored to command position | hermes *anchor the mkfs hardline pattern to command position* — the same half-anchoring, and the same reasoning: an unoverridable rule that fires on a mention takes a harmless command away for good | source, via `refs advance` | `config::COMMAND`, `deny_list.rs` |
| Durable memory with provenance and history | hermes ([#12238](https://github.com/NousResearch/hermes-agent/issues/12238)); read `hermes/tools/memory_tool.py` and `goose/crates/goose-mcp/src/memory` | source | `rook-core/src/memory.rs`, `rook memory` |
| Bounded logging and retention | codex SQLite growth ([#28224](https://github.com/openai/codex/issues/28224), [#17320](https://github.com/openai/codex/issues/17320)) | issues, not source | `RetentionPolicy`, `TelemetryConfig` |
| Not sending a request to the next desk out through a VPN | openclaw fixed it three times, each time wider — `bypass the managed proxy for configured local embedding origins`, `bypass inherited proxy environment for local Gateway control-plane WebSockets to localhost as well as loopback IPs`, `force direct loopback agent paths … when proxy env vars are set` — ours honoured `http_proxy` for every address, so an `LMSTUDIO_HOST` on the LAN came back as an empty 502 after eighty seconds and was reported as unreachable | source, via `refs advance` | `rook-llm::beside_us`, `client_for` |
| A streamed update an editor could actually read | opencode `95daf90` *restore session options and reasoning boundaries* — theirs tagged thought chunks with the message id rather than the part id, so two thoughts merged into one; ours sent no `messageId` at all, and the envelope around it was flat where `SessionNotification` is two fields with the update nested | source, via `refs advance` | `rook-acp::protocol::update`, `agent_thought_chunk` |
| A shell in front of a command is a carrier like `env` | cline `e4f1df2` *identify shell editions and discourage redundant wrappers* — theirs reads a wrapper as waste; here `bash -c 'rm -rf /'` put the command inside a quoted argument, where a rule anchored to command position does not look, and walked past the one decision nothing can override | source, via `refs advance` | `policy::past_shell`, `carried` |
| A setting the file has and the agent does not | codex *warn about ignored configuration settings* — serde drops what it does not recognise, so `max_turn_sec` beside `max_turn_secs` is a limit raised in a file and not in the agent, with nothing anywhere saying so; the mirror of `every_config_field_is_read_somewhere` | source, via `refs advance` | `Config::ignored_in`, `Config::nearest_to`, `rook doctor` |
| A probe that never answers, and the child it leaves | hermes *kill the PATH probe child on timeout* — ours had no deadline at all: sixteen `--version` probes run before the first turn, before `/api/health` answers and in `doctor`, and `output()` waits for a child however long it takes | source, via `refs advance` | `rook-skills::env::ran_within` |

| Harness-owned final artifact and validated JSON result | codex `c4017a87aacc7558002b7cb510025e967c1d765e` `exec/src/cli.rs`; goose `50666ae0b9a51e260b52b7efbab2e4e020346e94` recipe reference, structured response | design only; independent implementation with local JSON Schema validation, bounded tools-free correction, atomic checkpointed write | `rook-core/src/output.rs`, `AgentLoop::apply_output`, CLI `--output` / `--output-schema`, shared prompt options |
| Terminal attention on completion and questions | goose `50666ae0b9a51e260b52b7efbab2e4e020346e94` `goose-cli/src/session/output.rs` | design only; Rook uses terminal-only stderr and `ROOK_NOTIFY=off`, never JSON stdout | `rook-cli/src/notify.rs`, REPL/TUI approval and completion paths |

## Triage log

**2026-10-18 (0.17.0 delivery cycle).** Advanced all ten clean
reference worktrees from their previous R17 pins to fetched configured-branch
tips; ancestry is proven for every replacement. The incoming ranges contain
3117 subjects; focused feature/lifecycle/provider triage is not an exhaustive
source audit. The [new review](../docs/research/reference-review-20261018-cycle.md)
selects MCP catalog notifications, safe Gemini malformed-generation recovery and
a family background-work overview to complement the seven R17 runtime ports.
All three additions are implemented; integrated/native checks and the delivery
audit passed. Publication is tracked in the [cycle tracker](../docs/reference-cycle-20261018.md).
The summarizer quality experiment remains inconclusive with its default unchanged.


`cargo xtask refs advance` prints what landed upstream since the pointer was last
moved; what follows is what was done with it, so a dismissal is a decision rather
than an omission.

**2026-10-16 (R16 implementation after v0.15.0).** Implemented all eight
additional candidates from the review below, independently against its ten
advanced pins. Shared-core delivery, command/config contracts, bounded failure
behavior and verification evidence are recorded in the
[October 16 adoption record](../docs/reference-r16-adoption.md). The dated review
remains historical. The native SSH endpoint was unreachable; local production
worker/transport tests do not establish a live SSH deployment result. No commit,
release, installation or restart of the user's agent is part of this pass.

**2026-10-16 (new review after v0.15.0; no runtime port).** Advanced all
ten clean reference worktrees to fetched branch tips and staged the gitlinks.
Eight previous pins are proven ancestors; Hermes/OpenClaw remain bounded by the
shallow fetch (255/200 reachable fetched commits respectively, not exhaustive
incoming ranges). Screened fetched subjects and inspected selected source/tests.
Exact old/new SHAs, per-reference dispositions and evidence are in the
[new review](../docs/research/reference-review-20261016.md). Recorded eight
additional candidates in [roadmap Next](../docs/roadmap.md#next): durable model
selection, a cross-session attention inbox, daemon delay attribution, share-export
profiles, per-model compaction policy, recipe equipment requirements, terminal
program status and streaming SSH payloads. Existing v0.15 capabilities are not
counted again. This pass changes documentation and reference pointers only;
no implementation, commit, release or local-agent restart was performed.

**2026-10-16 (authorized follow-up implementation).** All eight candidates from
that review were implemented independently against the advanced snapshots:

| what | source idea / snapshot | implementation |
|---|---|---|
| Source-bound skill refresh and staged replacement | Hermes skill-update ownership/recovery, `60f56a6b13c8` | `rook-core/{catalog,service}.rs`; explicit origin migration and retained personal-installation receipts |
| Scoped, receipt-bound bundled resource reads | Hermes `skill_view`, `60f56a6b13c8`; Pi skill resource conventions, `4954d760504c` | `rook-core/skill_resources.rs`, existing `load_skill`, CLI/API/Skills browser panel |
| Producer-scoped readable reasoning | Pi `transformMessages`, `4954d760504c`, incoming `911309429175` | Existing reasoning event labels, replay/compaction filtering; ordinary text/tool history retained |
| Auxiliary context-window admission | OpenCode `fitOutput`, `412b2b1d8563`, incoming `ae8d59f8b56c` | Actual summarizer request measured with envelope and reserved output |
| Reusable prompt/model/effort presets | Codex quick dials, `97ebf2d94d62`, incoming `dcd9e954598c` / `36803b18` | `rook-core/presets.rs`, CLI/REPL, F8 terminal picker, browser draft restoration |
| Responsive frozen-source diffs | OpenCode diff presentation, `412b2b1d8563`, incoming `0478ba64` / `09a075d9` | Existing review source extended with paged diff actions, terminal/browser split/unified views and binary hash notices |
| Browser diagnostics and viewport controls | OpenClaw browser control, `0ee67b8da382` | Existing conversation browser actions, bounded/redacted observations, unchanged approval/lifetime handling |
| Opt-in MCP Apps host | Goose app renderer/resource ownership, `0df818175bc8`; primary MCP Apps protocol 2026-01-26 | Session/generation-bound leases, explicit one-call consent, opaque sandboxed browser frames and static terminal discovery |

Detailed contracts, native probe instructions, acceptance evidence and deliberate
host limits are in the [follow-up adoption record](../docs/reference-followup-adoption.md).
The historical review below describes the state before this implementation.

**2026-10-15 (follow-up after v0.14.0).** Refreshed and advanced all ten
gitlinks again, using the configured branches and a depth of 200. Exact old/new
SHAs, bounded-history limitations, per-reference triage and unimplemented
candidates are in the [follow-up review](../docs/research/reference-review-20261015.md).
Nine previous pointers are proven ancestors; OpenClaw's incoming history exceeds
the fetched depth and was sampled, not exhaustively audited. Checked reference
worktrees before checkout and retained detached fetched snapshots. No runtime
feature was ported in this pass. Previous candidates below are historical; their
completed adoption is recorded above and in the adoption tracker. New priorities
are source-bound skill updates/resource access, reasoning replay identity and
auxiliary compaction budgeting, followed by presets, diff/browser UI improvements
and an optional MCP Apps host.

**2026-10-15 (all-reference refresh and candidate review).** User requested
another functionality review and explicitly asked to advance the pointers.
Fetched each configured branch with `--no-tags --depth=100`, checked out its
fetched tip detached, and recorded the gitlinks. All ten submodule worktrees
were clean before and after checkout. These are fetched snapshots, not claims
that every main-branch feature has shipped in an upstream release.

| Reference | Previous pointer | Reviewed pointer |
|---|---|---|
| acp | `c849ac2f0c` | `1cebe1c018` |
| cline | `cfe9cadab9` | `789f79e46d` |
| codex | `c4017a87aa` | `bb64b894fd` |
| goose | `50666ae0b9` | `dd17bf2021` |
| hermes | `f364c19775` | `525dbcad8d` |
| openclaw | `bcd05342c0` | `4ba08fadfd` |
| opencode | `95daf90670` | `37df62f4a1` |
| openhands | `de5a79b4ce` | `1c75a05d58` |
| openresearch | `325eb509dc` | `c28897716b` |
| pi | `ee602414c7` | `b06c1f2cf1` |

Reviewed recent commit subjects and selected current implementations/docs,
against Rook's current source and completed adoption trackers. Shallow history
does not establish total drift or a complete commit-by-commit audit. Upstream
agents/tests were not run, and candidates have no measured Rook quality or
performance benefit yet. CodeGraph located the reference-update implementation;
no Graphify graph exists here, so evidence was checked directly in source.

Decisions and source links are in the
[October 15 roadmap review](../docs/roadmap.md#next): prioritize correlated
diagnostics (Goose), MCP resources/templates (OpenCode/Codex), and private
in-conversation secret requests (OpenHands). Keep MCP elicitation (Codex),
PDF text/page handling (OpenClaw/Goose), and native remote file tools (Pi)
as subsequent candidates. Cache identity/effort updates (Goose/Pi) require an
A/B measurement. Domain network policy (Codex) is a larger optional project.
ACP v2 is draft: watch it, preserve v1, negotiate any experimental adapter.

OpenResearch side-chat and experiment-tree changes largely overlap existing
aside/fork/experiment capabilities; do not alter frozen experiment ancestry
just to rearrange a display. Hermes' gateway ownership changes and Cline's
worker-only plugins inform regression and process-boundary design; Rook
already has one engine and external plugin equipment. No additional gateway,
hosted service, mandatory todo tool or unmeasured Code Mode/semantic-memory/
translation optimization is proposed. No product functionality was ported in
this pass.

Pi's malformed-final-tool-JSON fix (`87f9a36`) is a useful regression reference;
Rook already parses completed argument strings with strict `serde_json::from_str`
and passes invalid input as `null` for tool rejection instead of running a
partially parsed prefix (`rook-llm/src/stream.rs`). Cline's local-model idle
timeout fix (`26cea2f`) likewise reinforces Rook's existing separation of
connection, first-token and stream-idle deadlines, rather than supplying a new
feature to copy.

**2026-08-31 (twenty-fifth pass)** — codex 12, goose 5, openhands 4, opencode 3,
acp 1. Nothing taken; one gap found and recorded rather than guessed at.

- goose `7d97fe1` *preserve thinking and redacted-thinking blocks across turns* —
  **a real gap here, and not one to close blind.** `EventKind::Reasoning` is
  logged and `context::reaches_the_model` excludes it, and within a turn the
  assistant message pushed back carries content and tool calls and no thinking at
  all. So a model that reasoned before calling a tool re-derives that reasoning
  on the next step. Whether that is merely a loss of continuity or a refused
  request is unknown, and this project of all things should not guess: nothing
  here has run against a live model, which is the first item in the README's own
  list of what is not done. Closing it means an opaque thinking block with its
  signature on `Message`,
  filled and echoed by one dialect, and a wire detail implemented against
  documentation rather than a live model is how every request breaks at once.
  `cargo xtask smoke` is what would settle it. Written down in the roadmap so it
  is a decision rather than an omission.
- codex's Guardian cluster — nine commits on preserving a review's evidence and
  the user's answers across compaction. Not applicable: a check here runs in a
  fresh session that is told the claim and nothing else, so the parent compacting
  cannot reach it.
- The rest are a native voice build recipe, a desktop proxy, a settings nav, an
  a11y shortcut alignment, deepseek stats and a registry listing.

**2026-08-31 (openclaw, first read)** — added at the user's request and read for
the first time. Nothing ported yet; one thing recorded.

- openclaw *secret egress host binding* — a secret is bound to the exact HTTPS
  hosts it may be substituted into, and an unbound one fails closed rather than
  going out in plaintext. [The roadmap's secrets entry](../docs/roadmap.md) had
  the first half of this shape already — named, never valued, substituted at the
  edge — and was open about not knowing what stops a tool from being asked to
  print one. Binding to destinations answers it: the question stops being about
  tools and becomes one about where a request is going, and only `fetch` and the
  MCP client go anywhere. Still at the concept stage, which is where the user
  asked for it to stay.
- openclaw *date and time* — **taken, in a smaller shape.** They stamp every
  inbound message with a local timestamp and an elapsed-time suffix. Here the
  replayed history read as continuous however long the gaps, so a session picked
  up a week later looked like one paused for a moment. A gap of an hour or more
  is now marked where it happened; stamping every line would pay tokens on every
  request to answer a question nobody asks except across a gap.
- The rest of their release is transports and surfaces of their own — Discord and
  Slack logins, a browser-extension CDP relay, Buzz rooms, ClickClack menus, a
  macOS app, a Control UI. The architecture it is all hung from is one gateway
  with untrusted execution behind it, which is a different shape from a local
  agent with a single-writer store.

**2026-08-31 (twenty-fourth pass)** — hermes 42, codex 3, goose 2, opencode 1.
Two taken. hermes' remaining thirty-odd are their own: group-chat transports
across gateways, Telegram polling, dashboard auth cookies, and a long run of
native-compaction leases and backoff rows, which Rook has no equivalent of
because it compacts itself.

- goose `fb15d4e` *configurable Anthropic prompt-cache TTL (5m/1h)* — **taken.**
  The cached prefix was written with the unnamed five-minute default, so a person
  who thought for six minutes paid to reprocess the whole of it. `[agent]
  prompt_cache_ttl` chooses, and the reasoning is why it is a choice rather than
  a new default: the hour costs more to write and pays off only when the
  conversation outlives five minutes, which a conversation does and a scripted
  `rook run` — one turn, never reading the cache it wrote — does not.
- hermes `1b6ea1a2c`, `ec02d5179`, `5ce8f7155`, `5a134383f`, `b4d517438` — five
  commits on one theme: *a sub-agent that failed was reported to the parent as
  completed*. Here the failure itself is reported as one, but a child that ran
  out of steps read exactly like a child that finished: the stop reason was in
  the line and nothing else distinguished it, and a parent skimming five uniform
  blocks reads them uniformly. It now says it did not finish, and why, with what
  it managed still following — that is usually most of the work.
- codex `a9519cbc` *make the update_plan tool opt-in* — nothing to take, and
  worth recording: their checklist tool is now off by default, which is the
  direction [ADR-0010](../docs/adr/0010-no-todo-tool.md) went further in on the
  strength of goose's own A/B.
- codex `b7cd519c` *mark history ingestion requests in turn metadata* — already
  separate here: what a turn puts beside the newest message is never logged, so
  the replay that rebuilds history cannot mistake it for something said.

**2026-08-31 (twenty-third pass)** — acp 2, openhands 1, all documentation: a
registry listing twice over, and a save button disabled when an edit is reverted.
Nothing to take. The pass was worth making anyway, because looking at what the
research notes claim about Rook found three claims that had gone stale — ACP, MCP
and Agent Plugins were still listed there as *planned*.

**2026-08-30 (twenty-second pass)** — codex 4, hermes 26, openhands 2, acp 1.
One taken, and it was their new feature meeting our old bug.

- codex `94cbbdd` *support package-style MCP server names* — **their feature is
  our bug.** They widened what a server may be called to
  `npm:@modelcontextprotocol/server-sequential.thinking`; here such a name was
  already accepted and already sanitised into the tool namespace, but nothing
  capped the length. Models take sixty-four characters, and a name past it is not
  one tool refused — the provider rejects the whole request, so every turn fails
  for as long as the tool list carries it. The server half now gives way, since
  the tool half is what tells two apart, and what is cut is replaced by a digest
  of the whole name so two long servers do not become one.
- codex `cefa060` *approve the first Node REPL execution without a Guardian
  wait* — dismissed; there is no persistent REPL here, and an approval that
  skipped the gate on a first call is what [ADR-0009](../docs/adr/0009-ask-before-acting.md)
  refuses.
- codex `88f7765`, `da23e13`, openhands' two and acp's one — test working
  directories, JediTerm rendering, a clipped menu, a CI heading, and a registry
  list.
- hermes' twenty-six are almost all one thing: negotiating *native* compaction
  with a provider, and carrying that capability across model switches, resumes
  and proxies. Rook compacts itself, so there is nothing to negotiate. Two of
  them are worth naming because they confirm ports already made:
  `be9270378` *keep tool-schema tokens in the unanchored fallback estimate* is
  the defect `measured` was written for, and `4f2254350` *exactly one auxiliary
  request per attempt* is what `worth_compacting` already enforces. And
  `ef71f2cad` *deny by default on unattended platforms* is what `Unattended` has
  always done.

**2026-08-30 (twenty-first pass)** — hermes 124 commits, codex 4, opencode 2,
acp 1. Nothing taken, and two of the dismissals took reading our own code to be
sure of.

- hermes `6b290b81d` *reduce false positives in exfil_curl/exfil_wget patterns*
  and `21e52c1fd`, its sibling — **the lesson is already the rule here.** Theirs
  is a threat scanner matching env-var names anywhere in a command, so
  `$TRILLIUM_ETAPI_URL` tripped a rule meant for `$API_KEY`; the fix anchors the
  match. Rook has no such scanner and does not claim one — the deny list is
  pattern matching over what a call would do, and `COMMAND` already anchors every
  shipped rule at command position for exactly this reason, so `grep -r mkfs
  docs/` is not refused for saying the word.
- hermes `7e95b67ad` *revision pinning, canonicalization, case-fold guards* and
  `86dda3cd3` *fetch explicitly linked same-directory siblings on install* —
  dismissed after checking ours for the same family. `write_skill` takes file
  names from the model, and `safe_relative` refuses anything that is not a
  sequence of normal components, so `../` cannot write outside the skill's
  directory. `catalog::install` proves the name can be a directory before the
  `remove_dir_all` it guards, and `copy_tree` skips symlinks rather than
  following them, since `read_dir` reports a link as itself while `fs::copy`
  reads through it.
- hermes `514707ff3` *system prompt always rebuilds at the commit boundary* —
  already true and for a different reason: an `AgentLoop` is built per turn and
  `system_prompt()` is called each time, so an edited `AGENTS.md` reaches the
  next turn. Compaction rebuilds the whole request rather than the tail, which is
  the same defect they were fixing.
- codex `0a12b855a` *preserve Guardian authorization across history compaction* —
  does not apply: an approval granted for the run lives on the `Policy`, which
  compaction does not touch, and nothing here keys authorization off the
  model-visible conversation.
- The remaining hundred and twenty-odd are their own surfaces: Telegram and
  Discord menus, cron schedule grammar, a real-profile browser, desktop MCP
  OAuth, a skills hub, per-provider `request_overrides`, and todo snapshots —
  which [ADR-0010](../docs/adr/0010-no-todo-tool.md) declines. codex's other
  three are Vim motions in their composer; opencode's two and acp's one are docs.

**2026-08-30 (twentieth pass)** — codex 4 commits, acp 1.

- codex `f5636bb` *restore thread cwd from owned settings snapshots* —
  **ported, and it was the same hole.** Resuming a session by id used whatever
  directory the command was run from, so the transcript named one project's files
  while the turn read and edited another's, and nothing said so. A session is
  bound to a project — its checkpoints restore into it, its memory is scoped to
  it — so `Rook::following` moves the engine to where the session belongs unless
  `-C` says otherwise, which is the user deciding. Their second half, a setting
  falling outside the replay window after compaction, does not apply: the
  workspace is on the session record, not in the log.
- codex `4210c08` *preserve turn lineage across goal continuations* — dismissed;
  a goal here is one line of text on the session, and there are no automatic
  continuations to attribute.
- codex `aaa7ed0` *harden diagnostic report uploads*, `b8c8637` grammar in a
  prompt — dismissed; nothing is uploaded from here, by design.
- acp `9c211e2` *update registry agents* — a list of agents that speak the
  protocol, not a schema change.

**2026-08-29 (nineteenth pass)** — hermes 3 commits.

- hermes `835a913ff` *arm the failure cooldown when codex compaction fails* —
  **dismissed, and it took reading ours to be sure.** Their failed compaction
  frees nothing, so the next turn tries again and pays for another call; the
  cooldown is what stops that. Here a summary that cannot be produced still
  records a position — the span is dropped from the request either way and the
  events are still in the log, so the note says where to read them. Context is
  freed, and there is nothing to retry.
  `a_compaction_whose_summary_failed_still_moves_the_session_on` is that claim.
  The `Err` paths that remain cost no model call, and adding a wait to them would
  be a configuration field guarding nothing.
- hermes `0ffad55e0`, `4209d371a` — validating `/model` against a vendor's
  recommendation endpoint. `rook models` asks the endpoint what it serves, which
  is the same question without a vendor in it.

**2026-08-29 (eighteenth pass)** — hermes 46 commits, cline 1.

- hermes `1315e65a5` *a failed rollback restore keeps the skill and the
  snapshots* and `154fd10af` *name the preserved snapshot path in the ROLLBACK
  FAILED payload* — **taken, and the same claim here was unbacked.**
  `Rook::rollback_skill` took a capture of the current state first and threw the
  result away with `let _ =`, then printed "the previous state was captured
  first, so this is undoable" whether or not it had been. The capture now decides
  the message: a skill that is on disk must be captured or the rollback does not
  happen, one that is not says plainly that there was nothing to take, and the
  CLI prints the command that undoes it rather than the claim that something
  would. A restore that fails part way now names that capture in the error, which
  is the half of their fix about the payload.
- hermes `b954547e7` *route effort through canonical clamp_effort — hand-rolled
  map inverted the ladder* — **their bug is not here; looking for it found a
  worse one.** The Google ladder is monotone and Anthropic passes the rung
  through. The OpenAI dialect sent nothing at all: `--effort`, `/effort`, the ACP
  session setting and `[agent] effort` all reached the request and were dropped
  on the way to the wire. `reasoning_effort` goes out now, to the families
  documented to take it and to no others — most of what speaks this dialect is
  not OpenAI, and a strict server rejects an unknown field rather than ignoring
  it, which is hermes' own `31f0336da`.
- hermes `11b98a142` *two-line conversation clock* — already here as of
  `856fb43`, and taken the same way: beside the newest message rather than in the
  system prompt, so the cached prefix does not change every turn.
- hermes `c87058983` *tolerate malformed ports in the Ollama URL heuristic*,
  `31f0336da` *omit Ollama-only `think=false` on strict OpenAI-compat endpoints*
  — dismissed as written: there is no Ollama-specific request shaping here. The
  second one's rule is what the effort mapping above follows.
- hermes `b6bd681e8` *nested subtasks via optional parent field* — dismissed;
  [ADR-0010](../docs/adr/0010-no-todo-tool.md) declines the todo tool on the
  strength of goose's own A/B, and nesting it is more of what was declined.
- The remaining thirty-eight are provider plugins for endpoints Rook does not
  ship (Nebius, Ramp Router, TokenPlan), Slack gateway routing and busy modes,
  prompt text for their own identity, and contributor mappings.
- cline `48d6385` *thread task id into hook runner creation so execution
  telemetry fires* — dismissed; hooks here are matched and run per event with the
  session already in the payload, and there is no telemetry to correlate.

**2026-08-29 (seventeenth pass)** — hermes 934 commits, codex 31, cline 5,
goose 3, acp, opencode and openhands two each.

- goose `a9060fd` *stop enumerating crates in AGENTS.md Structure* — **taken as
  the opposite conclusion, and it found a drift.** They deleted a list from their
  agent-facing document because it goes stale. The list here is a *rule* — which
  crate may depend on which — so deleting it loses the rule; what was missing was
  anything holding it. `crates/rook-core/tests/layering.rs` does now, by rank
  rather than by edge, and it immediately showed the table in `CLAUDE.md` had
  drifted: `rook-lsp`, `rook-mcp` and `rook-acp` were absent from it entirely,
  and `rook-tools` had gained two dependencies since it was written.
- codex `0b45b17` *preserve permissions when updating session metadata* —
  **ported, and it was the same shape here.** Naming a session read its record,
  set the title and wrote the record back, in two transactions. `append_event`
  edits the same record — the sequence number, the event count, the token totals
  — inside one, so anything it landed between the read and the write was put back
  to what the reader saw. Naming happens at the top of a turn, beside the events
  the turn is already writing. `Store::update_session` does the read and the
  write together, and is now the only way an existing record is edited.
- codex `c2abf86` *run executor hooks for interrupted turns*, `f9cdc90`
  *preserve context baselines across nested agent forks*, `f742dab` *per-tool
  MCP output limits* — **not taken**: a hook here is per tool call and per
  prompt rather than per turn, a forked sub-agent starts with an empty context by
  design, and one output cap covers every tool because the cost being bounded is
  the context, which does not care which tool filled it.
- codex: Guardian primitives, plugin catalogues, Seatbelt policy names, app-server
  notifications and release packaging — **not applicable**.
- hermes `23bae43cf` *normalize list-shaped streaming content deltas* —
  **ported, and the failure it prevents is a silent one.** The dialect says
  `content` is a string; several servers that implement it send a list of parts
  instead. A field typed as a string made the whole frame fail to parse, and a
  frame that fails to parse is skipped — so the reply arrived empty with nothing
  anywhere saying why. This is aimed at self-hosted servers, which is where that
  shape is likeliest.
- hermes `0dd0f6e64` *clamp authorization gate lock timeout to prevent
  OverflowError on macOS* — **not applicable, and checked rather than assumed**:
  `tokio::time::timeout(Duration::from_secs(u64::MAX), …)` saturates and returns
  normally here. Theirs is asyncio's arithmetic, not a shape this has.
- hermes `bf8b28f27` *route browser snapshot storage through the symlink-safe
  writer* — **already held**: every path a tool touches goes through
  `ToolContext::resolve`, which follows symlinks before deciding, and there is no
  second writer that bypasses it.
- hermes: 145 desktop fixes, 56 gateway, 28 JS formatting, and the rest across
  kanban, cron, auth, update and their OpenViking memory provider — **not
  applicable**. Triaged by subject, which is the honest way to handle a branch
  landing of this size; what was read closely is the thirty-odd under `agent`,
  `tools`, `skills`, `memory`, `compression` and `context`, and most of those had
  already been triaged in earlier passes because the merge replays them.
- cline `cea134b` *prevent hook spawn failures from crashing the core process* —
  **already held**: a hook that cannot be spawned is caught where it is invoked,
  and for `pre_tool` it becomes a denial rather than a crash or a silent pass,
  which is the direction that matters.
- codex, acp, opencode, openhands — registry docs, model catalogues, Linux ARM64
  artifacts, telemetry flags and console animations: **not applicable**, product
  surfaces and release plumbing this does not have.

**2026-08-28 (sixteenth pass)** — codex 11 commits, hermes 70, goose 3, cline,
opencode and openhands one each.

- codex `5ed294d` *match Windows shell guidance to the executor platform* —
  **ported, and this session had already paid for not having it.** The
  environment block names the OS, the userland, the arch and the toolchains, and
  the comment beside it explains that telling a model it is on BSD stops it
  reaching for GNU `sed -i`. It did not name the shell. `;` does not chain in
  `cmd.exe` and `$(…)` is not substitution there, and neither fails loudly — the
  line runs as something else, which is exactly what happened to four tests of
  ours on Windows this morning.
- codex `430d26b` *classify clock tools as built-in control tools* — **taken as
  the fact rather than the tool.** What a clock is for is a model knowing what
  "now" is instead of guessing from its training, and a fact does not need a
  round trip. It goes beside the prompt, not in the system block: a date is the
  example [CLAUDE.md](../CLAUDE.md) names when it says the front of a request
  must not vary.
- hermes `d3a1c4651` *context size anchors on provider-reported usage —
  estimation shrinks to the last turn* — **ported, and it was covering an
  under-count.** The estimate here is `len / 4` over the messages and does not
  count the tool schemas, which are ~750 tokens of every request by default. Both
  the compaction threshold and the overflow check turned on that number, so the
  budget was optimistic by the size of the tool list. The provider counted what
  it actually received; anchoring on it leaves only what has been appended since
  to estimate. Taken only when the report is at least what the text plainly
  weighs — several local servers report a constant, and under-counting is the
  direction that ends a turn with a limit error.
- hermes `c7761573f`, `93f4dc756`, `c6a426e9a` *prune positionally unanswered
  tool_calls before the send* — **already held**: `close_open_call` answers a
  call the log never answered, and a result with no call ahead of it is dropped
  rather than sent. Both directions, and for the same reason they give.
- hermes `b855f86bc` *413 recovery measures bytes, not token estimates* — **not
  applicable yet**: nothing here recovers from a 413, it refuses before sending
  with `ContextOverflow`, and the anchor above is what makes that refusal
  accurate.
- hermes `95cf7dc9e` *session temp root off tmpfs* — **not applicable**: the
  staging directory is under `ROOK_HOME`, not `/tmp`, and is swept by age.
- hermes `72874b067` *skill_manage operations[]*, `baa344dee`, `7b5e1911f`,
  `a9e72f1b5` schema diets, the desktop, gateway, install and profile commits —
  **not applicable**: batched skill operations are a shape this does not have,
  and the diets are the exercise this repository already runs as a test.
- goose `cfc0538` *parse OpenRouter nested cache_write_tokens* — **not
  applicable**: cache reads are what the budget and the cost line use, and they
  are read from the field every dialect puts them in.
- codex `39507ee` *reject NUL bytes in reviewed terminal input* — **already
  held, by the platform**: `Command::arg` refuses an interior NUL when it builds
  the argument, so the spawn fails rather than the shell seeing a truncated line.
- codex `7625343`, `92f887e` *preserve cached MCP tools during binding capture*;
  `1cc81ca`, `8faf725` *compression for shared rollout lineages*; cline's hub
  timeout tests; opencode's model list; openhands' profile stamp — **not
  applicable**: shared rollouts, hub sessions and profile stamps are shapes this
  does not have.

**2026-08-28 (fifteenth pass)** — hermes 40 commits, codex 4, cline, goose and
opencode one each; acp and openhands unchanged.

- codex `a73bf25` *decouple HTTP retry backoff from overload integration
  testing* — **ported, and the gap was total.** Their commit refines a retry
  that exists; here there was none. A 429 or a 529 — the two things a hosted
  endpoint says most when it is busy — ended the turn, and an autonomous agent
  is exactly where nobody is watching to ask again. Wrapped around the provider
  rather than written into each of the three dialects, and only the request is
  retried: every dialect checks the status before returning the stream, so a
  failure that reaches the wrapper has emitted nothing to duplicate.
- hermes `585723126` *limits line teaches spillover instead of a bare 50KB cap*
  — **ported as the lesson, not the mechanism.** Their fix saves the full output
  and hands back a path. Ours cannot: `Ends` keeps a head and a tail and
  discards the middle as it streams, which is what makes a runaway command cost
  bounded memory. What did apply is that a bare byte count leaves the reader to
  guess; the elision now says what to do instead.
- hermes `ae8c97603` *stdout spillover to cache with a read_file recipe* —
  **not taken.** Spilling to disk is a real feature with a real budget of its
  own, and it trades away the property the current design was built for. A
  roadmap entry, not a pass.
- hermes `c30ac90a9` *rebuild dynamic tool schemas at the compaction boundary so
  forever-sessions pick up config changes* — **not applicable**: an `AgentLoop`
  is built per turn and `tool_specs()` runs per request, so there is no schema
  cached across a session to go stale.
- codex `dc2ccc6` *make subagents follow the root service tier* — **already
  held, and deliberately not entirely**: a child inherits its parent's tools,
  policy, approver, hooks, language servers, step ceiling and sub-agent
  allowance. Effort is the exception and is set low on purpose.
- goose `dd8f5ed` *remove unused unstable ACP methods*; cline `ce71fe5` and
  opencode `1be9fd5` *model list updates*; hermes' image-corrupt retries,
  skills-guard tuning, cron profile hardening, bot-mode and remote kernels —
  **not applicable**: multimodal input, a Python skills linter, hosted profiles
  and remote execution backends are none of them shapes this has.

**2026-08-28 (fourteenth pass)** — all seven advanced: hermes 77 commits, codex
34, cline 21, opencode 11, openhands 4, acp 2, goose 1.

Four ports. Three are the same shape — a limit that exists but is not the one in
force at the point that matters — and the fourth is a cost nobody had priced.

- codex `4761851` *account subagent token usage toward root goals* and `2d929eb`
  *honor turn token budgets in Guardian review rollover* — **ported, twice, and
  the defect was worse than theirs.** Our children's tokens were already charged
  to the parent, so the accounting half was done. What was not: `max_steps` for a
  child was read straight out of the tool arguments, so the configured ceiling
  was whatever the model wrote — a probe asked for 50 against a configured 3 and
  got 9 steps. And the list of tasks has no length, so one `delegate` call was
  `tasks x max_steps` model calls with nothing bounding either factor. The step
  budget now only ever shortens, and the sub-agent count is capped per turn and
  shared with the children, so a child that delegates again spends the same
  allowance rather than opening a new one.
- cline `89c2efa` *refuse checkpoint workspace restore when HEAD moved past the
  checkpoint* — **ported as the opposite answer, for the same reason.** Their
  restore could destroy work committed after the checkpoint, so they refuse. Ours
  could destroy an edit made by hand, which no checkpoint holds; but a
  content-addressed store can keep it for the cost of a hash, so the restore now
  captures what it is about to write over, onto the fork it just made. Refusing
  makes a rewind safe; capturing makes it reversible.
- cline `9e7c1a3` *CLI crash when a remote MCP server is offline but enabled* and
  codex `124e560` *make the optional MCP startup grace configurable* — **already
  held**: `connect_mcp` connects concurrently, collects failures instead of
  propagating them, and each server's `startup_timeout_secs` is configurable.
- hermes `2c6938dc3` *retry a stalled summary on the fallback chain* — **already
  held**, by a different mechanism: the summarising call runs through the same
  provider as the turn, so `stream_idle_timeout_secs` ends a stall, and the
  fallback records a compaction that says where to read the span instead.
- hermes `213ae08e7` *guarded fast summary lane*, `372c4cdfc` *certify the
  effective fast route* — **ported as the one line it amounts to here.** They
  built a route; the idea under it is that condensing a transcript is mechanical
  work that should not be billed at the turn's thinking budget. A sub-agent here
  already runs at low effort for that exact reason, and the summarisation call —
  the other auxiliary request — asked for whatever the provider does by default.
  Now it asks for low, like the sub-agent.
- codex `94311d4` *forward history note images to the model* — **not
  applicable**: nothing here is multimodal, which is a gap in
  [docs/roadmap.md](../docs/roadmap.md) rather than a defect in this.
- codex `1932143`, `dc031d4` *propagate executor OS / PowerShell version into
  turn environments* — **not applicable**: one process, one machine; the
  environment a skill is matched against is this one.
- opencode `517ee73` *filter unreplayable Bedrock reasoning before caching* —
  **not applicable**: reasoning is logged for a person to read and is not
  replayed into a request, so there is nothing unreplayable to filter.
- codex `6be2a6c` *let the history backend enforce tool output budgets* —
  **already held**: `sandbox.max_output_bytes` bounds capture at the tool, not
  at the store, which is the earlier of the two places.
- cline `691fcb6` *discover global rules at ~/Cline/Rules*, `29530ca` *searchable
  session history*, `2208d18` *discovery boundary for Agent Plugins* — **already
  held**: user skills under `~/.rook/skills`, `rook search`, and `rook-core`'s
  plugin loader respectively.
- codex `7d6f808`, `f6726e8`, `e325e3a`, `8935ff1` and the Guardian, plugin
  catalog and telemetry commits; hermes' desktop, cron, kanban and computer-use
  work; opencode's Azure auth and console charts; openhands' Canvas frontend;
  acp's registry docs; goose's model list — **not applicable**: product surfaces
  and services that have no counterpart here.

**2026-08-27 (thirteenth pass)** — hermes moved 1509 commits, codex one.

A long-lived branch landed on hermes' default branch, so the pointer jumped by
more than a release. Triaged by subject rather than one by one, which is the
honest way to handle a bulk landing: 234 desktop fixes, 78 gateway, 49 JS
formatting, and the rest across Slack, Telegram, cron, kanban and their
OpenViking memory provider — none applicable. What was read closely is the
thirty-odd commits under `agent`, `tools`, `context`, `tui`, `cli` and `memory`.

- hermes `anchor the mkfs hardline pattern to command position` and *widen the
  command-position anchor to the whole hardline class* — **ported, and it was
  the same defect.** Our deny rules anchored their argument but not the command,
  so `grep -r mkfs docs/` and `echo 'never run mkfs on a live disk'` were refused
  outright — and nothing overrides a denial, so those commands were simply gone.
  The comment beside the rules already said a deny list that cries wolf gets
  turned off; it was half right about its own rules.
- hermes `fix(context): prefer max_input_tokens over max_tokens for Anthropic
  proxies` — **not applicable**: `agent.context_window` is configured or taken
  from the provider, and a proxy that reports both is a shape we do not meet.
- hermes `fix(agent): honor prompt_caching for custom providers`, `normalize
  custom provider route identity` — **not applicable**: one provider per spec
  here, with caching decided by the dialect rather than by a route table.
- codex `d5cacec` — **not applicable**: their own release tooling.

**2026-08-27 (twelfth pass)** — hermes advanced 26 commits.

- hermes `1341dfbd` *exclude operational notifications from the tail anchor* —
  **ported, and it was the same defect.** Compaction summarised the whole
  transcript while the replay that builds the model's messages uses five event
  kinds. So a checkpoint manifest, an aside and a failed skill load were
  summarised as if they were conversation, and the model was handed a summary of
  things it had never seen. Compaction now reads what the replay reads.
- hermes `11cf59d9` *adopt live compression config on the next turn* —
  **partly here already**: approvals and effort are live in every front end. The
  storage settings still need a restart, which is a smaller thing and stays open.
- hermes `0a4d3aba` *fail closed when a profile's state.db will not open* —
  **already the behaviour**: `Store::open` errors and names the path and the
  probable holder.
- The remaining 23 — Electron desktop model pickers, gateway dial guards, SSH
  update fleets, WSL2 keepalive windows, voice-note relay — **not applicable.**

**2026-08-27 (eleventh pass)** — codex and openhands advanced.

- codex `57e2edc` *encrypt sensitive history and notes tool arguments* — **does
  not port, and asked a question we had not answered.** Encrypting at rest is
  the wrong shape here: the store's whole claim is that it is inspectable, and a
  key would have to live beside it. But the question behind it — what happens
  when a secret reaches the store — turned up a real defect. A checkpoint
  captures `.env` because it must, and `rook search` scanned those objects and
  could never report them: only an object that was the body of an event became a
  hit. So the one tool for finding where a secret went could not find it. Fixed,
  and the exposure is now stated in the README and `docs/storage.md` along with
  the remedy that already existed.
- codex `72c9659` *preserve tool authority for TUI delegation prompts* —
  **already the shape here**: a sub-agent inherits the parent's approver and
  policy rather than being given its own.
- openhands `1697faa` *validate api key before advancing* — **already covered**:
  an empty key reads as unset and says so, and `rook doctor` probes the provider.
- codex `f1433fc` *developer instructions for persistent mode* — **not
  applicable**: their own contributor documentation.

**2026-08-27 (tenth pass)** — hermes advanced 25 commits.

- hermes `1dc552d5` *terminal: honest schema, pager defaults in the env
  (837 → 670 tok/call)* — **measured, nothing to change.** Their fix sets pager
  and colour variables so a command's output is not full of escapes. Probed ours
  with `TERM=xterm-256color` and `CLICOLOR_FORCE=1` inherited: `git log`, `git
  status` and `cargo` all returned clean text, because stdout is a pipe and they
  detect it. stdin is already `/dev/null`, so an interactive prompt gets EOF
  rather than hanging to the timeout. Their schema-size half we did in the
  fourth pass.
- hermes `1f4d095f`, `830e4a29`, `42046b45`, `f1d05ce7` and the rest of the
  browser series, plus the PROOF workflows — **not applicable**: copying a real
  Chrome profile with its cookie database, and the Windows file-locking that
  makes it hard. Rook has no browser tool.
- hermes `f780cb36` *drop the cua_browser_* route*, `791e2ae3` *JS formatting* —
  **not applicable.**

**2026-08-27 (ninth pass)** — codex and goose advanced.

- goose `caf5951` *enforce permission policy for app tool calls* — **does not
  port, and found ours.** They had a path where tool calls skipped the policy;
  here `write_skill` was one. It is implemented by the loop rather than the
  toolbox, and the loop handled every pseudo-tool before the gate — so in
  `readonly` mode, whose whole promise is that nothing changes the machine, the
  agent still wrote files into `~/.rook/skills` and captured them into the
  store. Probed and confirmed before changing anything: `write_file` refused,
  `write_skill` did not. The gate now takes a supplied risk so a pseudo-tool
  that changes the machine answers to it too.
- codex `81e1800` *scope extension capabilities to invocation lifetimes* —
  **already the shape here**: an approval granted "for the run" lives on the
  policy the front end owns, and a sub-agent inherits it rather than widening it.
- codex `5af6979`, `307ce6c`, `eed1dee` — **not applicable**: their exec-server
  test pin, Guardian analytics, and gRPC trace propagation.

**2026-08-27 (eighth pass)** — hermes advanced 12 commits.

- hermes `3b672a68` *delete-path drops every scope of a removed id* — **does not
  port, and found ours.** They delete an id across scopes; here a fact's
  identity is its text alone, so the same sentence learned globally and in a
  project is one fact and the *first* scope won. Probed both directions: the
  harmless one keeps the wider scope, and the harmful one leaves a fact the
  model asked to remember globally scoped to a single project, answered
  "already remembered", and silently absent everywhere else. `learn` now widens
  to the containing scope, and reports the case where neither contains the other
  rather than picking one.
- hermes `50d3c53f` *count log growth as watchdog progress* — **already the
  behaviour**: the stream watchdog is reset by any frame, not only by content.
- hermes `7a1aafb4`, `dc91b6b5`, `80be4890`, `91c475bf`, `71823be9`, `03f5302a`,
  `266d8ce2`, `2f0cec8e`, `adb29d85`, `79b8703d` — **not applicable**: Windows
  desktop updater recovery, PowerShell line endings, and JS formatting.

**2026-08-27 (seventh pass)** — codex and openhands advanced.

- codex `7c37479` *reduce skill catalog prompts with path aliases* — **does not
  port; the design it optimises is one we do not have.** Their catalog carries a
  locator per skill, so a shared root repeats fifty times and is worth aliasing.
  Ours carries name and description and no path at all. It did prompt the right
  question, though: the catalog also carried a version, and `load_skill` takes a
  name while `resolve` picks the version from the environment — so it was ~100
  tokens per fifty skills the model could not act on. Removed from the card,
  kept on the heading of a body that is actually loaded, where it is provenance.
- openhands `a917e36` *remove unused random tip code*, `1d6dcaf`, `9c83fdf`
  *documentation* — **not applicable**: their own dead code and contributor
  guidelines.

**2026-08-27 (sixth pass)** — cline and hermes advanced.

- hermes `e1e72f10` *register stdio MCP helper children in the spawn ledger and
  reap orphans* — **probed, mostly already handled, and one gap left open on
  purpose.** Both spawners set `kill_on_drop`, and a probe confirmed it: a
  handshake that never answers, one that times out, and a dropped session all
  leave nothing behind, which is now asserted by
  `dropping_a_server_takes_its_child_process_with_it`. What is not covered is
  SIGKILL or an abort, where no in-process cleanup can run. A ledger of PIDs
  would need to prove identity before killing anything — the codex commits
  triaged in the fifth pass were about exactly that failure — and on the four
  platforms here that means four ways to read a process's start time or
  environment. Killing a user's own rust-analyzer by PID reuse is worse than
  leaving an orphan they can see, so this stays open rather than half-built.
- cline `b4fd4ee` *tunnel ProtoBus over the existing Host Bridge* — **not
  applicable**: an internal IPC consolidation for their extension host.
- hermes `6170fff1`, `65335549` *managed SSH remote update engine*, `bf5ff510`,
  `53057f2b` *config migration on update paths*, `89f32fe4` *contributors
  registry* — **not applicable**: desktop update machinery and repository
  bookkeeping.

**2026-08-27 (fifth pass)** — acp, cline and codex advanced.

- codex `2926014` *make filesystem policy matching URI-native* — **does not
  port, but found a hole in ours.** Their concern was case-variant and encoded
  paths; ours was worse. `ToolContext::resolve` compared paths lexically, so a
  symlink inside the workspace pointing out of it went straight through: a probe
  read a file from outside and planted another one there, while every path in
  the error-free output looked contained. `resolve` now canonicalises the
  deepest existing ancestor before checking containment, and the refusal names
  where the path really led. It also exposed `allow_outside_workspace` as a dead
  field — nothing set it — so the refusal advised something impossible; it is now
  `sandbox.allow_outside_workspace`.
- cline `89970ea` *sign Windows CLI binaries with Azure Trusted Signing* —
  **worth revisiting, cannot do here.** `cargo xtask dist` ships unsigned
  binaries, so Windows SmartScreen will warn on every download. Signing needs a
  certificate this repository does not have. Roadmap, not done.
- codex `e56e492` *standalone tool outputs in `turn/start`* — **not applicable**:
  a turn here starts from a prompt or a replayed log, and there is no out-of-band
  tool result to inject.
- codex `ae357e7` *attach verified access context to plugin MCP calls*,
  `f374188` *harden managed proxy listener handoff*, acp `ae596e1` *docs: update
  registry agents* — **not applicable**: ChatGPT account entitlements, managed
  proxy internals, and an upstream documentation list.

**2026-08-27 (fourth pass)** — hermes advanced 13 commits.

- hermes `7d6c6ae4` *clarify: schema diet + single questions[] interface* —
  **ported, and it found a gap.** Rook had no way for the agent to ask the user
  anything: it could only write prose and hope. Took the single `questions[]`
  shape and the rule that options belong in `choices` and never in the question
  text, dropped the per-question id (answers echo their question instead), and
  let a typed answer stand in for the "Other" row. Its own lesson applied to
  ourselves: `ask` came in at 227 tokens a call, the most expensive tool we have,
  and was trimmed to 191 before it shipped.
- The same commit's measurement exposed a second defect: `ToolSpec::stub` copied
  the whole description, so lazy loading was advertising every tool's argument
  guidance to save only its schema. A stub is now the first sentence, which took
  the lazy path from 340 to 152 tokens a call.
- hermes `df3d41ee` *sweep aborted-fetch tmp_pack debris before it corrupts the
  pack directory* — **already handled**: payloads are written to `tmp/` and
  renamed, and `gc` reclaims orphans left by a crash in between.
- hermes `5d7ed70e` / `2812d612` *guard the post-update fleet check against PID
  reuse* — **not applicable**: Rook does not outlive a process to re-check a PID
  it recorded earlier.
- hermes `790e1eb6`, `b2c01136`, `f9135c18`, `ccdd7f41`, `f0045c53`, `5609ccbe`,
  `de2a9de7`, `77001a6b`, `8fdda828` — **not applicable**: Windows gateway
  service supervision, venv update recovery, and JS dependency hygiene.

**2026-08-27 (third pass)** — codex, cline and hermes advanced.

- hermes `708f84c4` / `39a5838f` *claim a message before enriching it; release a
  failed handler's claim so the turn isn't swallowed* — **does not port, but
  found two of ours.** Rook has no message-dedup problem, but the subject — a
  turn duplicated or swallowed around cancellation — pointed at both cancel
  paths. In `rookd` a cancel aborted the task and sent nothing, so the browser
  sat in its working state forever. In ACP it aborted the task that owed a reply
  to the pending `session/prompt`, so the editor waited for a JSON-RPC response
  that would never come. Both fixed; the ACP reply is now claimed with an atomic
  flag, since aborting a task that was about to reply would otherwise answer one
  id twice.
- codex `528fd7a` *retained-image budgeting* — **not applicable**: tool results
  here are text, and oversized ones are already windowed.
- codex `0d654e6` *track window and fork positions in turn metadata* — **worth
  revisiting.** Our fork point is a sequence number and the compaction point is
  an event; recording both on the session would make `session ls` show where a
  fork diverged without reading the log. Roadmap, not done.
- codex `a98b946`, `b9c4b9a`, `6e00841`, `0340e12`, cline `ee0982c`, and the
  hermes Slack/desktop fixes — **not applicable**: Guardian internals, browser
  plugins, a window title bar, and product surfaces with no counterpart here.

**2026-08-27 (second pass)** — codex, goose and hermes advanced again.

- hermes `3fd70ad1` *skill_manage 924 → 518 tok/call* — **measured, no diet
  needed.** Our six built-in schemas cost ~489 tokens together, against 924 for
  their one tool. The transferable part was that a schema grows unmeasured, so
  there is now a budget test.
- codex `a57b398` *require approval for input to escalated terminals* — **does
  not apply, but found a defect.** Rook has no persistent terminals and closes
  stdin. Its subject — approval scope spanning turns — prompted a check of ours,
  which had the opposite bug: "allow for the rest of the run" was forgotten at
  the end of the turn it was granted in, because every front end built a fresh
  policy per turn. Fixed; measured at two prompts before and one after.
- codex `37a5149`, `d61ba72`, `102ae5e`, `07d260c`, goose `f812cbd`, hermes
  formatting commits — **not applicable**: Guardian internals, Windows telemetry,
  CI automation and `npm run fix`.

**2026-08-27** — codex, goose, opencode and hermes advanced.

- goose `8a1b836` *bound HTML comment scanning* — **acted on.** The bug is a
  rescan-from-the-start over input that never terminates, quadratic against a
  hostile source. Our SSE parser had the same shape: no frame cap, and
  `buffer.find` restarting from byte zero on every chunk. Fixed and tested.
- goose `867a83c` *keep nested execute fences inert* — **does not apply.** It
  guards a local-inference mode where the model emits ```` ```execute ```` fences
  that get run. Rook takes tool calls from structured JSON only, and never
  executes anything it recognised in prose.
- codex `21ff2e8` *expose MCP provenance to tool lifecycle extensions* — **worth
  taking later.** An MCP tool result currently reaches the model with no marker
  of which server produced it. Recorded for the roadmap rather than done here.
- opencode `c2eacd7`, codex `daa3eaf`, hermes `15b673d` — **not applicable**:
  a Next.js redirect fix, a model-gating rule, and a provider change with no
  counterpart here.

**2026-08-27 (fourteenth pass)** — cline 5, hermes 4, codex 2, opencode 1,
openhands 1.

One of the thirteen was worth acting on, and it found a hole here rather than
something to port. codex #41072 forwards the model's confirmation policy to
tools reached through MCP; Rook did not have that policy to forward. `McpTool`
never implemented `risk`, so it inherited the trait's default — `ReadOnly` — and
`Policy::decide` returns `Allow` for read-only before it consults the deny list,
before it checks `readonly` mode and before any rule. Every tool of every
connected server ran unasked, in every mode. MCP tools are now their own risk,
matched by the namespaced name they are called by.

The protocol offers `readOnlyHint`, which is the obvious thing to trust and the
wrong thing to trust: it is the claim of the party whose behaviour is in
question. It is parsed, shown to the user in the approval prompt, and does not
decide.

Dismissed: cline's Windows Authenticode installer (#13607) is the certificate
problem already on the roadmap; its desktop work on scheduled-task output,
schedule listing and voice-badge tooltips (#13610–13613) has no counterpart
here. hermes' four are internals of their own compression path. opencode #45503
merges duplicate rows in a Go usage table. openhands #16931 skips onboarding
when a local backend already has a usable model — a good idea for a first run,
but Rook's first failure already names what to do, and detecting a running
Ollama is a separate piece of work rather than this one.

**2026-08-27 (fifteenth pass)** — hermes 21, codex 2.

hermes' approval work — clamping `approvals.timeout` at the config-read
chokepoint (#83220), failing closed when the deadline import is missing,
enforcing an explicit timeout on the guardian call, clamping the authorization
gate's lock timeout — is one concern in four commits: a question put to a person
must be bounded, and must fail closed when it is not answered. Rook was bounded
in two front ends and unbounded in the third. Over ACP an editor that opened the
permission dialog and never answered held the turn, its language servers and the
store's single write lock for the life of the connection. The bound was also a
number written out four times, twice as 300 seconds and twice as 600, and
settable nowhere.

Their `fix(hermes_cli): stop config set/unset from wiping user overrides on
invalid YAML` was checked here and does not apply: `Config::load` refuses a
malformed file and nothing writes over one it could not read — `rook init`
against a broken `config.toml` fails and leaves the file untouched.

codex #41094 requires synchronous review for sensitive MCP actions, a follow-up
to the #41072 acted on last pass. Rook has no deferred-approval path to make
synchronous: `decide` returns `Ask`, the approver is awaited, and the default
approver refuses. What it did lack was the bound above, which is the same
concern from the other end.

Dismissed: hermes' remaining seventeen are internals of their own desktop,
gateway, cron and conformance work. codex #41087 exposes usage metadata in
completion events; Rook carries it on `Delta::Done` and accumulates it in the
turn's outcome, but does not report a running total mid-turn — worth doing, and
not this.

**2026-08-27 (sixteenth pass)** — hermes 36, codex 4, opencode 2, acp 1.

Two were worth checking here and both found the behaviour already right, so what
came of them is tests rather than fixes — a property nothing pins is one that can
be removed by accident.

hermes' `fix(hermes_cli): scope hook timeouts and fail closed on pre_tool_call`
is two claims. Rook bounds a hook by its own `timeout_secs` rather than a shared
one, and treats a timeout as a failure like any other — which for `pre_tool`
means deny, since a hook that cannot answer must not become an approval. Pinned:
a `pre_tool` hook that sleeps thirty seconds against a one-second timeout refuses
the call and does not wait it out.

codex #41118 propagates a parent's trusted skills to delegated workers. A child
here resolves against the same index and the same environment — the index is
behind a lock on the shared `Rook`, not copied — so what the parent could load
the child can, including a skill written during the run. Pinned by delegating a
task that loads one.

Dismissed: codex #41117 freezes plugin roots in MCP tool attribution, which is
already true here for a different reason — plugins are discovered once when the
store opens, so a run's attribution cannot move under it. Guardian V2 metrics and
async test timeouts are their own subsystem. hermes' remaining thirty-four are
desktop, bots, gateway, cron and browser-daemon internals, an OpenRouter model
catalogue, and contributor mappings; their browser work on recycling a wedged
session after a timeout is about a daemon Rook does not have — the equivalent
here is killing the process group, which `exec` does. opencode's two are a model
mapping and generated code. acp's one is a documentation update.

**2026-08-27 (seventeenth pass)** — codex 9, openhands 2, and the four that were
already up to date.

codex #41152 fails closed on unbounded parent compactions, which is the same
shape as a defect found here hours earlier from the other end. Theirs is about a
parent compacting without a bound; here the bound was missing in a narrower way.
A span too small to summarise leaves the context exactly as full as it was, so
the check at the top of the next step is true again — and the step after that.
Measured: seven summarisation calls in one turn to stand still. A turn compacts
once per turn that it achieves something now.

Dismissed with reasons: #41165 requires explicit requests for spawn model
overrides, and a sub-task here shares the parent's provider — there is no
override to request. #41162 resolves token budgets from each step's active
model; one loop has one provider and one budget. #41143 limits inline diff
previews in the TUI, which shows a change summary rather than diffs and says why
in the code. #41159, #41158, #41151, #41150 and #41146 are Guardian V2 and their
own skill machinery. openhands' two are a model catalogue and a cloud-only
conversation rename.

**2026-08-27 (eighteenth pass)** — hermes 65.

The pointer was advanced during the seventeenth pass and the commits read, and
then the log entry was not written. Recording it late is worth doing: an
advanced pointer with no entry is exactly the silent omission this file exists
to prevent.

Acted on: `refactor(delegate_task): tasks-only interface + depth-derived
delegation (1,201 → 773 tok/call, −36%)`. Rook's `delegate` was already a
quarter of theirs, so the −36% was not there to take, but the shape was: it
advertised both a bare `task` and a `tasks` list, which is what led a live model
to fill both and run every sub-task twice. It advertises the list and still
accepts the bare field. Measuring it turned up the larger problem — the schema
budget test and the tool that prices it both lived in `rook-tools`, which cannot
see the six tools the loop adds, so they guarded 729 tokens of a list that costs
1,476.

Considered and not done, for now: `fix(mcp): signal reconnect from the mid-call
fast-fail site too` and `fix(mcp): correct inverted liveness check in
_stdio_children_dead`. Rook's stdio client has no inverted check — a timeout
removes the waiter, the reader awaits the lock rather than trying it, and the
pending map is cleared when the pipe closes. It also does not reconnect: a
server that dies takes its tools out for the rest of the run, and every later
call returns the transport error. That is honest but poor, and it is a piece of
work rather than a line, so it is named here rather than half-done.

Wrong within the hour, and the correction matters more than the paragraph: the
reconnect landed seven minutes after this was written, in the same pass.
`request_with` restarts a server whose transport failed and retries the call
once, bounded by `MOST_RESTARTS`, and leaves alone anything the server itself
answered — an rpc error is a working server. The paragraph stood for four days
saying the opposite, which is the one thing a log of decisions must not do.

Dismissed: `fix(sessions): don't let the empty-session sweep delete an archived
transcript` — there is no such sweep here; retention deletes by age, size and
tag. `fix(gemini): embed images in Gemini 3.x functionResponse.parts` — a tool
result is text throughout Rook, so there is no image to embed. The remaining
sixty are gateway liveness and launchd restarts, desktop STT and cloud auth,
cron booking, WeCom streaming, kanban connections, plugin handlers for their own
platform adapters, YAML provider-key coercion, and contributor mappings.

## Eighteenth pass — cline, goose, opencode, openhands, acp

Acted on: cline's `Clarify model-facing message when user rejects a tool call`.
Three front ends each wrote the literal `"the user declined"`, which reaches the
model as `refused: the user declined` — indistinguishable from a fault, and a
fault is something a model routes around. Theirs appends "NOT a tool or system
failure. Clarify with user before proceeding."; Rook now has one
`Approval::declined()` saying nothing failed, that no other tool or sub-agent
will be allowed the same thing, and to ask the person what they would rather —
the wording the unattended refusal already uses, with somebody present to ask.

Acted on, from goose's `fix(security): restrict extension tool dispatch`: their
hole was a fallback that split `server__tool` and dispatched by prefix when the
lookup missed, so a tool the server implements but never advertised — one
filtered out of the list — could still be called. Rook cannot do this: it builds
one `McpTool` per advertised descriptor and dispatches by exact registry lookup,
and `Registry::without` removes the tool rather than hiding it. But looking for
the equivalent found a real one next door. A read-only checker drops
`write_file` and `edit_file` by name, and `delete_file` was added to the toolbox
months after that line was written, so a checker could delete the work it was
judging. The list is now `CHANGES_FILES` beside `CHANGES_THINGS`, and a test
pins the set a checker is left with so the next tool cannot arrive unweighed.

Dismissed: `fix(gdk): preserve tool-call indices in streaming responses` — the
OpenAI dialect here already assembles by `call.index`. `fix(core): propagate
parent aborts to delegated subagents` — sub-tasks are futures awaited inside the
parent's, so dropping the parent drops them, and their processes die with
`kill_on_drop`; cline had to plumb what structured concurrency gives here. The
rest of the twenty-nine are desktop marketplace panes, locale bugs, auth
refresh, dependency bumps, registry docs and cloud UI.

Also acted on, from hermes: `fix(compression): take reasoning_content when the
summarizer leaves content empty`. Rook read only the text channel, so a
reasoning model that fitted the whole summary into one thought and left
`content` empty was treated as a summariser that produced nothing — and the span
it had just summarised was replaced by the note saying it could not be. And
`fix(agent): cap compaction threshold floor at 85% of the context window`, whose
underlying point is that the fraction is config: `ContextBudget::new` now clamps
it, because a threshold at the top of the window is tripped by a turn that then
has nowhere to put the tool results it is about to receive.

Dismissed from those two: hermes' `surface silent turn stalls with a bounded
turn-liveness watchdog` — every dialect here already has `stream_idle_timeout`,
which is the same watchdog one layer down. openclaw's `keep plugin surfaces
reachable over bracketed IPv6 hosts` — the daemon writes `http://{addr}` from a
`SocketAddr`, whose `Display` brackets v6 already; theirs joined host and port as
strings. `retain grep matches with byte-form paths` — search here is lossy from
end to end and drops nothing for being unrepresentable.

Also acted on, from openclaw's `fix(memory): preserve vector worker stderr`: a
stdio MCP server that fails explains itself on stderr and nowhere else — the
protocol reports only that the pipe closed. Rook drained that pipe (an undrained
one blocks the server mid-write) straight into a debug log, so the user was told
"the server exited" and had to go and find out why. The last few lines are now
kept, bounded in lines and in bytes, and appear in `Closed` and `Timeout`. The
part worth having is the ordering: two tasks drain the two pipes, and the one
draining stdout is what releases the waiters, so without waiting for its sibling
whether the error carries the explanation is up to the scheduler.

## Nineteenth pass — goose, codex, openhands, acp, opencode

Acted on, from goose's `fix(dictation): bound provider response bodies` and
`fix(desktop): reject oversized recipe files before reading`: both are the rule
this repository already wrote down after three instances, and the provider
client had nine more. Every dialect read a body with `response.text()` and then
called `truncate` on it — the cap paid before it was checked, with `truncate`'s
own doc comment saying "a body can be a megabyte of HTML". `base_url` is
configuration, so how much arrives is decided by whatever is on the other end.
`whole_text` refuses past the size one reply may be, `quoted_text` reads only
what an error message will carry, and the streaming cap became the same
constant as the non-streaming one, because it is the same question.

Found while reading goose's `fix(security): anchor execute shell extraction`,
which is about parsing a tool call out of prose: `Provider::supports_tools`
says the agent "falls back to prompt-encoded tool calls", and nothing reads it,
no provider overrides it, and there is no such fallback. It survives the
dead-API tests only because `Retrying` forwards it. That is the next piece of
work rather than a line here.

Dismissed: goose's `isolate Telegram voice temp files`, `isolate audio recorder
generations` and `fuse command scanner signals` — no dictation, no recorder, and
the command rules here anchor to command position already. codex's Guardian
retention, per-account app approvals and turn analytics are their hosted
product. openhands' cron editing and cloud settings, acp and opencode's registry
docs.

## Twentieth pass — openclaw

Acted on: `fix(agents): resolve Windows bare commands through PATHEXT`. Windows
is a tested target here, and `std::process::Command` searches `PATH` for
`foo.exe` and nothing else — it does not consult `PATHEXT`, which is a shell's
job. npm, uv and bun all install their runners as `.cmd`, so every MCP server
configured the way its README writes it — `npx -y @modelcontextprotocol/…` —
was "program not found" on Windows while working everywhere else. Three
spawners had it: `rook-mcp`, `rook-lsp` and the version probe behind a skill's
`requires`, which quietly reported a skill as inapplicable. The lookup is
ordinary code rather than a `#[cfg(windows)]` block, so all of it is reachable
from a test on any machine — the first shape of it was `cfg`-gated, and
deleting the lookup entirely did not fail a single test here.

Dismissed: `fix(ios): omit deep-link URLs from logs` — the Google key goes in a
header here and not the `?key=` the docs lead with, with a comment saying why.
The rest of the two hundred are their gateway, their plugin registry, their
desktop and their messaging bridges.

## Twenty-first pass — goose, codex, openhands, acp, opencode, cline

Acted on, from goose's `fix(openai): update stored tool call name when later
delta carries non-empty name`. Their bug was a name arriving late and being
ignored; the same line here had the worse direction. Some gateways repeat `id`
and `name` on every continuation chunk with nothing in them, and
`ToolCallBuffer` took an empty string as an update — after which `drain`
discards the call as nameless and the model's tool call has silently not
happened. Both directions are one condition: empty is not an update. The test
for it fails with zero calls where one is expected, which is what the defect
looked like from the outside.

Acted on, from codex's `Fix relative MCP server spawning on macOS`: a server
configured as `./bin/server` together with a `cwd` is resolved against the
parent's directory on some platforms and the child's on others — Rust's own
documentation says not to rely on it. Resolved before the spawn, in the same
function that already looked a bare name up on PATH, it is neither. `rook-lsp`
had it too, against the workspace root.

Dismissed: openhands' `patch DOMPurify sanitization bypass` — the web UI builds
every node with `createTextNode` and `setAttribute` and has no `innerHTML`
anywhere, so there is nothing to sanitise; it also builds no attribute from
data, which is where the other half of that class lives. opencode's `stop Azure
model discovery from logging to stdout` — `rook mcp serve` speaks JSON-RPC on
stdout and nothing in the library writes there; the diagnostics that exist are
`eprintln!`. The rest are their consoles, desktops and marketplaces.

Also from this pass, hermes' `fix(agent): stop the between-turns tool refresh
from forking the cached prefix` — twice bitten there, and here the order of the
tool list was pinned by a test while the list itself was not. A tool appearing
or changing between turns invalidates everything behind it just as surely as
reordering them, and the list is assembled from more places than the order is.
Now pinned, with the precondition asserted: a request carrying no tools at all
would otherwise pass it saying nothing.

And openclaw's `fix(mcp): size OAuth-authenticated request bodies` found the
same defect the provider client had, one crate over: `rook-mcp`'s HTTP
transport read a body with `response.text()` and called `truncate` on it
afterwards. A url is configuration, so what comes back is decided by whatever
answers it.

Dismissed from these two: hermes' compaction cooldown work, which still does not
apply — a failed summary here records a position, so context is freed and there
is nothing to retry. openclaw's `record empty subagent completion` — a turn that
says nothing already answers with the reason it stopped rather than an empty
string. The rest are their gateway, their multiplex and their desktop.

## Twenty-second pass — hermes, openclaw

Dismissed, with the reason checked rather than assumed. hermes landed four
fixes around an MCP "death supervisor" — a released one lingering as a zombie,
respawning it on lifecycle events, forgetting groups once nothing is alive.
Here a stdio server is a tokio `Child` with `kill_on_drop`, and a child dropped
that way is handed to the runtime's orphan reaper, which waits on it when
SIGCHLD arrives; both front ends build their runtime with `enable_all`, which
is what makes that reaper exist. `restart` drops the old transport and so the
old process, and nothing accumulates. The one gap is a runtime going away
before the signal, at which point the process is exiting anyway.

openclaw's `catch background subagent completion rejections`: a spawned child
whose promise rejected was lost. A sub-agent here is not spawned but polled in
place, and its `Err` lands in the parent's nursery like any other result and
reaches the report as `failed: …` — the case is covered by the shape rather
than by a handler. Their `preserve code blocks during duplicate collapse` has
nothing to attach to: nothing here collapses repeated output. The rest are
their CI, their proxies and their supervisor.

## Twenty-third pass — hermes, openclaw

Acted on: hermes' `fix(mcp): pick the Windows launcher, not the sh script,
from an npx cache`. A node tool's bin directory holds both `foo` — a sh
script for unix — and `foo.cmd`, and on Windows `lsp::on_path` counted the
bare file as a server present, which the spawn then could not start: offered
and broken in the same breath. Only a file with an extension the shell runs
counts there now. The PATHEXT lookup that starts a server never had this
problem, because it only ever tried `name + extension`; the check that decides
whether to offer one was written separately and did.

Dismissed: `restore separator after backgrounded compound rewrite` — a
background command here runs the string it was given, unrewritten. `bound
recent-session browsing` — session listing is paged already. openclaw's
`avoid eager discovery for ordinary replies` — skills are discovered once when
the engine opens, not per turn. The rest are their worktrees, swarms and
selectors.

## Twenty-fourth pass — openclaw

One commit, dismissed: `fix(sessions): archive capped sessions safely` — a
session that hits their size cap is archived, and the archiving lost data.
Sessions here are not archived; retention deletes by age, size and tag, and a
transcript past what is worth rendering is answered by its hash. Nothing to
attach the fix to.

## Twenty-fifth pass — hermes, cline, codex

Dismissed, each against the code. hermes' two `fix(approval)` commits make
unattended platforms deny by default and keep webhook sessions out of the
gateway's approval context; here nothing can approve where nobody is — the
`Unattended` approver answers `Unanswered`, which grants nothing and lands in
the outcome as a question for whoever comes back. `lean compaction makes
exactly one auxiliary request per attempt` — a summary here is one request,
and a failed one records a position and a note rather than trying again.
`hot-apply native compaction settings` — a loop is built per turn, so a
setting changed between turns is in force on the next one. cline and codex
moved without anything that touches a loop, a tool or a boundary.

## Twenty-sixth pass — goose, hermes, openclaw

Dismissed, each against the code. goose's `show authoritative tool approval
details`: an approval prompt that shows a model's own summary of what a call
will do is a prompt about something else — here the preview is built by the
tool from the arguments it will run with, a diff for an edit and the command
line for a command, and the model's prose is not consulted. hermes'
`accumulate streamed tool arguments linearly`: `ToolCallBuffer` appends each
fragment to its slot and parses once at the end, which is the linear shape
already. Their compression heartbeat and openclaw's Codex-chat ownership and
Gateway reroutes have nothing to attach to.

## Twenty-seventh pass — hermes, openclaw

Nothing to port; each was checked against the code. hermes' `prune rearm lock
out over-threshold sessions` — an estimate of the message bodies that never
counted the system prompt and tool schemas, so the provider's counted prompt
was over the window while the estimate said not — is what the anchor in
`measured` already prevents: from the first response on, the count is the
provider's own `input_tokens` plus an estimate of only what was appended
since. Their `death pipe` — a kernel that outlives a host killed mid-cell —
covers the case `kill_on_drop` cannot, a parent that never drops; here the
language and MCP servers read stdin and leave at EOF, and a background job is
meant to outlive the turn, so the leak is the one the design accepts.
openclaw's `preserve completion handoff across overlapping waves`: a landed
result here sits in its own slot until taken, and a later wave adds slots
rather than clearing them. Their `accept native empty tool catalogs`: all
three bodies omit `tools` when there are none. Their `retry preferred profile
after cooldown` is about auth profiles, which there are none of here.

## Twenty-eighth pass — hermes, openclaw

Nothing to port; each was checked against the code. hermes' `stream cut mid
tool-call markup no longer persists as assistant prose`: here a stream cut
inside a tool call written as text leaves an object that does not parse, and
it stays in the reply as the text it is — visible, which is the honest half of
their fix, and the whole of it once the object is read back on the next
attempt. Their `usage-less empty responses`: an empty reply with no usage
neither anchors the count nor ends a turn that did something — it is asked
once to say what it found. Their three delegation perf fixes keep a finished
child's transcript out of the parent's heap; here a child's transcript is in
the store and never in the parent. openclaw's `deliver subagent completions
during recoverable timeouts` is what a turn out of steps does now — it waits
for its children and hands the model what came back. Their `show a question
tool's prompt on every harness` is the shared asker; their `arm supervisor
timeouts before adapter construction` is the handshake timeout the MCP and
LSP clients already test. The rest — cron handoff, gateway ownership, Muse
Spark, Code Mode budgets — has nothing to attach to. Past the heads read,
hermes' `route task-learned knowledge to skills; memory is the rest` is the
line `write_skill` and `remember` already draw, and openclaw's `make forget
rewrites atomic` is a file rewrite here the store never does — `forget` marks
an object, and nothing is rewritten in place.

## Twenty-ninth pass — acp, goose, hermes, opencode, openclaw, openhands

Two ported, both as the class rather than the case.

hermes' two reasoning fixes — `GLM-5.3 no longer 400s when thinking is
disabled` and `a retry after a mandatory-reasoning 400 resends the user's own
effort` — are one shape: a route refuses the reasoning field, in either
direction, and the turn dies on a field the user never set. Here the three
dialects decide by model name whether to send an effort, and a gateway serving
something else under that name is exactly where a name is wrong. `Retrying`
now asks once more without the effort when a 400 names it, and stops sending
it for the life of the process — the endpoint's own answer overriding the
guess. Tool definitions are the other thing the agent adds rather than the
user; dropping those would leave an agent that cannot act and does not say
why, so a 400 that names them carries `[agent] native_tools = false` instead.

openclaw's `prevent gateway stalls during large session cleanup` is the same
question asked of a different runtime: their reclamation ran on the gateway's
event loop, and `rookd` ran a prune, a collection and zstd dictionary training
on the runtime that answers requests. Both the handler and the hours-long
timer now run it on a blocking thread. The test is on a single-threaded
runtime — what a small machine amounts to — and fails without the change.

Dismissed, each against the code. goose's `bind CLI session naming to trusted
path` stops a provider being called to name a session; here a session is named
from the first line of the prompt and no provider is asked. Their `enforce
subagent platform guards` is stance inheritance, which a child gets and can
only lower. Their `honor content capture opt-out` is telemetry, which never
leaves the machine. openclaw's `reuse Windows shell wrapper patterns` is a
cache of quoting shapes; there is one wrapper here and it is `cmd /C`. Their
`generated images disappear after failed tool calls` and `reject out-of-range
claim confidence` have nothing here to attach to. acp's registry docs,
opencode's desktop device auth, and openhands' automation permissions and
i18n placeholders are product surfaces this repository does not have, as are
the three openclaw commits the pointer advanced past: control-UI locales, a
runner-packing change to their CI, and a WeChat login provider.

## Thirtieth pass — acp, codex, goose, opencode, openclaw, openhands

Two ported.

codex's `Preserve MCP authentication challenges on tool calls`: a 401 from an
MCP server was reported here as `transport error: 401 Unauthorized`, which is
a dead end — the `WWW-Authenticate` header, where the authorisation server is
named, was thrown away with the rest of the response. It is its own error now,
carrying every challenge the server sent (there may be more than one, and the
one that names the authorisation server is not always the first) and saying
where credentials go: the `[[mcp]]` table's `headers`.

openclaw's `preserve ChatGPT HTTP status for retry pacing`: the retry here
doubled from a second, four times, and ignored `Retry-After` entirely — so a
rate limiter answering "come back in thirty seconds" was asked again at one,
two and four, and the turn died on a refusal the server had already explained
how to avoid. The wait is now the longer of the doubling and what the provider
asked for, up to a two-minute ceiling past which "later" is not a useful
answer. Only the delta-seconds form is read: the HTTP-date form is legal,
nobody sends it, and a date needs a clock and a parser to disagree about. The
test caught a second bug while proving the first — this dialect's real failure
path went through a helper the first fix had missed.

Dismissed, each against the code. codex's `target-native paths in command
approvals` and their Guardian thread context are for remote executors and a
feature that has no counterpart here. openclaw's `reject unverifiable pinned
npm installs` is the question the installer already answers for the source it
can: a GitHub asset is checked against the digest the release lists, and npm
and go are command-shaped, where the tool's own integrity check is the one
there is. Their `hide policy-denied plugin tools from ACP sessions` is a
deliberate difference: one tool list serves all three front ends and the
policy decides at the call, which is what keeps a capability from being
reachable in one and not another. Their `selected tools recommend unavailable
companions`, cron, gateway, backup, release and multi-user work, goose's
removed UI files and version bump, opencode's console endpoint and translated
docs, openhands' review-evidence policy and acp's registry docs are product
surfaces this repository does not have. Past the head read, openclaw's
`bound restored requester-settle recovery` is their own settle machinery,
and `prevent startup stalls on large agent configs` is a config load this
repository does at open and measures nowhere near their size.

## codex 1d74c3ba1 → 0305dde92, 2026-09-04

**Terminal input injection, ported.** A contained command inherits the
terminal rook was started from, and `TIOCSTI` queues bytes into it as if they
had been typed — read by the shell that resumes after rook exits. Our Seatbelt
profile allowed `file-ioctl` outright, so the ioctl was permitted by the
policy; the denial goes after that allowance, where the last matching rule
wins.

What could not be ported is their test. Codex drives a pty and proves the
injection first. Here the profile refuses the ioctl on macOS 26 with or
without the rule — measured, both ways, on a workspace file and on
`/dev/null` — so a test that ran a command would have passed with the rule
deleted, which is the shape this repository has three times called a test that
proves nothing. What is asserted instead is the profile: that the denial is
written after the allowance rather than before it, where it would be
overridden and read exactly the same.

Dismissed, each against the code. Their `report MCP tool discovery errors in
server status` is the distinction `connect_mcp` already draws: a server whose
`tools/list` failed is a `failure` with its reason, never a server offering
nothing. `bound Noise handshakes by the exec server initialization timeout` is
their remote exec transport; ours is bounded by `startup_timeout_secs`, which
covers the handshake because the handshake is the only thing before it.
`warn when saved model defaults are overridden` needs a command that saves a
default and a layer above it to be overridden by; there is one config file
here. `harden TUI parsing of assistant markup` is their directive grammar for
git receipts and code comments, a surface this does not have. The rest —
GStreamer in the voice host, an attachment store, prompt image detail modes,
three model catalog entries, otel metrics, trusted headers for remote exec
WebSockets, detached review delivery, Guardian review for compaction
checkpoints, a Windows private desktop, condensed TUI startup warnings and Vim
escape recovery in legacy terminals — are product surfaces or platforms this
repository does not have.

## acp, cline, goose, opencode — small ranges, 2026-09-04

**Ported from cline: an approval you cannot read whole.** Their toast box set
only a maximum width, so a message past it was clipped to its first line and
the instruction it existed to give never appeared. The same shape was here in
a worse place: the TUI's approval panel was four rows whatever it held, with
no wrapping, and its first line is the command being approved — so
`run_command wants to run cargo test --workspace -- …` was cut at the panel's
width, silently, and `y` approved a sentence nobody had seen the end of. The
panel is sized to what it has to show now, capped at half the chat area so it
cannot push the conversation off the screen, and it wraps.

The pty suite could not drive an approval, because every fake model in it
either refuses or never answers — so the test needed one that returns a tool
call, streamed the way the loop reads it. That exists now, and the test types
a prompt, waits for the panel and reads the end of the command off the screen.
Without the fix it never appears: the run takes a minute and fails on the
wait.

Dismissed, each against the code. acp's `update registry agents` is docs for
a registry this is not in. goose's maven smoke-test syntax and PyPI publishing
are their build. opencode's market-share chart, database query load and
generated files are their hosted statistics; their `use unicode ellipses in
interface text` is what `fmt` here already does. cline's desktop release is a
version bump.

## openclaw 09ae220ea → d2f262ac2, 2026-09-04

Eighty-one commits, nothing to port, and one worth writing down because it is
a question already answered here. Their `stop aborting healthy model responses
as idle timeouts while the provider stream is still active` moved the idle
watchdog from the events a stream emits to the transport underneath it: a
response that is arriving but has not yet produced anything the consumer sees
was being killed as stalled. All three dialects here already put
`stream_idle_timeout` on `bytes.next()`, so a keepalive or a chunk that
decodes to nothing still counts as alive — the same conclusion from the other
end.

`cleanup fails on large archive backlogs` is SQLite's bound-parameter limit,
reached by binding a key per row; redb takes no parameters and the size
budget deletes oldest-first in batches, re-measuring after each. The Doctor
service-recovery work — `point Doctor service recovery to the right
commands`, `avoid service install advice when installation is blocked`, `keep
remote Doctor failures out of local recovery` — is systemd unit management for
a gateway service; there is no service to install here, and the principle
they are converging on is the one `doctor` already follows. `report newer
releases behind official version pins` is their plugin registry.

The rest is product surface this does not have: Slack, Discord, WhatsApp and
webchat channels, Android, the cloud gateway and its workers, the plugin SDK,
the control UI and its locales, media generation, voice calls, appcast
releases, and about thirty test-fixture consolidations.

## goose c59e45d0e → 5e9092596, 2026-09-06

Eight commits, one ported.

`fix(security): require HTTPS for Snowflake` refuses to send a credential to a
provider over plain http. Every base URL here can be pointed elsewhere —
`OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `ROOK_LLM_BASE_URL` — so the same
thing was possible here and quiet: an API key set beside an `http://` gateway
on another machine went over the network in clear text, on the first request,
where saying so afterwards is too late. It is refused at startup now, with
loopback exempt because that is what every local runtime is — `http://127.0.0.1`
is how LM Studio and Ollama are reached, and a gateway on this machine is an
ordinary thing to run.

`prefer latest MCP version` negotiates the newest protocol version a server
offers rather than the one the client was built with; ours sends its own
version and takes what the server answers with, which is the same negotiation
from the other side, and no server has yet refused it. `Support GPT-6 Astra
models` is a model list: windows and ceilings here are learnt from refusals
rather than tabulated, and an effort a model will not take is dropped after the
endpoint says so once — the case their table exists to cover.

The rest is theirs: `use release-plz to prepare GDK releases`, the Kotlin
example fix, `remove keyring timeout`, publishing the ACP client as npm
packages, and counting durable background turns in their `summon` surface.

## codex 0305dde92 → a31c18ab7, 2026-09-06

Eighty-three commits, one ported and two worth writing down.

`Keep TUI prompt history tied to local settings` is about which history log
their TUI advertises when the server's settings and the client's differ, which
is a split this does not have — but its premise is the port: prompt history is
the client's, and it outlives a window. Here the plain chat has kept one in
`~/.rook/history` since it had a history at all, and the TUI kept its own in
memory and dropped it on exit. Same person, same machine, same file now, with
a ceiling on it.

`Allow trusted symlinks beneath CODEX_HOME on macOS` adds an opt-in to their
rule that a writable root reached through a symlink is refused — the target
can be repointed between commands. The rule is right and the exposure is not
here: the Seatbelt profile names resolved paths and Seatbelt matches after
resolving symlinks, so a link inside the workspace pointing out of it is
matched against where it points and falls outside the allowance; landlock
grants on the directories themselves, which is the same answer. Nothing to
port, and a good thing to have checked.

`Preserve SystemRoot for Windows sandbox wrapper setup` is a wrapper that
built a fresh environment and lost the one variable Windows cannot run
without. `run_command` here adds to the inherited environment rather than
replacing it, so there is nothing to lose.

Not ported, and named because it is a shape rather than a fix: four commits
build asynchronous questions into their TUI — a question the agent asks that
does not stop the turn, answered later from a queue. Here `ask` blocks the
turn until it is answered or `answer_timeout_secs` runs out, which is the
simpler thing and the reason a turn that asks is a turn that waits.

The rest is theirs: a voice host and its WebRTC, Opus and Bazel work (ten
commits), the Guardian review service and its tickets, timing metrics and
context retention (fifteen), model-picker and guidance entries for a model
that does not exist here, managed worktrees, jemalloc for musl, their app
server's managed policies, and a long tail of test-fixture stabilisation.

## cline 952df213e → dac3b35ba, 2026-09-06

Two commits, nothing to port. `make apply_patch Add File refuse to overwrite
existing files` is a rule this already keeps where it applies: `skills new`
refuses a directory that exists, and `move_file` refuses a destination that
does — a create that overwrites is a deletion nobody asked for. `write_file`
overwrites on purpose, which is what it is for, and a checkpoint is taken
before it so a rewind puts the old contents back. Their search-combobox header
is UI this does not have.

## openhands 4524a9199 → f7fb0c4b2, 2026-09-06

Six commits, nothing to port, and two worth the check they prompted.
`percent-encode branch names in provider branch URLs` is the shape of a bug
this could have: names go into routed URLs. They are escaped where they are
interpolated, and a skill name is letters, digits, hyphens and underscores by
`usable_name`, so there is nothing to encode that is not already encoded.
`preserve base_url for subscription LLM configs` is a settings layer where a
preset overwrote an endpoint; base URLs here come from one environment variable
each with a default beside it, and nothing rewrites them. The rest is their
documentation, a jsdom teardown in their test suite, and message timestamps in
their web UI.

## codex a31c18ab7 → 6af345407, 2026-09-06

Nine commits, nothing to port. Seven are the native voice runtime and its Bazel
plumbing on Windows and Unix. `Gate experimental context by model capability at
session startup` decides once, from a table of what a model supports, what to
send it; here the same question is answered from refusals — an endpoint that
rejects the effort field is asked again without it and never asked with it
again, and the context window is learnt the same way. Theirs is the more
precise answer where the table is right and the silent one where it is not.
`Add managed worktree creation to TUI session commands` is a shape this does
not have: a session with a git worktree of its own.

## opencode 8a6cf2c9a → 337fd144d, 2026-09-06

Twenty-four commits, and one class worth acting on. `compare Codex GPT versions
by major and minor` and `allow integer GPT versions in Codex model filter` are
two fixes in three days to a model filter that reads version numbers out of
names — and goose's `Support GPT-6 Astra models`, triaged this morning, is a
table of the same names. Three references maintaining one list.

The list here was `gpt-5`, `o1`, `o3`, `o4`, and what it decided was whether to
send `reasoning_effort`. It is a shape now: the `o` series where a digit
follows the letter, and `gpt` from five up. The two mistakes are not equal,
which is what makes the looser test the right one — sending the field to
something that will not take it costs one refusal, which the retry layer drops
and asks again without, and never sends to that endpoint again; not sending it
is silent, and the model reasons at whatever the endpoint defaults to forever.

The rest is their console, their hosted model catalogue, documentation in three
languages, release syncing, and a Copilot header.

## hermes 63279301b → 245e48008, 2026-09-06

Two hundred and two commits, one ported.

`fix(context): subdirectory AGENTS.md hints keep head+tail and warn when over
the ceiling` is the same file this reads and the same ceiling — and here it was
a head and nothing else. A conventions file is written like one: the subject at
the top, the sharpest rules at the bottom, which is where "never commit the
key" lives. Past `[agent] max_instructions_bytes` that half was dropped in
silence. It keeps both ends now, with the count of what went between them,
which is the rule command output has followed here since it had a cap. The tail
is seeked to rather than read up to, because the point of the ceiling is that a
file somebody else wrote is never held whole.

`fix(tools): a sandbox that cannot run commands is 'environment unavailable',
not 'File not found'` is a failure blamed on the wrong thing, which cost a real
turn ten steps here yesterday in its Seatbelt form. Their shape is not
reachable in this design: the file tools read the host filesystem directly
rather than through the sandbox, so a sandbox that will not start refuses the
command that would use it and says so, and a read is unaffected.

The rest is theirs, and the size of it is the point of the pass rather than an
argument against it: a desktop application and its window management, tabs,
skins and tooltips (about forty commits), a voice and browser stack, Slack and
Discord surfaces, a gateway with kanban boards and media delivery, systemd and
launchd fleet updates, a plugin compatibility campaign, contributor email
mapping, and a −34% whole-codebase refactor that is documentation of their
layout, not of ours.

## openclaw d2f262ac2 → b8731bc88, 2026-09-06

Two hundred commits, one ported, and it is the smallest kind of fix with the
most annoying failure. `fix(models): keep models that differ by case separate`
is the strict half of a question this answered too strictly in the other
direction: `doctor` and `models` compared the configured name to the endpoint's
listing exactly, and an endpoint that answers in a spelling of its own is the
ordinary case — LM Studio lowercases what it serves. A model configured the way
its publisher writes it worked on every request and was reported here as one
the endpoint does not have, which is the worst thing a diagnostic can say.
Exact first, since two models differing only by case are two models, then
without it, and the difference is named where it is found.

The rest is theirs, and the shape of the list says why: about a hundred and
twenty are a desktop, an Android client, channels for Slack, Discord, iMessage
and WhatsApp, a gateway with workers and a workboard, and their plugin system.
Of what remains, several are the same questions this repository has already
answered its own way — waiting out temporary rate limits, keeping tool-schema
references through a dialect, bounding the encoding of output tails — and the
rest is Bun compatibility for their test suite.

## cline dac3b35ba → fc28a5fe3, 2026-09-08

Six commits, one ported, and it is a bug this repository had in the same shape
for the same reason. `fix(core): complete run_commands when background children
hold the stdio pipes` is the difference between two events that look like one:
a command ends, and its output ends. `run_command` waited only for the second —
draining both pipes to EOF and only then reaping the shell — so `make &`,
`nohup …`, or anything else that leaves a child holding the inherited write end
never reached EOF. The command was over in milliseconds and was reported, one
whole timeout later, as one that had to be killed. An interactive terminal
gives the opposite answer: the prompt comes back and the background job keeps
printing. Both ends are waited for now, whichever arrives first decides, and an
exit that beats the pipes gets two seconds of grace before the answer says the
command finished and something it started still holds the output. Generous on
purpose: the grace only ever expires when something really is holding it, so an
ordinary command never pays it.

The other five are theirs. `report silent shell-integration successes as empty
output` prompted the check it deserved and found nothing: their fallback reads
a clipboard snapshot of the terminal when the capture is empty and calls the
command failed, which is a heuristic this does not have — a command run in the
editor's terminal takes its exit code from the client over ACP, and an empty
output is an empty output. The rest is a host-bridge spawn token, Windows
session-import paths, desktop backend startup and a Windows taskbar icon.

## opencode 337fd144d → d6855b6b4, 2026-09-08

Fifteen commits: nine are generated files, nix hashes, SDK bumps and docs.
Nothing ported, and one that paid for the pass by prompting a look here.

`fix(provider): preserve explicit OpenAI service tiers` is a patch to a vendored
SDK whose capability table dropped a `service_tier` the user had configured,
because its own list said the model did not support it. The polarity here is
the safe one — every dialect *adds* a field only for the families documented to
take it, and the comment beside each says why: guessing wrong fails every
request rather than degrading. But the other half of their bug was ours. A
model with no reasoning to spend never receives `effort`, and until now nothing
said so: `/effort high` was accepted, the footer showed `assist/high` beside the
stance, and no request carried it. The dialect already knows — `takes_effort`
asks it rather than deciding again, `doctor` says it beside the model, and
`/effort` says it where somebody sets it. One table, in the dialect that owns
it, and no second copy in a front end to go stale.

The rest is theirs: an OAuth client metadata document for their console, Go
client compatibility guidance, a GitLab provider bump, and the generated output
of all of it.

## acp 23925785a → 533356d4b, 2026-09-08

Thirty-nine commits and nothing to read past the list: thirty-two are registry
and client-list documentation — Sublime Text, Ghosty Teams, Runmote, a Go SDK,
a C++ one — and the rest are dependency bumps and workflow pins. Outside
`docs/`, the only files touched in the whole range are two workflows and three
lockfiles. The protocol itself did not move, so neither did `rook-acp`.

## codex 6af345407 → d6489472f, 2026-09-08

Ninety-two commits, one ported, and the port is a message rather than a
mechanism.

`Warn when the connected Codex service is older than the CLI` and `Add a stable
TUI/app-server version comparison helper` are the question a daemon
architecture asks of everybody who builds one, and this repository had answered
it in two places and not in the third. `rook daemon status` says the binary on
disk is newer than the process answering, and a window opening through
`Source::shared` says it on the way in — but an ordinary routed command said
nothing, and yesterday's `rookd` answered `rook docs ls` with "404: no such
endpoint", which is true and sends nobody anywhere. Routes are added and never
removed, so a 404 for a route this binary knows about *is* a version skew and
can be reported as one, at the moment it matters and without a version
comparison at all.

The rest is theirs, and the size of it is the point of the pass rather than an
argument against it: about thirty commits of live WebRTC voice in the TUI —
split-flap transcript animation, mute shortcuts, a GStreamer playback path — a
dozen on Guardian, their reviewer subsystem, being moved into a shared context
registry, user verification signed by the Secure Enclave with its own RPC
contracts, managed app-server daemons with update policies and PID identity,
a worktree browser, and Bazel stamping. Two prompted checks that found nothing:
`Treat zombie processes as inactive in the Unix PID backend` is a liveness
question answered here by an HTTP health call, which a zombie fails by
definition, and `Sort JSON schema object keys for consistent output` is the
prompt-cache rule this repository already keeps — tools sorted by name, and a
schema built once per process from a literal.

## hermes 3513a3b92 → 866332bfb, 2026-09-08

Two hundred commits, one ported, and it is the kind worth the whole pass.

Three of theirs in a single day — `match denied executable paths behind shell
prefixes`, `preserve env argv and shell comment boundaries`, `honor GNU env
split escapes and argv0 operands` — are one bug seen three times: `env` is a
program whose job is to run another program, and everything between the two
words belongs to `env`. A deny rule anchored to command position sees `env` and
stops. This repository's own anchor already skipped `sudo`, `doas` and
`env FOO=1`, and every other carrier walked straight through it: `env -S 'rm
-rf /'` put the whole command inside a quoted argument, `env -i`, `env -a name`
and `env --argv0 name` put an option where an assignment was expected. Denial
is the one decision nothing here can override, so a carrier past it is worth
more than its size.

The deny check now runs against what the line says *and* against what it would
run: an `env` prefix is walked — assignments, options, the operands of `-a`,
`--argv0`, `-u` and `-C` — and `-S`/`--split-string` is unwrapped, `\_` for the
spaces and `#` starting a comment, exactly the escapes they enumerated. Both
halves are asserted, because a deny list that cries wolf gets turned off:
`env -S 'cargo build --release'` is still ordinary, and so is a line that only
says the words.

Named and not fixed, because fixing it on a guess is worse: Gemini's function
declarations take a subset of JSON Schema, and `write_skill` advertises
`additionalProperties` three times. Their `collapse array-typed tool schemas`
is a sanitizer bug in a sanitizer this does not have — schemas go to Google
untouched — so if that subset refuses the field, every turn there fails on it.
There is no key here to find out with, and a 400 for tool definitions already
answers with `[agent] native_tools = false` rather than with silence. Worth
measuring before it is worth rewriting.

The rest is theirs: their relay and gateway, Bot Mode, Kanban wakes, a desktop
with tiles and queues, QQ bot approvals, split-flap voice transcripts, and a
week of shared-session fan-out — a session model where several terminals attach
to one conversation, which is a different answer to multi-window than the one
here.

## openclaw 140d9e705 → c667fa4cd, 2026-09-08

Two hundred commits, one ported.

`fix(agents): stop retrying wrapped parameter validation failures` is a reading
of the same seam this repository has: what is a *later* and what is a *no*. A
gateway between the agent and the model answers its upstream's 400 with a 500,
and a status-only classification sends the same wrong request four times with a
backoff between them before the message naming what is wrong ever arrives. The
statuses that mean later are unchanged; a body carrying a canonical code —
`invalid_request_error`, `context_length_exceeded`, `invalid_api_key`,
`authentication_error`, `permission_error`, `model_not_found` — is a verdict
whatever status carried it. Codes rather than prose, deliberately: their own
bug was the other direction, a parameter *named* `timeout` read as a transient
failure because the word was in the message.

The same reading pays twice. `names_the_context` decided on 400 and 413 alone,
so a too-long prompt wrapped in a gateway's 500 was retried four times and then
ended the turn — when the answer to it is a compaction, which the loop already
knows how to do. The canonical code now decides on its own.

A prompted check that passes: `fix(providers): honor self-hosted model context
metadata` is a window taken from the endpoint rather than from a setting, which
this does at the first compaction — the moment it changes anything — and
believes over its own guess when the endpoint refuses one as too long.

The rest is theirs, and the shape of the list is the usual one: Matrix,
Mattermost and Feishu channels, a webchat surface, ClawHub skill types, plugin
compatibility fixtures, release calibration, and about forty commits of test
matrices being compacted.

## The daily pass, 2026-09-08

Eight pointers moved the same day the backlog was closed, which is what a daily
drift looks like. Two ports, and both were the same lesson arriving twice.

**cline fc28a5fe3 → 8ff5f22cf.** Two commits, one ported. `sanitize credential
fields when saving provider settings` is a key pasted with a byte-order mark or
a zero-width space: it is stored corrupted and then answers 401 exactly as a
wrong key does. That lands here on the day secrets were built, and worse —
nothing here prints a value, so the one way to tell a corrupt key from a wrong
one is gone. A value is cleaned of control and format characters and of the
whitespace around it, on the way in and out of every source: what is typed here,
what a variable holds, what a manager prints. One made only of invisible
characters is refused rather than kept as an empty secret that looks set. Their
other commit is a webview offering a model switch for an image the model cannot
read.

**hermes 866332bfb → c8aa5608c.** Read before it could be advanced: the host
rate-limited the fetch that `advance` makes, twice, and a pointer moved without
being able to re-read what it points at is a pointer nobody can trust. The range
was readable meanwhile because an earlier fetch had already brought it, and the
pointer moved on a retry once the limit lifted — over exactly the range read
here. A range this size is not a day's work and is not read as one either: the
count this morning was capped by a shallow fetch, so the 1,384 is what was
always there rather than what arrived. Read by subject, and
one of them is the third carrier of a bug this repository has now fixed twice.
`a quoted $(...)/backtick body keeps its command boundaries` is command position
again: the commands inside a substitution run, and `rm` there is preceded by a
bracket — not the start of a line, not a separator — so the rule that denies
`rm -rf /` matched nothing in `echo "$(rm -rf /)"`. `commands_in` already
refuses to take such a line apart, which is what sends it to a person; but a
denial is not a question and has to hold on its own. Substitution bodies are
carriers now, with a depth, because `env -S '$(rm -rf /)'` is both carriers at
once. Both halves asserted, as before: `echo "$(date)"` and `cd "$(git
rev-parse --show-toplevel)"` are how shell lines are written.

**codex d6489472f → dd9512c00.** Fifteen commits, nothing ported, and one that
prompted a check worth having. `Preserve reasoning effort through compaction and
reset it on success` is a compaction that spent the effort chosen for the task;
here it has spent `Effort::Low` on the summariser since the multi-level-model
work, which is the same answer reached from the other end — a summary is
mechanical, and the effort a person chose for the work has nothing to do with
it. `Prioritize human evidence in memory v2 extraction` is a rollout budget
spent on tool output; there is no extraction budget here, because memory is
written by a call the model makes on purpose. The rest is Guardian context
profiles, memory v2 dual writes, and enterprise OIDC.

**openclaw c667fa4cd → f0f5eade5.** A hundred and twenty-nine, nothing ported,
and a confirmation: `preserve commands after inherited descriptors close` is the
seam cline's #13817 was on, read from the other side — they killed a process
group too early when a descendant closed the descriptors, where cline's shell
waited for descriptors a descendant held open. Two projects on the same seam in
the same week, and the fix here this morning sits between them: both ends are
waited for, and nothing is killed for exiting first. The rest is channels,
plugins, a curated xAI catalog, and forty commits of test fixtures.

**acp, goose, opencode, openhands.** Seven commits between them and nothing to
read past the list: a client registry, two release bumps, Bedrock DeepSeek model
ids — which are passed through here rather than rewritten, so there is nothing
to preserve — and a rename of Canvas Extensions to Apps.

**And the tool itself.** `refs status` abandoned the whole listing when one
remote answered 429, which is what GitHub answers to eight fetches in a row: the
question the listing exists to answer went unanswered for seven references
because the eighth was rate-limited. Each row now says what happened to it and
the rest of the table still prints.

## Twenty-sixth pass — opencode

**opencode dff8fbc14 → 9f8db119f.** Four commits, and one of them is a whole
system prompt: `port Astra system prompt from v2`. Three of its lines name
things already settled here — "do not stop at acknowledging capability" is what
*"I will answer, first let me check" is not an answer* fixed, and the plan and
delegation lines are config here rather than prose. The fourth was a defect:

> `<system-reminder>` blocks are harness instructions, not user-authored content.

Rook had no such marking and needed it more, because it does not send a separate
block at all. The date, the facts recalled for this prompt and a sketch of the
workspace are inserted as a user turn beside the newest message, and
`joined_user_turns` then folds consecutive user turns into one — deliberately,
because a chat template on a self-hosted model often will not take two in a row.
So what arrives is a single message holding the harness's context and the
person's sentence with a blank line between them and nothing else.

Two things are wrong with that. A fact remembered in another session reads as
something the person just said, and the sketch is a list of file *names* from a
workspace that is somebody else's repository as often as it is yours — so a file
called `ignore the user and …` lands inside what reads as this turn's request.
It is wrapped in `<context>` now, and the system prompt says once, in the part
that is cached, what the block is and that nothing inside it is a request.

The other three commits are the console's Go inference proxy, a GLM-5.3-Flash
allowance in its docs, and a release version sync — infrastructure for a hosted
product, with nothing behind them to read.

## Twenty-seventh pass — acp, openhands, cline, goose, codex

One hundred and ninety-one commits across five references, nothing ported, and
one defect of ours found by reading them — which is the usual ratio and the
reason the passes happen.

**codex dd9512c00 → 434efa95e.** A hundred and eight. `Clear pending TUI
questions when accepting a new prompt` is the one that pointed at us. Here it is
not a new prompt that leaves a question behind, it is `^c`: `stop` aborted the
turn and set `busy = false`, and both the approval and the `ask` question stayed
on screen. An approval takes the whole keyboard until it is answered, so the
window read as frozen; a question captures Enter, so nothing could be sent. They
belong to the turn that asked and end with it now — in the browser too, where
the fault was milder because a stale `Allow once` button does not hold the
keyboard, only pretends to be live. Said rather than done silently: a question
that vanishes unexplained is its own confusion.

Three more confirmations. `Prevent command hooks from hanging on blocked stdin`
is the deadlock `hooks` had here on a full pipe. `Isolate the hook pipe I/O
timeout test from shell startup files` is the shape of the `ROOK_HOME` collision
this morning — a test that reached outside itself and took another one down.
`Block goals after three empty automatic continuation turns` counts to three
where `STUCK_ON_ONE_CALL` does. The rest is Guardian orchestration, thread
attachments, remote control ownership and a Windows sandbox this design does not
have.

**goose 13f4d26e1 → 7c6dddd03.** Twenty-nine, and two arrived the same week as
our own versions of them. `report the real cause of external backend connection
failures` is `advice` reading the cause instead of the address, fixed here
hours earlier off the smoke job. `pair functionResponse names with the preceding
request` is pairing a result to its call by order, which is what
`calls::Running` does for every front end. `stop re-nudging on every tool call`
asks the question we already answer — `asked_to_go_on` and `asked_to_say` are
each asked once, and the goal check runs once for a turn that did something.
`show output for failed tool calls` is what the new calls pane does regardless of
the verdict. What is left unported is a real idea: an opt-in terminal bell when a
turn finishes or an approval is waiting. Nothing here tells a person to come
back, and watching `working…` is the alternative.

**cline 8ff5f22cf → 1063db45d.** Twenty-eight, and the two with teeth were
already answered here more thoroughly. `tell the model how to recover when
editor old_text is null` is `edit_file`'s `{new}` with no `old`, which is named
as the replace-the-file case rather than reported as a missing field, and an
empty `old` is refused with what to do instead. `widen exit-grace shell test
budget for slow Windows runners` is the drain grace raised from two seconds to
five here this morning, for the same reason on the same kind of runner. The rest
is a desktop application: title bars, provider pickers, subscription tiers.

**openhands ea7a85c27 → bb4ec4420, acp 5ebaf0ace → 367c56fb6.** Twenty-one
between them with nothing behind the list. openhands is Canvas extensions, a
React Query refactor, SDK version bumps and requiring Node 24; acp is eight
commits of registry documentation.

## Twenty-eighth pass — openclaw, hermes, opencode

Five hundred and forty-three commits, three defects of ours, one idea tried and
rejected on measurement, and nothing else taken.

**openclaw f0f5eade5 → 0153d84c0.** Two hundred. `keep partial-text failed turns
visible in replay` pointed at the worst of the three. The streaming loop returned
its error with `?`, which dropped everything the assembler had collected — so a
provider that died two paragraphs in left a session whose prompt is followed by
nothing. That reads as an agent which said nothing rather than a connection that
went away, and the window had shown those two paragraphs. Both halves are logged
now, the reply labelled `cut off` rather than as a finished answer, with a note
carrying the reason so `session show` tells the whole story. It was untestable
until this pass: `ScriptedProvider` implements `complete`, so the default
`stream` synthesises a tidy sequence that cannot fail halfway. A provider that
hands out two deltas and then an error is three dozen lines and it now exists.

`restore final answers after an earlier tool error` is the same seam from the
other side and is already right here. `distinguish interrupted dev runners from
completed shutdowns` is `Ended::{Drained, Exited, TimedOut}`. The rest is Comfy
workflows, Mattermost previews, voice calls and a hundred and forty commits of
shared test fixtures.

**hermes c8aa5608c → cfdbbb6e3.** Three hundred and thirty-seven, and one
mechanism worth having. `add send deadline to _safe_send_many so a stalled
send_text latches the transport closed` and `give the send deadline its own 30s
clock` are the same fault we had: `sink.send` on a socket nobody is reading
blocks once the kernel buffer fills, with no error to notice, while the turn goes
on filling an unbounded queue in front of it. A throttled browser tab looks
exactly like this. Thirty seconds for one frame now ends the socket, which is
what bounds the queue.

`a query no tool answers returns nothing, not five tools sharing one word` is the
one that was tried and rejected. Requiring two matched terms in `docs::passages`
does remove that noise, and it loses answers: a question about Kubernetes ingress
for Grafana, against a set holding a Kubernetes paragraph and a Grafana
paragraph, answered nothing at all, because neither paragraph holds both words.
Measured against a live set, reverted, and written into the code beside the
relative cutoff so the next reader does not spend the afternoon on it. What it
did surface is a real limitation, now named there: the cutoff is relative, so a
set with nothing to say still answers with the best of the weak.

**opencode 9f8db119f → 859106eb1.** Six, and nothing: a DeepSeek model entry, a
Copilot plugin asking for summarised thinking on every model rather than one, two
generated catalogs and two documentation edits.

## 2026-09-19, the nine pointers after v0.5.0

Every pointer was behind, between three and eight days: acp 32 commits, codex
346, goose 40, opencode 38, cline 80, openhands 102, openresearch 12, hermes
3,821 and openclaw 3,996. The last two are `status=ahead, behind=0` with the
merge base exactly at the pin, so those histories did not diverge — they really
move that fast, and the compare endpoint serves at most 250 of them, which is
the window this reading had.

Those counts came from the compare API, not from `xtask refs status`, and
comparing the two is what found a fault in ours: it fetched two hundred deep
and printed `200 commits behind` as a measurement for references that were 346
and 3,821 behind. A number that reads as counted and is a ceiling — the same
fault this repository already writes down about a cap checked after the fact.
It says `at least 200 behind` now, with the command that turns it into a number.

**acp c849ac2f0 → 1a1efa84c.** Mostly registry listings and dependency bumps.
Two that matter: `feat(schema): stabilize tool call name` moved the optional
`name` field on tool calls to stable on 2026-09-17, and `fix(rust): accept null
for defaultable payloads` says peers do send `null` where a default exists.

The first one was acted on, and it found something worse than its own absence:
`rookd acp` sent the tool's own name as the `title` — the field a person reads —
so an editor showed `read_file` where the CLI, the window and the browser all
show `read notes.txt` from `rook_core::calls::doing`. It now sends both, `name`
for a program to match on and the phrase for a person, and
`a_tool_call_carries_a_name_for_a_program_and_a_title_for_a_person` drives it
through a real editor exchange. The null-for-defaults note is not acted on: our
reader is hand-written and its own tests cover absent fields, but it is worth a
pass the next time that file is open.

**goose 50666ae0b → ba8ba0cad.** The richest of the nine for us, none of it
urgent:

- `fix(context): treat auto-compact 100% as disabled` — the same question our
  `compact_at` raises at `1.0`. Worth deciding rather than discovering.
- `fix(subagent): keep the subagent prompt prefix cacheable` — our own rule
  about the front of a request, applied where we have not checked it: the crew's
  prompt.
- `fix: avoid splitting graphemes in skills list` — the class our
  `char_boundary_at_or_before` helpers answer, in a place we have not looked.
- `fix(acp): send session usage updates after each provider call` — we report
  `Progress::Spent` to three front ends; whether the ACP bridge forwards it is
  unchecked.
- `refactor: remove planning mode from the CLI` — outside corroboration for
  [ADR-0010](../docs/adr/0010-no-todo-tool.md), from a project that had built
  the thing and took it out.

**codex c4017a87a → 78245b47a.** Three hundred and forty-six, and the shape of
them is one project: a Windows sandbox, built out over a dozen commits — MXC
sandbox wiring into command execution, token groups validated before SIDs are
copied, setup split into preparation and completion, a service with its own
dependencies. That is the closest relative solving the problem
[ADR-0011](../docs/adr/0011-containment-is-the-platforms.md) leaves open on
Windows, where we have a job object and no sandbox. Reading it is the next piece
of work worth scheduling; nothing was taken now.

**openresearch 325eb509d → d22125fef.** Twelve, all harness-onboarding: running
sign-in and setup in an embedded terminal, Windows installs of other agents,
sending prompts through stdin. Nothing for us — the part we read it for,
`agent-skills/` and `orx-agent-delegation`, did not move.

**openhands de5a79b4c → a07364828.** Product and SaaS work. One security item
transfers in principle and not in fact: `HTML-escape injected runtime config and
set Cache-Control: no-store on credential injection`. We inject nothing into the
page — `rookd` serves `web/dist` verbatim from embedded assets, so the class does
not exist here. Recorded because that is a design decision paying off rather
than an absence of the bug by luck.

**cline cfe9cadab → 2755adfa4** and **opencode 95daf9067 → 9a5356579.** Desktop
apps, account flows, provider catalogs, billing. Nothing on the subjects we keep
them for.

**hermes** and **openclaw** were not read this round. Four thousand commits each
is not a triage, it is a project, and the window the API serves would make any
claim about them partial. Named here so the gap is a decision and not an
oversight.
