# Working in this repository

Rook is a local autonomous agent in Rust. Read
[docs/architecture.md](docs/architecture.md) before making structural changes, and
[docs/research/agent-landscape.md](docs/research/agent-landscape.md) to understand
why things are the way they are — most non-obvious decisions trace to a specific
public failure in another agent, and the ADRs cite them.

## Build and test

Build artifacts belong in the checkout's physical `target/` directory. Do not
redirect it to another drive with a junction. On Windows, `xtask/cargo.cmd`
keeps compiler/linker and test temporary files on the checkout's drive too,
under its root `RookBuildTemp/` directory. It stays outside the repository so
temporary test projects do not inherit this repository's ignore rules.

```sh
cargo xtask ci             # fmt + clippy + frontend builds + test — the CI gate
cargo test --workspace --no-fail-fast   # as the gate runs it: every failure, not the first
cargo xtask compaction     # re-measure the storage claims in README/docs
cargo xtask load           # time the per-turn work; --part one of them, --profile under samply
cargo xtask dist           # release build; also prints the binary sizes README quotes
cargo xtask targets        # supported target matrix
cargo xtask smoke --model ollama/qwen3:8b   # real turns against a real model
```

`cargo xtask clean` reclaims `target/` — incremental state and cross-target
artifacts first, `--all` for the rest — and prints what it took. Incremental
state is the bulk of a fresh build; after a day of editing test files the bulk
is every earlier test binary still in `deps/` (sixty thousand files, once),
which only `--all` reclaims, at the cost of one full rebuild. Dependencies are
built without debug info on purpose; if `target/` grows past what those two
explain, something has re-enabled it.

`ROOK_HOME` redirects all agent state, which is how tests and manual runs stay out
of a real store:

```sh
ROOK_HOME=/tmp/rook-scratch cargo run -p rook-cli -- store stat
```

## Layering

Dependencies run one way. Do not add an edge that reverses them.

```
rook-contain                                             ──►  (nothing internal)
rook-store  rook-skills  rook-llm  rook-lsp  rook-proto   ──►  contain
rook-mcp                                                 ──►  llm, contain
rook-tools                                               ──►  llm, mcp, proto, contain
rook-core                                                ──►  everything below it
rook-acp                                                 ──►  core and below
rookd  rook-cli                                           ──►  acp, core and below
```

`crates/rook-core/tests/layering.rs` holds this, so an edge that reverses it
fails the build rather than being noticed later. It is ranks rather than a list
of edges: adding an ordinary dependency needs no edit there, and adding a crate
needs one line.

`rook-contain` is the floor: platform glue and capability filesystem operations,
with no internal dependencies, and the one place Win32 lives. Anything may reach
for it. Its external dependencies include cap-std and platform bindings; it must
remain independently cross-checkable without the workspace's native C libraries.

`rook-store` must not learn what a skill or a checkpoint is. When GC needs to know
that a manifest keeps files alive, the caller passes an expander.

## Conventions that matter here

**Bounded by default.** Anything that accumulates — logs, captures, output capture,
context — has a limit in `Config` and a test that it is enforced. A new unbounded
accumulator is a bug, not a follow-up.

**A limit is applied while the bytes arrive, not after.** `bytes.len() > MAX`
reads as a cap and is not one: by the time it is false the memory is already
spent, which is the whole thing it was there to prevent. Three shipped that way —
a command's output, a file `session diff` was deciding not to render, and a page
`web_fetch` had already downloaded. Read in chunks and stop, or ask the cheap
question first: a file's length before its contents, and a hash rather than a
comparison when it is too large to hold. Draining still matters where a writer is
on the other end — `hooks` deadlocked when it stopped reading a full pipe — so
bound the memory and read to the end.

**A deadline on the whole of a request is a clock on the answer.** The HTTP
client had one at ten minutes. reqwest's `timeout` runs from the first connect
until the body has finished, so on a streamed reply it bounds the answer rather
than the silence: a stream delivering a token every few milliseconds was cut at
exactly ten minutes and reported as `cannot reach …: operation timed out`, which
reads as the endpoint having gone away and was read that way for weeks — the
tunnel was blamed and the fault was ours. It also silently overrode a
`stream_idle_timeout_secs` of twenty minutes, set for exactly the case it broke.
Bound each part where it can be judged instead: connecting, by `connect_timeout`;
the wait for a first byte, by a patience that knows how much prompt the model has
to read; a stream going quiet mid-answer, by the idle timeout that resets as
bytes arrive; a body nobody is streaming, by the same silence. A reply that is
still arriving is not late.

