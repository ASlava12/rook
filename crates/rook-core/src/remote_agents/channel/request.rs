use serde::{Deserialize, Serialize};
use std::io::{self, Error, ErrorKind};

const TTL: u64 = 120;
const MAX_TEXT: usize = 16384;

fn invalid(msg: &'static str) -> Error {
    Error::new(ErrorKind::InvalidData, msg)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub(crate) request_id: String,
    pub(crate) expires_at: u64,
    pub(crate) text: String,
}

impl Submission {
    pub fn new(text: String, now: u64) -> io::Result<Self> {
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).map_err(|e| Error::other(e.to_string()))?;
        let expires_at = now.checked_add(TTL).ok_or_else(|| invalid("expiry overflow"))?;
        let s = Self { request_id: hex::encode(raw), expires_at, text };
        s.validate(now)?;
        Ok(s)
    }

    pub(crate) fn validate(&self, now: u64) -> io::Result<()> {
        let limit = now.checked_add(TTL).ok_or_else(|| invalid("expiry overflow"))?;
        if self.expires_at <= now || self.expires_at > limit {
            return Err(invalid("expiry out of range"));
        }
        let id = self.request_id.as_bytes();
        if id.len() != 32 || !id.iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)) {
            return Err(invalid("request_id"));
        }
        if self.text.trim().is_empty() || self.text.len() > MAX_TEXT {
            return Err(invalid("text"));
        }
        Ok(())
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Accepted {
    pub receipt: String,
    pub duplicate: bool,
}

