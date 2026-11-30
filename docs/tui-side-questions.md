# Side questions while a turn is running

In an open TUI conversation, `/btw <question>` asks about the current work while
the foreground turn continues. It uses one auxiliary model request without tools.
The foreground correction queue and turn retain their existing owners. Side
questions use the model explicitly selected in the window, or the session's
last applied model if the window has no selection. Asking a side question
leaves any pending foreground model change queued for the next turn.
Provider concurrency limits still apply. A named endpoint defaults to one
in-flight model request; a side question then waits for that request to finish.
It can answer during a tool or user-input wait, or concurrently with model work
when the endpoint's configured `parallel` limit permits another request.

In a new local window, a first valid `/btw` creates an empty conversation for
its auxiliary transcript note, preserving the existing local startup behavior.
It does not start a foreground turn. Invalid questions keep their draft and do
not create a conversation. A window still awaiting its foreground session ID
keeps the side-question draft until that session is available.

One side question can run per window. Sending another keeps its draft and shows
that the first is still running. Results leave the editable draft in place.
The masked exchange lives in an auxiliary transcript note. The foreground
conversation and the command recall history exclude side questions. The plain
`rook chat` prompt also keeps `/btw` out of command recall history.
The bounded answer is displayed after completion so known credentials can be
masked even when they span several model fragments. Request messages, saved
question/answer text and provider errors use the existing known-value mask.
The result heading includes the masked question when the backend returns one.
Transport failures and replies from older daemons can produce a heading that
contains only `[aside]`.
An unconfirmed end of stream or stream error produces a failed side question,
without displaying a successful answer. Masked partial output is retained as an
explicitly incomplete auxiliary note, together with any reported usage. It is
excluded from foreground conversation replay.

Use `/btw --cancel` to cancel the side question while the foreground turn
continues. Changing sessions or closing the window also cancels it.
A routed window uses the daemon's side-question API. Dropping its response
body cancels that auxiliary future. A daemon without the endpoint reports an error.

Questions are limited to 8192 UTF-8 bytes and answers to 32 KiB. Requests have a
three-minute deadline and at most four can run in a process. The remote client
accepts at most 256 KiB of response data. API request bodies have a 64 KiB limit.

This implementation is independent of Hermes. Its early `/btw` dispatch before
busy-turn queue handling informed the routing review.
