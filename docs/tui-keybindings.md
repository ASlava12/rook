# Terminal keys and prompt undo

## Conversation scrollback

Page Up moves ten displayed rows toward older messages. Page Down moves ten
rows toward the latest message. The wheel moves three rows at a time. With an
empty prompt, End returns to the live tail. F5 and F6 navigate tool results.

While you read earlier output, the chat keeps the top message and its
displayed row offset as new output arrives or the composer changes height.
If that message leaves the bounded scrollback, the view starts at the
oldest remaining message. Resizing can change which words fit on a row.
Reversing the wheel at either edge takes effect within the same input batch.

## Context usage

Open `/context` from the chat or choose **context** in Ctrl+P.
Use `/context 8192` to estimate usage with a specific window size.
The panel reads the session in the background. Press **r** to refresh or
retry a failed read. While a read is pending, repeated refreshes request
only one additional read. The panel retains the chosen window on refresh.
When a saved compaction is shown, press **s** to open that exact summary
in history. The first line identifies the last event it covers. Use **n**
for the next page. A fallback summary indicates that the model could not
summarize the span. Older daemons can show the replay position without
providing a link.
Use the mouse wheel, arrows, j/k, Page Up/Down, Home or End to scroll.
Esc or q closes the panel without waiting for the result.

## Current turn checklist

Use `/checklist` or press Ctrl+P and choose **checklist** to inspect the
latest execution of the current session. Opening it from the palette keeps
your draft. The separate **tasks** pane manages scheduled runs.

The panel reads the saved list locally or through rookd. It refreshes in the
background every two seconds while open. Press **r** to refresh, **o** to
toggle remaining steps with their original numbers, and **Esc** to close.
Scroll with the wheel, j/k, arrows, Page Up/Down, Home or End.
If a read is in flight, **r** discards that reply and requests a fresh
snapshot when the read finishes. Repeated refreshes during the same
read collapse into one follow-up request.

The header shows checked steps, execution status and checklist revision.
A fully checked list can still have an incomplete execution. The panel is
read-only and never starts another turn. To record plans for future turns,
set `turn_checklist = true` under `[agent]` in the operator config.
See [task progress over MCP](agent-api.md) for programmatic access.

## Models and session navigation

F10 opens the model picker without changing your draft. To remap it, set
`models = ["f12"]` under `[tui.keys]`. The command `/model` also prints the
current model and configured aliases. Move with the arrows or j/k. Press e
to preview another effort level, Enter to save the selection, or Esc to leave
without applying it. A saved change applies to the next turn.

The footer shows the requested alias and effort. Shortcuts collapse on narrow
screens to leave room for that choice. Resuming a local conversation loads
its saved selection and uses the workspace defaults for unset preferences.
Switching sessions clears the previous conversation's token counters and
keeps the unsent draft. The provider may still route a request to a fallback.

Before the first local prompt, F10 stages the alias without creating an
empty session. The first prompt or /new saves it with the conversation.
Opening an existing conversation discards the staged choice. A new daemon
connection sends the explicit alias before its first prompt. The daemon stores
the selection with the prompt ID, so a retry cannot overwrite a later edit
from another window. Attaching to a running session sends no settings.

If the requested alias disappears, navigate to a replacement before pressing
Enter. A rejected socket model blocks subsequent prompts on that connection
until a model setting succeeds. Pick the replacement with F10 and use /retry
to resend a retained daemon prompt with its original ID.

If local session creation or provider setup fails before submission, Rook
restores the draft and attachments. If you have already started typing or
added new attachments, the failed draft stays separate. Clear the composer
and attachments and use /retry to restore it for editing, or /discard to drop
it. Restoring a local draft does not contact the provider.

After switching conversations, /retry tells you which /session to reopen.
Wait for that session to attach and then retry. If the daemon never returned
a session ID for the first prompt, use /new to recover the staged model and
effort before /retry. The original prompt ID, text and attachments stay
unchanged. A local draft held separately while you type in another draft
also requires its original session when one was assigned.

Use o for the offline catalog or r for live discovery. With the alias list
focused, e cycles through the levels reported for the highlighted alias.
Configured overrides take precedence. An explicit lack of support or an
empty list of levels disables adjustment. Selecting such an alias leaves
the session preference intact. Without current metadata or an override,
all request levels remain available. The provider adapter determines what
can be sent. Tab returns from the catalog to the alias list.

For an existing daemon session, Enter and `/model <alias>` save in the
background. After Enter, Esc hides the picker while the request continues.
You can keep typing. If you try to send a prompt before confirmation, the
draft stays in the composer. Send it again once the choice is confirmed.
If the acknowledgement is missing or invalid, reopen the picker to check
the saved choice before retrying. Rook never repeats the write automatically.