/// Read-only correlation after a lost acknowledgement. Never accept task text
/// or an operation in this frame, including after the replay window has closed.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lookup {
    pub request_id: String,
    pub expires_at: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LookupReply {
    pub request_id: String,
    pub expires_at: u64,
    pub receipt: Option<String>,
}
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum WireQuery {
    Task(Query),
    Lookup(Lookup),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub receipt: String,
    pub action: TaskAction,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub(crate) enum TaskAction {
    Status,
    Result { offset: usize, source: Option<String> },
    Cancel,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskView {
    pub receipt: String,
    /// None while awaiting dispatch. No local paths, task instructions or session IDs.
    pub status: Option<rook_proto::work::Status>,
    pub iterations: u32,
    pub tokens: u64,
    pub page: Option<ResultPage>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultPage {
    pub source: String,
    pub offset: usize,
    pub total_bytes: usize,
    pub text: String,
    pub next_offset: Option<usize>,
}

impl ResultPage {
    pub(crate) fn from_redacted(reply: &str, offset: usize, source: Option<&str>) -> Option<Self> {
        let digest = rook_store::ObjectId::of(reply.as_bytes()).to_hex();
        Self::from_snapshot(reply, &digest, offset, source)
    }

    pub(crate) fn from_snapshot(
        reply: &str,
        digest: &str,
        offset: usize,
        source: Option<&str>,
    ) -> Option<Self> {
        const MAX: usize = 4096;
        match source {
            Some(s) if s != digest => return None,
            None if offset != 0 => return None,
            _ => {}
        }
        if offset > reply.len() || !reply.is_char_boundary(offset) {
            return None;
        }
        let total_bytes = reply.len();
        let mut end = offset.saturating_add(MAX).min(total_bytes);
        while !reply.is_char_boundary(end) {
            end -= 1;
        }
        Some(Self {
            source: digest.to_owned(),
            offset,
            total_bytes,
            text: reply[offset..end].to_string(),
            next_offset: (end < total_bytes).then_some(end),
        })
    }
}

/// In-memory cursor for one redacted reply. Keep it across reconnects.
/// Drop it and start again if the host reports a stale source.
pub struct ResultDownload {
    host: super::Pin,
    receipt: String,
    limit: usize,
    version: Option<(String, usize)>,
    text: String,
    complete: bool,
}

impl ResultDownload {
    pub fn new(host: super::Pin, receipt: &str, limit: usize) -> io::Result<Self> {
        if rook_store::parse_session_id(receipt).is_none() {
            return Err(invalid("invalid receipt"));
        }
        Ok(Self {
            host,
            receipt: receipt.to_owned(),
            limit,
            version: None,
            text: String::new(),
            complete: false,
        })
    }

    pub fn received(&self) -> usize {
        self.text.len()
    }

    pub fn result(&self) -> Option<&str> {
        self.complete.then_some(self.text.as_str())
    }

    /// Request one page. Returns true once the full digest is verified.
    pub async fn advance<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
        &mut self,
        channel: &mut super::Controller<S>,
    ) -> io::Result<bool> {
        if self.complete {
            return Ok(true);
        }
        let stream = channel.stream.as_ref().ok_or(ErrorKind::NotConnected)?;
        if !matches!(stream.get_ref().1.peer_certificates(), Some([leaf]) if super::fingerprint(leaf) == self.host)
        {
            return Err(super::denied());
        }
        let source = self.version.as_ref().map(|(digest, _)| digest.as_str());
        // Controller::query checks receipt, offset, page size and forward progress.
        let view = channel.result(&self.receipt, self.received(), source).await?;
        if view.status != Some(rook_proto::work::Status::Completed) {
            return Err(invalid("result is not complete"));
        }
        self.accept(view.page.ok_or_else(|| invalid("missing result page"))?)
    }

    fn accept(&mut self, page: ResultPage) -> io::Result<bool> {
        if page.total_bytes > self.limit {
            return Err(invalid("result exceeds download limit"));
        }
        let version = (page.source, page.total_bytes);
        if self.version.as_ref().is_some_and(|v| v != &version) {
            return Err(invalid("result changed during download"));
        }
        let start = self.text.len();
        self.text.push_str(&page.text);
        if page.next_offset.is_none() {
            if rook_store::ObjectId::of(self.text.as_bytes()).to_hex() != version.0 {
                self.text.truncate(start);
                return Err(invalid("result digest mismatch"));
            }
            self.complete = true;
        }
        self.version = Some(version);
        Ok(self.complete)
    }
}

#[cfg(test)]
mod page_tests {
    use super::{ResultDownload, ResultPage};

    fn download(limit: usize) -> ResultDownload {
        ResultDownload::new([7; 32], "01ARZ3NDEKTSV4RRFFQ69G5FAV", limit).unwrap()
    }

    #[test]
    fn download_limit_applies_before_buffering_and_allows_empty_results() {
        let mut d = download(0);
        assert!(d.accept(ResultPage::from_redacted("a", 0, None).unwrap()).is_err());
        assert_eq!(d.received(), 0);
        assert!(d.result().is_none());
        assert!(d.accept(ResultPage::from_redacted("", 0, None).unwrap()).unwrap());
        assert_eq!(d.result(), Some(""));
    }

    #[test]
    fn download_retries_a_corrupted_tail_without_exposing_partial_text() {
        let body = "β".repeat(3000);
        let mut d = download(body.len());
        let first = ResultPage::from_redacted(&body, 0, None).unwrap();
        let tail = || ResultPage::from_redacted(&body, 4096, Some(&first.source)).unwrap();
        let mut changed = tail();
        changed.total_bytes -= 2;
        changed.text.pop();
        let mut corrupt = tail();
        corrupt.text.replace_range(..2, "γ");
        let good = tail();
        assert!(!d.accept(first).unwrap());
        for page in [changed, corrupt] {
            assert!(d.accept(page).is_err());
            assert_eq!(d.received(), 4096);
            assert!(d.result().is_none());
        }
        assert!(d.accept(good).unwrap());
        assert_eq!(d.result(), Some(body.as_str()));
    }

    #[test]
    fn crosses_multibyte_boundary() {
        let reply = format!("{}é", "a".repeat(4095));
        let p = ResultPage::from_redacted(&reply, 0, None).unwrap();
        assert_eq!(p.total_bytes, 4097);
        assert_eq!(p.text.len(), 4095);
        assert_eq!(p.next_offset, Some(4095));
        let q = ResultPage::from_redacted(&reply, 4095, Some(&p.source)).unwrap();
        assert_eq!(q.text, "é");
        assert_eq!(q.next_offset, None);
    }

    #[test]
    fn stale_and_missing_digest() {
        let p = ResultPage::from_redacted("hello", 0, None).unwrap();
        assert!(ResultPage::from_redacted("hello", 0, Some("deadbeef")).is_none());
        assert!(ResultPage::from_redacted("hellp", 1, Some(&p.source)).is_none());
        assert!(ResultPage::from_redacted("hello", 1, None).is_none());
    }

    #[test]
    fn nonboundary_and_invalid_offset() {
        let p = ResultPage::from_redacted("aébc", 0, None).unwrap();
        assert!(ResultPage::from_redacted("aébc", 2, Some(&p.source)).is_none());
        assert!(ResultPage::from_redacted("aébc", 99, Some(&p.source)).is_none());
        let end = ResultPage::from_redacted("aébc", 5, Some(&p.source)).unwrap();
        assert!(end.text.is_empty() && end.next_offset.is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_and_workspace_injection() {
        let s = Submission::new("hello".into(), 10).unwrap();
        assert_eq!(s.expires_at, 130);
        assert_eq!(s.request_id().len(), 32);
        assert!(s.validate(129).is_ok());
        assert!(s.validate(130).is_err());
        assert!(s.validate(9).is_err());
        assert!(Submission::new("   ".into(), 10).is_err());
        let ok = serde_json::to_string(&s).unwrap();
        assert!(serde_json::from_str::<Submission>(&ok).is_ok());
        let bad = format!(
            "{{\"request_id\":\"{}\",\"expires_at\":130,\"text\":\"hello\",\"workspace\":\"x\"}}",
            s.request_id()
        );
        assert!(serde_json::from_str::<Submission>(&bad).is_err());
    }
}