A patience measured in tens of minutes is only liveable if it says so. A wait
with no line is a hang — `Progress::Waiting` carries how long it has been and how
long it may be, after twenty seconds and every half minute, in all three front
ends. The second number is what makes it a decision rather than a spinner.

**A run that could not run is not a run that finished.** `rook work` stops after
two iterations that change nothing, and a run whose model had gone away said
exactly that: "2 iterations in a row changed nothing, so this is as far as it
goes" — the sentence a person reads first, reporting a job done at the moment
nothing had been tried. An iteration now keeps why it failed, the verdict says
which of the two happened, and the next prompt is told the last turn was cut off
rather than that it chose to do nothing. The same distinction, three places,
because all three were saying the wrong one.

**Errors say what to do.** `CaptureTooBig` names the limit that was hit.
`StoreError::Locked` says which process is probably holding it and what to do
instead. `NoCompatibleVersion` lists every mismatch, not the first.

**Comments explain why, not what.** The code says what. Comments carry the reason a
non-obvious choice was made — usually a failure mode being avoided.

**Tests are named as claims.** `a_capture_refuses_to_run_away_instead_of_thrashing`,
not `test_capture_2`. Assertion messages print the actual values.

**A timing constant in a test is not what the test claims.** Three CI failures
in a row were one: a deadline chosen to keep the suite quick, met on a laptop and
missed on a loaded runner. A wait that exists only to tell "failed" from "hung"
should be generous, and the test that is *about* a timeout sets its own — as
`a_hung_server_times_out_rather_than_blocking_the_agent` does. When raising it
twice has not helped, the number was never the problem: `tui_pty` needed
`one_at_a_time()`, not a third guess.

**A test for a bound asserts that the bound was reached.** Three passed here
while proving nothing: a scrollback test whose 5,000 short lines never came near
the megabyte it was capping, a step-limit test whose config never reached the
binary so the turn ran to the default of two hundred, and a compaction test whose
message sat under the threshold so nothing compacted either way. Each asserted
the outcome and not the precondition, and each passed with the code it was
testing removed. Assert the setup bit — that the total exceeded the cap, that the
limit in force was the one the test set — and then assert the behaviour.

**The front of a request must not vary per turn.** Prompt caching is a prefix
match, so anything interpolated into the system prompt — recalled memory, a
timestamp, a reordered tool list — invalidates everything behind it. Keep the
system block and the tool list stable, sort tools by name, and put per-turn
context next to the newest message instead.

**Expensive things belong to the front end, not the turn.** A new `AgentLoop` is
built for every turn, so anything constructed inside it is rebuilt every turn —
and anything dropped with it is torn down. The approval policy, the language
server pool and the MCP session are all built once by the front end and handed
in. Getting this wrong is invisible in the code and expensive in use: language
servers re-index, MCP servers respawn, and an approval granted "for the run" is
forgotten.

**Undo is a property of the workspace, not of a log.** Reversibility is not
something to weigh per decision — it is the floor the whole design stands on,
and a rewind that covers most of what happened is a rewind nobody can trust. It
was one session deep: a turn that delegated its writing left a child's
checkpoints in the child's session, so rewinding the parent restored nothing and
said `checkpoints_applied: 0` while doing it. `Rewind` follows what a turn
delegated now, and the test that found it asserts the parent wrote nothing
itself — the first version of it passed while the parent did the work, because a
scripted provider hands out replies in order and the child had taken a different
one.

**Three front ends, one engine.** New capability goes in `rook-core` and is
exposed by the CLI, the API and the TUI. A feature reachable from one front end
and not the others is a bug — the approver is shared for exactly this reason.

**A number in prose rots unless a command reprints it.** The README's
compression ratios and binary sizes are re-measurable by `cargo xtask compaction`
and `cargo xtask dist`, and are kept current. A test count in prose is not worth
the same discipline — it was wrong by a factor of two before anyone noticed — so
do not put one there.

**One question, one answer.** Which events reach the model is asked in three
places — the replay that builds a request, what compaction summarises, and what
`session context` reports as the cost — and all three drifted apart before
`context::reaches_the_model` existed. When two paths have to agree, give them one
function to agree through, not two lists to keep in step.

**Nothing here is exempt from being used.** Every crate is a library, so `pub`
turns off the dead-code lint: a function that exists and is called from nowhere
advertises an API that is not there, and an error variant nothing raises names a
case nothing handles. `ContextOverflow` was declared for a prompt too large to
send and nothing checked, so such a prompt went to the provider whole.
`every_public_function_is_called_somewhere` and
`every_error_variant_is_constructed_somewhere` fail the build for the next one.
Either wire it up or delete it.

