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

Links come from local Rust modules and use statements, relative JavaScript and
TypeScript module imports, Python imports and local Markdown links. The graph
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

The first semantic query embeds up to 512 passages in the current scope.
Unchanged passages reuse vectors in the running process. Exact local matches
retain priority in hybrid results. When the endpoint is missing, unreachable
or incompatible, the call reports lexical fallback and returns local matches.

[Ollama OpenAI compatibility](https://docs.ollama.com/api/openai-compatibility) · [BAAI BGE-M3](https://huggingface.co/BAAI/bge-m3)