Press o to read the saved catalog without contacting providers or executing
credential helpers. Press r to reset endpoint rotation and query providers.
Successful complete listings update the same cache as the models command
when caching is enabled. A failed refresh displays the error. Press o to
revisit the last saved observation. A missing cache never creates a model
listing from the configured alias.

Both keys use the connected daemon when present. Its offline route requires
an updated daemon. Opening the picker itself never contacts providers.
Cached rows show no live latency. The catalog shows the observation age
and marks entries past their TTL at read time as stale. Offline browsing
does not check whether the current credentials can access a model.
Left and Right page through advertised IDs for the selected alias.

Press / to search the selected endpoint's loaded catalog. Type or paste
up to 256 UTF-8 bytes. All space-separated terms must appear in the model
ID, in any order, ignoring case. While searching, letters such as r and e
are text. Use arrows, Page Up/Down, Home or End to move. Enter acts on
the highlighted result and does nothing for an empty result set. Esc
clears the filter and keeps the highlighted ID. Tab returns to aliases.
Searching is local and leaves the chat draft untouched.

If a refresh reorders the catalog, the picker follows the highlighted ID
under the same alias and endpoint name. If the ID or alias disappears,
navigate to a new selection before pressing Enter.

After either lookup, USD/M shows configured input and output prices in US
dollars per million tokens for each alias with at least one known price.
Zero is a configured price. A question mark means unknown. Prices do not
carry over to newly advertised IDs and neither lookup fetches public rates.

To select an advertised model, press Tab and move with Up/Down, Page Up/Down,
Home or End. Press Enter. An existing alias for the same endpoint and model
is highlighted in the upper list. For a new model, type a unique alias
(1–64 ASCII letters, digits, underscores or hyphens), then press Enter to
review the model ID, endpoint and alias. Press y to save or Esc to cancel.
Press Enter on the highlighted alias to select it. Saving alone leaves the
session selection and default model unchanged.

Adding models requires a named endpoint in the operator's config.toml and
a daemon version that reports its name when running through rookd. An inline
address can still be browsed. A new alias references the endpoint and model
only. Set prices, context overrides and fallback priority separately if needed.
The editor rejects concurrent file changes. If another window changed the
session selection, reopen the picker to review it before choosing again.

Sessions start in compact mode. A +N badge counts hidden descendants. The
selected child remains visible when you collapse its family. Press x for
the full tree and session details, f for history, or b for branches. The
wheel scrolls the message detail in history and the transcript in sessions.

In daemon mode, `/session last` and `/session <id>` look up the destination
in the background. You can type while waiting. Enter keeps your draft until
you send it again. Esc in chat cancels the lookup. A later selection takes
precedence over any earlier reply.

When you open a daemon session, its recent history loads in the background.
You can keep typing while you wait. Saved rows appear above live output.
Changing sessions discards the previous view's late responses.

While a turn runs, its progress and model-wait status appear on the prompt
field's border. The editable draft keeps the same width and arrow-key movement
as an idle prompt. The next queued message remains at the bottom, above the
footer; `/queue` edits or withdraws it. Withdrawing into the draft appends its
text to existing input without sending it.

The `prompt.followup` action sends the current draft after the full ordinary
turn or managed goal completes. It is available in the command palette and
has no default shortcut; assign one in `[tui.keys]` if desired. Pausing a goal
does not release its follow-ups. `/followup TEXT` uses the same queue. Both
accept text only: clear attachments, recipe and output settings first, and
answer an outstanding question before queuing a follow-up. An immediate refusal
keeps the draft and undo history. An uncertain asynchronous send retains its
original text and receipt ID in `/queue` for inspection and explicit retry.

