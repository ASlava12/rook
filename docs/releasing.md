# Publishing the binary workspace

Rook releases GitHub binary archives, not crates.io packages. Follow
`skills/rust-release/SKILL.md` for the source preflight and version/lockfile
update. Keep the English and Russian README introductions and versioned notes
in `docs/releases/` consistent with the package version.

The `periodic release` workflow checks `main` every three hours, at minute 17
UTC. If `main` still points at the current published release, it skips the
build. Otherwise it prepares the next patch version, or uses a newer version
already prepared on `main`. It runs CI on the exact candidate before tagging,
builds the draft through the same five-target release workflow, and downloads
the draft for archive verification and Windows runtime probes. A failed gate
leaves the release unpublished. A subsequent run can resume a draft created by
this workflow. Before a tag exists, a retry refreshes the generated notes for
the new candidate when `main` has moved. Manual edits to the notes take
precedence. Existing manual tags stay with the manual release process.
Run the workflow manually with `dry_run` to check the selected version without
changing Git or GitHub.
If hosted macOS ARM runners are unavailable, manual dispatch can set
`macos_intel=true`. The macOS suite then runs natively on Intel, cross-checks
ARM against the macOS SDK, and builds both macOS packages on Intel.

A successful push CI run for the current `main` also checks the release cadence.
After three hours without a publication, it can request a periodic release
when no release run is active. The planner checks the CI revision and the
publication time again before preparing the candidate.

The source must pass formatting, workspace/all-target clippy and workspace
tests. Inspect all ten required platform and standalone-web CI jobs on the release revision;
the optional model smoke is separate evidence, including its failures.
Its [preparation step](../xtask/probes/model-smoke/README.md) requires a complete
pull response and confirms the requested model is available. HTTP 200 alone is
insufficient; a preparation failure stops before scenarios and is recorded
separately from model task failures. Offline preparation regressions run in the
required Linux gate.
The smoke's endpoint check, scenario turns and transcript reads set both
`ROOK_HOME` and `ROOK_CONFIG_DIR` to the scenario's temporary directory. An
inherited config override must not replace the requested model, eight-step
limit or disabled server installation. This isolates the scenario config;
provider endpoints and credentials still follow the normal config machinery.
On failure, diagnostics read the latest root session and at most two of its
direct children, including verifier sessions. Each read covers up to 40 newest
events with 1200-byte body previews. The display keeps the beginning and end
within 80 lines for the root and 40 per child, with omitted lines marked. These
are bounded excerpts, not a complete transcript or an independent verdict.
The Linux CI job also runs the pure-Python archive verifier regressions.

An annotated stable `vX.Y.Z` tag triggers `.github/workflows/release.yml`.
Five target builds check binary runtime linkage, package the binaries and
bundled skills, and create a **draft** GitHub release containing five archives
and `SHA256SUMS`. Before draft creation, the collected archives pass the
repo's Python verifier against the source skills and build identity. A
successful build does not publish that draft.

Manual workflow dispatch builds downloadable workflow artifacts only. Its
optional `source_tag` rebuilds an existing stable tag without moving it.
Every archive's `BUILD-INFO.txt` records the checked-out source commit, workflow
recipe commit, target, flags, compiler and run URL. Retain both commit identities
when the recipe differs from the immutable tagged source.

Download the GitHub-hosted draft assets into an isolated verification directory:

```sh
gh release download vX.Y.Z --dir /path/to/release-verification
python3 xtask/probes/release-packages/verify.py /path/to/release-verification \
  --skills /path/to/tagged-source/skills --web /path/to/tagged-source/web --version X.Y.Z \
  --source-commit SOURCE_SHA --recipe-commit RECIPE_SHA \
  --run-url https://github.com/OWNER/REPO/actions/runs/RUN_ID
```

Verify all five archive checksums against `SHA256SUMS`, safe archive paths,
expected binary architectures, source/recipe provenance, package versions and
the exact bundled skills and standalone web resources from the tagged source.
Omit `--web` only for historical packages that embedded the interface and have no
standalone web component. Linux binaries must have no
ELF interpreter or shared-library dependencies; Windows binaries must not
import the dynamic C runtime. Both host binaries must report the package
version and pass the owned runtime checks for the changed behavior. Record
which targets ran natively and which received archive/linkage checks.

Use the extracted binaries and isolated test state for runtime checks. The
installer changes a user's installation and is not the artifact test runner.
Retain the verified SHA256s and native probe results in the release evidence.
When the standalone interface or agent integrations change, run
`node xtask/probes/web-workspace/run.mjs --bin-dir /absolute/extracted/bin --web-dir /absolute/extracted/share/rook/web`
on Windows with an installed Chromium browser. This uses the downloaded daemon
and UI, isolated state and a fixture provider; it checks HTTP/MCP tasks, approvals,
reconnects, project switching and independent UI shutdown. Preserve its JSON result.
For selected CLI integration fixtures, set `ROOK_TEST_BIN_DIR` to the absolute
extracted `bin` directory and run these exact `rook-cli --test cli` cases:

