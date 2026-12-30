//! Bounded, local source navigation. Edges retain the source line that gives them evidence.

mod browser;
pub use browser::Browse;
mod embedding;
mod parse;

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rook_llm::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};

pub use embedding::Settings;

use crate::{Result, Tool, ToolContext, ToolError, ToolOutcome, policy::Risk};

pub const NAME: &str = "project_graph";
const FILE_KINDS: &[&str] = &[
    "rs", "py", "pyi", "js", "ts", "jsx", "tsx", "mjs", "cjs", "md", "mdx", "go", "java", "kt", "cs", "c",
    "h", "cpp", "hpp", "sh", "rb", "php", "sql", "toml", "yaml", "yml",
];
const MAX_FILE_BYTES: usize = 256 * 1024;
const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;
const MAX_FILES: usize = 8192;
const MAX_LINKS: usize = 32768;
const MAX_WALK_ENTRIES: usize = 65536;
const MAX_CHUNK_BYTES: usize = 2200;
const FRESH: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Cache {
    snapshot: tokio::sync::Mutex<Option<Snapshot>>,
    generation: AtomicU64,
    vectors: embedding::Vectors,
}

impl Cache {
    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    async fn get(
        &self,
        workspace: PathBuf,
        scope: PathBuf,
        max_files: usize,
        refresh: bool,
    ) -> Result<Arc<Index>> {
        let mut slot = self.snapshot.lock().await;
        let generation = self.generation.load(Ordering::Relaxed);
        if !refresh
            && let Some(previous) = slot.as_ref().filter(|previous| {
                previous.workspace == workspace
                    && previous.scope == scope
                    && previous.max_files == max_files
                    && previous.generation == generation
                    && previous.built.elapsed() < FRESH
            })
        {
            return Ok(previous.index.clone());
        }
        let root = workspace.clone();
        let scoped = scope.clone();
        let index = tokio::task::spawn_blocking(move || Index::scan(&root, &scoped, max_files))
            .await
            .map_err(|error| invalid(format!("indexing failed: {error}")))?;
        let index = Arc::new(index);
        *slot = Some(Snapshot {
            workspace,
            scope,
            generation,
            max_files,
            built: Instant::now(),
            index: index.clone(),
        });
        Ok(index)
    }
}

struct Snapshot {
    workspace: PathBuf,
    scope: PathBuf,
    generation: u64,
    max_files: usize,
    built: Instant,
    index: Arc<Index>,
}

#[derive(Default)]
pub struct ProjectGraph {
    cache: Arc<Cache>,
    backend: Option<embedding::Backend>,
    advertise_navigation: AtomicBool,
}

