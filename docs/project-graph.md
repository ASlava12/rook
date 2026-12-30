# Project graph

Use the built-in `project_graph` tool to find the small part of a workspace worth
reading. It returns paths, line numbers, short excerpts and source-backed links.
The index stays local by default. Tool responses are capped at 4 KiB and at the
configured tool output limit.

| Action | Use |
| --- | --- |
| overview | List files by incoming links and show declaration counts. |
| search | Find paths, declarations and matching source passages. |
| outline | List declarations or Markdown headings with line numbers. |
| neighbors | Follow imports, dependents or both for a file. |
| path | Find a shortest recorded connection between two files within the requested depth. |
| refresh | Rescan the selected scope immediately. |
| semantic_search | Search passages by meaning when an embedding backend is configured. |

With lazy tool loading, the first call accepts a `query` or opens the overview.
Rook adds the navigation arguments to the model's next request in that turn.
For example, start with `{"query":"refresh_session"}`. The full search form is
`{"action":"search","query":"refresh_session","limit":5}`. Use a returned path as
`node` in `{"action":"neighbors","node":"src/session.rs","direction":"dependents"}`.
Use `read_file` on the relevant lines. Graph line numbers start at 1, so use
one less as the `read_file` offset. Paths are relative to the workspace.
Supply `path` to narrow indexing to a file or directory. Use `offset` to continue
a capped result page with the same arguments.

## Controlling output size

Automatic memory recall is capped at one seventh of the compaction threshold
and at the configured `memory.context_budget_tokens`, whichever is lower.
The agent defaults to about 1% of its current compaction threshold per graph
page, clamped to 32–1024 estimated tokens. Use an explicit `budget_tokens`
in that range to request another size. The sandbox output ceiling and 4 KiB
graph ceiling still apply. For example, try
`{"action":"semantic_search","query":"сверка платежей","limit":3,"budget_tokens":32}`.
If more matches fit by dropping excerpts, search returns just file locations.
Read the indicated lines or repeat the search with a larger budget.
A continuation offset counts only returned rows. The estimate covers text
returned by the tool, excluding message framing and any follow-up reads.

Links come from local Rust modules and use statements, relative JavaScript and
TypeScript module imports, Python imports, local Markdown links and quoted
C includes relative to the including file. For example, a guide can link to
`../src/reader.c`, which includes `../include/wire.h`. Use the `path` action
with the guide as `node`, the header as `to` and `depth` set to 2.
Tree-sitter parses the original bounded .c and .h files for declarations,
definitions, macros and includes. It does not evaluate preprocessor conditions
or search system include paths. The graph
resolves common file layouts and shows the line that supplied each link.
Outlines and links are best-effort source indexes. Language-specific analysis
of dynamic calls and compiler-resolved symbols belongs to the language server.

The scan honours ignore rules, skips symlinks and common generated directories,
and reports partial coverage when limits or unreadable files affect the index.
Rook uses a short-lived workspace snapshot and rebuilds it after known writes
or `refresh`. The tool uses the local disk tree. Use the editor's file tools when
a connected editor owns the workspace or supplies unsaved buffers.

## Graph workflows