- `remote_agents::two_owned_daemons_exchange_agent_tasks_and_live_messages_and_keep_receipts_after_restart`
- `unicode_history_search_keeps_original_coordinates_locally_and_through_the_daemon`
- `model_call_cli::registered_secrets_are_scrubbed_in_native_compaction_requests_and_saved_prose`
- `model_call_cli::model_call_native_compaction_adds_its_own_purpose_without_rewriting_earlier_snapshots`

Use `cargo test -p rook-cli --test cli NAME -- --exact`. Their common runtime
helper requires the matching daemon version and never rebuilds the supplied pair;
the compiled helper only seeds/verifies private data. This override does not cover
every CLI test. Record both extracted binary hashes before and after the probes.
Keep the packaged built-in skills enabled during artifact checks. Their catalog
adds Markdown headings between individual JSON source envelopes; provider fixtures
must scan the source lines rather than treat the whole context as a JSON stream.
If a test-only fixture repair is needed after tagging, retain the original failure
and record the verification-helper commit separately from the immutable binary
source and build-recipe commits. Confirm that the repair changes no shipped code
or resources and that the supplied binary hashes remain unchanged.
Run `xtask/probes/deferred-work/run.py --bin-dir /absolute/extracted/bin` as well;
retain all 22 conditions, including execution in a different workspace, restart,
capacity and guidance. A successful fresh run does not explain the historical
0.21.21 queue timeout; retain that uncertainty separately in release evidence.

The [archive verifier](../xtask/probes/release-packages/README.md) can extract and
check Windows host versions with `--host`. Run the
[owned dialog probe](../xtask/probes/browser-dialogs/README.md) on the extracted
CLI when browser behavior changes, alongside the managed-work probe.
When ACP payload handling changes, run the
[owned ACP null/default probe](../xtask/probes/acp-null/README.md) on the extracted
CLI. Require all twenty-eight flags, including the independent read/write
capability matrix, malformed/error controls, required
read/output content, terminal exit evidence, single normal cleanup and durable
uncertain-effect recovery.
Its editor buffers and provider are
local fixtures; it does not establish compatibility with a particular editor.
When credit-limited provider recovery changes, run the
[owned credit-output probe](../xtask/probes/credit-output/README.md) against the
extracted CLI. Require all ten flags: one useful smaller-budget retry, bounded
repeated/bad-budget refusals, unchanged owned workspace and unchanged binary.
When retry scheduling changes, run the
[owned concurrent retry probe](../xtask/probes/retry-jitter/README.md).
Require all eight functional flags and retain the physical request timings.
Arrival spread is observational, not a statistical pass gate; deterministic
injected-sampler tests establish jitter's wait bounds. Use the extracted CLI and
preserve its SHA256 before and after this probe.
  When provider retry observations change, run the
  [owned provider-wait probe](../xtask/probes/provider-wait/README.md).
  Require all eight flags in both main and auxiliary modes on the extracted host CLI and
  daemon; retain the actual request times, status snapshots and binary hashes.
  When Retry-After interpretation changes, run the
