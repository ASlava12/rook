use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Hit, Index, display, excerpt};
use crate::Secrets;

const PASSAGES: usize = 512;
const BATCH: usize = 24;
const BAD_BATCH: &str = "lexical fallback: embedding batch rejected";
const CACHE_ENTRIES: usize = 1024;
const MAX_DIMENSIONS: usize = 4096;
const MAX_RESPONSE: usize = 3 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Base URL for the OpenAI-compatible embeddings API, including its version path.
    pub embedding_url: String,
    pub embedding_model: String,
    /// Optional name of a bearer token in Rook's vault.
    pub embedding_secret: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { embedding_url: String::new(), embedding_model: "bge-m3".into(), embedding_secret: None }
    }
}

impl Settings {
    pub fn validate(&self) -> std::result::Result<(), &'static str> {
        if self.embedding_url.is_empty() {
            return Ok(());
        }
        if self.embedding_model.trim().is_empty() || self.embedding_model.len() > 256 {
            return Err("project_graph.embedding_model must name a model (at most 256 bytes)");
        }
        self.endpoint().map(|_| ()).ok_or(
            "project_graph.embedding_url must be an HTTP(S) base URL without credentials, query or fragment",
        )
    }

    fn endpoint(&self) -> Option<reqwest::Url> {
        let mut url = reqwest::Url::parse(&self.embedding_url).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        url.path_segments_mut().ok()?.pop_if_empty().push("embeddings");
        Some(url)
    }
}

pub(super) struct Backend {
    pub(super) endpoint: reqwest::Url,
    client: reqwest::Client,
    model: String,
    secret: Option<String>,
}

#[derive(Default)]
pub(super) struct Vectors(tokio::sync::Mutex<VectorCache>);

#[derive(Default)]
struct VectorCache {
    order: VecDeque<[u8; 32]>,
    entries: BTreeMap<[u8; 32], Arc<Vec<f32>>>,
    rejected: BTreeMap<[u8; 32], std::time::Instant>,
}

impl VectorCache {
    fn insert(&mut self, key: [u8; 32], value: Arc<Vec<f32>>) {
        self.rejected.remove(&key);
        if let Some(previous) = self.entries.get_mut(&key) {
            *previous = value;
            return;
        }
        if self.order.len() >= CACHE_ENTRIES
            && let Some(old) = self.order.pop_front()
        {
            self.entries.remove(&old);
        }
        self.order.push_back(key);
        self.entries.insert(key, value);
    }
}

pub(super) struct Dense {
    pub(super) hits: Vec<Hit>,
    pub(super) partial: bool,
    pub(super) failed: usize,
}

struct Document {
    file: usize,
    chunk: usize,
    key: [u8; 32],
    text: String,
}

