# 0014 — Durable tasks belong to the daemon

Status: accepted.

## Problem

A single model turn has finite context, step, time and token allowances. The
foreground work loop depends on a client process and a project scorecard; two
failed/no-change iterations stop it. Repeatedly raising those allowances cannot
give it reliable operation across outages and restarts. Volatile interjections
also cannot tell a reconnecting client whether a correction was delivered.

## Decision

Keep the bounded AgentLoop. Add a durable task state machine in `rook-core`,
scheduled by `rookd` and exposed to all frontends through `rook-proto` and HTTP.
Retain the foreground `rook work` interface for scripts.

Persist the goal, cumulative budgets, active iteration session, completed turn
receipt, retries and bounded history. Publish the registry and a new record in
one store transaction. Serialize record updates so a worker cannot overwrite a
correction or pause saved while it awaited a model. Only one worker owns a task,
and only one nonterminal task owns a workspace.

Steering IDs are client-generated idempotency keys. Acceptance saves a pending
receipt. At safe boundaries AgentLoop logs the instruction, places it into
context, and saves its acknowledgement. Previously applied instructions carry
forward across iterations/retries; replaying context does not authorize replay
of effects. Final verification is fenced by the instruction revision, so a late
correction invalidates completion. This is durable delivery, not exactly-once
execution of the business operation described in a prompt.

Provider failure retains the session and schedules a bounded retry. Unknown
operation effects use the existing execution recovery gate, including harness
commands. Completed checks are reused through their witness-aware receipt cache.
Completion requires independent evidence for the current goal as well as any
configured project scorecard. Saved model verdicts are not trusted after a
restart without checking current evidence again.

For a direct local request such as `Create a.md and src/b.c`, the scheduler
also checks each named output after a positive review. A missing file or
directory in place of a file invalidates the verdict. The run summary names
the position in the list so a later iteration can inspect what remains.
A file's presence says nothing about its contents or when it was written.
Use project checks for those requirements.

This check covers simple, relative, extension-bearing names separated by
commas, `and` or `и`, up to 16 files and 2048 bytes of instructions.
Extra conditions, remote file adapters and command transports leave
verification to the regular review. Symlinks and indeterminate metadata
do not establish absence.

When the user steers a turn, the file check uses the last whole accepted
message. A direct replacement such as `Instead, create final.md` or
`Вместо этого создай файл final.md` can therefore invalidate a passing
review. A different kind of correction leaves the decision to regular
review. The checker still receives the bounded correction history. A
multi-line message is never split to infer a new request from a quotation.
The scheduler uses applied instructions only. Withdrawing a pending draft
leaves the previous request in force. An accepted conversation `/goal`
uses the updated goal.

Foreground turns use the same local check on a proposed finish, including
after delegation. The check looks in the parent's workspace. Files that only
exist in a child's separate worktree still need integration. A missing output
uses the existing bounded correction loop. A recorded file refusal in the
parent turn or its local delegation tree blocks this retry even if another
write succeeded. During dispatch each active ancestor receives an internal
`rook:child-write-denied:v1` note with a constant body. The note carries no
child session ID, file path or argument. Explicit continuation reads these
notes along with the parent's operation receipts. A new task has a new
event boundary. A managed stage rechecking a saved answer after an outage
also scans from its recorded start before retrying a missing deliverable.
This check concerns automatic retries after a positive review. It does not
grant or revoke any tool permission. The check skips
turns with a pending output contract or a shortened original request.

A failed completion classifier retains the proposed reply and retries only its
classification, including after restart. It must not re-enter the work/tool loop
to obtain another reply. Three consecutive classification failures park the run
for explicit review/resume, independently of the iteration limit or retry window.
A valid continuation verdict admits another iteration; a finish verdict still
requires independent goal verification. Replies that require the user's answer,
login or physical input are classified as blocked, even when they also suggest
further investigation.

An explicit `block_work` checkpoint saves a human prerequisite atomically with
the tool result and execution receipt. It ends the stage without classification
or a timer. Existing controls explicitly resume the same transcript; restart
alone keeps it parked. See [managed blockers](../managed-blockers.md).

## Costs and limits

A running operating-system process, available machine and working model are
still required. Boot/restart supervision belongs to systemd, launchd or the
operator; Rook resumes tasks when its daemon starts. Safe-boundary cancellation
waits for the current operation. Context, record counts, message sizes, retained
summaries and retry windows are bounded/configurable. Budget checks are not
provider-side billing enforcement. Independent model verification can still be
wrong, and unrelated external edits can invalidate evidence after it was read.

Tests simulate elapsed days and exercise actual process restarts, pending
delivery, late corrections, retry accounting and unknown-effect recovery. They
do not substitute for a real multi-day soak with a production model.


## Session goals

`/goal <text>` uses the existing chat session as the run identity and keeps every
stage in that same transcript. An optional conversation descriptor records the
session, model, effort, stance and turn options as JSON; existing records default
to standalone runs. Conversation goals have no overall budget by default, while
the individual AgentLoop stages and ordinary chat keep their bounds. A saved
stage's starting event sequence prevents an earlier stage's completion receipt
from being mistaken for a newly admitted stage; token accounting starts at the
existing session family's current spend.

The daemon reuses its live-chat registry for streaming, approvals, questions and
session switching. The supervisor restores missing live conversations after a
restart. Steering is durable, Ctrl-C pauses at an operation boundary, and closing
or switching a view never cancels a goal. No second task ID or task pane is needed.