`/turns` opens recorded results and token totals for the current session. In the
history viewer, `t` opens the same view, `n` scans older results, Enter opens the
full stored outcome, and `h` returns to history. Esc closes without changing the
draft. See [recorded turn results](durable-work.md#recorded-turn-results) for
accounting scope and pagination limits.

`/export-html [FROM..THROUGH] NEW_FILE` saves an inclusive range of this
session's recorded history to a new local HTML file. For example,
`/export-html 12..24 C:\reviews\selected history.html`; the path may contain
spaces. Omit the range to export saved history. The history reader performs the
export and reports the saved count, shortened bodies or error in chat. Existing
files are never replaced. Exports contain at most 512 events and 8192 displayed
body bytes per event, identify their source range and describe historical
conversation evidence. They do not verify current workspace files or tests.

`/tree [session-id]` opens [conversation branches](conversation-branches.md).
The same view is `v` in history or `b` in the sessions pane. Enter explores a
node, `h` reads its history, and `c` continues it while preserving the draft.
In history, `Shift+B` branches from the selected event. A user message becomes an
editable draft with its attachments; other events continue after that point.
An existing draft must be saved or cleared first. Creating a branch does not
submit a prompt or restore files; lowercase `b` still navigates back in history.
The tree's `e` edits a branch name. In history, `m` labels the selected event
and `l` opens bookmarks; Enter jumps to one, `m` edits it, `x` removes it, and
`b` returns to history.

The Sessions pane groups each conversation with its children and grandchildren,
using tree guides. Families with recent child activity rise together, so a
waiting parent remains easy to find. Reload preserves the selected session when
families move. `rook session ls` and the browser's Sessions view use the same
ordering; `/api/sessions?tree=true` includes each row's depth and tree guides.
Plain `/api/sessions` and `rook session ls --json` retain their flat recent-first
listing. A missing parent does not hide its remaining children.

`/summary TARGET_SESSION reviewed text` copies an explicitly sourced historical
summary from the open conversation into another branch; it does not switch or
restore files. See [conversation branches](conversation-branches.md).
`/summary-draft TARGET_SESSION` displays bounded source excerpts to review
before writing that summary. `/summary-suggest TARGET_SESSION` asks the
configured model to condense those excerpts without saving the result. Review
and edit the answer before `/summary`; that command retains the suggested
source event boundary. `/summary-at TARGET_SESSION EVENT reviewed text` pins an
explicit boundary when saving a manually edited draft.

Open `rook config edit`, enter `tui`, then `keys`. Each named action has its own
description and list of shortcuts. Missing actions keep their defaults; an empty
list disables a shortcut. Conflicting shortcuts, unknown action names and invalid
key spellings fail offline validation before save. Reopen the TUI to apply edits.

For example:

```toml
[tui]
undo_events = 256
undo_bytes = 1048576

[tui.keys]
"prompt.undo" = ["ctrl+x"]
"prompt.redo" = ["alt+x"]
"prompt.editor" = ["alt+e"]
"prompt.followup" = ["f9"]
```

Keys use `ctrl`, `alt`, `shift`, or `super`, followed by a key name. Examples:
`ctrl+x`, `alt+left`, `shift+enter`, `f5`. Use `plus` for the plus key and `space`
for space. Modified keys depend on the terminal: for example, Super usually
requires an enhanced keyboard protocol and some terminals reserve Alt+Enter.
Choose a combination the terminal actually delivers. `ctrl+j` remains a default
newline shortcut that works without an enhanced protocol.

The command palette lists named actions with their **active** shortcuts and can
execute an action even when no key is bound to it. The help pane also lists the
active map; PageUp/PageDown scroll it. Global actions work across ordinary panes;
prompt actions apply while the composer has focus. Modal approval answers and
picker navigation retain their own keys.

Defaults preserve the existing palette, editor and history gestures:

| Action | Default |
|---|---|
| Command/action palette | Ctrl+P |
| External prompt editor | Ctrl+E |
| Transcript search | Ctrl+F |
| Tool calls | Ctrl+O |
| Undo prompt edit | Ctrl+Z |
| Redo prompt edit | Alt+Z |
| Submit | Enter |
| Queue draft as follow-up (`prompt.followup`) | Unbound; command palette |
| Newline | Ctrl+J, Shift+Enter, Alt+Enter |

The Tool calls pane shows calls from the newest 2,000 saved events, with their
bounded arguments and results. Its title says when older calls are outside that
window; Session history can inspect them by event number. Press `r` in the pane
to reload calls made since it opened.

Long draft lines wrap to the input width, including pasted text without spaces.
The box grows to ten rows and then scrolls vertically to keep the cursor visible.
When rows are outside the box, its border shows how many are hidden above and
below. Palette, memory, checkpoint-name and history input fields also grow for
long pasted lines. A paste exceeding a history field's limit reports the limit
instead of silently dropping the text.
Up/Down move through the visual rows before entering prompt history. Resizing
reflows the view; these soft wraps do not add newlines to the submitted prompt.

Undo and redo change only the draft. `/undo` and session rewind continue to
restore workspace changes. Pasting a paragraph, completing a mention, clearing
the prompt or returning text from the external editor creates one undoable edit.
Adjacent word typing is grouped; moving the cursor starts a new group. A new edit
after undo discards the redo branch. Submission clears the draft's undo history.

The limits apply to the combined retained undo and redo edits. The history stores
text deltas, so typing into a large prompt does not copy the whole prompt each
time. An individual edit larger than the configured history budget is applied
without retaining an undo record and clears older history, whose offsets would
otherwise refer to a different draft. The limits do not truncate the prompt.

If a hand-written configuration contains invalid key settings, TUI reports the
errors and uses built-in shortcuts. `rook config check --offline` explains the
configuration errors without starting a provider or opening the store.