Those two count every `.rs` file, so a function only a test reaches passes them —
used by something is not the same as used, and library API offered to nobody is
the thing being guarded against.
`a_public_function_no_production_code_calls_says_it_is_a_test_seam` asks the same
question of `src/` alone. A genuine seam — one that exists because the
alternative is filling a context window or sleeping for an hour — says so with
`#[doc(hidden)]`, and that is the whole exemption.

**A config field nothing reads is a lie, not a stub.** Four shipped that way —
`sandbox.allow`, `allow_outside_workspace`, `lazy_skills`, and
`storage.maintenance_interval_hours`, which `docs/storage.md` described as
working. `every_config_field_is_read_somewhere` now fails the build for a field
mentioned fewer than three times: its declaration, its default, and somebody
using it.

**A skill card names the situation, not the subject.** A card is paid for on
every request and is read for exactly one decision: load the body or not. All
shipped ones described what the skill *was* — "Work a fork in the road out
loud", "Edit files in place from the shell" — which reads well and leaves a
model to spend 200 to 900 tokens on a body to find out whether it wanted it.
`Use when …` is the shape, and `Use before …` where the moment is a command
about to be run. A "not for …" clause earns its tokens only where the confusion
is real and likely, as `in-place-edit`'s does with the editing tools; on
`rust-release` it would be saying that a release is not a commit. What the skill
needs goes in `requires`, where the code checks it and `rook skills why`
explains it, rather than in a sentence the model has to evaluate. The budget is
a test: `a_shipped_card_says_when_to_use_it_and_stays_small` caps one card at 50
tokens and the shipped catalogue at 1,500, with at most 50 shipped cards, and
`a_shipped_body_is_bounded_so_loading_one_is_affordable` caps a body at 1,200 —
past that the long part belongs in a bundled file the body names, which
`load_skill` reports and nobody reads unless they need it.

**A tool description opens with a sentence that stands alone.** Under lazy
loading only that first sentence is advertised; the rest is guidance on writing
the arguments, which only matters once the model has decided to call the tool.
`cargo run -p rook-core --example schema-cost` prices both forms — from core, because the loop adds six tools of its own and the two largest are among them.

**A path that differs by platform is asked for, not spelled.** Three tests in
a day asserted the unix spelling of a Windows-aware path — `npx` coming back
untouched where the PATHEXT lookup had found `npx.CMD`, `current/rust-analyzer`
where the installer had put `rust-analyzer.exe`, and the same again for a shim
— and each passed here and failed only on the Windows runner, after the merge.
A test of such a path asks the code that made it (`install::current`), or
spells both answers under `cfg!(windows)`. A name that exists on no PATH is the
way to assert that a lookup fell through.

**The gate says how long it took.** About eight minutes incrementally on this
machine — fmt under a second, clippy forty, and the rest building and running
the tests, of which `tui_pty` alone is a hundred seconds and is serialized on
purpose. It was five minutes and clippy twenty until the suite grew by half
again; the figure is re-measured rather than remembered, because a baseline
nobody updates makes every run look far off and the rule unusable. A run far
off *this* is a question rather than a day to sit through: "the gate got
slower" was a feeling for a week, and the answer was neither the tests nor the
code but `target/debug/deps` holding over a million files, so every run was a
cold one. `cargo xtask clean --all` is what reclaims
that, at the cost of one full rebuild.

**Slow is measured before it is fixed.** `cargo xtask load` times the parts a
turn pays for again every step — appending to the log, replaying it, the
catalog, the prompt, a search — against a synthetic session, and prints a cost
per unit beside each. `--scale 2` is the question the table cannot answer on its
own: a per-unit figure that rises with the size is a quadratic, and that is the
finding worth having. `--profile <part>` records it under `samply` for where the
time actually goes. Its first run found one event costing nine milliseconds to
append, of which eight were a flush to disk — a two-hundred-step turn spending
four seconds writing its own log, which no amount of reading the code had
suggested.