[owned HTTP-date probe](../xtask/probes/retry-after-date/README.md) against the
extracted CLI. Require all eight flags, including a physical retry no earlier
than the specified date, numeric-delay preservation and bounded invalid/distant
date fallbacks.
When checker history acquisition changes, run the
[owned checker-history probe](../xtask/probes/checker-history/README.md) against
the extracted CLI. Require all ten flags, including an actual stage exceeding
the retention limit, explicit omitted-range coverage and old proof read back by
the checker through `session_recall`.
When version discovery changes, run the
[owned environment-probe fixture](../xtask/probes/environment-startup/README.md).
Require all eight flags on the extracted host CLI: exact maps, one execution per
inventory entry, finished probes, observed parallel execution, the four-probe
cap, no model calls and unchanged workspace/binary. Record timing as observation,
without a speed threshold.
When version output/deadline handling changes, run the
[owned version-capture fixture](../xtask/probes/version-capture/README.md).
Require all eight flags on the extracted host CLI, including the thirty-second
inherited-pipe control, accepted stdout/stderr versions, rejected combined/
individual output floods, exact calls, owned holder retirement and unchanged
workspace/binary.
When language-server startup changes, run the
[owned daemon LSP probe](../xtask/probes/lsp-startup/README.md) against the extracted
daemon as well. It checks shared-pool behavior through ordinary chat sockets.
When PATH language-server discovery changes, also run the
[owned LSP detection fixture](../xtask/probes/lsp-detection/README.md) on the
extracted host CLI. Require all eleven flags, including the still-running
admission and descendant retirement after both successful and refused parents.
When discovery parallelism changes, run the
[owned discovery-pool fixture](../xtask/probes/lsp-discovery-parallel/README.md)
on the extracted host CLI. Require all eight conditions: overlapping probes,
the four-probe bound, exactly five valid calls, retirement before fixture cleanup,
stable language output order and HTTP/workspace/binary isolation. Preserve the
separate status/descendant and workspace-admission fixtures. Record timings as
controlled observations without a speed gate or global startup deadline claim.
When support diagnostic metadata handling changes, run the
[owned diagnostic metadata fixture](../xtask/probes/diagnostic-metadata/README.md)
on the extracted host CLI/daemon pair. Require all eighteen conditions, including
readable neighbor/activity preservation, bounded primary/ancestor handling,
remote explicit-ID listing bypass and unchanged saved records/bodies. Its
compiled helper seeds/verifies private data; report reads must use the extracted
pair, with their SHA256s preserved.
When workspace admission for language-server discovery changes, run the
[owned workspace fixture](../xtask/probes/lsp-workspace-detection/README.md) on
the extracted host CLI. Require all twelve conditions, including no probes for
notes-only folders, exact per-language calls, mixed ordering, explicit overrides
and refusal. Preserve the separate eleven status/descendant-retirement checks.
When skill-source caching changes, run the
[owned source identity fixture](../xtask/probes/catalog-source-identity/README.md)
on the extracted host CLI. Require all ten flags, including three physical
remote fetches, correct warm reuse/refresh, the unchanged legacy cache and exact
manifest/resource bytes after explicit-origin installation and saved-origin update.
When cache-install ownership changes, run the
[owned background-install probe](../xtask/probes/lsp-install/README.md) on the
extracted daemon. Two ordinary workspace chats must share the physical download
while retaining their own finished background receipts; require all ten flags.
When cache writer coordination changes, also run the
[independent CLI publication probe](../xtask/probes/install-publication/README.md)
against the extracted CLI. Both same-version and different-version callers must
succeed, with checked final payload/tag and no cache mutation after digest refusal;
require all eight flags.
When release-tag validation changes, run the
[owned CLI metadata probe](../xtask/probes/release-metadata/README.md) on the
extracted CLI. Its isolated refusals must precede all asset-download requests.
When model-terminal admission changes, run the
[owned daemon terminal probe](../xtask/probes/model-terminal/README.md) against
the extracted daemon. The first two incomplete chats must stop without tool
effects or further model requests while preserving partial text and reported
usage. A third chat must retain its earlier confirmed action while refusing an
unconfirmed forced final answer before writing the output artifact. Require all
twelve check flags.

When Anthropic image conversion changes, run the
[owned legacy image replay](../xtask/probes/anthropic-image-only/README.md) on
the extracted host CLI/daemon pair. Require all eight conditions, including
ordinary CLI/WebSocket completion, exact image bytes, both cache TTLs and
unchanged original saved input. The helper only seeds/verifies private data;
the requested binary pair performs all provider requests.

When release-asset transport changes, run the
[owned CLI recovery fixture](../xtask/probes/asset-download-recovery/README.md)
on the extracted host pair. Require all twelve conditions, including ordinary
same-version force update, exact resumed/restarted payloads, bounded attempts,
refused invalid ranges/digests, complete installation-tree preservation on
refusal and retained previous files. The provided pair must remain unchanged.

When command-output presentation changes, run the
[owned Cargo capture fixture](../xtask/probes/cargo-output/README.md) on the
extracted host CLI/daemon pair. Require all twelve conditions, including both
frontends, explicit raw output, four checked original captures, exact physical
commands, preserved diagnostics/exit codes and workspace
boundaries. The helper emits controlled compiler-shaped output; it does not
establish real-model performance or arbitrary Cargo log compatibility.

When local crate API selection changes, run the
[owned crate identity fixture](../xtask/probes/crate-identity/README.md) against
the extracted host CLI/daemon pair. Require all twelve flags, including source-root
link refusal, ambiguity
refusal, explicit version selection, wrong-cache exclusion, normal model/tool
completion and unchanged workspace/cache trees and binary bytes.

When local documentation or automatic build notes change, run
`xtask/probes/local-build-notes/run.py` on the extracted host pair and require
all fifteen flags. Both ordinary CLI and daemon chat must retain cited,
deduplicated advice, exact requested-version refusal, local hit/miss/refresh
behavior, oversized-set omission, bounded model requests and unchanged binary,
workspace and documentation-object bytes. The helper only seeds/verifies private
cache data; all source URLs and search endpoints point at the owned loopback
server. It emits controlled compiler-shaped output and does not measure model
quality or replace the real Cargo regression test.

After the source gates and downloaded-draft checks pass, publish that same
draft, without rebuilding or replacing its tested archives:

```sh
gh release edit vX.Y.Z --draft=false --latest
```

Download the public assets once more and confirm their SHA256s match the
verified draft. Record the public URL, source and recipe commits, workflow run
and verification limits in the release notes or linked verification ledger.