impl ProjectGraph {
    pub fn configured(
        cache: Arc<Cache>,
        settings: &Settings,
        proxy: &rook_llm::Proxy,
        network: bool,
    ) -> Self {
        let backend = network.then(|| embedding::Backend::new(settings, proxy)).flatten();
        Self { cache, backend, advertise_navigation: AtomicBool::new(false) }
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Overview,
    Refresh,
    Search,
    SemanticSearch,
    Outline,
    Neighbors,
    Path,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Direction {
    #[default]
    Both,
    Imports,
    Dependents,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Query {
    action: Option<Action>,
    path: Option<String>,
    query: Option<String>,
    node: Option<String>,
    to: Option<String>,
    direction: Direction,
    depth: Option<usize>,
    limit: Option<usize>,
    budget_tokens: Option<usize>,
    offset: usize,
}

#[async_trait]
impl Tool for ProjectGraph {
    fn name(&self) -> &str {
        NAME
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Project graph with file:line evidence for overview, refresh, search or semantic_search (query), outline or neighbors (node), and path (node, to).".into(),
            parameters: json!({"type":"object","properties":{
                "action":{"type":"string","enum":["overview","refresh","search","semantic_search","outline","neighbors","path"]},
                "path":{"type":"string","description":"Optional index scope."},
                "query":{"type":"string"},"node":{"type":"string"},"to":{"type":"string"},
                "direction":{"type":"string","enum":["both","imports","dependents"]},
                "budget_tokens":{"type":"integer","minimum":32,"maximum":1024,"description":"Estimated output cap. Small pages can omit excerpts."},
                "depth":{"type":"integer"},"limit":{"type":"integer"},"offset":{"type":"integer"}
            },"additionalProperties":false}),
        }
    }

    fn advertisement(&self, lazy: bool) -> ToolSpec {
        if !lazy {
            return self.spec();
        }
        // Pay for navigation arguments only in turns that use the graph.
        if self.advertise_navigation.load(Ordering::Relaxed) {
            return self.spec().stub_with_constraints(&["action", "direction"]);
        }
        ToolSpec {
            name: NAME.into(),
            description: "Search the project graph.".into(),
            parameters: json!({"type":"object","properties":{"query":{"type":"string"}}}),
        }
    }

    fn risk(&self, args: &Value) -> Risk {
        if args.get("action").and_then(Value::as_str) == Some("semantic_search")
            && let Some(backend) = &self.backend
        {
            return Risk::Network(backend.endpoint.to_string());
        }
        Risk::ReadOnly
    }

    async fn call(&self, ctx: &ToolContext, args: &Value) -> Result<ToolOutcome> {
        if ctx.files.is_some() {
            return Err(ToolError::Denied(
                "project_graph uses the local disk tree; use the editor's file tools in this session".into(),
            ));
        }
        let query: Query =
            serde_json::from_value(args.clone()).map_err(|error| invalid(error.to_string()))?;
        let token_limit = query.budget_tokens.unwrap_or(1024);
        if !(32..=1024).contains(&token_limit) {
            return Err(invalid("budget_tokens must be 32..1024"));
        }
        let budget = ctx.max_output_bytes.min(token_limit * 4);
        let action =
            query.action.unwrap_or(if query.query.is_some() { Action::Search } else { Action::Overview });
        let root = ctx.resolve(".")?;
        let scope = within(ctx, &root, query.path.as_deref().unwrap_or("."))?;
        let index = self
            .cache
            .get(
                root.clone(),
                scope.clone(),
                ctx.max_files_searched.min(MAX_FILES),
                action == Action::Refresh,
            )
            .await?;
        let limit = query.limit.unwrap_or(10).clamp(1, 20);
        let mut mode = None;
        let mut locations = Vec::new();
        let mut missed = 0;
        let rows = match action {
            Action::Overview | Action::Refresh => index.overview(),
            Action::Search | Action::SemanticSearch => {
                let text = query
                    .query
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty() && text.len() <= 1024)
                    .ok_or_else(|| invalid("search needs a query of 1–1024 bytes"))?;
                let local = index.clone();
                let query_text = text.to_owned();
                let mut hits = tokio::task::spawn_blocking(move || local.lexical(&query_text))
                    .await
                    .map_err(|error| invalid(format!("local search failed: {error}")))?;
                if action == Action::SemanticSearch {
                    match self
                        .backend
                        .as_ref()
                        .filter(|_| ctx.isolation.network && !ctx.isolation.network_policy.enabled)
                    {
                        Some(backend) => match backend
                            .search(&self.cache.vectors, &index, &hits, text, ctx.secrets.as_deref())
                            .await
                        {
                            Ok(dense) => {
                                missed = dense.failed;
                                hits = merge_hits(hits, dense.hits);
                                mode = Some(if missed > 0 {
                                    "hybrid, some embeddings failed"
                                } else if dense.partial {
                                    "hybrid, bounded semantic coverage"
                                } else {
                                    "hybrid"
                                });
                            }
                            Err(reason) => mode = Some(reason),
                        },
                        None => mode = Some("lexical fallback: embeddings are unavailable in this session"),
                    }
                }
                hits.into_iter()
                    .map(|hit| {
                        let file = &index.files[hit.file];
                        let location = format!("{}:{}", display(&file.path), hit.line);
                        locations.push(location.clone());
                        format!("{location} {} {}", hit.label, hit.excerpt)
                    })
                    .collect()
            }
            Action::Outline | Action::Neighbors | Action::Path => {
                let from =
                    locate(&index, ctx, &root, query.node.as_deref().or(query.path.as_deref()), "node")?;
                match action {
                    Action::Outline => index.outline(from),
                    Action::Neighbors => {
                        index.walk(from, query.direction, query.depth.unwrap_or(1).clamp(1, 3))
                    }
                    Action::Path => {
                        let to = locate(&index, ctx, &root, query.to.as_deref(), "to")?;
                        index.route(from, to, query.direction, query.depth.unwrap_or(6).clamp(1, 8))
                    }
                    _ => Vec::new(),
                }
            }
        };
        let scope = if scope.as_os_str().is_empty() { ".".into() } else { display(&scope) };
        let mut head = format!("{} files, {} links in {scope}", index.files.len(), index.edge_count);
        if index.partial {
            head.push_str(" (partial scan; narrow path for more coverage)");
        }
        if let Some(mode) = mode {
            head.push_str(&format!(" · {mode}"));
        }
        self.advertise_navigation.store(true, Ordering::Relaxed);
        let mut page = render(&head, &rows, query.offset, limit, budget);
        if page.truncated && !locations.is_empty() {
            // Prefer a complete page of locations when excerpts would crowd
            // out evidence. Do not lose excerpts for limit-only pagination.
            let count = locations.len().saturating_sub(query.offset).min(limit);
            if page.meta["returned"].as_u64().unwrap_or_default() < count as u64 {
                let compact = render(&head, &locations, query.offset, limit, budget);
                if compact.meta["returned"].as_u64() > page.meta["returned"].as_u64() {
                    page = compact.with("locations_only", true);
                }
            }
        }
        let estimated = page.content.len().div_ceil(4);
        Ok(page
            .with("estimated_tokens", estimated as u64)
            .with("failed_passages", missed as u64)
            .with("files_indexed", index.files.len() as u64)
            .with("links_indexed", index.edge_count as u64)
            .with("partial_index", index.partial))
    }
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::Invalid { tool: NAME.into(), message: message.into() }
}

fn within(ctx: &ToolContext, root: &Path, path: &str) -> Result<PathBuf> {
    ctx.resolve(path)?
        .strip_prefix(root)
        .map(Path::to_path_buf)
        .map_err(|_| ToolError::Denied("project_graph only indexes its own workspace".into()))
}

fn locate(index: &Index, ctx: &ToolContext, root: &Path, path: Option<&str>, field: &str) -> Result<usize> {
    let path = path.ok_or_else(|| invalid(format!("provide a workspace-relative file in {field}")))?;
    let relative = within(ctx, root, path)?;
    index.lookup.get(&relative).copied().ok_or_else(|| {
        invalid(format!("{path:?} is outside the current index; try search or a narrower scope"))
    })
}

fn display(path: &Path) -> String {
    path.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join("/")
}

fn excerpt(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(128).collect()
}

fn prefix(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default()
}

fn render(head: &str, rows: &[String], offset: usize, limit: usize, budget: usize) -> ToolOutcome {
    let mut content = head.to_owned();
    if rows.is_empty() {
        content.push_str("\nNo matching evidence in this index.");
    }
    let mut next = offset.min(rows.len());
    for row in rows.iter().skip(offset).take(limit) {
        let footer =
            if next + 1 < rows.len() { format!("\nMore results: offset {}.", next + 1).len() } else { 0 };
        if content.len() + 1 + row.len() + footer > budget {
            break;
        }
        content.push('\n');
        content.push_str(row);
        next += 1;
    }
    let truncated = next < rows.len();
    if truncated && next > offset {
        content.push_str(&format!("\nMore results: offset {next}."));
    } else if truncated {
        content.push_str("\nThe next result exceeds the output budget.");
    }
    let mut outcome = ToolOutcome::ok(prefix(&content, budget).to_owned());
    outcome.truncated = truncated || content.len() > budget;
    outcome.with("returned", next.saturating_sub(offset) as u64)
}

#[derive(Clone, Copy)]
struct Edge {
    from: usize,
    to: usize,
    kind: &'static str,
    line: usize,
}

struct Reference {
    kind: &'static str,
    candidates: Vec<PathBuf>,
    line: usize,
}

struct Symbol {
    name: String,
    line: usize,
}

struct Chunk {
    first: usize,
    text: String,
}

struct File {
    path: PathBuf,
    symbols: Vec<Symbol>,
    chunks: Vec<Chunk>,
    includes: Vec<(PathBuf, usize)>,
}

struct Index {
    files: Vec<File>,
    lookup: BTreeMap<PathBuf, usize>,
    outgoing: Vec<Vec<Edge>>,
    incoming: Vec<Vec<Edge>>,
    edge_count: usize,
    partial: bool,
}

impl Index {
    fn scan(root: &Path, scope: &Path, max_files: usize) -> Self {
        let mut files = Vec::new();
        let mut partial = false;
        let mut bytes = 0;
        let mut attempted = 0;
        let selected = root.join(scope);
        let walk = ignore::WalkBuilder::new(root)
            .follow_links(false)
            .require_git(false)
            .sort_by_file_path(Path::cmp)
            .filter_entry(move |entry| {
                if !entry.path().starts_with(&selected) && !selected.starts_with(entry.path()) {
                    return false;
                }
                entry.depth() == 0
                    || !entry.file_type().is_some_and(|kind| kind.is_dir())
                    || !matches!(
                        entry.file_name().to_str(),
                        Some("node_modules" | "target" | "vendor" | "dist" | "build" | "__pycache__")
                    )
            })
            .build();
        for (visited, entry) in walk.enumerate() {
            if visited >= MAX_WALK_ENTRIES {
                partial = true;
                break;
            }
            let Ok(entry) = entry else {
                partial = true;
                continue;
            };
            let Some(relative) = entry.path().strip_prefix(root).ok().filter(|path| {
                path.to_str().is_some_and(|path| path.len() <= 512 && !path.chars().any(char::is_control))
            }) else {
                partial = true;
                continue;
            };
            if !entry.file_type().is_some_and(|kind| kind.is_file())
                || !relative
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| FILE_KINDS.contains(&ext))
                || matches!(entry.file_name().to_str(), Some("secrets.toml" | "secrets.yml" | "secrets.yaml"))
            {
                continue;
            }
            if attempted >= max_files || bytes >= MAX_INDEX_BYTES {
                partial = true;
                break;
            }
            attempted += 1;
            let ceiling = MAX_FILE_BYTES.min(MAX_INDEX_BYTES - bytes);
            let Ok(text) = rook_contain::files::read_text(root, relative, ceiling) else {
                partial = true;
                continue;
            };
            if text.as_bytes().contains(&0) {
                partial = true;
                continue;
            }
            bytes += text.len();
            let mut file = File {
                path: relative.to_path_buf(),
                symbols: Vec::new(),
                chunks: chunks(&text),
                includes: Vec::new(),
            };
            if matches!(relative.extension().and_then(|e| e.to_str()), Some("c" | "h")) {
                parse::c_items(&mut file, &text);
            }
            files.push(file);
        }
        let lookup = files.iter().enumerate().map(|(index, file)| (file.path.clone(), index)).collect();
        let mut outgoing = Vec::with_capacity(files.len());
        let mut remaining = MAX_LINKS;
        for (index, file) in files.iter_mut().enumerate() {
            let edges = parse::collect(index, file, &lookup, remaining);
            remaining -= edges.len();
            outgoing.push(edges);
        }
        if remaining == 0 {
            partial = true;
        }
        let mut incoming = vec![Vec::new(); files.len()];
        for &edge in outgoing.iter().flatten() {
            incoming[edge.to].push(edge);
        }
        let edge_count = outgoing.iter().map(Vec::len).sum();
        Self { files, lookup, outgoing, incoming, edge_count, partial }
    }