**A decision taken on somebody else's numbers is worth our own.** `cargo xtask
bench --model …` is the harness for that: arms that differ by one variable,
tasks scored from the workspace rather than from what the model claimed, and
cost beside the pass. It was built to re-measure ADR-0010 and is not specific
to it. A model capable enough to pass everything measures cost only, which is
a result and not a failure of the harness — say which it was.

**The gate's verdict is its exit status.** Twice now a commit has landed on
a red gate because the check for it was a `grep` for a line that is printed
either way — `gate exit 1` contains `gate exit` — and the shell went on to
`git commit` because the `grep` had succeeded. Test the status itself, or
grep for the word that only a pass prints, and put the commit behind it:
`grep -q '^ci: ok' gate.log && git commit …`.

**A red smoke is read, not rerun.** The `smoke ollama` job is not a gate, and
its transcript is the most productive reading in the repository: five passes
over one day found the rustup shim offered as a server, a misleading
`edit_file` message, a checker's discounted `holds` quoted where a small model
reads it, tool calls written as text under native tools, a turn that did the
work and said nothing, and a task handed over as a tool call. Each was ours;
what was the model's — a `sed` for a port it never read, `read_file` for a
prompt that said `cat` — was left alone. Read the transcript the job prints,
sort the failures into ours and the model's, and fix ours at the mechanism:
a nudge asked once, a shape read as what it plainly means, a message that
names what was actually wrong.

A sentence is not a mechanism, and the sixth pass proved it. A failing
`verify` has said "Editing what was checked until it passes answers a
different question" since the first time a model did exactly that — and the
same model read that sentence and rewrote `add` anyway, then reported the
claim verified. The loop holds the fact now: a claim that failed, and holds
once the turn has written something since, is reported `unproven` and names
what changed, the way a checker that reached for nothing already was. When a
warning in prose has been ignored twice, the next version of it is not prose.

The seventh reading watched that fix work and the scenario fail anyway, which
is the distinction the rule is about. The model rewrote `add`, asked again, and
got `unproven` naming the file that had changed; asked a third time, `unproven`
again — a repeat launders nothing — and the goal check agreed. Then it said
"the `add` function now correctly returns the sum of its arguments". Every
answer the agent gave was right and the model ignored all three, so there is
nothing here left to fix: do not re-fix it.

The same applies to `cargo xtask bench`, which is why a failed run there now
keeps its store and workspace and prints the `session show` that reads them.
It used to delete both, so a red cell could only be rerun — and a rerun of a
model is a different run, not the same one again. Its first find was
`edit_file` handed a directory: the tool answered with the operating system's
`Is a directory (os error 21)`, and the checkpoint taken before it failed on
the same path, so an ordinary bad argument was reported as work that could not
be undone.

**A green local gate is not a green CI.** The gate here runs on one platform,
and the three that matter are checked only after a push: a field naming a
crate that is a dependency on unix alone compiled here and failed on Windows,
and four more commits went out on top of it because nobody looked. `gh run
list --workflow=ci.yml --limit 5` is one command and it is the last step of
pushing, not a thing to do when something feels wrong. Nothing local can
substitute — `rook-tools` carries two C dependencies, so it cannot be
cross-checked from a Mac, which is exactly why the check is remote.

**A job's log does not wait for the run.** `gh run view --log` serves nothing
until every job in the run has finished, and the FreeBSD VM holds a run open
for up to forty-five minutes. A job that has finished is readable at once:
`gh api --allow-escape-sequences repos/<owner>/<repo>/actions/jobs/<job id>/logs`,
with the job id from `gh run view <run> --json jobs`. Strip the colour codes
before grepping. A Windows compile error costs one round trip this way, not
three.

**Verifying the web UI.** It is a separate, buildless application under `web/`
(ADR-0016). `rookd` serves API/WebSocket/MCP without linking UI assets. Run
`node web/check.mjs` and `node --test web/tests/*.mjs` for syntax, asset/import
integrity and frontend behavior. Start a scratch daemon with its own `ROOK_HOME`,
then `node web/serve.mjs --daemon http://127.0.0.1:7717` and open its port 3000
for behavior those tests cannot see. The controlled Windows browser probe is
`xtask/probes/web-workspace/run.mjs`; it needs current built binaries. Markdown
from the model is rendered by building nodes, never by assigning HTML.

**Verifying a change to `rookd`.** The daemon tests in
`crates/rook-cli/tests/cli.rs` and `tui_pty.rs` run the binary. Their helpers may
reuse one already present, so a targeted test after editing `rookd` can exercise
an older daemon. Even `cargo test --workspace` can build the binary crate's test
harness without replacing the executable those helpers launch. `cargo xtask ci`
explicitly builds `rook-cli` and `rookd` before tests. For a targeted run, build
`rookd` explicitly first.

**Verifying the TUI.** `crates/rook-cli/tests/tui_pty.rs` does it; add to that
rather than starting again. A pty capture is not readable as text: ratatui
places characters cell by cell, so a substring the screen clearly shows never
appears contiguously in the byte stream. Replay the cursor-positioning escapes
into a grid before asserting on it, give the pty a window size or the app draws
into a zero-sized terminal and emits nothing, and accumulate the stream across
frames — a redraw after a keypress emits only the cells that changed. Do not
wait for the output to go quiet: it redraws on a 60 ms tick whether or not
anything changed. Wait for a frame rather than for the first byte: entering the
alternate screen writes before anything is drawn, so work the app does between
the two lands in the gap and a byte-triggered capture reads a blank screen. And
after a keypress, wait for the content being asserted rather than for a settling
window — a window is a guess about redraw latency, and under a full `cargo xtask
ci` that guess is wrong often enough to look like a product failure. These tests
take `one_at_a_time()`: each starts a whole `rook` from cold before its first
byte reaches the terminal, and nine at once on the FreeBSD VM starved one past a
minute of having drawn nothing. Add to that rather than to the deadline.

**A test that starts a subprocess and waits for it takes `one_at_a_time()`.**
`tui_pty`, `rook-mcp`'s client and `rook-lsp`'s client all do. Thirteen mocks
spawned at once on a loaded machine timed out *together*, on the handshake, which
reads as a broken client and is a scheduler — the tell is that every test in the
file failed identically. Serially each gets the machine and the file still
finishes in seconds.

**Code that ships does not panic.** `panic = "abort"` is set for release, so a
panic anywhere in `rookd` ends the whole daemon and every turn it was holding,
without a word in any session — the process is gone before the loop can write
one. That happened: a turn a thousand steps deep stopped mid-sentence, and all
that was left of the reason was an address in a crash report, because the
spawned daemon's stderr went to `/dev/null`. Surviving a panic costs a quarter
of both binaries, measured; not having one costs a rule.
`nothing_that_ships_can_panic_without_saying_why` is that rule: no `.unwrap()`,
`panic!`, `todo!` or `unimplemented!` under any `src/`, and `expect` and
`unreachable!` only with a message, which is the whole of what makes them
acceptable. The five that were there were five unmade decisions, not
inevitabilities — a poisoned lock is read through with
`unwrap_or_else(|e| e.into_inner())`, a serialisation that cannot fail falls
back instead of asserting, and a daemon that cannot install a signal handler
says so and keeps running. Slicing a `&str` by a computed byte index is the same
class of bug and is already answered by `at_boundary`, `boundary_at_or_after`
and `char_boundary_at_or_before`; use them rather than an index. That rule was
written and then broken twice in one crate, because nothing asked the compiler.
`clippy::string_slice` is on in `rook-llm`, `rook-mcp` and `web.rs` — the three
places text arrives from outside, and so the three where characters wider than a
byte turn up. Not workspace-wide: the workspace slices its own ASCII in eighty
places, and a warning allowed eighty times is decoration. When it fires, use a
helper or say in a sentence why the index is where a character starts — usually
"it is a `find` result", which is worth writing down because the next edit will
not know it.

## Storage changes

- Bump `FORMAT_VERSION` in `crates/rook-store/src/schema.rs` for any change older
  builds cannot read. Opening a newer format must keep failing cleanly.
- **Adding a field to a stored struct breaks every record already written.**
  postcard is not self-describing, so a decoder reading an old record hits the
  end of the buffer looking for the new field. Put session-scoped extras in the
  `kv` table instead — that is where `goal/<session>` lives.
- **Never change how an existing object decodes, and do not trust the codec byte
  to tell you whether you have.** It says an object used *a* dictionary, never
  which one — so retraining a dictionary and overwriting the file changed how
  every object under the old one decoded, which is to say it stopped. One store
  lost 2,942 objects of 4,108 that way, in silence, while three comments and an
  ADR said it could not happen. What holds now is that every replaced dictionary
  is kept and a decode tries each generation; anything that narrows that is the
  same bug again. `store verify` is what notices, and nothing else does.
- Re-run `cargo xtask compaction` and update the numbers in `README.md` and
  `docs/storage.md` if they move. Those numbers are load-bearing claims.

## Adding a skill capability

Frontmatter fields go in `crates/rook-skills/src/manifest.rs`. Keep them in keys
the Agent Skills spec leaves free, and keep unknown fields round-tripping —
[ADR-0003](docs/adr/0003-agent-skills-format.md) explains why both matter.

## Platform work

Platform branches belong in `paths.rs`, `exec.rs`, `isolate.rs` or the `userland`
predicate — not scattered through call sites. Win32 calls live in `rook-contain`,
which has no C dependencies, so `cargo check --target x86_64-pc-windows-msvc -p
rook-contain` works from a Mac; the rest of the workspace does not cross-check,
because `ring` needs a C toolchain for the target. FreeBSD is a tested target; see
[docs/platforms.md](docs/platforms.md) for the two C dependencies that constrain
cross-compilation.
