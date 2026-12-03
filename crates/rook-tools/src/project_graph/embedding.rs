use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Hit, Index, display, excerpt};
use crate::Secrets;

const PASSAGES: usize = 512;
const BATCH: usize = 24;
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
}

impl VectorCache {
    fn insert(&mut self, key: [u8; 32], value: Vec<f32>) {
        if let Some(previous) = self.entries.get_mut(&key) {
            *previous = Arc::new(value);
            return;
        }
        if self.order.len() >= CACHE_ENTRIES
            && let Some(old) = self.order.pop_front()
        {
            self.entries.remove(&old);
        }
        self.order.push_back(key);
        self.entries.insert(key, Arc::new(value));
    }
}

pub(super) struct Dense {
    pub(super) hits: Vec<Hit>,
    pub(super) partial: bool,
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
        let builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(12));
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
            return Ok(Dense { hits: Vec::new(), partial: false });
        }
        // Take the first useful passage of each file before deeper passages.
        let mut documents = Vec::new();
        let max_depth = index.files.iter().map(|file| file.chunks.len()).max().unwrap_or_default();
        'passages: for chunk in 0..max_depth {
            for (file, node) in index.files.iter().enumerate() {
                if documents.len() >= PASSAGES {
                    break 'passages;
                }
                let Some(passage) = node.chunks.get(chunk) else {
                    continue;
                };
                let text = redact(format!("{}\n{}", display(&node.path), passage.text));
                let mut key = namespace.clone();
                key.update(&text);
                documents.push(Document { file, chunk, key: key.finalize().into(), text });
            }
        }

        tokio::time::timeout(Duration::from_secs(35), async {
            let query = redact(query.to_owned());
            let mut query_vector = self.embed(&[&query], token.as_deref()).await?;
            let query_vector =
                query_vector.pop().ok_or("lexical fallback: missing embedding query vector")?;
            let mut cache = cache.0.lock().await;
            let missing: Vec<_> = documents
                .iter()
                .filter(|doc| {
                    cache.entries.get(&doc.key).is_none_or(|value| value.len() != query_vector.len())
                })
                .collect();
            for batch in missing.chunks(BATCH) {
                let input: Vec<_> = batch.iter().map(|doc| doc.text.as_str()).collect();
                let vectors = self.embed(&input, token.as_deref()).await?;
                if vectors.iter().any(|vector| vector.len() != query_vector.len()) {
                    return Err("lexical fallback: inconsistent embedding dimensions");
                }
                for (doc, vector) in batch.iter().zip(vectors) {
                    cache.insert(doc.key, vector);
                }
            }

            let mut scores: Vec<_> = documents
                .iter()
                .filter_map(|doc| {
                    let vector = cache.entries.get(&doc.key)?;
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
                        file: doc.file,
                        line: passage.first,
                        score: 0,
                        excerpt: excerpt(passage.text.trim()),
                        label: "[semantic passage]",
                    })
                })
                .collect();
            Ok(Dense { hits, partial: total > documents.len() })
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
