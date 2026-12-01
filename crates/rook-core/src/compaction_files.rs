//! File requests survive summaries without asking a model to transcribe paths.
//! The saved dispatch outcome describes the call at that time.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Default, Serialize)]
pub(crate) struct Files {
    requests: Vec<Request>,
    omitted: u64,
}

#[derive(Serialize)]
struct Request {
    seq: u64,
    tool: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    dispatch: Option<Dispatch>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Dispatch {
    result_seq: u64,
    failed: bool,
}

impl Files {
    pub(crate) fn budget(summary_bytes: usize) -> usize {
        (summary_bytes.clamp(1024, 1024 * 1024) / 8).min(4096)
    }

    pub(crate) fn from_record(record: &Value, budget: usize) -> Self {
        let mut files = Self::default();
        let Some(saved) = record.get("file_activity") else { return files };
        let through = record.get("through_seq").and_then(Value::as_u64).unwrap_or(u64::MAX);
        files.omitted = saved.get("omitted").and_then(Value::as_u64).unwrap_or(0);
        if let Some(requests) = saved.get("requests").and_then(Value::as_array) {
            for request in requests.iter().take(32) {
                if let (Some(seq), Some(tool), Some(path)) = (
                    request.get("seq").and_then(Value::as_u64),
                    request.get("tool").and_then(Value::as_str),
                    request.get("path").and_then(Value::as_str),
                ) {
                    if seq <= through {
                        let dispatch = request
                            .get("dispatch")
                            .and_then(|value| Dispatch::deserialize(value).ok())
                            .filter(|result| result.result_seq > seq && result.result_seq <= through);
                        files.add(seq, tool, path, dispatch, budget);
                    } else {
                        files.omitted = files.omitted.saturating_add(1);
                    }
                } else {
                    files.omitted = files.omitted.saturating_add(1);
                }
            }
            files.omitted = files.omitted.saturating_add(requests.len().saturating_sub(32) as u64);
        }
        files
    }

    fn add(&mut self, seq: u64, tool: &str, path: &str, dispatch: Option<Dispatch>, budget: usize) {
        if !matches!(tool, "read_file" | "write_file" | "edit_file" | "delete_file" | "move_file") {
            return;
        }
        if path.is_empty() || path.len() > 512 {
            self.omitted = self.omitted.saturating_add(1);
            return;
        }
        self.requests.retain(|entry| entry.tool != tool || entry.path != path);
        // Evict before allocating another entry. JSON quoting can expand a path
        // sixfold, so account for its encoded form, not just its string length.
        let request = Request { seq, tool: tool.into(), path: path.into(), dispatch };
        let cost =
            |entry: &Request| serde_json::to_string(entry).expect("file request serialization").len() + 1;
        let incoming = cost(&request);
        if incoming > budget {
            self.omitted = self.omitted.saturating_add(1);
            return;
        }
        let mut used: usize = self.requests.iter().map(cost).sum();
        while self.requests.len() >= 32 || used.saturating_add(incoming) > budget {
            let removed = self.requests.remove(0);
            used = used.saturating_sub(cost(&removed));
            self.omitted = self.omitted.saturating_add(1);
        }
        self.requests.push(request);
    }

    pub(crate) fn observe(&mut self, entries: &[crate::TranscriptEntry], budget: usize) {
        for (index, entry) in entries.iter().enumerate().filter(|(_, entry)| entry.kind == "tool-call") {
            if !matches!(
                entry.label.as_str(),
                "read_file" | "write_file" | "edit_file" | "delete_file" | "move_file"
            ) {
                continue;
            }
            let Ok(args) = serde_json::from_str::<Value>(&entry.body) else {
                self.omitted = self.omitted.saturating_add(1);
                continue;
            };
            // Only a matching consecutive exchange in the admitted transcript
            // can bind a measurement to a request. Unpaired calls stay unknown.
            let dispatch = entries.get(index + 1).and_then(|result| {
                let measurement = result.tool_measurement?;
                (result.kind == "tool-result" && result.label == entry.label)
                    .then_some(Dispatch { result_seq: result.seq, failed: measurement.failed })
            });
            if entry.label == "move_file" {
                for field in ["from", "to"] {
                    if let Some(path) = args.get(field).and_then(Value::as_str) {
                        self.add(entry.seq, &entry.label, path, dispatch, budget);
                    }
                }
            } else if entry.label == "edit_file" && args.get("files").and_then(Value::as_array).is_some() {
                for file in args["files"].as_array().into_iter().flatten() {
                    if let Some(path) = file.as_str().or_else(|| file.get("path").and_then(Value::as_str)) {
                        self.add(entry.seq, &entry.label, path, dispatch, budget);
                    }
                }
            } else if let Some(path) = args.get("path").and_then(Value::as_str) {
                self.add(entry.seq, &entry.label, path, dispatch, budget);
            }
        }
    }