The bundled `repository-investigation` skill covers native graph navigation.
For more specialized guidance, install [codegraph](../optional-skills/codegraph/SKILL.md)
for dependency impact or [graphify](../optional-skills/graphify/SKILL.md) for
documentation maps using the [optional collection](../optional-skills/README.md#installation).
These skills can use native search without an embedding service. Installing a
skill does not install an external graph engine.

## Optional embeddings

Set the following in the user configuration, normally
`~/.rook/config.toml` or `%LOCALAPPDATA%/rook/config.toml` on Windows.
A repository's own configuration cannot set an embedding destination.

```toml
[project_graph]
embedding_url = "http://127.0.0.1:11434/v1"
embedding_model = "bge-m3"
# embedding_secret = "embedding-backend"
```

For Ollama, install the model with `ollama pull bge-m3`. The server must support
OpenAI-compatible `/embeddings` requests. An optional `embedding_secret` names
a token in the Rook vault. Only `semantic_search` sends a query and bounded
workspace passages to the configured endpoint. The tool uses the session's
network permissions and never follows redirects.

Each semantic query selects up to 512 passages in the current scope.
When the scope exceeds this limit, up to 32 slots go to passages containing
the strongest local matches, including matches deep in a file. The remaining
slots sample Markdown and source files across the sorted path range, one
passage per file before deeper passages. Each group can use the other's
unused slots. Unchanged passages reuse vectors in the running process.

If a batch receives HTTP 413, 422 or 500, Rook can split it up to eight times
across one search within the same 35-second deadline. If a single passage
still fails while others succeed, the response reports partial coverage and
`failed_passages` counts excluded passages. Rook skips that passage for 60
seconds. Changing the content, model, credential or endpoint changes its cache
key. Authentication, rate limit and connection failures do not trigger splits.

Local search scores term frequency across each file and its path with BM25,
then boosts matching phrases, paths and symbols. The first 16 alphanumeric
query terms contribute to BM25. Hybrid search combines local and embedding
ranks by reciprocal rank fusion with k = 60. An exact relative path or
declaration name keeps priority. To limit the influence of a coincidental
word match, other lexical contributions are weighted by the fourth power of
the fraction of query terms found in the file. Shared hits use the semantic
passage when local coverage is incomplete. Each file appears once. When the endpoint is missing, unreachable
or incompatible, the call reports lexical fallback and returns local matches.

[Ollama OpenAI compatibility](https://docs.ollama.com/api/openai-compatibility) · [BAAI BGE-M3](https://huggingface.co/BAAI/bge-m3)

## Reproduce the retrieval comparison

Run `cargo test --locked -p rook-tools --test project_graph retrieval_quality_and_context_cost -- --nocapture`.
The fixture builds three C files and three English Markdown pages in a temporary
directory. Nine queries cover identifiers, English text and Russian paraphrases.
It reports the expected file's position in the first three results and the
estimated cost of the tool response text (UTF-8 bytes divided by four, rounded
up per response). This excludes request framing, prompts and embedding traffic.

The test compares 1024 and 32 estimated tokens per page.
For the same queries with BGE-M3, set `ROOK_TEST_BGE_PORT` to the port of a
running local OpenAI-compatible service exposing the model as `bge-m3`.
The test then runs both modes and fails if a semantic query falls back to local
search. Only the synthetic corpus and queries are used. The separate HTTP fixture
tests ranking with fixed vectors and cannot measure model quality.

### Windows baseline

On 2026-12-29, Ollama 0.20.7 served BGE-M3 (790764642607, 1024 dimensions)
on loopback. After passage selection and fusion changes the full hybrid page total
rose from 658 to 664. Compact output and hit counts stayed the same. The local service may take up to the full 35-second search deadline
to load weights. Non-loopback requests retain a 12-second per-request timeout.

| Search | Page budget | Correct first result | Correct within first three | Estimated tokens across nine responses |
| --- | ---: | ---: | ---: | ---: |
| BM25 and symbol matching | 1024 | 6/9 | 6/9 | 192 |
| BM25 and symbol matching | 32 | 6/9 | 6/9 | 135 |
| Hybrid with BGE-M3 | 1024 | 9/9 | 9/9 | 664 |
| Hybrid with BGE-M3 | 32 | 9/9 | 9/9 | 203 |

The three additional hits were Russian queries about English pages. These
numbers measure file selection on a small synthetic corpus. They do not
measure answer accuracy, production latency or total task cost.

### Rook source and documentation benchmark

With the same local port set, run
`cargo test --locked -p rook-tools --test project_graph rook_corpus -- --ignored --nocapture`.
This optional benchmark requires Git commit `8fcb2db395828516f76a97c88a3002e3f65f13ba`.
It copies regular Rust source files under crate source directories and Markdown
under docs from Git objects into a temporary directory under target. The test
sends queries and selected committed passages to the specified loopback port.
It uses no uncommitted file bodies. Both scans reported partial coverage.

Each query has one expected path, a limit of three locations and a budget of
64 estimated tokens. Three queries are exact symbols, three are English titles
and six are Russian descriptions. The docs-only scope excludes symbol queries.
Numbers below are from Windows with the same Ollama model as above.

| Search scope and method | First | First three | Estimated tokens | Queries with lexical fallback |
| --- | ---: | ---: | ---: | ---: |
| 557 files, lexical | 6/12 | 6/12 | 579 | n/a |
| 557 files, hybrid before changes | 6/12 | 6/12 | 736 | 0 |
| 557 files, hybrid after changes | 7/12 | 10/12 | 726 | 0 |
| 192 docs, hybrid before changes | 4/9 | 4/9 | 541 | 9 |
| 192 docs, hybrid after changes | 5/9 | 8/9 | 516 | 0 |

Ollama returned HTTP 500 while serializing a non-finite value. Each docs-only
query reported one unavailable passage after isolation. Full-scope hybrid
search missed the terminal key bindings and long-task compaction guides in
the first three. Restricting the search to docs recovered the latter. This is
a regression fixture used during tuning, not an independent evaluation.