    fn overview_order(&self) -> impl Iterator<Item = usize> {
        let mut order: Vec<_> = self.files.iter().enumerate().collect();
        order.sort_by_key(|(id, file)| (std::cmp::Reverse(self.incoming[*id].len()), &file.path));
        order.into_iter().map(|(id, _)| id)
    }

    fn overview(&self) -> Vec<String> {
        self.overview_order()
            .map(|id| {
                let file = &self.files[id];
                format!(
                    "{} · {} deps / {} dependents / {} declarations",
                    display(&file.path),
                    self.outgoing[id].len(),
                    self.incoming[id].len(),
                    file.symbols.len()
                )
            })
            .collect()
    }

    fn outline(&self, id: usize) -> Vec<String> {
        let file = &self.files[id];
        let path = display(&file.path);
        file.symbols.iter().map(|symbol| format!("{path}:{} {}", symbol.line, symbol.name)).collect()
    }

    fn edges(&self, id: usize, direction: Direction) -> impl Iterator<Item = (usize, Edge)> + '_ {
        self.outgoing[id]
            .iter()
            .filter(move |_| !matches!(direction, Direction::Dependents))
            .map(|&edge| (edge.to, edge))
            .chain(
                self.incoming[id]
                    .iter()
                    .filter(move |_| !matches!(direction, Direction::Imports))
                    .map(|&edge| (edge.from, edge)),
            )
    }

    fn label(&self, edge: Edge) -> String {
        format!(
            "{}:{} -> {} [{}]",
            display(&self.files[edge.from].path),
            edge.line,
            display(&self.files[edge.to].path),
            edge.kind
        )
    }

    fn bfs(
        &self,
        from: usize,
        direction: Direction,
        depth: usize,
        to: Option<usize>,
    ) -> (Vec<Option<(usize, Edge)>>, Vec<Edge>) {
        let mut parents = vec![None; self.files.len()];
        let mut queue = VecDeque::from([(from, 0)]);
        let mut discovered = Vec::new();
        while let Some((id, distance)) = queue.pop_front() {
            if Some(id) == to {
                break;
            }
            if distance == depth {
                continue;
            }
            for (next, edge) in self.edges(id, direction) {
                if next == from || parents[next].is_some() {
                    continue;
                }
                parents[next] = Some((id, edge));
                discovered.push(edge);
                queue.push_back((next, distance + 1));
            }
        }
        (parents, discovered)
    }

    fn walk(&self, from: usize, direction: Direction, depth: usize) -> Vec<String> {
        if depth == 1 {
            return self.edges(from, direction).map(|(_, edge)| self.label(edge)).collect();
        }
        self.bfs(from, direction, depth, None).1.into_iter().map(|edge| self.label(edge)).collect()
    }

    fn route(&self, from: usize, to: usize, direction: Direction, depth: usize) -> Vec<String> {
        if from == to {
            return vec![format!("Same file: {}", display(&self.files[from].path))];
        }
        let parents = self.bfs(from, direction, depth, Some(to)).0;
        let mut route = Vec::new();
        let mut current = to;
        while let Some((parent, edge)) = parents[current] {
            route.push(self.label(edge));
            if parent == from {
                route.reverse();
                return route;
            }
            current = parent;
        }
        vec![format!("No recorded path within {depth} hops.")]
    }

    fn lexical(&self, query: &str) -> Vec<Hit> {
        let phrase = query.to_lowercase();
        let words: Vec<_> = phrase
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|word| !word.is_empty())
            .take(16)
            .collect();
        // Keep only query frequencies, never a vocabulary of the workspace.
        let terms: std::collections::BTreeSet<_> = tokens(&phrase).take(16).collect();
        let terms: Vec<_> = terms.into_iter().collect();
        let mut df = [0usize; 16];
        let mut total = 0;
        let mut hits = Vec::new();
        for (id, file) in self.files.iter().enumerate() {
            let path = display(&file.path).to_lowercase();
            let mut tf = [0usize; 16];
            let mut length = 0;
            let mut count = |value: &str| {
                for token in tokens(value) {
                    length += 1usize;
                    if let Ok(i) = terms.binary_search(&token) {
                        tf[i] += 1;
                    }
                }
            };
            count(&path);
            let rate = |value: &str| {
                let overlap = words.iter().filter(|&&word| value.contains(word)).count();
                overlap.saturating_mul(2) + usize::from(value.contains(&phrase)) * 16
            };
            let path_score = rate(&path).saturating_mul(3);
            let mut best = Hit {
                exact: false,
                coverage: 0.0,
                file: id,
                line: 1,
                score: path_score,
                excerpt: String::new(),
                label: "[path]",
            };
            for symbol in &file.symbols {
                let score = rate(&symbol.name.to_lowercase()) * 2
                    + usize::from(symbol.name.eq_ignore_ascii_case(query)) * 64;
                if score > 0 && score + path_score > best.score {
                    best = Hit {
                        exact: false,
                        coverage: 0.0,
                        file: id,
                        line: symbol.line,
                        score: score + path_score,
                        excerpt: excerpt(&symbol.name),
                        label: "[declaration]",
                    };
                }
            }
            for chunk in &file.chunks {
                for (offset, line) in chunk.text.lines().enumerate() {
                    let lower = line.to_lowercase();
                    count(&lower);
                    let score = rate(&lower);
                    if score > 0 && score + path_score > best.score {
                        best = Hit {
                            exact: false,
                            coverage: 0.0,
                            file: id,
                            line: chunk.first + offset,
                            score: score + path_score,
                            excerpt: excerpt(line),
                            label: "[text]",
                        };
                    }
                }
            }
            total += length;
            for (docs, freq) in df.iter_mut().zip(tf) {
                *docs += usize::from(freq > 0);
            }
            if best.score > 0 {
                let exact = path == phrase || file.symbols.iter().any(|s| s.name.eq_ignore_ascii_case(query));
                hits.push((best, tf, length, exact));
            }
        }
        let n = self.files.len() as f64;
        let avg = total.max(1) as f64 / n.max(1.0);
        let idf = df.map(|docs| ((n + 1.0) / (docs as f64 + 0.5)).ln());
        let mut ranked = Vec::with_capacity(hits.len());
        for (mut hit, tf, length, exact) in hits {
            let norm = 1.2 * (0.25 + 0.75 * length as f64 / avg);
            let bm25: f64 = tf
                .iter()
                .zip(idf)
                .map(|(&freq, weight)| {
                    let f = freq as f64;
                    weight * f * 2.2 / (f + norm)
                })
                .sum();
            let rank = bm25 + (hit.score as f64).ln_1p() * 0.2;
            hit.exact = exact;
            hit.coverage = tf.iter().filter(|&&n| n > 0).count() as f64 / terms.len().max(1) as f64;
            ranked.push((rank, hit));
        }
        ranked.sort_by(|(a, x), (b, y)| {
            y.exact.cmp(&x.exact).then_with(|| b.total_cmp(a)).then(x.file.cmp(&y.file))
        });
        ranked.into_iter().map(|(_, hit)| hit).collect()
    }
}

