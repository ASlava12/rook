---
name: codegraph
description: Use when tracing callers, dependencies or change impact with CodeGraph or Rook's project graph.
---

# Trace a code path

Identify the workspace root, the symbol or behavior and the decision the
trace should inform. Keep read-only investigations free of generated files.
Prefer a narrow question over a whole repository dump.

## Native navigation

Start with `project_graph` and `{"query":"load_config"}`. Pick the path that
matches the caller's package. Inspect its outline and then request
`{"action":"neighbors","node":"src/config.rs","direction":"dependents","limit":5}`,
substituting the actual path. Follow imports in the other direction to find
providers. To connect two known files, use action `path` with `node`, `to`
and a small `depth`. Change one bound at a time when results are partial.

## External CodeGraph

When CodeGraph itself is requested, check for its installed CLI or advertised
MCP tools. Confirm the local version supports the intended command. For example,
replace the absolute root and question in this read-only query.

~~~sh
codegraph ask --compact 'Who calls load_config?' /repo --no-cache
~~~

Resolve ambiguous matches by file and node ID. Use the returned ID with
`node-card` for context, `impact` for consumers or `journey` for a path.
Keep limits small. If unavailable, identify the missing integration and
distinguish any results obtained with native tools.

Read the source at the cited lines, including a consumer and relevant test.
Report the shortest supported chain, affected contracts and unresolved calls.
An import alone cannot establish that a function executes.
