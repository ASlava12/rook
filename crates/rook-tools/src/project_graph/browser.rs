//! Structured, bounded local navigation for the desktop inspector.
use super::*;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Browse {
    pub query: String,
    pub node: Option<String>,
    pub offset: usize,
    pub refresh: bool,
}

impl Cache {
    pub async fn browse(&self, root: PathBuf, max_files: usize, request: Browse) -> Result<Value> {
        if request.query.len() > 256
            || request.node.as_ref().is_some_and(|s| s.len() > 512)
            || (request.node.is_some() && !request.query.is_empty())
        {
            return Err(invalid("invalid graph selection"));
        }
        let index = self.get(root, PathBuf::new(), max_files.min(MAX_FILES), request.refresh).await?;
        tokio::task::spawn_blocking(move || index.page(request))
            .await
            .map_err(|e| invalid(format!("graph navigation failed: {e}")))?
    }
}

impl Index {
    fn page(&self, request: Browse) -> Result<Value> {
        const LIMIT: usize = 40;
        let mut rows = Vec::new();
        let mut count = 0;
        let mut row = |id: usize, kind: &str, line: Option<usize>, text: &str| {
            let at = count;
            count += 1;
            if at >= request.offset && rows.len() < LIMIT {
                rows.push(json!({"path":display(&self.files[id].path),"kind":kind,
                    "line":line,"text":prefix(text,512),"incoming":self.incoming[id].len(),
                    "outgoing":self.outgoing[id].len(),"symbols":self.files[id].symbols.len()}));
            }
        };
        if let Some(node) = request.node {
            let id = *self.lookup.get(Path::new(&node)).ok_or_else(|| invalid("file is not indexed"))?;
            for (other, edge) in self.edges(id, Direction::Both) {
                row(other, if edge.from == id { "out" } else { "in" }, Some(edge.line), edge.kind);
            }
            for symbol in &self.files[id].symbols {
                row(id, "symbol", Some(symbol.line), &symbol.name);
            }
        } else if request.query.trim().is_empty() {
            for id in self.overview_order() {
                row(id, "file", None, "");
            }
        } else {
            for hit in self.lexical(request.query.trim()) {
                row(hit.file, "hit", Some(hit.line), &hit.excerpt);
            }
        }
        Ok(json!({"files":self.files.len(),"edges":self.edge_count,"partial":self.partial,
            "total":count,"offset":request.offset,"items":rows}))
    }
}
