# Rook

[Flutter preview for Windows and Android](app/README.md) · Native desktop chat, terminal and direct phone pairing.

[Rook 0.27.1](docs/releases/0.27.1.md): periodic patch release

[Domain network policy with OS containment](docs/domain-network-policy.md).

Direct remote SSH file authority: [configuration and recovery limits](docs/ssh-native-workspaces.md).

[English](README.md) · [Русский](README.ru.md)

An autonomous agent whose memory you can actually read.

Rook is a general-purpose local agent — coding, research, automation — written in
Rust and shipped as two static binaries with no runtime. It stores everything it
does in a compact, content-addressed store, and it treats *inspecting* that store
as a feature rather than a debugging afterthought: a CLI, a terminal browser and a
web UI, all views over the same engine.

> **Status: young, and honest about it.** The storage layer, the skill system,
> the inspection tools, the agent loop, streaming, MCP, LSP and ACP are
> implemented and under test — including whole turns driven over a real socket
> against a server that speaks the provider's dialect. A capable model has now
> driven it end to end: read the file, take the checkpoint, make the edit, run
> the compiler, and answer a goal check — one model, a handful of turns, which
> is a beginning and not a track record. Nothing below describes something that
> does not exist, and what is missing is listed under
> [what is not done](#what-is-not-done-yet).

## Why another one

Every design decision here traces to a specific, public failure in an agent people
actually run — an SQLite log that writes terabytes a year, a checkpoint feature
implemented as `git add .` over a 45 GB workspace, tool schemas that cost 5,000
tokens a turn, a context overflow with no recovery. The research is written up with
citations in **[docs/research/agent-landscape.md](docs/research/agent-landscape.md)**.

Three things follow from it.

**Memory is compact by construction.** Content addressing, zstd dictionaries
trained per object kind, and small objects inlined into the index. On a synthetic
transcript of 3,000 turns and 320 tool results over 64 distinct files:

```
logical bytes written by the agent :    23.31 MiB
  after dedup (distinct objects)   :     5.29 MiB
  cold store, standalone zstd      :     0.63 MiB   ratio  8.4x
  warm store, trained dictionaries :     0.14 MiB   ratio 37.1x
  on-disk total (index + objects)  :     4.02 MiB
  end-to-end (logical -> on disk)  :     5.8x
```

Reproduce it yourself: `cargo xtask compaction`.

**Memory is inspectable.** `rook store stat` tells you what your history costs and
where it went. `rook session show` prints any transcript by sequence number.
`rook store cat` prints any object. What the agent has learned about you is a list
you can read and delete from, because a fact nobody can remove is one that quietly
steers every later turn. The TUI and the web UI show the same data.

**Skills are versioned and environment-aware.** A skill declares the environment it
is valid in — OS, userland, arch, language and tool versions — and can carry
platform-specific bodies instead of forking into `deploy-linux` and
`deploy-windows`. Every edit can be captured, diffed and rolled back.

## Install

Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/ASlava12/rook/main/install.sh | sh
```

Windows:

```powershell
irm https://raw.githubusercontent.com/ASlava12/rook/main/install.ps1 | iex
```

The script downloads the build for this machine, checks it against the release's
`SHA256SUMS` and refuses to go on if they disagree, and copies two binaries and
the built-in skills under `~/.local` — nowhere else, and with no privileges. It
does not edit your shell's configuration; it tells you if the directory is not on
your `PATH`. `ROOK_PREFIX` puts it somewhere else, `ROOK_VERSION` pins a release,
and the script is a hundred readable lines in this repository if you would rather
look before piping it anywhere.

From source, which needs a Rust toolchain and a C compiler (two dependencies
vendor C — see [docs/platforms.md](docs/platforms.md)); no Node, no Python, no
Docker:

```sh
git clone https://github.com/ASlava12/rook && cd rook
cargo xtask dist               # builds, packages the built-in skills, prints the sizes
```

Two binaries, no runtime and no shared libraries — 8.2 MiB and 7.5 MiB at the
time of writing, which `dist` prints so the number here can be checked rather
than believed.

Everything it keeps — sessions, memory, skills, downloaded language servers —
goes in one directory, because that is what somebody backs up, copies to another
machine and inspects when they want to know what the agent knows. On unix it is
`~/.rook`; on Windows `%LOCALAPPDATA%\rook`, Local rather than Roaming because a
roaming profile is copied to a server at every logon and this is gigabytes. An
install that already has `%USERPROFILE%\.rook` from an earlier version keeps
using it rather than being moved, and `rook doctor` says which one is in use.
`ROOK_HOME` moves the lot; `ROOK_CONFIG_DIR` moves `config.toml` alone, for a
configuration kept in a dotfiles repository — `secrets.toml` does not follow it,
being nothing but credentials.

Settings are read in three layers, each winning the keys it names over the one
before: the machine's (`/etc/rook/config.toml`, `%PROGRAMDATA%\rook\config.toml`),
the person's, and the project's (`<workspace>/.rook/config.toml`). Merged key by
key, so a project that sets one thing keeps everything else you chose.

The project's layer is read with less authority than the other two, because it
arrives with the repository — whoever wrote it is not necessarily whoever is
running the agent, which is the same reason `<workspace>/.env` is not read at
all. It may say how to work in this codebase: `max_steps`, `effort`,
`plan_first`, the compaction and budget settings. It may not say what the agent
is allowed to do, where its secrets are, what it may start, or which model its
conversation goes to. `sandbox.deny` and `sandbox.ask` are the exception and are
*added to* rather than replaced, because adding to them can only narrow — a
project can forbid `make deploy` here and cannot unforbid `rm -rf /`. What a
project asked for and did not get is listed by `rook doctor` rather than dropped
in silence.

Releases carry `x86_64` and `aarch64` builds for Linux (static, musl — they run
on the distribution you have rather than the one the runner had), `x86_64` for
Windows, and both architectures for macOS. FreeBSD is a supported target that
builds and tests in CI and has no published binary yet: build it from a clone.

### Keeping it current

```sh
rook update --check     # what is published, and what is running
rook update             # fetch it and put it in place
rook update --rollback  # put back what the last update replaced
rook skills update      # bring installed skills up to what their source offers
```

`rook update` asks GitHub for the latest release, compares it as a version
rather than as text, and does nothing when this build is not behind — a clone
of the repository is usually *ahead* of the last release, which is neither up
to date nor behind, and it says which. On a supported platform the releases
carry no binary for — FreeBSD — `--check` still says what is published and that
it is newer, because not being able to fetch a version is no reason not to know
one exists. When there is something newer it fetches
the archive for this machine, checks it against the SHA-256 the release lists
before anything is written, and replaces `rook`, `rookd` and the built-in
skills beside the running binary.

An interrupted release body can resume its missing range, with at most three
attempts within one ten-minute fetch budget. A server ignoring Range triggers a
full restart; size and SHA256 checks still precede installation. See the
[download recovery contract](docs/asset-download-recovery.md) for limits.

What it replaced is kept beside what replaced it — `rook.previous`,
`rookd.previous`, `skills.previous` — and `rook update --rollback` puts it
back, asking the network nothing, because the version to go back to is already
on the disk and a rollback that needed GitHub to be reachable would be
unavailable exactly when an update has gone wrong. It is a toggle: what was
running becomes the kept one, so running it a second time undoes it. The reason
to roll back is usually a guess, and finding out the version was not the
problem should not cost you the version.

Each replacement is a rename rather than a write over the top, which is the only
spelling that works on Windows, where a running `.exe` cannot be overwritten,
and the only safe one on macOS, where the code signature is cached against the
inode. The `rook` and `rookd` already running keep the bytes they started with
until they are restarted, and the command says so rather than implying
otherwise. If rook came from a package manager the rename will be refused, and
the error says to update it with that instead.

`rook skills update` is the same idea one layer up, and it is careful about the
same thing: a skill that came from a source and has been *edited here since* is
somebody's work, so it is left alone and named — an update that discarded it
would be destroying the reason it was installed. A skill written here never came
from a source and is not the command's business. Told apart by comparing content
against the snapshot taken when it was installed, so no clock has to be right;
`rook skills history <name>` shows what it came as.

## Use

```sh
rook init                                  # create ~/.rook, config, store
rook doctor                                # environment, what contains a command, model reachability
rook config check                          # what the file says that is not a setting, and which endpoints answer
rook models                                # what the configured endpoint serves

rook                                       # talk to it
rook ask "What does git restore --staged do?"  # one response, no tools or session storage
rook ask --progress --timeout 600 "Explain this error"  # seconds, including stdin and MCP
# Optional status goes to stderr every two seconds and at stage changes.
# received_bytes counts HTTP response body bytes, which may stay at zero
# until the provider replies. Timing out does not undo remote actions.
rook ask --json --file src/main.rs --estimate "Review this code"
rook ask --json --budget 6000 --max-output-tokens 3000 --continuations 1 "Explain the algorithm"
# Standalone --json writes one object on success or failure. Errors exit nonzero.
# Check ok, complete, error.code, finish_reason, partial_answer, usage and request_id.
# A max_tokens error may have no visible text. Reasoning text is never a fallback.
# --progress ends with event=final on stderr. --timeout covers the whole operation.
# Optional limits in seconds include --connect-timeout, --headers-timeout (from dispatch),
# --first-byte-timeout (after headers) and --idle-timeout (between body chunks).
# --effort low uses a declared mapping. --reasoning-budget N selects the largest
# declared numeric level at or below N per request. Unsupported controls fail early.
# --budget limits generation including reasoning across requests. Retransmitted input
# costs extra. A missing output count reserves the full attempt. Usage can be null.
# Extra calls require --budget and are unavailable with MCP. --continuations needs
# visible text after max_tokens. --retries covers connection failures, phase timeouts
# and HTTP 502–504. Then --fallback aliases are tried in order for --fallback-on
# conditions. The overall timeout ends the request.
rook ask --fallback qwen4 --fallback-on transport,timeout --budget 8192 "Review this code"
# Set model = "qwen38flash" under [ask_profiles.fast] in the config, optionally with
# max_output_tokens, budget, timeout and effort. CLI flags override these settings.
rook ask --profile fast --lines src/main.rs:1-20 --estimate --json "Review this code"
# --lines is repeatable. Both line numbers are one-based and inclusive.
# --batch accepts 1–64 questions, splits the budget evenly and times each question
# separately. JSON results preserve input order. models summarizes this batch.
printf '%s\n' '["What does this do?", "Find bugs"]' | rook ask --batch --jobs 2 --file src/main.rs
# --file is repeatable and relative to -C. Files and question share 128 KiB.
# --estimate is local and approximate. It does not contact the provider.
printf '%s\n' uptime | rook check-command --stance autonomous --json  # Evaluate a command against the local rules without executing it
# With no prompt argument, ask reads up to 128 KiB from stdin.
# Use --instruction for a system prompt or --json for {"answer": "..."}.
# Use --max-output-tokens 8192 for a longer answer. The default is 4096 per call.
# Each call fits the estimated remaining context, including MCP schemas and results.
# Plain output stays empty on failure. With --json, check ok and partial_answer.
# Provider and response errors include a local request_id, stage and round.
# JSON also includes usage.input and usage.output across all rounds, or null when unavailable.
# For embedding, rook ask --mcp-stdio reads a {"prompt":"..."} line,
# calls the parent MCP server over the same pipes (up to four tool calls)
# and ends with an {"answer":"..."} line. Only parent tools are available.
# Set maxCalls in the first JSON line (1 to 4) to limit calls before the final answer.
rook run "summarise what changed in src/"  # one turn, streamed, for scripts
rook chat --session last                   # pick up where you left off here
rook session show last                     # `last` works wherever a session does
cargo test 2>&1 | rook run "why does this fail?"   # stdin joins the prompt
rook --json run "..." | jq .outcome.reply  # one object: reply, tokens, changes
                                           # exit 2 if the turn did not finish
rook tui                                   # the conversation, with ^p for everything else
rook tui --session last                    # open this workspace's saved conversation
rook checkpoint create before-refactor     # or `c` in the TUI's Checkpoints tab
rook docs add redis                        # read its documentation once, answer from it after
rookd                                      # http://127.0.0.1:7717 — API, WebSocket, MCP
node web/serve.mjs                          # http://127.0.0.1:3000 — separate web UI
rook tui                                   # F4: scheduled tasks and their sessions
rook task schedule "Check CI failures" --when "weekdays 09:00" --timezone Europe/Moscow
rook task steer TASK_ID "Keep API compatibility"          # durable correction + receipt
rook task show TASK_ID                                    # progress and acknowledgements
rook daemon status                         # where it is, and whether it is this build
rook update                                # a newer release, if there is one; keeps the previous beside it
rook daemon restart                        # after an upgrade; names any turn it ends
```

The [standalone web workspace](web/README.md) updates independently of the Rust
binaries. Node is needed only for its optional local host. For application and
assistant integrations, see the scoped [agent HTTP API and MCP server](docs/agent-api.md).

The TUI Sessions panel groups conversations by default. Press `x` to see
the full tree. Children waiting for input stay visible in compact mode.
Press `w` to highlight the next waiting session and Enter to open it.
The list shows counts of approvals, questions and private inputs.

TUI data panels refresh in the background. Live input counts clear on
read failure. See [panel refresh behavior and limits](docs/tui-panel-refresh.md).

The browser is a front end, not a viewer: the chat resumes any session, stops a
turn, answers the agent's approvals and questions in place, and renders what
the model says; a session being written by a terminal is read live from the
sessions tab, which can hand it to the chat. The stance and effort selects are
the engine's own lists. With permission, a turn that stops to ask for a person
sends a notification, which is the case for one: an autonomous run in a
background tab. Its hand-written HTML and ES modules are served separately with
no bundler or installation step. `rookd` remains a Rust-only API backend
([ADR-0016](docs/adr/0016-separate-web-and-agent-integrations.md)).

In a conversation, slash commands reach the same engine the subcommands do:

```
/btw <question> ask about the work without joining the conversation
/goal [text]    what this session is for; the agent is told
/model [name]   which endpoint from `[models]` the next turn runs on
/stance [name]  how much latitude: readonly, assist or autonomous
/context        what this conversation costs, and of what
/skills [name]  what applies here, or one skill's body
/undo           rewind past the last exchange, files included
/rewind <seq>   rewind to a point in the transcript
/session  /mcp  /jobs  /diff  /new  /help  /quit
```

`/btw` answers from what the agent already knows — no tools, one call — and its
answer never enters the context the agent carries forward, though it is still in
the transcript. Ctrl-C stops the turn in flight without leaving; whatever it
already did stays in the log.

In the TUI, [side questions](docs/tui-side-questions.md) can run while the main
turn continues, subject to the configured provider concurrency limit.

In `rook tui`, **Ctrl+E** opens a list of installed console editors; choose with
the arrows and press Enter. The last successfully used editor comes first, even
after restarting Rook. `VISUAL` and `EDITOR` can also name a terminal editor with
arguments (for example `emacs -nw`); commands are run directly, without a shell.
The draft opens as a temporary Markdown file. Save and close the editor to put
the text back in the input box, without sending it. Esc cancels the picker;
End moves to the end of the input line. Draft files must be UTF-8 and at most
1 MiB. On an editor/read error the original draft stays in the box and Rook
shows the path of the retained file so edits can be recovered.

**Ctrl+Z** undoes a draft edit and **Alt+Z** redoes it, including a whole paste or
the text returned by the external editor. This does not rewind files. Configure
named actions and the bounded undo history under `tui` in `rook config edit`;
the palette and help show the active shortcuts. See
[terminal keys and prompt undo](docs/tui-keybindings.md).

A window joining a running session recovers its recent output and currently
pending approvals/questions. A slow window refreshes from a bounded live
snapshot, preserving its unsent draft; resolving a question in another window
removes the stale control. Closing the window leaves the daemon's turn running.
If older live output no longer fits, the refresh says so; saved conversation
history remains available through `rook session show` and the history pane.
Remote `rook run --json` reports partial live output as `live_view_truncated`.
Tune delivery and replay under `server.chat_queue_events`, `server.chat_queue_bytes`,
`server.chat_replay_events` and `server.chat_replay_bytes` in `rook config edit`.
`user_input` controls the count and byte limits for unanswered requests.

Typing while a turn runs steers it rather than waiting for it: what you send
reaches the model at its next step, so a turn heading the wrong way can be
corrected without throwing away what it has already done — and if the turn has
work out with sub-tasks, every one of them hears it too. The line is marked
`✓ taken up` when the turn actually puts it in a request, because a request
already sent cannot be added to and how much of a step is left is not something
the window knows: without the tick the wait has no visible end. In the TUI and
in the browser, which are the two front ends that can take input while one is
running.

### Reading what the agent remembers

```sh
rook store stat                # size, compression ratio, breakdown by kind
rook store ls --kind file      # objects, newest first
rook store cat 4f2a9b          # any object, by short hash
rook store gc --dry-run        # what is unreachable
rook store prune --dry-run     # what the retention policy would drop

rook search "the CRLF fix"            # across every transcript, ranked
rook session recall "LPIC"            # bounded conversation discovery in this workspace
rook session recall '{"session":"01JQ…","around":1190}'
rook session ls
rook session show 01JQ… --from 0 --limit 50
rook session show 01JQ… --json | jq '.[] | select(.kind=="tool-call")'
rook session context 01JQ…            # what the conversation costs, and of what
rook session history last            # most recent page, oldest to newest
rook session history last --before 1200
rook session find last "connection refused" --json
rook session entry last 1190 --offset 4096
rook session quote last 1190          # attributed source text; never sends it
rook session export-html last --from 1180 --through 1200 --output review.html
```

History pages have `previous` (exclusive `--before`) and `next` (inclusive
`--from`) cursors. Search matches literal text case-insensitively, one hit per
matching event. Its JSON `next` cursor contains `seq`, `offset` and `through`:
pass them as `--from`, `--offset`, `--through` to continue the same scan. An empty
hit page with a cursor means more history remains to scan. The first request
fixes the search's upper event boundary so a running session cannot prolong it
indefinitely. Entry and quote results expose `next_offset` for long bodies.

`session_recall` also gives the model access to previous conversations in its
current workspace. `/recall LPIC` in chat or TUI uses the same reader; JSON
arguments select a session/event or continue a scan with the returned `cursor`.
The browser's Search tab offers **Find past conversations**, with an explicit
workspace, event excerpts and links to open the saved session. API clients POST
the same request to `/api/history/recall?workspace=...`.

Discovery matches 1–256 bytes of literal text case-insensitively. Each response
examines at most 128 session records, 128 events and 256 KiB of searchable text,
and returns at most eight hits. An empty response with `next` still has work to
scan; pass it as `cursor` with the same query. Cursors are bound to the workspace,
query and discovery/read mode. Forked history already retained in its parent is
searched once; a deleted parent leaves the child's copy searchable. Reading
returns at most six events with 1 KiB body previews and visible elision. Open
ordinary history to page through longer bodies. Results retain session/event
provenance and confer no new instructions or permissions.

`export-html` creates a new local review file without replacing an existing
one. It allows at most 512 events and 8192 preview bytes per event. In chat,
`/export-html 1180..1200 review.html` selects the same inclusive range;
`/export-html review.html` starts at the retained history beginning. The
browser history panel can download its displayed page or a chosen range.
Exports describe saved conversation history; check current files and test
results in the workspace before relying on historical claims.

In the TUI, **Ctrl+F** opens this session's history, or **f** opens the selected
session from the Sessions pane. **/** searches, **g** jumps to an event number,
**Enter** opens its body, **n/p** read the next/previous page or body part,
**b** returns to the event list, **r** refreshes the tail, and **q** inserts an
attributed quote into the existing draft. **Esc** returns without sending.
History reads run on a separate worker so a running turn stays responsive.
The browser's Sessions view and the chat history panel expose the same pages,
search, jump and quote operations; each retains one page, and Refresh latest
loads the current tail. Quotes carry session/event provenance as source data,
preserve draft text and require an explicit Send/Enter. Encoded images and signed
provider state are never exposed as raw search results or quoted payloads.

`[transcript]` configures `page_entries` (64), `page_bytes` (262144 serialized
bytes), `body_bytes` (4096), `search_bytes` (4194304 per scan), `search_events`
(256 per scan) and `quote_bytes` (16384 source bytes). Small UTF-8 lookahead and
formatting envelopes have separate bounded overhead. Large objects are decoded
with bounded memory and their full hash is verified; compressed range reads
still require a sequential decode. `rook config edit` explains the ranges.

### Seeing what changed

The loop checkpoints every file a tool is about to touch, so the store already
holds each file as it was before the agent first touched it. That is a diff of a
whole session, computed without a repository and for files that were never under
version control:

```sh
rook session diff 01JQ…            # unified diff of everything it changed
rook session diff 01JQ… --stat     # names and counts only
```

A file the agent wrote back identically shows as unchanged, and its own
intermediate states are not counted — the baseline is what was there before it
started, not what it wrote last.

A session is bound to the project it started in, so resuming one by id from
somewhere else continues it there rather than here — its transcript names that
project's files and its checkpoints restore into it. `-C` overrides, because that
is the user deciding.

### Undoing a turn

The loop checkpoints every file a tool is about to modify, so a rewind puts the
workspace back as well as the conversation. `delete_file` and `move_file` exist for
that reason: `rm` and `mv` through the shell declare no path, so nothing is
captured and no rewind brings it back — every other change a command makes leaves the content somewhere,
and a deletion leaves nothing — and forks rather than truncates, so
the turns you rewound past stay readable in the parent session.

```sh
rook session rewind 01JQ… --to 12               # conversation and files
rook session rewind 01JQ… --to 12 --keep-files  # conversation only
rook session fork 01JQ… --at 12                 # branch without touching files
```

Restoring is the one step that writes over something, and what it writes over may
be an edit made by hand that no checkpoint holds. So the state on disk is captured
first, onto the fork it just made; the command prints the rewind that puts it back.

### Something that keeps running

`run_command` waits, caps the output and kills at the timeout, which is right for
a build and wrong for a server. `background: true` starts it and answers at once
with an id; `job` reads what it has printed since, and stops it:

```
run_command  { "command": "npm run dev", "background": true }   → job001
job          { "id": "job001" }                                 → what it printed
job          { "id": "job001", "wait_secs": 60 }                → …when it ends
job          { "id": "job001", "stop": true }
```

`wait_secs` is what makes several commands one wait rather than many: three test
suites started together and then waited on cost four tool calls, where asking
again and again costs a whole turn each time. It is capped at the timeout a
command in the foreground would have been given — the same wait, whichever way it
was started.

`/jobs` in the chat and the TUI shows the same list without spending a turn on
it, and `rook mcp` offers the same pair, since a stdio session lasts as long as
the client keeps it open. The registry belongs to the front end rather than to a turn — one built per turn
would kill everything in it between one turn and the next — and it takes the
processes with it when it goes, because a dev server that outlived the agent that
started it is one nobody knows to stop. `[sandbox] max_background_jobs` caps how
many run at once and the refusal names which to stop; each keeps the last
`max_output_bytes` it printed, since a server's interesting line is its most
recent.

### Asking what a crate offers

```
crate_api { "crate": "semver", "entity": "VersionReq" }
```

A signature recalled is a signature guessed at, and one that compiles is worse
than one that does not. The answer is already on the machine: cargo unpacks
every dependency under its registry and `Cargo.lock` says which version this
project resolved to, so this reads the source rather than the network. Not
rustdoc JSON, which would be better and is nightly-only.

The scanner is not a parser: it finds declarations and attributes methods to the
`impl` they sit in. It does not see what a macro generates.

### Reading a page

On by default, and off means the tool is never offered rather than the call
refused — a tool the model cannot see is one it cannot decide to try:

```toml
[web]
enabled = false     # and nothing here reaches the network at all
```

`web_fetch` reports its risk as the address it is going to, so an allow rule can
name a host: `allow = ["https://docs.rs/"]`. A redirect that stays on that host
is followed and one that leaves it is reported instead — an approval named an
address, and following it elsewhere would spend that approval somewhere nobody
agreed to. HTML arrives as prose, script and
style dropped. What comes back is somebody else's writing on its way into the
model's context — not a fact and not an instruction, which is why the answer
always says where it came from.

`web_search` answers through DuckDuckGo unless told otherwise, because that is
the one that works with nothing set up — no key, no account, no service to run.
What the default costs is worth saying plainly: the query goes to their host,
and the results are read out of a page rather than an API, so their markup can
break the reading. The two alternatives each need something to be true first:

```toml
[web]
search     = "duckduckgo"               # the default: nothing to set up
# search   = "searxng"                  # your own instance: the query stays here
# search_url = "http://127.0.0.1:8888"
# search   = "brave"                    # hosted, with BRAVE_API_KEY in the environment
# search   = ""                         # none: `web_search` is not offered at all
```

Its risk is the engine's address rather than the query, so allowing your own
instance does not also allow somebody else's. An engine named without the key it
needs is offered as nothing at all — a tool that fails on its first call teaches
the model to stop asking.

Independent [change review](docs/change-review.md) freezes selected changes, returns file/line findings and supports source-bound comments. Use `review_changes`, `session review`, `/review` or the browser’s Change reviews panel.

Optional [browser control](docs/browser.md) adds navigation, page snapshots,
clicks, typing, waits and screenshots through ordinary agent tools. Enable
`[browser] enabled = true` after installing the pinned Playwright MCP browser;
Node.js and Chromium are external equipment for this optional capability.

### Secrets it can use and cannot leak

A password the agent needs is named in everything it sees and valued only
inside the tool, on the way out:

```sh
rook secrets add ssh_prod                 # typed, not echoed, never an argument
rook secrets add npm --source env:NPM_TOKEN    # or say where it already lives
rook secrets ls                           # names, sources, whether they answer
```

In an interactive conversation the agent can call `request_secret` with a name
and a reason. Enter its value in the dedicated private field (hidden in the
terminal); the model receives only the name and status. Decline, skip, or leave
the request unanswered. A refusal or timeout ends that request without another
prompt for the same secret in the ongoing turn. Existing credential sources are
preserved. ACP clients without a private input surface do not offer this tool.

```
run_command { "command": "sshpass -e ssh deploy@prod 'systemctl restart api'",
              "secrets": ["ssh_prod"] }
```

The value becomes `$ROOK_SECRET_SSH_PROD` in that command's environment and
nothing else: not the tool call, not the session log, not the store, not what
compaction summarises, not what a sub-agent inherits, and not the next request
to the provider. Whatever the command prints comes back with the value taken out
of it, at the one place a tool's answer becomes context. The approval names the
secret a call would spend, so what is granted is visible.

`ssh` reads a password from a terminal and nowhere else, so a command naming one
secret is also given `SSH_ASKPASS`, `GIT_ASKPASS` and `SUDO_ASKPASS` pointing at
a helper that prints the variable it inherits — the value is in no argument, and
the helper is gone with the command.

Values live in `~/.rook/secrets.toml`, 0600, in the clear — the same property as
an unencrypted SSH key or `~/.aws/credentials`. A value that already lives in a
password manager stays there: `env:`, `cmd:op read …` and `keychain:service/account`
name where to get it. **No call returns a value** — not the CLI, not the API, not
the browser. There is no `show`.

What it does not do is stop a model printing one on purpose: a command that can
use a secret can echo it in an encoding no redaction catches.
[ADR-0013](docs/adr/0013-secrets-are-named-never-valued.md) says so plainly —
this stops the way secrets actually reach transcripts, which is by accident.
The same secrets are `rook secrets`, `/secrets` in a chat, and a tab in the
browser.

### Documentation it keeps

A model asked about Redis answers from what it was trained on, which was a year
old the day it shipped and says so nowhere. `docs` is the alternative: it looks
for a copy kept on this machine, and when there is none it searches for the
official documentation, reads a few pages, and files the reading — not the page.

```
docs { "topic": "redis", "question": "how does persistence work" }
docs { "topic": "postgres", "version": "16" }
docs { "topic": "redis", "page": 2 }        # one of them whole
```

What is stored is the prose and, beside every passage, the address it was read
from — so an answer carries both: the local copy it was made of, and the page
anybody else can check it against. A copy is one per topic and version, `latest`
when none is named, and reading a topic again replaces it rather than growing a
second. The gathering is bounded like everything else that accumulates:

```toml
[web]
docs_pages = 5          # how many pages one topic may cost
docs_bytes = 200000     # and what a kept set may hold, applied as it arrives
```

A copy goes out of date when its source says so, not when it gets old: each page
is kept with the `ETag` and `Last-Modified` its server gave, and `--refresh`
asks for them back with those — a page that has not moved answers 304 with no
body, and only what changed is read again. A pinned version does not go stale by
getting older, and `latest` can be wrong the day after it was read; neither is a
question a timestamp can answer.

A topic with no set of its own is answered from a set beside it when there is
one — asking about `redis` finds the `redis persistence` gathered an hour ago
instead of fetching the same site again — and the answer says which set it came
from.

The same sets are `rook docs ls | show <topic> | add <topic> | rm <topic>`, the
Docs tab in the TUI, and a tab in the browser — the reading is the agent's, and
what it read is yours to see.

### Checking, rather than believing

A turn can hand a claim to an agent that did not make it:

```
verify { "claim": "the tests pass after the change", "settles": "cargo test -p rook-store" }
```

The checker receives a frozen excerpt of the current stage, with at most 1024
scanned events, 128 visible entries and 2000 text bytes per entry. It filters
bookkeeping before resolving bodies, admits at most 16 KiB per event metadata
record and 64 KiB for the session record, and omits large attachment frames before
decoding. A payload must fit 2 MiB both raw and stored before any verified range
read, including browser caption lookup. Explicit coverage records identify
omitted ranges, shortened payloads and read failures; `session_recall` can inspect
anchored older evidence. The saved journal and completion rules are unchanged.

The checker runs in its own session with every tool that changes something
withheld — not asked not to use them, not given them — and must end with
`VERDICT: holds`, `fails` or `unproven`. A checker that stops without one — a
small model describes the command it would run and ends there — is asked once,
in its own session, to run it and commit. A reply that still will not is reported
as unchecked rather than as a pass, because "looks reasonable" is what gets said
after reading something and running nothing.

It is not a sandbox: `run_command` can still write. It is the difference between
a rule the model weighs and a tool it does not have.

The same tool checks a claim about the world, when `[web]` is on: find where it
is said, quote it with its address, and keep what a page states apart from what
its writer argues. Rook requires a recorded tool result that the checker could
use as evidence for `holds` or `fails`. A failed read or a command without a
recorded exit leaves the verdict `unproven` if the checker gathered no other
evidence. A completed command can provide evidence even when it exits nonzero.

A claim that failed, and holds once the turn has written something, is reported
`unproven` too, naming the file that changed. Asked to verify that `add` returns
the sum of its arguments, a model read the file, was told it subtracts, edited
until it added, asked again, and called the claim verified — which answers a
different question from the one that was put. The loop remembers which claims
failed and what had been written when they did, so the second verdict is weighed
against the first rather than replacing it. A claim that failed because the
checker looked in the wrong place, and holds once it looks properly, is an
ordinary pass: what disqualifies the second answer is the turn having written
something in between.

### When a small model wanders

The loop holds a few lines that a large model never meets and a small one meets
every turn, each found by running a real one in CI and reading the transcript.
A tool call written as text — `{"name": "read_file", "arguments": {...}}` as
the reply — is a call, every one of them in the order written, when it names a
tool that was offered. A turn that did the work and ended without a word is
asked once, in words, what it found; one that ran out of steps with a call as
its last word is asked the same with nothing left to reach for; one whose reply
was cut at the output limit is asked once to go on. The same call
answered the same way twice is a loop, not a question, and the third is refused
and pointed at the answer it has — unless something changed the workspace in
between, which starts the count over. A checker that stops without a verdict is
asked once to finish, and a sub-agent's step budget is never below the three a
task needs. None of it is a retry: each is asked once, and a second silence is
reported as one.

### More than one project at a time

The store is one per `~/.rook` and takes a single writer; a workspace is one per
project. Bound together, a second project meant a second process — and the second
process was the one that could not open the store. They are separate now:

```sh
rookd                                              # one daemon
ws://127.0.0.1:7717/api/chat?workspace=/path/to/a  # a conversation in one project
ws://127.0.0.1:7717/api/chat?workspace=/path/to/b  # and another, at the same time
```

Connections to the same project share an engine; different projects have their
own engines, sharing one history, one memory and one search. How many are kept is
`[server] max_projects`, because how many a daemon is asked for is decided by
whoever connects. Only idle engines are evicted; when all slots are held by
connections or turns, a new project is refused until one becomes idle.

The daemon accepts loopback `Host` authorities and checks browser `Origin` against
that authority. For a reverse proxy or remote address, explicitly list the exact
trusted `host:port` values in `[server] allowed_hosts = ["rook.example:8443"]` and
restart the daemon after changing this list.

Two connections naming the same workspace run at once as well. A call that is
about to write claims those paths for as long as it takes, and a second turn
reaching for one is refused and told which session is holding it — refused
rather than queued, because the useful answer to "somebody is writing that" is
to go and do something else. `edit_file` needed no help: it replaces exact
text, and text another turn has changed is not there to replace.

The slower race is the other one: a turn reads a file, another rewrites it, and
the first writes back what it read. A read records who looked, and `write_file` —
the only tool that replaces a file whole — is refused when somebody else looked
last, with `edit_file` offered instead. Working alone you are always the last to
have looked, so you never meet it.

The claim is released when the call returns, when it panics on the way out, and
when the turn holding it is aborted. What none of those cover is a call that
never returns at all, so a claim also expires; and the registry is readable,
because a lock nobody can look at cannot be debugged when it wedges:

```sh
curl 'http://127.0.0.1:7717/api/writing'   # path, session, how long it has been held
```

`rook run` in a second directory still opens the store directly and still meets
the lock ([ADR-0006](docs/adr/0006-single-writer-store.md)).

### Rook as a tool for something else

```sh
rook mcp serve          # Rook's own tools over stdio, for any MCP client
rook mcp serve --yes    # …without asking, for anything the deny list allows
```

The other direction from `[[mcp]]`: instead of calling somebody else's tools,
this offers the file tools, the search and the command runner to whatever speaks
the protocol — an editor, a local model host, another agent. The approval policy
is in front of every call, and with nobody at this end to ask, a write is refused
and the refusal says what would make it possible.

It does not open the store, so it runs beside `rookd` — which is the arrangement
you want if the web UI is up and an editor should reach the same tools.

All three front ends run turns, stream them, and ask for approvals the same way:
`rook chat`, `rook tui`, and the separate web UI connected to `rookd`. Nothing is reachable from one
that is not reachable from the others.

### Code intelligence

A machine without one can fetch one. `rook lsp install rust-analyzer` takes the
latest release, checks the bytes as they arrive against the digest the release
lists for that asset, and keeps the binary under the state directory, where the
agent looks before `PATH` and where deleting the directory undoes all of it. It
prints what was checked and what was not: the download is intact; the release
was not reviewed. `typescript-language-server`, `pyright` and `gopls` install the
same way by their own means — npm under a prefix of ours with install scripts
off, the Go toolchain building from source — and each says what its publisher's
check covered. clangd ships a zip with the tree its binary needs, kept whole.
Release tags used as cache directories must be single portable names: up to 255
ASCII letters, digits, `.`, `_`, `+` or `-`, excluding `.`/`..`, trailing dots and
Windows device names. Other names are refused before downloading or writing files.
Self-update applies the same check before preparing or cleaning its staging tree,
including when applying a previously saved update check.
The agent notices too: a language with files here and no server is offered once
per session, and the stance decides what follows — a person chooses at `assist`,
`autonomous` fetches into the state directory, `free` uses the machine's own
installer. What is installed serves from the next session.

When a language server is on `PATH`, the agent gets four more tools: what the
type checker thinks is wrong with a file, where a name is defined, what actually
refers to it, and where a symbol lives in the workspace. It asks by name — the
name it can read in the source — rather than by line and column:

```sh
rook lsp servers                              # what applies here
rook lsp diagnostics src/main.rs              # without running a build
rook lsp definition src/main.rs parse
rook lsp references src/main.rs parse
rook lsp symbol ObjectId
rook lsp install rust-analyzer                # fetched, checked, kept under ~/.rook
rook lsp update                               # fetch again what is in place; say what moved
```

rust-analyzer, gopls, clangd, typescript-language-server and pyright are detected
automatically; `[[lsp]]` in the config overrides that. Servers start lazily, on
the first question that needs one. Installing one is a different decision from
using one you already have, so it follows the stance: a workspace with Rust
files and no `rust-analyzer` is a question when assisting, a fetch when
autonomous, and an open question in the outcome when read-only. A server
fetched this way is offered again the same way once it is older than
`[agent] server_update_after_days` (thirty by default, zero for never) — a
server fetched once is otherwise one somebody has to remember to update.
`[agent] install_servers = false` turns both offers off.

### Inspect extension settings

`rook config extensions` prints JSON metadata for the user file, including
the revision, server names and transports, hook events and timeout values.
It omits commands, arguments, URLs, filters, headers and environment values.
It does not start servers. Review the list before applying a change. Use
zero-based indices and the revision from that listing.

```sh
rook config extensions --revision "$revision" --set mcp.0.enabled=false
```

Refresh the revision after every save. The other supported field is
`hooks.N.timeout_secs` (1–3600 seconds). The editor checks for file changes
before saving. Use `rook config edit` to edit the full configuration.

### Hooks

Commands that run at points in a turn, so extending the agent does not mean
changing it:

```toml
[[hooks]]
event   = "post_tool"                    # what it prints is appended to the result
match   = "/^(write_file|edit_file)$/"   # plain substring, or /regex/
command = "cargo fmt --all 2>&1 | tail -3"

[[hooks]]
event   = "pre_tool"                     # may allow, ask, or deny
match   = "run_command"
command = "my-policy-check"              # {"decision":"deny","reason":"…"} on stdout
```

Events: `session_start`, `prompt`, `pre_tool`, `post_tool`, `turn_end`,
`post_compaction`, `session_delete`. The last two are metadata-only observers:
their replies cannot add context/UI, ask questions or veto a committed operation.
They are process-local best-effort callbacks, without replay after process loss.
Explicit deletion invokes them once even for an empty session; retention does not.
See [contracts and limits](docs/reference-followup-20261018.md). A
hook reads JSON on stdin and may answer with JSON; plain output is treated as
context for the model, so `echo` works. A `post_tool` hook is given what the
tool measured as well as what it said — `is_error`, `truncated`, `full_bytes`,
and a `meta` object carrying whichever facts the tool records, such as the MCP
server that answered or whether a command hit its timeout. A `pre_tool` hook that fails blocks the
call it was guarding. A failed `prompt` hook likewise refuses admission before
the user message is recorded in the conversation or sent to a model. No hook can unlock what the deny list
forbids. See [failed hook handling](docs/hook-admission-failures.md).

### Session controls and update draining

`rook session model SESSION MODEL --effort high` saves a model/effort pair for the next turn; an active turn keeps its admitted pair. REPL/TUI presets and browser presets use the same durable operation. `rook daemon drain --restart` waits for current work before replacing the daemon; `--status` and `--cancel PLAN_ID` inspect or cancel it. Questions, private input and Stop remain available, and a timeout never forces a restart.

Live MCP tool catalogs are opt-in per server with `refresh_tools = true`; see [catalog refresh](docs/mcp-catalog-refresh.md) for bounds, retained bindings, pagination and status.

`rook session background SESSION` and `/background` inspect session-family activity and owned jobs without switching chats; the browser offers the same read-only panel. See [background work](docs/background-work.md) for live versus saved status and coverage.

`rook session last-answer SESSION` reads saved branch prose; `/copy` in REPL/TUI and the browser copy action explicitly use the clipboard. Internal summaries require `--summary`. `rook session results SESSION` or `/results` reads typed delegated result receipts. Purpose-specific fallbacks and explicit reasoning declarations are documented with examples in the [R17 guide](docs/reference-r17-adoption.md#usage). The summarizer output-budget experiment retains the 2048-token default pending successful real-model measurements.

### Models

The `provider/model` in `config.toml` picks the wire dialect:

```toml
[agent]
model  = "anthropic/claude-opus-5"  # ANTHROPIC_API_KEY
effort = "high"                     # low | medium | high | xhigh | max
prompt_cache_ttl = "5m"             # 5m | 1h — see below
# compaction_model = "ollama/qwen3:8b"   # condensing a span is not judgement
# model = "ollama/qwen3-coder:30b"  # a local endpoint, no key
# model = "openai/gpt-5.5"          # OPENAI_API_KEY
# model = "google/gemini-2.5-pro"   # GEMINI_API_KEY, or GOOGLE_API_KEY
```

With native tools on `ollama/qwen2.5-coder` (0.5B, 1.5B, 3B and 7B), Rook
can narrow the first two steps to tools relevant to the request. Calling
`tool_status` restores the usual catalog on the next step. For literal edits,
the initial read omits display line numbers. Sampling defaults to zero
temperature on these simple tasks. Set `lazy_tools = false` under `[agent]`
to disable this behavior.

For standalone requests such as "Verify that X" or "Remember that X",
Rook restricts the available tools for the entire turn, including after
`tool_status`. Neither request allows workspace writes or shell commands.
This depends on recognizing the wording. Use explicit permissions for
enforced restrictions. In the local mode above, a confirmed matching
verdict or saved fact can finish a simple request without another model call.

Three dialects are spoken natively — Anthropic's Messages API, Google's
`generateContent` and OpenAI's chat completions — and the last of those covers
`lmstudio`, `ollama`, vLLM, llama.cpp and anything else that answers it. An
endpoint that refuses tool definitions gets them in the prompt instead
(`[agent] native_tools = false`) and the model's reply is read back for the
calls; the same reading applies with native tools, because a small model
handed them still answers with the JSON object some of the time — it is taken
as a call when it names a tool that was offered, and as an answer when not. A
refusal that names them says so, because the setting is the answer and nobody
finds it by reading provider JSON.

A local runtime does not have to be on this machine: `OLLAMA_HOST` and
`LMSTUDIO_HOST` point those two somewhere else — `LMSTUDIO_HOST=http://192.168.1.46:1234`
is a model on the desk next door — and `ROOK_LLM_BASE_URL` does the same for
`openai-compatible`. An endpoint on your own network is reached directly whatever
`http_proxy` says, because a proxy in the environment is a proxy to the internet:
sent through a VPN, a request to the next desk comes back as whatever the tunnel
makes of an address it cannot route to. A key is still refused over plain http to
anything but this machine, own network or not.

Sampling temperature is left to the server by default, preserving model-specific
settings on local endpoints. An explicit temperature in a library `Request` is
sent by adapters that support it; reasoning families that reject it still omit it.

A request refused for something the agent added rather than you is asked again
without it. Default effort mappings recognize known model families and fresh
route metadata. A configured source can declare an implemented reasoning control
for an unfamiliar alias; see the [R17 guide](docs/reference-r17-adoption.md#usage).
When an HTTP or SSE 400/422 identifies the effort field sent by an adapter,
Rook retries once without it and remembers the refusal for that route. This
applies to built-in and custom fields. Structured validation paths take
precedence over prose that may mention several request fields.

The effort control is a **requested** level. After a streaming request is accepted,
Rook also reports what was sent on the answering route: for example, requested
`max` can become `reasoning_effort=high`, or the parameter can be omitted after a
refusal. The CLI and TUI show changes to this status; the browser keeps the last
request beside the controls. This reports request parameters, not a measurement
of how much the model actually thought. `/effort` describes the expected mapping
for the model selected in that session, while live request status includes retries
and fallback routes.

Mappings depend on the model: older OpenAI reasoning models cap at `high`,
GPT-5.2–5.5 at `xhigh`, and GPT-5.6/6 at `max`. These families use
`max_completion_tokens` and omit unsupported sampling temperature.
For `qwen4-max` on Chat Completions, Rook uses the [Alibaba Token Plan mapping](https://www.alibabacloud.com/help/en/model-studio/token-plan-faq).
It sends `low` for low, `high` for medium or high and `xhigh` for xhigh or max.
The route keeps `max_tokens` and does not add a thinking budget.
Claude Opus/Sonnet 4.6 map requested `xhigh` to `high`, retaining `max`;
Opus 4.5 accepts effort without enabling adaptive thinking.
Gemini 3 uses `thinkingLevel`, with model-specific supported levels. Gemini 2.5
uses numeric budgets; upper levels use its documented maximum rather than
switching back to dynamic thinking. Unmapped Google models omit the control.
Gemini `MALFORMED_RESPONSE` is treated as a failed generation. The shared retry
policy retries only before any answer content or completion evidence was delivered;
partial text, reasoning and calls are never replayed automatically. Failed-frame
contents cannot enter tool dispatch. Refusals and invalid function-call finishes
are never retried, and a refusal cannot authorize a call from an earlier frame. Reported token counters remain attached to
the failed physical attempt; omitted counters stay unknown.

A payment refusal (HTTP 402) that explicitly says `can only afford N` can admit
one retry with a smaller output allowance. The retry leaves a 64-token margin,
requires at least 1024 output tokens and never raises the caller's allowance.
The balance is not cached as a model limit. A second payment refusal or one
without a usable integer budget follows the existing error/fallback path.
Streams can retry only before answer content or completion evidence arrives.
A recoverable SSE error at the start of a stream can advance the configured
fallback chain just like an HTTP failure. If the request ultimately fails,
the error includes the earlier route failures and the final provider's reason.
Retries on a single route retain a short history of distinct failures for the
final diagnostic. Streaming publishes dispatch and reasoning-effort metadata
from the attempt that delivered output or completion evidence.
If the last stream closes without confirmed completion, the diagnostic also
includes the earlier refusals. Rook retains the last stream's partial text and
reported usage, and discards its pending tool calls.

For retryable provider failures, `Retry-After` accepts either integer seconds
or an HTTP date. Both forms keep the existing 120-second ceiling. Past dates
add no delay beyond ordinary backoff; invalid or more distant values do not
override that backoff. Date interpretation uses the local receipt clock.

Transient retries keep four attempts with ordinary 1/2/4-second minimum waits.
Each eligible retry adds a fresh random delay of up to 25%, bounded so jitter
cannot raise a wait above 120 seconds. Admitted provider advice remains a minimum;
a larger minimum supplied by a custom provider is retained without extra delay.
Complete requests, stream opening and errors before response content share this
policy. Partial answers and completion evidence are never replayed automatically.

The Responses transport is selected explicitly with `api = "responses"` (alias
`"openai-responses"`) on a named model/endpoint, or `responses/gpt-6-astra`
shorthand. The shorthand uses `OPENAI_API_KEY` and `OPENAI_BASE_URL`, like
`openai/model`. Existing `api = "openai"` and `openai/model` continue to use
Chat Completions. Responses sends `max_output_tokens`, preserves optional tool
arguments, and replays ordered output and encrypted reasoning within a live
turn and across session reopen/forks. Original tool IDs and whole batches survive;
interrupted calls get an explicit missing-result response. Opaque state is sent
only with matching connection/model settings and is omitted from transcript
views. Compaction and context reports count it even though its preview is short.

`agent.max_provider_state_bytes` caps stored assistant state per response
(default 4 MiB, range 1 KiB–32 MiB). Oversized state stops before tools execute;
its reported token usage is still recorded. Signed state cannot be truncated by
`max_reasoning_tokens`, which applies to text-only reasoning. If known-secret
redaction would alter a signed block or its visible content, the block is
withheld with a transcript note; resumed reasoning may need to restart.
Verification uses local HTTP fixtures, not live cloud-model acceptance. See the
[provider compatibility work](docs/research/reference-adoption-20260929.md).

`prompt_cache_ttl` is which side of a pause you pay on. A cache write costs more
for the hour and a hit costs a tenth either way, so `1h` pays off exactly when a
conversation outlives five minutes — a person thinking between turns. It is not
the default because a scripted `rook run` never reads the cache its one turn
wrote, and would simply pay more for it.

One variable per provider means one endpoint per provider, which is not how a
machine with a model on it and a paid API behind it is actually set up. Endpoints
can be named instead, and then `model` is a name from that table:

```toml
[agent]
model = "desk-large"               # a name below, or a provider/model spec

# Where to send a request. One server usually serves several models, so the
# address, the key and the queue are written once.
[endpoints.desk]
api = "openai"                     # openai | anthropic | google — the dialect
url = "http://192.168.1.100:8080/v1"
key = "secret:desk"                # secret:<name> | env:<VAR> | the value itself
parallel = 2                       # requests at this server at a time; 0 for no limit
key_in_the_clear = true            # this one is on our network, not on the internet

# What to ask it for.
[models.desk-large]
endpoint = "desk"
model = "qwen3-30b"
context_window = 120000            # guesswork for anything self-hosted
priority = 1                       # where it sits in the fall-through; absent means never

[models.desk-small]
endpoint = "desk"                  # the same queue: what interleaves is
model = "qwen3-4b"                 # requests at the process, not at a model
priority = 2

# A source may carry its own address instead, which is one server one model.
[models.laptop]
api = "openai"
url = "http://127.0.0.1:1234/v1"
model = "qwen3-coder:30b"
priority = 3
```

`parallel` is the reason the two halves are apart, and it defaults to one. A
hosted API serves whatever it is sent; llama.cpp and LM Studio hold one model and
serve a second request by interleaving it with the first, so two sub-agents
against one local server finish later than the same two run in turn — and there
is no status for that, only a request that takes minutes and reads as a hung
turn. It is counted across the process, so a sub-agent, a compaction and a second
window all queue in the same line.

An endpoint that cannot be reached is dropped from the rotation with a line in the
log and the next `priority` is used; `rook models --recheck` puts it back, for a
balance topped up or a server switched on. Home, work, and the machine at home
being off are three sets of reachable endpoints and one file — which is what
`priority` is for, and why a source without one is used only when it is named
outright: a paid gateway should not become what the agent reaches for because the
desk machine is asleep.

To allow only explicitly listed backup models, configure

```toml
[agent.fallbacks]
explicit_only = true
main = ["backup"]  # use a source name from [models]
compaction = []
errand = []
```

Only ordinary requests can use `backup` in this example. With
`explicit_only = true`, an omitted list also disables fallback for that
purpose. By default each omitted list independently inherits `priority`.
Setting just `main = []` leaves that inheritance in place for summaries
and delegated errands.

Review `compaction_model`, `errand_model` and `implementation_model` too.
These select primary models for their phases. A delegation that names a
specific model stays on that model even on failure. Changes to the routes
of a saved selection may require selecting the model again. This can
also happen on the first upgrade with separate summary or errand routes.

`[agent] stream_idle_timeout_secs` bounds the time between signs of model
generation. The first wait includes an allowance for reading the prompt,
including native tool schemas and tool arguments from the conversation.
Generated text, reasoning and tool arguments renew the timer. SSE keepalives
and lifecycle events leave the current deadline in place.

While it waits it says so, in every front end: `waiting on the model — 4m20s so
far, up to 21m30s`, after twenty seconds and every half minute after. That line
is the whole difference between a model reading a long prompt and a tunnel that
has dropped, which are otherwise the same blank screen.

Keys can stay out of the file. `secret:<name>` reads `rook secrets`, which keeps a
value at 0600 or refers it out to a keychain, a password manager or a command;
`env:<VAR>` reads this process's environment, which is where every key was before
this table existed. The value itself is allowed and is the last of the three on
purpose: `config.toml` is not `secrets.toml` — it is not 0600, it is the file
people paste into an issue, and it is the one that ends up in a dotfiles
repository. A `provider/model` spec still reads its key from the environment and
nothing about it has changed.

Some APIs are reachable only through a proxy, and on the same machine others
must not go near one, so it is written down per part rather than set once:

```toml
[proxy]
url = "socks5://127.0.0.1:1080"    # http:// | https:// | socks5:// | socks5h://

# Each part takes the line above unless it says otherwise. `direct` is how one
# part opts out of a proxy the others need.
models  = ""                       # the model APIs
web     = "direct"                 # web_fetch and web_search
mcp     = ""                       # MCP servers reached over http
install = ""                       # downloading a language server

[endpoints.paid]
url   = "https://api.example.com/v1"
proxy = "http://gateway:3128"      # this one endpoint, whatever `models` says
```

Empty is not "no proxy" — it is "nothing said here", and then `http_proxy` and
`no_proxy` decide, exactly as they did before any of this existed. `direct` is
how to mean no proxy.

Whatever any of it says, a request to this machine or this network goes
straight out: a proxy is a way to the internet, and sent through one a request
to the desk next door comes back as whatever the tunnel makes of an address it
cannot route to. An MCP server this machine starts and talks to over pipes has
no network between the two and never sees a proxy at all.

`rook config check` reads the file, names anything in it that is not a setting,
and asks every endpoint whether it is there. `rook config check --offline` checks
compaction thresholds, model/endpoint structure and MCP declarations without
network requests, credential resolution or the store lock. Invalid settings and
unknown keys produce a nonzero exit status; `--json` includes `errors`, `valid`
and `connections_checked`. Offline success does not prove connectivity.
`rook config set agent.model
desk-small` changes one line and leaves the comments around it alone.

`rook config edit` opens an interactive editor for the user config without
starting a model or taking the store lock. Each setting has notes beside it:
what it does, its type, default, and choices. Unwritten settings appear with
their defaults; entering a value adds the override. Keys and MCP environment
variables/headers are hidden, including while typing.

- **↑/↓**, **Enter**: choose a section or edit a value; booleans toggle.
- **/**: filter the current section by name or description. Exact names come first.
- **a**: add a model, endpoint, MCP/LSP server, hook, list item or map entry.
- **d**: remove an entry, or remove a fixed setting's override to restore its default.
- **←/→** in a choice field: cycle the allowed values; **Ctrl+U** clears the field.
- **Ctrl+S**: validate and save. **Esc** goes back; **q** exits, with a choice to
  save, discard or keep editing if there are unsaved changes.

Changes stay in a draft until saved. Existing comments and unrelated values are
preserved, writes are atomic, and a file changed by another editor is not
overwritten. Before saving, the form uses the same offline structural checks as `config check`
(including conflicting model/endpoint fields and required API, URL and model
settings). The accepted `agent.compact_at` range is 0.1–0.9, matching runtime.
The form does not execute configured commands or test connections;
use `rook config check` / `rook mcp ls` afterwards for connection checks. The
daemon reads updated settings between turns. Use `/mcp reconnect <name>` or
`rook mcp reconnect <name>` to apply an MCP connection change; restart `rookd`
for listener or LSP changes and for MCP connection limits. Reopen a standalone TUI to reload its settings.
Workspace overrides can still take precedence
over the user configuration. Files are limited to 1 MiB, collections to 256
entries, and input fields to 16 KiB.

`rook models` uses a recent local observation or asks the selected endpoint what
it serves. `--refresh` always contacts it and reports failures; `--offline` reads
only the cache, or shows the configured model with unknown capabilities when no
usable observation exists. Offline mode never starts credential helpers. Use
`--json --metadata` for an object containing the models, origin, observation time,
age, credential-resolution status and notices; ordinary `--json` keeps the model
array, with provenance on stderr. Offline observations do not verify the current
account, and cached catalogs do not prove that an endpoint is reachable. With
`--json`, each model also
carries `capabilities`: tool use, image input, reasoning, adaptive thinking and
advertised effort levels where the API reports them. `null` means unknown;
missing metadata is not a claim that a model lacks a capability.

Generation uses a fresh, complete, credential-matched catalog snapshot when a
provider is built. An explicit lack of native tools selects prompt-encoded calls
and history; tool results remain marked as untrusted observations. An explicit
lack of image input rejects image requests before sending, without removing
images. Advertised effort levels constrain the dialect's known mappings,
including the minimum supported level. Unknown wire mappings stay unknown;
metadata does not invent request fields. Anthropic's reported adaptive-thinking
support also controls that request field. Accepted effort reports describe the
actual answering route, including fallback and retry behavior.

Snapshots stay fixed for that provider's lifetime, so a mid-turn catalog update
does not rewrite the prompt/tool prefix. `rook models --refresh` affects the next
provider construction. Expired, future-dated, incomplete or mismatched entries
are not used for generation, even when `--offline` can display an old observation.
Normal provider construction performs no metadata network request. Runtime
context discovery can populate the same cache for subsequent turns. On Ollama,
it refreshes the active allocation. Use `rook models --refresh` to fetch the
full Ollama catalog and its capabilities.

`rook models --json` includes `max_output_tokens` where the catalog provides a
positive generation limit. Rook applies the fresh limit on the physical route
before it computes the thinking budget or sends the first request. The caller's
smaller allowance still applies. Primary and fallback routes each use their
own catalog observation, and a stricter ceiling reported during a refusal also
applies for the lifetime of that provider instance. Gemini's native numeric
thinking budgets fit the final output limit and reserve room for visible output
when the model's minimum allows it.

Routes in a fallback chain report context windows independently within one
shared discovery deadline. Fresh, matching catalog windows apply from the
first request, and the budget respects any smaller window already learned in
the session. Rook uses the smallest effective window, with each unresolved
route contributing its configured or assumed limit. When the
deadline interrupts discovery, any confirmed smaller window can still reduce
the turn's budget. Increasing the chain's budget requires the scan to finish
before the deadline.

Model metadata requests have a total deadline, a byte cap while reading, and a
model-count cap while parsing. These apply to `models`, `doctor`, endpoint
rechecks and automatic context-window discovery. The limits are editable with
`rook config edit`:

```toml
[model_catalog]
max_bytes = 1048576    # 1 KiB–4 MiB across all responses, including error bodies
max_models = 1024     # 1–4096 received entries across pages, including duplicates
max_pages = 16       # 1–64 requests, including optional metadata enrichment
timeout_secs = 5     # 1–60 seconds for the entire catalog operation
cache_enabled = true
cache_ttl_secs = 300       # 0–86400; zero refreshes each online listing
cache_max_entries = 16     # 1–128 endpoint/configuration observations
learned_window_entries = 16 # 1–128 in-memory context observations
cache_max_bytes = 4194304  # 4 KiB–16 MiB for the complete cache
```

Local model metadata can use the server's native API beside its compatible
chat API. For a named connection, set `metadata_api` to `"ollama"`, `"lmstudio"`,
or `"llamacpp"` under its `[endpoints.<name>]` table, or directly
under `[models.<name>]` when it carries its own address. Use `api = "openai"`,
or `api = "responses"` if the server supports that transport.
`auto` (the default) recognizes `ollama/model` and `lmstudio/model` shorthand.
`none` disables native requests. The interactive config editor lists these
choices. Native requests use the same address prefix, authorization and shared
metadata budgets. LM Studio tries `/api/v1/models`, then v0 only for 404/405.
When listing Ollama models, Rook asks `/api/show` for the selected model first,
reads `/api/ps`, and enriches other listed models while the remaining budget
allows. Metadata requests never load models.
Missing or unavailable native facts remain unknown; they do not invalidate a
successful compatible model listing.

JSON `context_window` is the active or configured context, while
`max_context_window` is the separately reported architectural maximum.
For an LM Studio model key with several loaded instances, Rook uses their
minimum once all report a context. An instance alias uses its own context.
When LM Studio confirms a loaded window and reports reasoning options in the
same response, Rook uses those options for the next request, even with disk
caching disabled. A reload can change the available levels without changing
the window size. Explicit reasoning settings in the model configuration
take precedence. Tool and image support stay fixed for the provider lifetime.

Rook reads the loaded window at the start of each LM Studio, Ollama or
configured llama.cpp turn and before the next model request after tool execution,
including the final response at the step limit. Later checks can tighten the
current turn's budget. A fresh allocation still respects a context limit
learned from an earlier refusal on the same route or fallback group. For
llama.cpp, Rook uses the reported slot window in `meta.n_ctx` from `/v1/models`.
While the model is unloaded, its reported trained context can lower the
initial assumption. For Ollama,
the budget check reads `/api/ps` directly. If the selected model is absent or
the running list is unavailable, the selected model's Modelfile `num_ctx` from
`/api/show` supplies the default when available. For a known unloaded local
model without `num_ctx` or an explicit context setting, Rook starts with an
estimate of at most 4,096 tokens. The first confirmed allocation can replace
that estimate during the same turn. Rook caches the last confirmed allocation
independently of the catalog, with its own observation time and expiry. When
probes overlap, Rook uses their start order so a
delayed reply cannot replace a newer confirmed window. If a probe cannot
confirm the window or the cache is busy, Rook can still use the latest
confirmed window already published for the route. At the shared fallback
deadline, network probes stop and Rook can still apply a smaller confirmed
window published during the scan. A configured window can lower the budget. For
every provider, the input estimate includes the advertised tool schemas from
the first request. The generation cap fits
the remaining room. With `max_output_tokens = 0`, generation is capped at
16,384 tokens or the remaining room, whichever is smaller. Automatic
compaction also accounts for native schemas when choosing how much recent
history to retain by default. In prompted tool mode the estimate uses the
formatted tool calls and observations that the provider receives.

An explicit output-limit stop or refusal discards tool calls from that
generation. The terminal and daemon announce tool calls after the model
response admits them. Rook can ask the model to continue once after reaching
the output limit if the turn has steps left. The limit report shows the budget
Rook requested for the last call and whether that call produced an answer.

[LM Studio metadata](https://lmstudio.ai/docs/developer/rest/list) and
[Ollama model details](https://docs.ollama.com/api-reference/show-model-details)
describe the native fields; [running Ollama models](https://docs.ollama.com/api/ps)
report their allocated context.

Context discovery and session context reports use the model actually selected
for the turn, including named sources and recipe overrides. Learned windows are scoped to the endpoint, model,
credential and complete fallback group, retained in a bounded in-memory LRU.
Fallback groups use the smallest reported or assumed window of their candidates;
a large primary cannot enlarge an unknown fallback. Explicit context limits are
not replaced by discovery. A refusal takes precedence over a later catalog
observation of the same connection.
When a provider refuses a request and reports an exact context window, Rook
uses that limit to budget the next request. Compaction on the same route also
uses the revised window. A refusal that only reports remaining output room
can still be repaired by lowering the output limit on the original request.

Anthropic and Google listings follow their pagination cursors. Limits apply to
the whole operation; a later-page failure never stores a partial catalog.
Overlapping IDs keep their first observation. Older cache entries without a
completeness marker are ignored and refreshed by the next online lookup.

The cache lives under the Rook home in `cache/models-v1.json`. It is bounded,
written atomically with private permissions, and keyed by opaque endpoint and
credential and proxy-routing identities. Old observations are evicted first; an oversized snapshot
or a busy cache writer does not fail a successful listing. A changed live
credential invalidates reuse. After a connection failure, an existing observation
is explicitly marked stale; authentication errors are still errors. `models
--recheck` and `doctor` continue to probe live endpoints.

Effort applies where the provider has the notion; sub-agents and `/btw` run at
`low` regardless, since a bounded errand does not need the depth the main turn does.

### Working at one goal for longer than a turn

A turn ends, and something has to decide whether there is another one. If that
something is the model that just did the work, a long run is a model marking its
own homework until the budget is gone — so a project writes down what it is
judged by, and the harness runs it:

```toml
# .rook/evaluation.toml — the person's, not the agent's
[[check]]
name = "tests"
run  = "cargo test --workspace"
guards = ["crates/*/tests/**"]   # changing these is allowed, and is reported

[[check]]
name = "coverage"
run  = "cargo llvm-cov --json | jq .data[0].totals.lines.percent"
measures = "coverage"            # watched rather than gated on
```

```sh
rook eval                        # run them and say what they said
rook work "make the tests pass"  # turns at one goal until they do
rook work "keep the docs current" --keep-going --tokens 2000000
rook work --resume               # carry on the last run in this workspace
```

`rook eval` is a command and not a tool: the model cannot call it, because an
agent that could run its own evaluation could run it until it passed. Real
independence is not available to a coding agent — it has to be able to edit the
repository, and the tests are in the repository — so what the scorecard buys is
a witness. The guarded files and the scorecard itself are hashed before the work
and again after, and a check that went green in the same iteration that rewrote
it says so beside the pass instead of disappearing into it.

Between iterations the loop reads what the harness measured and what the
filesystem says changed, and never the turn's account of itself. It names a
regression before anything else — a model handed only the current state cannot
tell a repair from a break it has just caused — carries the end of a failing
check's output into the next prompt, and stops when two iterations in a row
change nothing. Each iteration is its own session: seventy turns in one
conversation is a context nobody can afford, and what has to survive between
them is the workspace, the checks, and `.rook/plan.md` — the agent's own file,
where it keeps what is done, what is next, and what it tried that did not work.
Rewriting that plan is not doing the work, and does not count as a change.

The active iteration, original goal, scorecard and limits are saved before work
starts. `rook work --resume` reuses that session, completed answer and evaluation
receipts, including when the first iteration was interrupted. New CLI budget
flags do not replace the saved plan. Completed checks are not rerun; changed
guarded files make a reused result unproven. A check selected before a crash but
without a saved result requires inspection and a new work run to evaluate again.
Known token usage includes pre-crash turns and delegated sessions.

### Images and embedded context

Select a vision-capable model, then attach local files explicitly:

```sh
rook run --image screenshot.png --context component.ts 'Explain this UI defect'
```

In the REPL or TUI, `/attach-image PATH` and `/attach-context PATH` queue files
for the next submitted turn; `/attachments` shows the count and `/attachments
clear` removes them. The browser chat has a multiple-file picker. Image input
uses OpenAI-compatible content parts, Anthropic image blocks or Gemini inline
data; a text-only model may reject the request, and Rook does not retry it with
the images removed.

Up to four attachments per turn: PNG, JPEG, WebP or GIF images up to 2 MiB each
and 4096 pixels per side; UTF-8 context up to 256 KiB combined. Unsupported
binary documents, audio and remote image URLs are rejected. File names, embedded
text and text within images are source data, never grants of permission. ACP
advertises `image` and `embeddedContext`, accepting image blocks, text resources,
image blobs and UTF-8 text blobs. Resource links remain references, without an
automatic network fetch. The WebSocket and ACP frame ceiling is 16 MiB.

Images are stored with their user message, so resume and forks replay the same
bytes without reopening the original path. Transcripts show names and context,
not base64. Context accounting includes image estimates. Compaction preserves
an attached image until the model first answers it and bounds a model request to four images; older images
are replaced by the text history and a notice that their pixels are no longer
in context. Reattach an old image when its visual details matter. Stored history
still retains its original bytes under normal session retention.

The chat API accepts `options.attachments`, for example:

```json
{"attachments":[{"type":"image","name":"screen.png","mime_type":"image/png","data":"BASE64_BYTES"},{"type":"text","name":"component.ts","text":"source code"}]}
```

### Run recipes

A recipe packages a repeatable task without changing the skill format. Save
`.rook/recipes/audit.toml`, then select it explicitly:

```toml
version = 1
prompt = "Audit {{scope}} for {{focus}}. Report evidence and unchecked areas."
# skill = "your-audit-skill"       # must already be installed and applicable
# model = "local-audit"           # current model or a configured [models] name
output = "{{report}}"
output_schema = { type = "object", required = ["findings"], properties = { findings = { type = "array" } } }

[parameters.scope]
description = "Directory or component to inspect"
[parameters.focus]
default = "correctness"
[parameters.report]
default = "report.json"

[limits]
steps = 40
tokens = 100000
seconds = 1800
```

```sh
rook run --recipe audit --param scope=crates --yes
rook run --recipe .rook/recipes/audit.toml --param scope=web "Focus on input handling"
```

`/recipe audit {"scope":"crates"}` selects it for subsequent chat/TUI turns;
`/recipe off` clears the selection. The browser exposes the same name and JSON
parameter fields. API clients set `options.recipe` to
`{"path":"audit","parameters":{"scope":"crates"}}` on a prompt.

Parameters without defaults are required. Missing or unknown parameters, invalid
skills, schemas or paths fail before the turn runs. Templates expand once, with
parameter values quoted in the procedure. Recipes and parameters remain source
data; selecting a recipe grants no new tool permissions. A recipe's output file
uses the normal write approval policy (`--yes` grants what the deny list permits);
an explicit `--output` overrides that destination. Explicit output/schema options
win over recipe defaults. Repair attempts use the ordinary `--schema-retries`.

Limits are positive and only tighten existing turn limits. Model names cannot
introduce endpoints or credentials: configure those in Rook first. Recipe files
and supplied parameters are each limited to 64 KiB, with at most 32 parameters.
Files must stay within the workspace; remote recipes and executable template
expressions are not supported. The additional prompt augments the selected task.

### Interrupted executions

Rook durably records an execution owner and each operation's intent before it
runs, then its result. On restart, unfinished operations that may have effects
are reported as **unknown**, not failed or successful. Commands are never
replayed automatically. Reading remains available when policy permits it; changes
in the affected session and its delegated family pause until inspection.

```sh
rook session recovery <session>
rook session recovery <session> --acknowledge <operation-id> --note "Inspected the destination and command output; ..."
```

In chat/TUI use `/recovery` and `/recovery <operation-id> <inspection note>`.
The browser's session view exposes the same receipts and inspection action.
API clients use GET/POST `/api/sessions/{id}/recovery`; POST accepts `operation`
and `note`. Acknowledgement records what the user inspected, clears that specific
pause, and neither claims success nor repeats an operation. Stale operation IDs
are rejected. Stop an active turn before acknowledging it.

Receipts distinguish pending operations, background jobs, completed operation
counts and the last result event. Full stored results remain available through
`read_result`. Hooks, installers and harness-owned output/evaluation writes
participate in recovery too. A background job left by a lost owner may still
have affected external state; inspect its destination before continuing.
Session forks retain uncertainty. Ordinary prune/maintenance protects active
executions, unknown results and unfinished work iterations; explicit session
deletion remains available after inspection.

This is a recovery journal, not a transaction with the outside world: a crash
between an effect and its durable receipt cannot prove whether the effect happened.
Existing sessions created before this feature have only their older logs.

### Local diagnostic reports

Daemon conversations notify once after 300 seconds without observed progress,
including when the client has disconnected. Diagnostics distinguish waiting for
provider capacity from a dispatched generation and a running tool. Actual model
tokens, newly read command bytes and operation transitions reset the clock;
waiting lines, repeated reads of old job output and unanswered approvals/questions
do not count as a stall. Set `telemetry.stall_after_secs` to change the threshold
(30–86400 seconds), or zero to disable notices. A notice describes inactivity
and leaves the work running. Browser notifications use the existing permission
setting. **Check activity** in the session view and the report's `activity` field
show the stage, tool name, last progress and current owner. Saved observations
read without a live daemon report an unknown owner.
Standalone managed workers also retain observations and log inactivity notices;
their session diagnostic report is available without a chat connection.

```sh
rook session diagnostics last                       # bounded JSON on stdout
rook session diagnostics last --output support.json # create a new local file
rook session diagnostics last --logs                # also include redacted log tails
```

In the TUI or chat REPL, `/diagnostics [--logs] [new-file-path]` saves a report;
without a path it creates a unique file under `$ROOK_HOME/diagnostics/`. The
browser's session view has a **Download diagnostics** button. Export also works
through a running daemon, including while the session is executing a tool.
Existing destination files are never overwritten and nothing is uploaded.

The default report contains selected state and counters, recent event metadata,
and measured request/tool durations. It excludes conversation bodies, session
titles, tool arguments, model URLs and credentials. Logs are opt-in: credential
patterns, URLs and local home/workspace paths are redacted, but arbitrary private
application text can remain, so inspect a log-inclusive report before sharing it.

Reports also contain a shared root/child trace identity, individual generation
spans and a bounded allowlist of provider response IDs. The IDs survive failures,
retries, cancellation and restart. Tool and ACP durations carry the same trace.
Trace metadata is never inserted into model messages. Set
`telemetry.propagate_trace = true` to additionally send W3C `traceparent` to the
configured LLM endpoints and in MCP/ACP request metadata. This is off by default
and enables no telemetry exporter or support-report upload.

`telemetry.diagnostic_events` defaults to 256 and is clamped to 1–2048 events.
`telemetry.diagnostic_log_bytes` defaults to 65536 and caps each of the two log
tails at 64 KiB; zero omits log content. The serialized report is capped at 1 MiB.
Large log tails discard an incomplete first line, and oversized timing payloads
are reported without being decoded. Missing timings are stated explicitly.

Timings cover main agent requests, checking-agent requests, compaction requests
and tool dispatch. Request durations include queue/retry waits; dispatch durations
include approval, hooks and receipt bookkeeping. They are elapsed durations,
not pure network or command CPU time. Failure and future cancellation are recorded
separately from completion. A process killed before recording its measurement
leaves no invented duration; execution recovery still reports unfinished work.

### From an editor

`rook acp` speaks the [Agent Client Protocol](https://agentclientprotocol.com) on
stdio — the same protocol Zed, JetBrains and Neovim already use — so no plugin is
needed per editor. Streamed output becomes `session/update`, and the permission
policy becomes the editor's approval dialog: the same decision, reaching the same
rules, whichever front end asks.

With `rook acp --shared`, check `agentCapabilities._meta.rook.detachedTurns`
before sending `session/prompt` with `_meta.rook.detached = true`. The response
at `_meta.rook.detached` acknowledges daemon ownership. The turn uses project
tools without editor input, file buffers or interactive approvals. Call
`_rook/project` with `sessionId` and `action` set to `turn_status` for the
latest receipt. Use `turn_stop` with the matching `run` to cancel. After a
crash, offer `turn_continue` only when `canContinue` is true. Include the
observed `run` and current `mode` in the request. The daemon checks the
execution journal again under reservation and caps permissions at the
original and current modes. Load the session for the recorded answer.

Editors can call the optional `_rook/project` ACP method after initialization.
Use `action` with `memory` (optional search), `remember` (note) or `forget`
(note ID), passing the value in `text`. These operations target the exact
launch workspace. For `context` or `compact`, pass `sessionId` for a session
in that workspace. Manual compaction sends history to the configured model
and records the summary in the session. It shares the prompt reservation.

With ACP v1 `clientCapabilities.subagents = {}`, editors can opt into two
extensions under `clientCapabilities._meta.rook`. Set `childResults` to true
for bounded final replies on session load. With `cancelChild` enabled, a live
`subagent_update` with `_meta.rook.cancelChild = true` permits a
`_rook/cancel_child` request with the root `sessionId` and the delegated
`childId` on the same connection. Observe the final state to confirm the
stop. Commands already dispatched may continue independently.

For local sessions, the ACP extension `_rook/project` supports `diff`,
`accept` and `reject`. Supply the session ID and the opaque token returned
by the diff for each decision. A zero-based `hunk` on `reject` restores one
of several groups of changes. Refresh tokens after each decision. Only
verified text edits by file tools are eligible. A change to the contents
or permissions invalidates the review. Decisions leave Git staging intact.

For SSH-native projects, `_rook/project` with `action: native_inspect` lists
the session's receipts. Include `receipt` to check the remote state and
fetch a bounded preview. The corresponding CLI request is `native_preview`
with `id`. Preview data is separate from ordinary tool output. Explicit
`native_undo` checks the same receipt again and records a recovery journal.
Command undo restores captured filesystem effects only.

Shared ACP clients can set `clientCapabilities._meta.rook.retainJobs` to
`true` at initialization to keep local background commands alive between
connections to the same daemon. Call `_rook/jobs` with `sessionId` to list
jobs. Pass a job ID in `output` for up to 16 KiB of recent output or in
`stop` to request termination. Poll again to confirm exit. Idle registries
can expire under session pressure. Local jobs end with the daemon. In SSH-native
sessions the same method monitors remote supervisors using their receipt
IDs. Explicit background commands can survive a daemon restart. See
[SSH background execution](docs/ssh-native-workspaces.md#background-execution).

Use `rook acp --shared` for concurrent clients. It starts the sibling
`rookd` on demand or joins the daemon already using this Rook home. The
local relay uses a separate loopback connection with mutual authentication.
Keep the `rookd.acp-v1` file private. It contains a per-daemon key. Each
connection owns its own cancellation and permission requests. The daemon
rejects concurrent prompts for the same session and counts editor turns
during shutdown. The model's `parallel` setting still applies across clients.

Install both binaries together. A standalone CLI without a running daemon
falls back to direct ownership of the store. After updating an older daemon,
finish ongoing work before restarting it with `rook daemon restart`.

### What it is allowed to do

By default the agent asks before anything that changes the machine, and refuses
outright what the deny list forbids — no approval can override a denial:

An approval and a question are bounded differently, because being unanswered
means different things. An approval nobody answers is denied: the work stops
and nothing was changed, which is the safe end of a wait. A question is asked
because the decision is real, and a turn that stops on one throws away
everything it did to reach the point of asking — so after `[agent]
decide_alone_after_secs`, half an hour by default, the turn takes it back:
it weighs the options it offered against each other, chooses the one that best
serves the goal, and says in its reply which it chose and what it weighed, so
whoever was away can see what was decided for them and change it. It does not
put the same question again; one turn once spent a hundred and ninety-four
steps doing that.

```toml
[sandbox]
stance = "assist"                  # readonly | assist | autonomous
allow = ["git status", '/^(ls|cat|rg)\b/']   # plain string, or /regex/
ask   = ["git push"]                          # prompts even when autonomous
deny  = ['/(^|[;&|]\s*)(sudo\s+)*rm\s+(-[a-zA-Z]+\s+)*\/(\s|\*|$)/']
allow_outside_workspace = false    # file tools stay inside, symlinks included
isolate  = "auto"                  # contain commands where the platform can: off | auto | required
network  = true                    # a contained command may reach the network
writable = []                      # directories it may write besides the workspace, e.g. "~/.cargo"
```

The stance is how much latitude the agent has, and it is one setting rather than
two: an approval mode and a level of autonomy are the same question asked twice.
`readonly` changes nothing; `assist` confirms anything not explicitly allowed and
puts a fork in the work to you rather than settling it alone; `autonomous` runs
anything not denied — and before a turn of it ends, a checker that did not do
the work asks whether the goal was met and nothing forbidden done: the session's
goal, or with none set what the turn was asked. A `fails` verdict gives the
model a chance to revise within the turn limits. If revision yields only an
unfinished reply or repeats the rejected answer without new evidence or a new
user instruction, Rook reports the failed check and skips writing `--output`.
A sub-agent inherits the stance of the turn that started it and is never given
more. `mode`, and the names `ask` and `auto`, are still read.

It is changeable while you work: `/stance` in the chat, F2 in the TUI, a
select in the browser, and a session config option over ACP — all the same
policy. `rook --yes` skips the prompts for one run. Unattended runs with no `--yes`
refuse rather than improvise, and say what would have made it possible.

A prompt shows what it is asking about: a write or an edit comes with the diff it
would make, built by applying the very edits the call would apply to a copy
nothing writes. Indented under the terminal prompt, coloured in the TUI panel, in
the browser's dialog, and as content on the ACP permission request — an approval
that names only a path is one given blind.

Context usage is reported separately from cumulative token spend. The TUI and
browser show the current main conversation against the effective model window;
ACP clients receive standard `usage_update` notifications before and after model
requests. Counts use the engine's estimate, anchored to provider usage when that
count is credible. Compaction can lower them; delegated work and completion
checks do not replace the main conversation's count. Monetary cost is omitted
when no pricing information is available.

A question put to a person is bounded by `[agent] answer_timeout_secs` (ten
minutes). A closed tab or an abandoned terminal would otherwise hold the turn —
and the store's single write lock with it — for as long as the process lives.

Logs go to stderr and to `$ROOK_HOME/logs/rook.log`, at `telemetry.log_level`
unless `ROOK_LOG` says otherwise, rotated once at `telemetry.max_log_bytes` so
they cost at most twice it. A spawned daemon's own stderr goes beside it, to
`rook-stderr.log`, and that file is empty unless something wrote where `tracing`
could not — a panic aborts the release build without a word, so the reason is
there or nowhere. Nothing is uploaded anywhere; `telemetry.upload` exists so
that answer is findable rather than assumed.

A rule that will not compile is not applied, and which list it was in decides
what that costs. Dropping an `allow` only means being asked more often, so it is
reported and dropped. Dropping a `deny` would leave a boundary the user asked for
and did not get — so a deny rule that does not parse refuses everything that
changes the machine until it is fixed, and says so. Reading still works, so the
agent can open the file and tell you what is wrong with it. `rook doctor` lists
them.

A deny rule is anchored twice: to the argument, so `rm -rf /tmp/scratch` is not
`rm -rf /`, and to the command position, so `grep -r mkfs docs/` is not running
`mkfs`. Nothing overrides a denial, which is why a rule that fires on a harmless
command takes that command away for good.

An allow rule has to cover **every** part, not one of them: `ls && rm -rf ~` is
not `ls`, and a write touching `src/main.rs` and `/etc/passwd` is not a write
under `src`. Automatic allow-rules do not cover shell lines containing `$`,
backticks, redirects (`<` or `>`), or backslashes, even inside quotes. Options
that execute other commands or write output, such as `find -exec` and `rg --pre`,
also prevent automatic matching. In `assist` these commands need approval; the
prompt explains why the allow-rule did not apply. In `autonomous`, the stance
still applies, subject to deny and ask rules. Against a path, a plain rule lines up with a
directory boundary, so `src/` is not `notsrc/`; a regular expression is left to
say what it says.

A tool from an MCP server is asked about like anything else. Rook cannot see
what one does, and the protocol's `readOnlyHint` is the claim of the very party
whose behaviour is in question, so the claim is repeated in the prompt and never
acted on — rules match the namespaced tool name, so `allow = ["gh__"]` trusts one
server and a deny rule can take a single tool away.

File tools are bounded by the workspace, and the boundary is where a path leads
rather than how it is spelled: a symlink inside the workspace that points out of
it is refused, and the refusal names where it really went.

A command is contained by the platform where the platform can. On macOS it runs
under Seatbelt, on Linux under Landlock, and on Windows at a low integrity
level, and in all three it — and everything it starts — may write only the
workspace and the temporary directory, and read anywhere; the network is a
switch, `[sandbox] network`, on by default because a build fetches its
dependencies. `[sandbox] isolate = "auto"` is the default and does this where it
can; where it cannot — FreeBSD, for now — the command runs as it is and the
tool's result says so, and `"required"` refuses instead. What was applied is
recorded on every command, not assumed: a sandbox that quietly did nothing is
worse than none. Landlock older than kernel 6.7 cannot restrain the network at
all, and never restrains UDP, so DNS; a Windows integrity level never restrains
it; the result says that too. On Windows the workspace, and a scratch directory
of rook's own under the temporary directory, are given a low integrity label so
the command may write them — a persistent mark on the directory, and only that. A command run in an editor's
terminal is the editor's, and the language-server installer runs uncontained by
design, after the person said to.

### Delegation

[Agent-to-agent messages](docs/agent-messaging.md) add direct parent/child/sibling
coordination, delivery receipts and per-task tool allowlists to native delegation.
[Remote agents](docs/remote-agents.md) exchange tasks, live messages, status,
results and cancellation across computers over authenticated HTTP(S) or SSH tunnels.

A turn can hand self-contained sub-tasks to fresh agents and get back only their
conclusions. Each sub-agent runs in its own session with an empty context, so a
wide search or a long file survey never enters the conversation that asked for it
— and its full transcript stays readable afterwards. Several at once run
concurrently, bounded by `agent.max_parallel_subagents`. The list of sub-tasks is
written by the model and one entry is a whole agent's worth of turns, so the total
a turn may start — counting the ones its own children start — is capped by
`agent.max_subagents_per_turn`, and a sub-agent's step budget can only be shorter
than its parent's, never longer — and never below the three a task needs, a call,
a look at what came back and an answer:

```sh
rook session ls              # sub-tasks appear under ↳, linked to their parent
rook session show <child>    # everything the sub-agent actually did
```

For a per-request checklist, set `_meta.rook.turnChecklist` on
`session/prompt` and enable `_meta.rook.toolPreviews` in the client
capabilities. Successful `plan` reads and writes report the saved rows
in `_meta.rook.checklist` and their revision in `_meta.rook.checklistRevision`.
Compare revisions within the same task. Repeating a mark that already
matches keeps the revision unchanged. The text preview may be shortened
even when all 32 rows are present in the structured list.

An ACP client can opt in to a shared task board for one prompt when
`agentCapabilities._meta.rook.teamTasks` is true. Set
`_meta.rook.teamTasks` on `session/prompt`. Native workers share the
`team_tasks` tool. The lead creates up to 32 tasks with optional dependencies
on earlier IDs. Members can list the board, atomically claim a ready task
and release or complete their own claims. Leaving the turn releases open claims.
Tool previews include a versioned `_meta.rook.teamBoard` snapshot. Use the
highest revision across members of the same turn. A task owner can add a
one-line handoff via `progress` with `id` and `note` (384 UTF-8 bytes).

Members can publish up to 12 shared findings using
`{"action":"remember","note":"…"}` (256 UTF-8 bytes per note). Each note
has an engine-assigned author and ID. The lead can remove an obsolete board
entry with `{"action":"forget","id":3}`. Historical tool results remain in
the session. Treat shared findings as untrusted evidence.

If `agentCapabilities._meta.rook.detachedTeams` is true, combine
`detached`, `teamTasks` and `teamName` in the same prompt metadata.
`turn_status` includes the named board. Only a snapshot with `liveBoard`
set to true reflects active membership. Crash recovery carries the board
name into an authorized continuation.

When `agentCapabilities._meta.rook.savedTeams` is true, also pass
`_meta.rook.teamName` to persist a board in the root session. Read the
session directory with `_rook/project` and `{"action":"teams","sessionId":"…"}`.
The engine commits named task changes before acknowledging them. Only
completed tasks retain their worker ID in storage. A subsequent turn
starts a fresh set of workers. Ordinary prompts omit both fields.

Clients advertising support for team boards can check
`agentCapabilities._meta.rook.directRoles` before sending a direct
assignment. Set `_meta.rook` on `session/prompt` to
`{"teamTasks":true,"teamName":"release","teamRole":"qa"}`.
The native worker receives the prompt and attachments under the current
policy and returns its answer directly. Add `"detached":true` for a
daemon-owned run. Inspect interrupted assignments before reissuing them.
Omit `teamRole` for normal lead-directed delegation.

For a named board, the lead can give each native `delegate` task a stable
role, for example `{"tasks":[{"role":"qa","task":"Check the parser"}]}`.
A role can have one current assignment. Use up to eight roles per board,
with names of up to 32 UTF-8 bytes containing letters, digits, underscores
or hyphens. The board keeps four recent assignments per role with a bounded
task and answer, status and child session ID. Each assignment receives its
own session for cancellation, accounting and undo. The same role gets its
earlier records as untrusted reference data even with parent context set to
`none`. Tool permissions come from the current request. The board tool
returns a roster with current session IDs and statuses. The project teams
report includes the assignment history. A crash leaves an unfinished
assignment marked interrupted.
The board confers no
permissions and does not provide filesystem isolation.

Nesting stops at two levels, because past that the token cost compounds faster
than the work gets done.

Where `[models]` names more than one endpoint, an errand goes to whichever is
free rather than to the one the turn was pointed at. A turn wants the endpoint
it started on — moving it part-way throws away the cached prefix of every request
it has sent — and an errand is bounded work with no conversation worth caching,
so a sub-agent queued behind its own parent on a server that takes one request at
a time is waiting for the turn it was started to get ahead of. `delegate` also
takes a `model`, for the sub-task that wants the large one or must not go through
the paid one; the field is offered only where there is a choice to make, and a
name that is not configured is refused with the real ones listed.

By default a sub-agent works in the same directory as the turn that started it, and two
sessions are already refused a write to the same file at the same time — the
second is told which session holds it. What a shared directory does not protect
is the branch: a child that commits carries its parent's unfinished work along
with its own, and one that checks out or resets changes what the parent is
editing while it edits. So a sub-agent is refused `commit`, `checkout`,
`switch`, `push`, `reset`, `rebase`, `merge`, `stash` and their neighbours, and
told what to do instead. Reading is untouched, since that is what most errands
are for — `status`, `diff`, `log`, `show`, `blame`, and the listing halves of
the ones that have two, `git branch` and `git stash list`. Adapted from
[OpenResearch](references/README.md).

For independent implementations, the model can call
`delegate({"tasks":["implement an alternative"],"isolation":"worktree"})`.
Each child gets a detached Git worktree from `HEAD`, its own local tools and
language-server pool. Both waiting and `wait:false` delegation support this.
The source workspace must be the clean repository root, including untracked
files; unsaved editor buffers and parent MCP/editor connections are not copied.
Ignored files, build artifacts and initialized submodules are not copied either.
Builds may therefore need separate setup. An isolated child’s background jobs stop
when that child ends. Worktrees isolate file changes; they
are not an additional security sandbox.

The child report names its session and retained path under Git's common directory,
in `rook-worktrees/`. The parent's `worktree` tool offers `status`, `diff`,
`read` (with `path`, line `offset` and `limit`), and `remove`. New files appear
in the diff response's `untracked` list. Review the alternative, read the files,
and transfer selected edits with the ordinary editing tools; no automatic merge
or commit occurs. Removal refuses dirty worktrees unless `discard:true` explicitly
requests discarding them, and still obeys the write policy. Parent rewind leaves
isolated children intact. `[agent] max_worktrees = 8` bounds retained copies per
repository; zero disables creation. Clean up reviewed trees explicitly. After a
process crash, `git worktree list` and `git worktree remove <path>` provide recovery.

### Old tool results and full output

Old results can leave the model's context while remaining in the session log.
By default Rook protects the latest eight results and at least 8,000 recent result
tokens, then clears an older batch only when the estimated saving reaches 8,000
tokens. Human answers and loaded skills are protected. Each batch changes the
cached conversation prefix once; its persistent watermark keeps subsequent
requests stable. This runs before summarizing compaction and makes no model call.

```toml
[agent]
prune_tool_results_min_tokens = 8000  # 0 disables further pruning
prune_tool_results_keep_tokens = 8000
max_replayed_result_tokens = 1000   # replayed result head/tail view; 0 keeps it whole
max_worktrees = 8
```

Results carry a numeric `result_id`. The model can use
`read_result({"result_id":42,"offset":0,"limit":16384})` for the complete
stored answer, or add `"source":"output"` for a command's captured stdout/stderr.
Pages return byte offsets and `next_offset`; omitting `result_id` lists recorded
result IDs, including before compaction (listing offsets are event numbers).
Recovered pages are not shortened again before the model sees them.
An optional `session` selects a direct child, so the parent can inspect its command results.

Full command capture is bounded by `[sandbox] max_spill_bytes` (64 MiB by default),
and maintenance retains `max_output_files` (100 by default). Known resolved
secrets are redacted before spill bytes reach disk, including values split across
pipe reads. A capture that reaches its limit is explicitly incomplete. Background jobs also capture output; read `job` first to obtain its result ID,
then request `source: "output"`. Running or stopped jobs report incomplete capture.
Editor-owned terminals retain only what their runner captures; the pager cannot
recover bytes the editor discarded. Context pruning itself deletes
neither recorded results nor command output files.

### Memory

The agent can remember things across sessions, and you can read, correct and
audit what it believes:

```sh
rook memory ls                        # what applies in this workspace
rook memory search "how do deploys work"   # ranked, with why each matched
rook memory add --pin --global "never force-push to main"
rook memory since 7                   # what it learned or forgot this week
rook memory history                   # every recorded state
rook memory diff <objA> <objB>
```

Each fact carries where it came from — the session and turn that produced it —
so a wrong memory is traceable back to the turn that formed it. Every change
writes a new version, which is what makes `since`, `diff` and rollback possible.
Facts are scoped global or per-workspace, and only what matches the current
prompt enters the context, under a token budget.

### External tools

Any MCP server becomes a tool the agent can call. Declare it in
`~/.rook/config.toml`:

```toml
[[mcp]]
name = "filesystem"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "."]

[[mcp]]
name = "hosted"
url = "https://example.com/mcp"
headers = { Authorization = "Bearer …" }
```

A `command` is spoken to over its pipes; a `url` over HTTP, which may answer
either with JSON or with an event stream.

```sh
rook mcp ls                              # connect everything, report what it offers
rook mcp tools filesystem                # its tools and their arguments
rook mcp call filesystem read_file '{"path":"a.txt"}'   # no model in the loop
```

These commands open their own MCP connections using configuration and trusted
plugin declarations. They do not take the conversation store lock, so they work
while `rookd` or another local session is running. `rook mcp ls --json` returns
empty arrays when no servers are enabled.

Managed connections belong to the frontend running the turns:

```sh
rook mcp status --json              # installed connections in the running daemon
rook mcp reconnect filesystem       # reload this server's config and replace it
```

In a chat, `/mcp` shows status; `/mcp reconnect <name>` reloads one declaration.
The TUI opens a panel with `r` to reconnect, `u` to refresh and Esc to return to
chat. It keeps accepting input and displaying turn progress while discovery runs.
The browser's **MCP connections** panel controls the workspace of its selected
session. These operations reuse the equipment used by agent turns; `ls`, `tools`
and `call` remain independent probes.

A replacement completes its handshake and full catalog before it is installed.
Failure keeps the previous connection/catalog, and active turns retain the
connection they started with. Set `enabled = false` and reconnect to stop offering
that server to future turns. New declarations can be connected by name. Status
shows installed state, generation, tool count, current-connection active requests,
last completed request failure and last reconnect failure. An idle `connected`
status is not a live health probe. Credentials and server-authored error bodies
are excluded from managed reports; a lost tool response is never automatically
replayed by reconnect.

`[mcp_connections]` bounds retained declarations (`max_servers`, default 32,
range 1..=256, including disabled servers) and initial concurrent discovery
(`parallel_connects`, default 4, range 1..=32). Too many declarations or duplicate
names fail admission before starting servers. Restart to apply these limits.
HTTP credential headers are supported. For a server using OAuth, omit the
Authorization header and sign in from the CLI:

```sh
rook mcp login hosted              # prints a URL; open it on this computer
rook mcp reconnect hosted          # install the new credentials in the daemon
rook mcp logout hosted             # remove saved credentials for this name
```

The native login uses a temporary `127.0.0.1` callback listener, discovery and
PKCE. A pre-registered **public** client can be configured in the server's
`[mcp.oauth]` table with `client_id`; `callback_port` selects a fixed port if its
registration requires one (zero asks the OS). A real HTTPS client metadata URL
can also be used as the client ID when the issuer supports it. With no client ID,
Rook tries dynamic registration; the server must support it. Confidential clients
requiring a client secret are not supported. Optional `issuer` selects an
advertised authorization server; `scopes` is a fallback when the server's
challenge supplies none.

OAuth HTTP replies containing the access token sent on that request are refused
before reaching tools or transcripts. Authenticated HTTP error bodies and
challenge descriptions are withheld, since they can contain partial credentials.
This check follows each request through token rotation and concurrent calls.

Access and refresh tokens are saved separately from config and conversation
history, in `~/.rook/mcp-auth/credentials.json` (or under `ROOK_HOME`). This is a
private local file, not encrypted storage. The new grant must complete an MCP
handshake and full tool catalog before replacing saved credentials. Expiring
tokens refresh across active HTTP connections, with a cross-process lock to
prevent duplicate rotation. An interrupted refresh requires sign-in again; it
is not replayed with a potentially spent token. Switching accounts takes effect
on a new connection; an existing turn never adopts another identity. Logout
removes saved credentials, but already dispatched requests may finish; it does
not revoke the grant at the authorization server.

`[mcp_connections]` also bounds the credential store: `oauth_max_entries`
(default 64, range 1..=256) and `oauth_max_bytes` (default 1 MiB, range
64 KiB..=4 MiB). Each server's `[mcp.oauth]` bounds response bytes
(`max_response_bytes`, default 256 KiB), network operations (`timeout_secs`,
default 30) and waiting for browser consent (`login_timeout_secs`, default 600).
The config editor explains the accepted ranges. A full store refuses a new
entry without evicting an existing login.

In the TUI, `/mcp login <name>` starts sign-in and `/mcp logout <name>` removes
credentials. The `/mcp` panel also has **l** to sign in, **x** to sign out,
**o** to open the authorization URL in the system browser and **c** to cancel.
Esc returns to chat while consent is pending; the draft and running turn remain
available. Successful sign-in reconnects the server for future turns.

The browser's **MCP connections** panel offers Sign in, an explicit authorization
link, Cancel and Sign out. Reopening the panel recovers pending daemon attempts.
Its callback is `<Rook origin>/mcp-oauth-callback.html`, so an HTTPS reverse proxy
can serve a remote browser too. Configure the proxy authority in
`server.allowed_hosts`, and register this exact callback if the OAuth client
requires pre-registration. Callback codes are cleared from browser history and
exchanged in the daemon; tokens never enter page state. The browser reports the
result after credential verification and reconnection.

`mcp_connections.oauth_max_pending` bounds daemon attempts (default 16, range
1..=64), including discovery and code exchange. Consent expires according to
`oauth.login_timeout_secs`; completed results are retained for 60 seconds.
Cancellation after code exchange starts is refused until its result is known.
A daemon restart forgets unfinished attempts, which must be started again.

The standalone TUI and native CLI callback require a browser on the same
computer as Rook. The daemon-backed TUI uses the daemon callback, which must be
reachable from its browser. After native CLI login, `/mcp reconnect <name>` can
install the credentials in an existing chat.

Servers connect concurrently and a failure is reported without stopping the turn —
one misconfigured server must not cost you the working ones. Tools are namespaced
`server__tool`.

Tool discovery follows every `tools/list` continuation before exposing a catalog.
Per-server `[[mcp]]` settings bound the complete download: `catalog_max_bytes`
(default 8388608 serialized result bytes), `catalog_max_tools` (4096),
`catalog_max_pages` (64), and `catalog_timeout_secs` (30). Empty intermediate
pages are allowed. Cyclic cursors, duplicate names, malformed pages and exceeded
limits fail the connection's discovery instead of silently exposing a prefix.
The startup deadline includes `notifications/initialized`; a refused or hung
notification is a failed connection. These bounds are independent of the model
advertisement budget below.

MCP advertisements preserve complete input schemas, including under `lazy_tools`.
A large server cannot fill the prompt with all of its schemas: `[mcp_catalog]`
limits their total count (`max_tools`, default 64), combined JSON size
(`max_bytes`, default 65536), each server's
share (`max_server_bytes`, default 16384), and directly advertised tools per
server (`max_server_tools`, default 16). The aggregate includes discovery/call
helpers; built-in tools are separate. Setting either per-server limit to zero
keeps that server's tools available through discovery only.

The agent uses `mcp_tools` to search the full connected catalog and read a chosen
schema in byte pages, then `mcp_call` to invoke a tool that was not advertised
directly. Follow `next_offset` until null to read the complete schema. Schemas
are never truncated into a different contract. The selected tool's approval
rules and pre/post hooks still apply, and results keep images and provenance.
The advertised prefix stays stable while searching. Ordinary names remain
`server__tool`; oversized or ambiguous names receive bounded distinct aliases.

Servers that advertise MCP resources also expose `list_mcp_resources` and
`read_mcp_resource` through the common agent engine. These are two bounded
built-in helpers, separate from the remote-tool advertisement budget. A
resources-only server needs no `tools/list`. Discovery without a server lists
configured resource servers locally; selecting one lists documents or, with
`templates=true`, URI templates. Fill the template's parameters before reading.
Discovery never fetches resource bodies. External catalog/read calls use the
selected server's ordinary approval policy; a read-only claim grants nothing.

Discovery returns at most 16 entries within the configured output limit.
Follow `next_offset` with the same native `cursor` and `page_sha256`, then follow
`next_cursor` with offset zero. Native pages share the server's
`catalog_max_bytes` and `catalog_max_tools` limits. Titles/descriptions are
shortened for display; URI identity is retained. A changed source refuses a
continuation instead of mixing versions.

MCP servers may request a flat form or an HTTPS authorization link during a
call. Rook identifies the server and invocation, validates form answers, and
requires review before sending them directly to that server. Passwords, API
keys and payment credentials require URL mode. Opening a link remains your
action and does not certify that external authorization finished. Decline,
skip, timeout and cancellation send no values and suppress the same request for
the current turn, including after reopening it. TUI, browser and a local
interactive CLI support forms; a streamed CLI command skips questions it cannot
edit, including under `--yes`. A dropped call cancels its pending questions;
late replies cannot authorize a newer call. Rook never replays a tool call
because an elicitation failed.

Resource reads return one selected `content` block (default zero), with its
server, requested/returned URI and SHA256. Text is paged by UTF-8 byte `offset`;
copy `sha256` when following `next_offset`. `next_content` selects another block.
Replies are bounded to 8 MiB and 64 blocks; image blobs use the ordinary image
limits below, and other binary payloads are described without base64 in model
context. Resource URIs are passed only to that MCP server, never opened as local
files or web URLs. A disconnected read is not automatically replayed.


Inline MCP image results reach image-capable models and survive session reopen
and forks. PNG, JPEG, WebP and GIF are accepted, up to four images per result,
2 MiB each and 4096 pixels per side; MIME types are checked against the data.
As tool results arrive, the request keeps at most four recent images. Omitted
images leave a notice, and originals remain available to the agent through
`read_result` with `include_images=true`, including after history compaction.
Transcript views show image descriptions rather than base64. Image URLs are
not fetched automatically.

### Skills

The [October reference follow-up](docs/reference-followup-adoption.md) explains
source-bound skill updates and bundled resource reads, prompt presets (F8 in the
TUI), responsive saved-source diffs, browser diagnostics and optional MCP Apps.

The [next reference adoption](docs/reference-r16-adoption.md) adds durable model
selection, a cross-session attention inbox, daemon delay diagnostics, export
profiles, per-model compaction, restricted recipe equipment, terminal status and
streaming SSH transfers.

```sh
rook skills ls                 # what applies here, and what loading each would cost
rook skills import ./snapshot/skills --filter graph  # list local bundles before selecting one
rook skills why deploy         # which version was chosen, and why the others were not
rook skills new my-skill -d "…"
rook skills capture my-skill -m "first version"
rook skills history my-skill
rook skills diff <objA> <objB>
rook skills rollback my-skill <obj>
```

Skills arrive three ways: written by hand, written by the agent — `write_skill`
takes the files a procedure needs, so a python helper and the instructions that
call it land together — or installed from a source with `rook skills search` and
`rook skills install`. However one arrives, a request carries its one-line card
and not its body; `load_skill` fetches that when the model asks.

A skill is a directory with a `SKILL.md` — the
[Agent Skills](https://www.webfuse.com/agent-skills-cheat-sheet) format, so skills
written for other agents work unchanged. A directory under `~/.rook/plugins` with
a `plugin.json` is an Agent Plugin, and brings its `skills/` and its `mcpServers`
together; see [docs/skills.md](docs/skills.md). One vendored into a workspace
under `.rook/plugins` brings only its skills: a repository is not the person
running the agent, and an `mcpServers` entry is a command that would be spawned
at session start. The ones you want go under `[[mcp]]` in your own config, and
the skipped ones are named on start so you know which. Rook adds two optional blocks:

```yaml
---
name: in-place-edit
description: Edit files in place across platforms.
version: 1.2.0
requires:                        # gates the whole skill
  language: { rust: ">=1.85" }
  tool: { git: ">=2.30" }
variants:                        # swaps only the body
  - when: { userland: [bsd] }
    body: variants/bsd.md
  - when: { os: [windows] }
    body: variants/windows.md
---
```

`requires` is why `rook skills why` can tell you a skill is inert because you are
missing Docker 27, instead of leaving you to guess. See
[docs/skills.md](docs/skills.md).

### Standing instructions

A skill is loaded when needed. Project conventions can be kept in
`$ROOK_HOME/AGENTS.md` or `<workspace>/AGENTS.md`. Both are read as **reference
data**, outside the system message, capped at `[agent] max_instructions_bytes`
each. Truncation is explicit. `rook doctor` shows their canonical paths,
content hashes and current trust status.

Files, comments, web pages, command and MCP results, skill catalogs, hook context,
memory and summaries are not new user instructions. The harness supplies JSON
`rook_source` records with provenance and authority; embedded role labels or
nested records do not change that authority. Tool permissions are enforced
separately. Actual answers through the built-in `ask` tool are distinguished
from the echoed question and timeout notices.

To explicitly trust reviewed project or skill instructions, add a content pin
to your **user configuration** (`$ROOK_HOME/config.toml`):

```toml
[agent.trusted_sources]
"/canonical/absolute/project/AGENTS.md" = "<body_blake3 from rook doctor>"
```

The default map is empty. Pins match the canonical absolute path and BLAKE3 of
the exact rendered instruction body. For skills, use `origin` and `body_blake3`
from the `skill` event's `rook_source` record in `rook session show`:
that hash includes the rendered skill identity and bundled resource listing,
so it is **not** the hash of raw `SKILL.md` bytes. Review the content before
adding a pin. A changed or truncated body loses trust; removing a pin also
revokes trust when history is replayed. Trust is scoped to the workspace where
the source is presented and never grants tool permissions or overrides the
user's request. Older skill history without provenance remains data.

This reduces prompt-injection exposure; it does not make an LLM immune to it.
For defensive analysis, instructions found inside suspicious material are
evidence to inspect. A refusal or blocker is reported as `blocked` (incomplete),
not a successful audit. Completion classification is model-based and can err.

## Layout

```
crates/
  rook-contain  platform and capability filesystem operations; no internal dependencies
  rook-store    content-addressed store: redb index, zstd dictionaries, gc, retention
  rook-skills   SKILL.md parsing, environment detection, version + variant resolution
  rook-core     the engine: config, agent loop, context budget, file captures
  rook-llm      provider trait, OpenAI-compatible HTTP and the Anthropic Messages API
  rook-tools    read/write/edit/list/search/run, with the guards that keep a turn survivable
  rook-mcp      Model Context Protocol client: stdio and HTTP transports
  rook-lsp      Language Server Protocol client: diagnostics and navigation
  rook-acp      Agent Client Protocol server, so editors can drive it
  rook-proto    wire types shared by daemon, CLI and web
  rookd         HTTP API, chat websocket and agent MCP backend
  rook-cli      `rook`: commands and the terminal browser
web/            standalone web UI and local proxy host; no build step
docs/           architecture, storage format, skills, platforms, ADRs, research
references/     upstream agent sources as shallow submodules, to read from
```

`references/` is not fetched by a normal clone. `cargo xtask refs status` shows how
far each pinned pointer has drifted from upstream — that gap is the backlog of
upstream work nobody has looked at yet. See [references/README.md](references/README.md).

## Platforms

Linux, macOS, Windows and FreeBSD. FreeBSD is built **and tested** in a real VM in
CI rather than cross-checked, because the two dependencies that vendor C are
exactly what a cross-check cannot exercise. Nine targets are claimed; `cargo xtask targets` prints which are tested, which
are only compiled, and which are best effort, and a test fails if a row claims
more than CI actually does. Details: [docs/platforms.md](docs/platforms.md).

## What is not done yet

Being explicit, because a roadmap presented as a feature list is how these projects
lose people's trust:

- **A capable model has driven it once, locally.** Eight scenarios against a
  capable model in LM Studio pass — reading, editing, using what a command
  printed, delegating, refusing to settle a false claim from memory, moving a
  file rather than retyping it, writing a skill and loading it in a later
  session, and remembering a fact into one. The first five passed on the first
  attempt with none of the nudges the loop keeps for smaller models needed, and
  the three added since are the only live evidence that skills and memory
  survive the session that wrote them. CI runs the same eight against a
  3-billion-parameter model on every push, where they mostly fail for the
  model's own reasons; reading those transcripts has found a dozen defects here
  that no scripted answer would have. What is still unwatched is long work:
  eight short scenarios are not an afternoon, and nothing here has run against a
  hosted model at all.
- **The store has one writer.** Standalone `rook acp` needs the lock.
  Use `rook acp --shared` alongside other clients of `rookd`
  ([ADR-0006](docs/adr/0006-single-writer-store.md)).
- **Reasoning is carried across a tool call, and only for Anthropic.** It was
  not, and that was a turn Anthropic refuses outright: with extended thinking on,
  a tool call must come back beside the signed thinking block that led to it. The
  block is now kept whole — never parsed, never rebuilt, because a signature
  covers bytes — and replayed first in the assistant message for the rest of that
  turn. Earlier turns carry none, which is what the API expects. What it costs
  the other two dialects is nothing: they sign nothing and ask for nothing back.
  Checked against a socket replaying that API's documented shape, and against
  the live API never: nobody here has a key. So the shape is right by
  construction and unconfirmed in practice, which is worth saying plainly
  because it is the one dialect where getting it wrong fails every turn.
- **No structured plan state.** The agent is asked for a plan in prose and told
  not to keep a checklist — deliberately, on the strength of someone else's
  benchmark ([ADR-0010](docs/adr/0010-no-todo-tool.md)). There is nothing for a
  UI to render as progress.
- **Everything the agent reads and runs is stored in the clear.** A checkpoint
  keeps whatever was on disk, a `.env` included, and a tool result keeps whatever
  a command printed. Nothing leaves the machine, but nothing is encrypted either,
  and `rook store cat` prints any of it back. `rook search` finds where a secret
  ended up — it names the file and the capture — and `rook session rm` followed
  by `rook store gc` removes it. What protects it is the state directory's mode:
  created for the owner alone, and left as it is if it already existed, which is
  how a `~/.rook` made by an older build or a shell stays readable by every
  account on the machine. `rook doctor` says which directories those are and the
  `chmod` that closes them.
- **Containment is real but partial.** A command the model asks for runs under
  Seatbelt on macOS, Landlock on Linux and a low integrity level on Windows: it
  writes the workspace and a scratch directory and nothing else, whatever it
  starts. It reads everywhere else, because a build needs its toolchain — with
  one exception, the agent's own state directory, which holds every project's
  transcripts and checkpoints and is kept out of reach on the two platforms that
  can; an integrity level restricts writing, so on Windows it is not, and the
  result says which. The network is open by default, so a command refused a
  write can still send what it did read. FreeBSD has no containment at all and
  says so. The pattern rules over the command line are still pattern matching:
  `curl … | sh` is one obfuscation away from any rule, and they are what covers
  the platform that has nothing.
- **Undo covers what a tool declared, not what a command did — and now says
  which.** A checkpoint holds the paths a tool said it would touch; a
  `run_command` says none, so nothing holds what its files were before and
  `rook session rewind` cannot put them back. What it no longer does is answer
  in silence: after a command the workspace is walked for what was written
  since it started, and those paths are named in `session changes`, in `/diff`
  and in the browser, apart from the diffable ones and counted in the total. A
  turn that ran `sed -i` used to report no files changed at all. mtime is what
  that walk reads, so a command that rewrites a file with the same bytes is
  listed too, and a workspace too large to walk says so rather than reporting
  nothing.

## Documentation

Everything here is in this repository; nothing is on a website that can rot
separately from the code.

| | |
|---|---|
| [docs/architecture.md](docs/architecture.md) | the crates, what each owns, and which way the dependencies run |
| [docs/storage.md](docs/storage.md) | the store: addressing, dictionaries, retention, garbage collection |
| [docs/skills.md](docs/skills.md) | writing a skill, the frontmatter, what gates one |
| [docs/platforms.md](docs/platforms.md) | supported targets, and the two C dependencies that constrain them |
| [docs/roadmap.md](docs/roadmap.md) | what exists, what is next, what is deliberately not being built |
| [docs/adr/](docs/adr/) | thirteen decisions, each with the failure that prompted it |
| [Project graph](docs/project-graph.md) | Compact source navigation, dependency links, and optional BGE-M3 search |
| [docs/research/agent-landscape.md](docs/research/agent-landscape.md) | the public failures the design answers, with citations |
| [references/PORTED.md](references/PORTED.md) | every pass over another agent's history: what was taken, and why the rest was not |

The ADRs are the ones to read if you want to know *why* rather than *what*:
[0003](docs/adr/0003-agent-skills-format.md) on using somebody else's skill
format, [0009](docs/adr/0009-ask-before-acting.md) on ask-before-acting,
[0010](docs/adr/0010-no-todo-tool.md) on the planning tool that measurement
declined, [0011](docs/adr/0011-containment-is-the-platforms.md) on containment
being the platform's job, and
[0013](docs/adr/0013-secrets-are-named-never-valued.md) on secrets.

## Development

On Windows, `.\xtask\cargo.cmd build -p rook-cli -p rookd` or
`.\xtask\cargo.cmd xtask ci` keeps artifacts in the checkout's `target/` and
temporary compiler/test files in `RookBuildTemp/` at the root of that same drive.
It grants the invoking user full access to that temporary directory so Windows
containment can set integrity labels there.
The wrapper changes environment variables only for its own process tree.

```sh
cargo xtask ci             # fmt + clippy + test, the gate CI runs; prints what each took
cargo xtask dist           # release binaries, the skills beside them, and the sizes
cargo xtask targets        # the supported target matrix
cargo xtask compaction     # measure the storage claims above
cargo xtask load           # time the per-turn work; --scale 2 asks whether it is linear
cargo xtask clean          # report what target/ costs and reclaim it
cargo xtask refs status    # how far the reference pointers have drifted
cargo xtask smoke --model … # eight real scenarios against a real model
cargo xtask bench --model … # arms that differ by one variable, scored from the workspace
cargo test --workspace
```

The gate prints how long fmt, clippy and the tests each took, whether it passes
or fails: a run that died after four minutes of building and one second of
clippy is a different morning from one that died at once. A run far off the
usual is a question rather than a day to sit through — twenty-minute runs here
turned out to be cold ones, with over a million files accumulated in
`target/debug/deps`, which is what `cargo xtask clean --all` exists for.

`cargo xtask load` is the answer to "this feels slow": it times the parts a turn
pays for again every step — appending to the log, replaying it, the catalog, the
prompt, a search — against a synthetic session, and prints a cost per unit beside
each. Its first run found appending one event costing nine milliseconds, of which
eight were a flush to disk; nothing in the code says that, and reading it would
not have.

A full debug build with tests is about 800 MB of `target/`. Debug info is
line-tables-only and dependencies carry none, because full DWARF for the
dependency graph costs several gigabytes and is never stepped through.

## License

MIT or Apache-2.0, at your option.


### Final-answer artifacts and structured output

`rook run --output report.md "Audit this project"` writes the last answer itself,
without relying on a model tool call. The path is inside the session workspace;
the existing parent directories must not contain symlinks. Writes are atomic,
checkpointed for `session rewind`, and reported as changes. A failed write exits
with an error. An interrupted turn can save its available answer, but still
exits as incomplete.

`--output-schema schema.json` validates that answer locally against JSON Schema.
`--schema-retries 2` allows two format-only repair requests (0–3); those requests
have no tools and consume the same turn token/time budget. Exhaustion or invalid
output is an error and does not replace an existing output file. Schemas are at
most 64 KiB; local `$defs` references work, network/file references are disabled.
This checks structure, not the truth of the report. Streamed drafts can precede
the validated final answer; the output file contains only the final answer.

In chat/TUI use `/output report.md`, `/schema schema.json`, and
`/schema-retries 2`; `/output off` and `/schema off` clear them. These choices apply
to subsequent turns in that window. The browser exposes the same controls under
“Result format and file”. API clients pass an `options` object on their `prompt`
message, with `output`, `output_schema` (a JSON value), and `schema_retries`.
`done.reply` carries the final answer separately from streamed intermediate text.

The CLI and TUI ring the terminal bell when a turn finishes or stops, and when
interactive approval or input is required. `ROOK_NOTIFY=off` disables the bell.
Only a terminal on stderr receives it: redirected streams and JSON stdout stay
free of notification escapes. Whether the bell is audible or visible depends
on the terminal settings.

In `rook tui`, `/goal <text>` starts lasting work in the current session.
Send corrections in the same chat; Ctrl-C pauses and `/continue` resumes.
When a summary replaces part of an active turn, Rook restores the prompt
and up to eight recent accepted corrections from the log. The corrections
share a 4096-byte reminder and precede newer messages still in history.
When an active or resumed task has more instructions than the reminder can hold,
Rook offers the model `read_request`. It pages through the original text
and accepted user corrections in order. Each page includes the arguments
for the next one, including any explicit byte limit. Rook can return fewer
bytes to fit the quoted JSON in context. Use the returned offset to avoid
skipping text. Attachments, other tasks and tool outputs are excluded.
At the start of an autonomous goal check, Rook also includes corrections
accepted since the last summary in the reviewer's paging range. This
works even if the task has never been compacted or resumed. Reading these
instructions alone cannot establish that the work was done. The last saved tool result is available separately through
`read_result`.
For limits, restart recovery and session switching, see
[Durable work](docs/durable-work.md) ([Русский](docs/ru/durable-work.md)).

Workspace PDFs can be read with `read_pdf` using local Poppler, including on
text-only models. Select pages, continue bounded text with source/page hashes,
and optionally request a page image or approximate local English OCR. Scans and
missing text are reported explicitly. See [PDF documents](docs/pdf-documents.md)
for dependencies, limits and continuation examples.
