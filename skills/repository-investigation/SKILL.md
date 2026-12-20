---
name: repository-investigation
description: Use when entering an unfamiliar repository or tracing the code and tests affected by a change.
---

# Repository investigation

Build an evidence-backed map of the relevant behavior, not an inventory of every
file. Before proposing edits:

1. Read applicable project instructions and identify build and test entry points.
2. Find the feature's entry point: command, route, event handler, exported API or
   scheduled job. Follow its configuration and data to the implementation.
3. Find a similar implementation and its conventions: error handling, naming,
   ownership, dependency direction and test placement.
4. Locate callers, tests and external contracts. Trace at least the dependency
   path that the proposed change would affect.
5. Read the actual source spans that support the map. A name match or inferred
   graph edge is a lead, not evidence of runtime behavior.

When available, start `project_graph` with a narrow query such as
`{"query":"refresh_session"}`. Use the returned relative path as `node` for
`outline` or `neighbors`. Choose `direction: dependents` for impact and
`imports` for dependencies. Use `path` with `node` and `to` for a connection.
Follow a single promising branch. Read the cited lines using `read_file` with
a zero-based offset and a small limit.

A Markdown link at docs/setup.md:12 can explain a recorded edge. A match in
src/session.c:41 needs inspection at offset 40 and possibly a language server
to confirm a call. Keep search hits, recorded links and verified behavior
distinct. Check partial coverage and refresh stale snapshots. Prefer editor
reads for unsaved buffers. Fall back to focused search when the graph misses
a link. Skip generated and vendor trees unless they own the behavior.

Stop exploration when the entry point, implementation, consumers, conventions
and verification path are known well enough for the task. If a link is unresolved,
name it instead of filling it in from assumptions.

Return relevant paths and symbols, the observed flow, likely edit locations and
the checks that exercise them. Do not modify code during a read-only inquiry.
