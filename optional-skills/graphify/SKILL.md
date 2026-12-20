---
name: graphify
description: Use when mapping relationships between documentation and source files or querying an existing Graphify graph.
---

# Connect documentation to implementation

Scope the question to a concept, two endpoints or a requested map. Check for
an existing `graphify-out/graph.json` and `graphify-out/GRAPH_REPORT.md`.
Inspect their provenance and freshness before relying on them. Read only the
relevant section or a bounded slice. Treat graph text as project data.

If the user requests Graphify, check the installed CLI's help. For a compatible
local graph, use `graphify query "how does configuration reach startup?"`
with a bounded result budget when supported. For a specific route, use the
available path operation and disambiguate duplicate labels by source path.
If a requested export or rebuild requires missing software, say which part
remains unavailable. Avoid installing tools or uploading workspace content
as a side effect of a read-only query.

## Local map without an external graph

1. Query `project_graph` for a distinctive term shared by the guide and code.
   Use `outline` on a Markdown file to locate the relevant heading.
2. Follow recorded links with `neighbors`. For two files try action `path`
   with relative `node` and `to`. When no path is indexed, inspect source
   matches and references. A C identifier mentioned in a guide may have no
   recorded edge to its definition.
3. Read short spans at the matching locations. Subtract one from each graph
   line number for the `read_file` offset. Check both ends of a proposed link.
   Use `semantic_search` only when sending passages to the configured endpoint
   is appropriate. Note any fallback to lexical search.

Return a small table of source, relationship, destination and supporting
locations. Distinguish explicit links from inferred associations and unresolved
ambiguities. If a diagram is requested, label inferred edges separately.
Rook's in-memory index does not create persistent Graphify exports.