impl Backend {
    pub(super) fn new(settings: &Settings, proxy: &rook_llm::Proxy) -> Option<Self> {
        settings.validate().ok()?;
        let endpoint = settings.endpoint()?;
        rook_llm::init_tls();
        // A loopback model may need to load its weights before the first
        // response. The whole search (including all batches) is still bounded.
        let local = endpoint.host_str().is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
        });
        let builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(if local { 35 } else { 12 }));
        let client = proxy.on(builder, Some(endpoint.as_str())).ok()?.build().ok()?;
        Some(Self {
            endpoint,
            client,
            model: settings.embedding_model.clone(),
            secret: settings.embedding_secret.clone(),
        })
    }

    pub(super) async fn search(
        &self,
        cache: &Vectors,
        index: &Index,
        lexical: &[Hit],
        query: &str,
        secrets: Option<&dyn Secrets>,
    ) -> Result<Dense, &'static str> {
        let token = match self.secret.as_deref() {
            Some(name) => Some(
                secrets
                    .and_then(|secrets| secrets.value(name))
                    .ok_or("lexical fallback: embedding credential unavailable")?,
            ),
            None => None,
        };
        let redactions = secrets.map(Secrets::redactions).unwrap_or_default();
        let redact = |mut text: String| {
            for value in redactions.iter().filter(|value| !value.is_empty()) {
                text = text.replace(value, "[redacted]");
            }
            text
        };
        let mut namespace = Sha256::new();
        for part in [self.endpoint.as_str(), &self.model, token.as_deref().unwrap_or_default()] {
            namespace.update(part);
            namespace.update([0]);
        }
        let total: usize = index.files.iter().map(|file| file.chunks.len()).sum();
        if total == 0 {
            return Ok(Dense { hits: Vec::new(), partial: false, failed: 0 });
        }
        let mut documents = Vec::new();
        for (file, chunk) in select_passages(index, lexical, total) {
            let node = &index.files[file];
            let passage = &node.chunks[chunk];
            let text = redact(format!("{}\n{}", display(&node.path), passage.text));
            let mut key = namespace.clone();
            key.update(&text);
            documents.push(Document { file, chunk, key: key.finalize().into(), text });
        }

        tokio::time::timeout(Duration::from_secs(35), async {
            let query = redact(query.to_owned());
            let mut query_vector = self.embed(&[&query], token.as_deref()).await?;
            let query_vector =
                query_vector.pop().ok_or("lexical fallback: missing embedding query vector")?;
            // Pin this query's hits across eviction, and do not hold the
            // shared cache lock while waiting for a network request.
            let mut available = BTreeMap::new();
            let mut missing = Vec::new();
            let mut failed = 0;
            let mut rejected = Vec::new();
            {
                let mut cache = cache.0.lock().await;
                cache.rejected.retain(|_, when| when.elapsed() < Duration::from_secs(60));
                for doc in &documents {
                    if let Some(vector) =
                        cache.entries.get(&doc.key).filter(|v| v.len() == query_vector.len())
                    {
                        available.insert(doc.key, vector.clone());
                    } else if cache.rejected.contains_key(&doc.key) {
                        failed += 1;
                    } else {
                        missing.push(doc);
                    }
                }
            }
            let mut batches: VecDeque<_> = missing.chunks(BATCH).collect();
            let mut splits = 0;
            while let Some(batch) = batches.pop_front() {
                let input: Vec<_> = batch.iter().map(|doc| doc.text.as_str()).collect();
                let vectors = match self.embed(&input, token.as_deref()).await {
                    Ok(vectors) => vectors,
                    // Isolate an oversized or unencodable document without retrying
                    // credentials, rate limits, or network failures.
                    Err(BAD_BATCH) if batch.len() > 1 && splits < 8 => {
                        splits += 1;
                        let (left, right) = batch.split_at(batch.len() / 2);
                        batches.push_front(right);
                        batches.push_front(left);
                        continue;
                    }
                    Err(BAD_BATCH) if batch.len() == 1 && documents.len() > 1 => {
                        failed += 1;
                        rejected.push(batch[0].key);
                        continue;
                    }
                    Err(reason) => return Err(reason),
                };
                if vectors.iter().any(|vector| vector.len() != query_vector.len()) {
                    return Err("lexical fallback: inconsistent embedding dimensions");
                }
                let mut cache = cache.0.lock().await;
                for (doc, vector) in batch.iter().zip(vectors) {
                    let vector = Arc::new(vector);
                    available.insert(doc.key, vector.clone());
                    cache.insert(doc.key, vector);
                }
            }

            if failed == documents.len() {
                return Err(BAD_BATCH);
            }
            // Only cool down isolated failures when another passage worked.
            // Keys include endpoint, model, credential and redacted content.
            if !rejected.is_empty() {
                let mut cache = cache.0.lock().await;
                for key in rejected {
                    if cache.rejected.len() < CACHE_ENTRIES && !cache.entries.contains_key(&key) {
                        cache.rejected.insert(key, std::time::Instant::now());
                    }
                }
            }
            let mut scores: Vec<_> = documents
                .iter()
                .filter_map(|doc| {
                    let vector = available.get(&doc.key)?;
                    if vector.len() != query_vector.len() {
                        return None;
                    }
                    let score: f32 =
                        vector.iter().zip(&query_vector).map(|(value, query)| value * query).sum();
                    (score > 0.3).then_some((score, doc))
                })
                .collect();
            scores.sort_by(|(a, left), (b, right)| {
                b.total_cmp(a).then_with(|| (left.file, left.chunk).cmp(&(right.file, right.chunk)))
            });
            let mut seen = std::collections::BTreeSet::new();
            let hits = scores
                .into_iter()
                .filter_map(|(_, doc)| {
                    if !seen.insert(doc.file) {
                        return None;
                    }
                    let passage = &index.files[doc.file].chunks[doc.chunk];
                    Some(Hit {
                        exact: false,
                        coverage: 0.0,
                        file: doc.file,
                        line: passage.first,
                        score: 0,
                        excerpt: excerpt(passage.text.trim()),
                        label: "[semantic passage]",
                    })
                })
                .collect();
            Ok(Dense { hits, partial: total > documents.len() || failed > 0, failed })
        })
        .await
        .unwrap_or(Err("lexical fallback: embedding time budget reached; narrow path for another query"))
    }

    async fn embed(&self, input: &[&str], token: Option<&str>) -> Result<Vec<Vec<f32>>, &'static str> {
        let body =
            serde_json::json!({"model": self.model, "input": input, "encoding_format":"float"}).to_string();
        let mut request =
            self.client.post(self.endpoint.clone()).header("content-type", "application/json").body(body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let mut response =
            request.send().await.map_err(|_| "lexical fallback: embedding endpoint did not respond")?;
        if matches!(response.status().as_u16(), 413 | 422 | 500) {
            return Err(BAD_BATCH);
        }
        if !response.status().is_success() {
            return Err("lexical fallback: embedding endpoint refused the request");
        }
        if response.content_length().is_some_and(|length| length > MAX_RESPONSE as u64) {
            return Err("lexical fallback: embedding response is too large");
        }
        let mut bytes = Vec::new();
        while let Some(chunk) =
            response.chunk().await.map_err(|_| "lexical fallback: incomplete embedding response")?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE {
                return Err("lexical fallback: embedding response is too large");
            }
            bytes.extend_from_slice(&chunk);
        }
        parse(&bytes, input.len()).ok_or("lexical fallback: invalid embedding response")
    }
}