fn tokens(value: &str) -> impl Iterator<Item = &str> {
    value.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty())
}

fn chunks(text: &str) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    let mut current = Chunk { first: 1, text: String::new() };
    for (offset, line) in text.lines().enumerate() {
        let line = prefix(line, MAX_CHUNK_BYTES - 1);
        let number = offset + 1;
        if current.text.len() + line.len() + 1 > MAX_CHUNK_BYTES || number - current.first >= 40 {
            if !current.text.trim().is_empty() {
                chunks.push(current);
            }
            current = Chunk { first: number, text: String::new() };
        }
        current.text.push_str(line);
        current.text.push('\n');
    }
    if !current.text.trim().is_empty() {
        chunks.push(current);
    }
    chunks
}

struct Hit {
    exact: bool,
    coverage: f64,
    file: usize,
    line: usize,
    score: usize,
    excerpt: String,
    label: &'static str,
}

fn merge_hits(lexical: Vec<Hit>, semantic: Vec<Hit>) -> Vec<Hit> {
    // Reciprocal rank fusion avoids comparing cosine and BM25 scores directly.
    // Prefer lexical evidence for a shared file, especially declaration lines.
    let mut ranked = BTreeMap::new();
    for (dense, list) in [(true, semantic), (false, lexical)] {
        for (i, hit) in list.into_iter().enumerate() {
            // A shared preposition or substring alone must not double the
            // score of an otherwise weak semantic result.
            let weight = if dense || hit.exact { 1.0 } else { hit.coverage.powi(4) };
            let score = weight / (61.0 + i as f64);
            match ranked.entry(hit.file) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert((score, i, hit));
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    let (sum, rank, evidence) = slot.get_mut();
                    *sum += score;
                    *rank = (*rank).min(i);
                    if weight == 1.0 {
                        *evidence = hit;
                    }
                }
            }
        }
    }
    let mut rows: Vec<_> = ranked.into_values().collect();
    rows.sort_by(|(a, i, x), (b, j, y)| {
        y.exact.cmp(&x.exact).then_with(|| b.total_cmp(a)).then(i.cmp(j)).then(x.file.cmp(&y.file))
    });
    rows.into_iter().map(|(_, _, hit)| hit).collect()
}
