# SSH-native workspaces

Opt in to direct remote file authority with a trusted SSH profile:

```toml
[execution_environment]
selected = "lab"
native_workspace = true

[execution_environment.profiles.lab]
kind = "ssh"
host = "user@trusted-host"
program = "ssh"
remote_workspace = "/srv/project"
```

`native_workspace` defaults to false. Existing SSH replica execution retains its
copy/synchronize behavior. In native mode the local workspace holds Rook session
bookkeeping. No replica is created: `ssh_workspace` reads, lists, searches,
edits, writes and runs commands at the configured remote root.
Ordinary local file/command tools and local language servers are withheld.
Project instructions on the remote host must be read explicitly. The context
identifies local probe results separately from the remote environment.

SSH uses existing trusted host keys and batch authentication, with no automatic
host acceptance, agent forwarding or credential prompt. A Unix client and remote
Python 3 are required. Executing commands additionally requires Linux, Python
3.9+ and pidfd support. Editor-owned filesystem/terminal bridges and standalone
`rook mcp serve` cannot provide this session-bound authority and refuse native
mode. CLI, daemon/API, TUI and browser turns share the same engine/tool.

Paths are relative to the configured root. Reads refuse symlink traversal and
nonregular files. Results include the configured host, root, profile, workspace
identity and content hash. Search is literal. Reads support hash-bound byte
continuations; directory listing supports name continuations. Transfers and
scans use the existing execution environment file, total, entry and output
limits, applied before retaining data. Text operations require UTF-8.

Every edit/write/run has a session-owned receipt. Preimages stay in a private
checkpoint directory on the host; local receipts contain only identity, paths,
hashes and phase. Preparation is observed and saved before admission. Unknown
outcomes block new mutations; no original command is automatically replayed.
Inspect or undo through the tool, or without a model:

```sh
rook session environment SESSION '{"action":"native_inspect"}'
rook session environment SESSION '{"action":"native_inspect","id":"RECEIPT"}'
rook session environment SESSION '{"action":"native_undo","id":"RECEIPT"}'
```

The TUI accepts the same JSON after `/environment`. In the browser session's
Execution environment panel, list owned checkpoints, inspect one and choose
Undo inspected checkpoint. Merely opening or inspecting the panel changes no
files and makes no model call.

Undo checks the recorded after source before restoring. It refuses another
session's receipt, a changed profile/root or external changes. Recovery itself
has a durable child operation session. Ordinary session rewind refuses while
remote changes remain applied or uncertain; undo those owned receipts first.

A foreground command runs with the SSH account's permissions, not inside an OS
sandbox. Descendant cleanup is restricted to its owned process tree; loss of the
SSH channel stops it and retains an inspectable outcome. Command snapshots are
bounded and omit configured `exclude` names (such as `.git`, `target` and
`node_modules`). They cover the selected remote root only, not writes elsewhere
on the host or excluded data. Unsupported objects or a capture limit prevent a
claim of complete capture. Inspection reports quiescence separately from exit
status and captures. A nonzero exit retains its file effects and undo receipt.
Multi-file restoration is sequential: an interruption or filesystem failure can
leave a partial undo requiring inspection/manual recovery. It is not a
transactional filesystem rollback.

### Background execution

Foreground execution remains the default. To run a bounded job independently
of the SSH connection, use the parent session's `ssh_workspace` tool with
`{"operation":"run","command":"make test","background":true}`.
Keep the original `receipt.call`. A launch acknowledgment confirms admission
only. A supervisor on the remote host holds the exclusive workspace lock
while it owns the process tree and captures the final snapshot. Its lifetime
is bounded by the command timeout, with a ceiling of one hour. Closing the
SSH connection or restarting the local client does not request termination.
Server logout policies, reboot or loss of the private checkpoint directory
can still make recovery unavailable.

Use the same profile, session and workspace to inspect progress, request
termination, then check the recorded outcome.

```sh
rook session environment SESSION '{"action":"native_status","id":"RECEIPT"}'
rook session environment SESSION '{"action":"native_stop","id":"RECEIPT"}'
rook session environment SESSION '{"action":"native_inspect","id":"RECEIPT"}'
```

Status reads the published record without scanning the current tree.
Only `native_inspect` and `native_preview` compare the final snapshot with
current files. While running, the live record provides byte counts and
bounded stdout and stderr. Commands using named secrets withhold partial text.
Stop targets the receipt's supervisor and waits for cleanup. If a request
fails, inspect the receipt before taking another action. An interrupted or
unknown result cannot certify a successful exit. Confirm `execution.quiet`
and check `execution.code` and `execution.interrupted` separately. After
completion, normal snapshot checks apply to undo.

Named secrets must already exist in Rook's private secret store; missing values
refuse execution before admission. Values pass on stdin into an ephemeral remote
environment, never SSH arguments. Output is redacted before remote receipt
persistence and again before local reporting. No secret is requested repeatedly
when the user declines or leaves it unanswered.

Verification uses deterministic CLI/daemon provider fixtures and a trusted Linux
host with uniquely owned temporary workspaces. It covers same-named local file
isolation, source limits/symlink escape, receipt ownership, changed-source undo,
read-only checks, exit failures, secret output and actual SSH disconnect cleanup.

## Selecting a workspace from an ACP client

A client can leave the global defaults unchanged and call
`rook acp --ssh-profiles` to enumerate user-configured SSH profiles as JSON.
Each entry contains `name`, `host`, `root`, `id` and an absolute bookkeeping
path `cwd`. Discovery does not open a network connection. Start
`rook acp --ssh-profile NAME --profile-id ID` with the selected entry and
send its `cwd` in ACP session requests. The server checks the profile again
at startup and pins the selection for its lifetime. A change to name, host,
program or remote root creates a distinct session namespace. File and
terminal requests stay with the native workspace tools. Client-side file
and terminal bridges are disabled for these turns.

Use `rook acp --local-workspace` to fail at startup if a native SSH
workspace is configured globally.