#[derive(Deserialize)]
struct Response {
    data: Vec<Embedding>,
}

#[derive(Deserialize)]
struct Embedding {
    index: usize,
    embedding: Vec<f32>,
}

fn parse(body: &[u8], count: usize) -> Option<Vec<Vec<f32>>> {
    let Response { mut data } = serde_json::from_slice(body).ok()?;
    if data.len() != count {
        return None;
    }
    data.sort_unstable_by_key(|row| row.index);
    let dimensions = data.first()?.embedding.len();
    if !(1..=MAX_DIMENSIONS).contains(&dimensions) {
        return None;
    }
    data.into_iter()
        .enumerate()
        .map(|(index, mut row)| {
            if row.index != index || row.embedding.len() != dimensions {
                return None;
            }
            let norm = row.embedding.iter().map(|&value| f64::from(value).powi(2)).sum::<f64>().sqrt();
            if !norm.is_finite() || norm <= 0.0 {
                return None;
            }
            for value in &mut row.embedding {
                *value = (f64::from(*value) / norm) as f32;
            }
            Some(row.embedding)
        })
        .collect()
}

// Keep likely passages even deep inside long files. Share the remaining
// coverage between documentation and source at each depth. When a group
// overflows, sample across its full sorted range rather than taking a prefix.
fn select_passages(index: &Index, lexical: &[Hit], total: usize) -> Vec<(usize, usize)> {
    let mut selected = std::collections::BTreeSet::new();
    if total > PASSAGES {
        for hit in lexical.iter().take(32) {
            let chunks = &index.files[hit.file].chunks;
            if let Some(chunk) = chunks.partition_point(|c| c.first <= hit.line).checked_sub(1) {
                selected.insert((hit.file, chunk));
            }
        }
    }
    let depth = index.files.iter().map(|f| f.chunks.len()).max().unwrap_or(0);
    for chunk in 0..depth {
        let room = PASSAGES - selected.len();
        if room == 0 {
            break;
        }
        let mut docs = Vec::new();
        let mut code = Vec::new();
        for (id, file) in index.files.iter().enumerate() {
            if file.chunks.len() <= chunk || selected.contains(&(id, chunk)) {
                continue;
            }
            if matches!(file.path.extension().and_then(|e| e.to_str()), Some("md" | "mdx")) {
                docs.push(id);
            } else {
                code.push(id);
            }
        }
        let doc_count = docs.len().min((room / 2).max(room.saturating_sub(code.len())));
        let code_count = code.len().min(room - doc_count);
        for (files, count) in [(docs, doc_count), (code, code_count)] {
            for i in 0..count {
                let position = if count == 1 { files.len() / 2 } else { i * (files.len() - 1) / (count - 1) };
                selected.insert((files[position], chunk));
            }
        }
    }
    selected.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::super::{File, chunks};
    use super::*;

    #[test]
    fn coverage_includes_late_markdown_and_deep_evidence_without_exceeding_limit() {
        let mut files = Vec::new();
        for n in 0..800 {
            files.push(File {
                path: format!("src/{n:04}.rs").into(),
                symbols: vec![],
                chunks: chunks("ordinary"),
                includes: vec![],
            });
        }
        files[411].chunks = chunks(&format!("{}rare_declaration", "common\n".repeat(120)));
        files.push(File {
            path: "z/manual.md".into(),
            symbols: vec![],
            chunks: chunks("# Guide"),
            includes: vec![],
        });
        let index = Index {
            files,
            lookup: BTreeMap::new(),
            outgoing: vec![],
            incoming: vec![],
            edge_count: 0,
            partial: false,
        };
        let hits = index.lexical("rare_declaration");
        let selected = select_passages(&index, &hits, 804);
        assert_eq!(selected.len(), PASSAGES);
        assert!(selected.contains(&(411, 3)));
        assert!(selected.contains(&(800, 0)));
        assert!(selected.contains(&(0, 0)) && selected.contains(&(799, 0)));
        assert_eq!(selected, select_passages(&index, &hits, 804));
    }
}