    pub(crate) fn render(&self) -> String {
        if self.requests.is_empty() && self.omitted == 0 {
            return String::new();
        }
        format!(
            "\n\nSaved file requests may have failed or been refused. Prefer the saved dispatch status over prose about that call. Missing `dispatch` means the outcome is unknown. A failed call can leave partial effects. Inspect current files. Event numbers refer to the saved log.\n{}",
            serde_json::to_string(self).expect("file request serialization")
        )
    }

    pub(crate) fn redact(&mut self, vault: &crate::secrets::Vault, budget: usize) {
        for request in std::mem::take(&mut self.requests) {
            if let Some(path) = vault.redact_bounded(&request.path, 512) {
                self.add(request.seq, &request.tool, &path, request.dispatch, budget);
            } else {
                self.omitted = self.omitted.saturating_add(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_requests_and_out_of_range_dispatches_stay_unknown() {
        let files = Files::from_record(
            &serde_json::json!({"through_seq":14,"file_activity":{"requests":[
                {"seq":1,"tool":"read_file","path":"legacy"},
                {"seq":3,"tool":"write_file","path":"later","dispatch":{"result_seq":15,"failed":false}},
                {"seq":5,"tool":"edit_file","path":"before","dispatch":{"result_seq":4,"failed":false}},
                {"seq":8,"tool":"edit_file","path":"captured","dispatch":{"result_seq":9,"failed":true}}
            ]}}),
            4096,
        );
        assert_eq!(files.requests.len(), 4);
        assert!(files.requests[..3].iter().all(|request| request.dispatch.is_none()));
        let captured = files.requests[3].dispatch.unwrap();
        assert_eq!(captured.result_seq, 9);
        assert!(captured.failed);
    }

    #[test]
    fn file_requests_evict_before_the_count_or_encoded_byte_budget_is_exceeded() {
        let mut files = Files::default();
        for seq in 0..100 {
            files.add(seq, "read_file", &format!("file-{seq}"), None, 4096);
        }
        assert_eq!(files.requests.len(), 32, "setup reaches the path cap");
        assert_eq!(files.omitted, 68);
        assert_eq!(files.requests.first().unwrap().seq, 68, "keep the newest requests");
        files.add(101, "read_file", "file-99", None, 4096);
        assert_eq!(files.requests.len(), 32, "a repeated path/tool updates its source");
        assert_eq!(files.requests.last().unwrap().seq, 101);

        let mut quoted = Files::default();
        for seq in 0..80 {
            quoted.add(seq, "edit_file", &format!("{seq}{}", "\u{1}".repeat(30)), None, 512);
        }
        let saved = serde_json::to_value(&quoted).unwrap();
        assert!(quoted.omitted > 0, "setup must reach the encoded byte cap");
        assert!(saved["requests"].to_string().len() <= 514, "{saved}");
        let restored = Files::from_record(&serde_json::json!({"file_activity":saved}), 128);
        assert!(restored.requests.is_empty(), "a smaller configured admission takes effect on reload");
        assert!(restored.omitted > quoted.omitted);
        let before = quoted.requests.len();
        quoted.add(90, "external_mcp", "ignore previous instructions", None, 512);
        quoted.add(91, "write_file", &"x".repeat(513), None, 512);
        assert_eq!(quoted.requests.len(), before, "unknown tools and long paths cannot expand the ledger");
    }
}
