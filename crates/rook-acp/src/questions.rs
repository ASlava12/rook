//! Optional ACP question forms. Only indices refer to model-supplied choices.
//! Never reuse a permission outcome or infer a default from a missing reply.
use rook_tools::ask::{Answer, Question};
use serde_json::Value;

pub(super) fn answers(questions: &[Question], reply: Option<&Value>) -> Vec<Answer> {
    let rows = reply.and_then(|v| v["answers"].as_array()).filter(|r| r.len() == questions.len());
    questions
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let chosen = rows.and_then(|r| parse(q, &r[i])).unwrap_or_default();
            Answer { question: q.question.clone(), chosen }
        })
        .collect()
}

fn parse(q: &Question, row: &Value) -> Option<Vec<String>> {
    if row.is_null() {
        return Some(vec![]);
    }
    if let Some(text) = row.as_str() {
        let text = text.trim();
        return (!text.is_empty() && text.len() <= 4096 && !text.contains('\0'))
            .then(|| vec![text.to_owned()]);
    }
    let indices = row.as_array()?;
    if indices.len() > q.choices.len() || (!q.multi && indices.len() > 1) {
        return None;
    }
    let mut chosen = Vec::new();
    for index in indices {
        let label = q.choices.get(usize::try_from(index.as_u64()?).ok()?)?;
        if chosen.contains(label) {
            return None;
        }
        chosen.push(label.clone());
    }
    Some(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn only_negotiated_questions_close_on_timeout_and_cancellation() {
        use std::{sync::Arc, time::Duration};
        let mut init =
            json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"rook":{"questions":true}}}});
        assert!(crate::ClientFiles::from_initialize(&init).questions);
        init["protocolVersion"] = 2.into();
        assert!(!crate::ClientFiles::from_initialize(&init).questions);
        assert!(!crate::ClientFiles::from_initialize(&json!({"protocolVersion":1})).questions);
        let (send, mut messages) = rook_core::delivery::channel(4096, 65536);
        let peer = Arc::new(crate::Peer::new(send, Arc::new(tokio::sync::Notify::new())));
        for cancel in [false, true] {
            let client = peer.clone();
            let pending = tokio::spawn(async move {
                client
                    .request_within(
                        "_rook/ask",
                        json!({"sessionId":"root"}),
                        (!cancel).then_some(Duration::from_millis(5)),
                    )
                    .await
            });
            let request: Value = serde_json::from_str(&messages.recv().await.unwrap().text).unwrap();
            if cancel {
                pending.abort();
                assert!(pending.await.is_err());
            } else {
                assert!(pending.await.unwrap().is_none());
            }
            let close = tokio::time::timeout(Duration::from_secs(2), messages.recv()).await.unwrap().unwrap();
            let value: Value = serde_json::from_str(&close.text).unwrap();
            assert_eq!(value["method"], "_rook/ask_closed");
            assert_eq!(value["params"], json!({"sessionId":"root","requestId":request["id"]}));
            assert!(peer.waiting.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn typed_replies_do_not_imply_selection_or_permission() {
        let mut q =
            Question { question: "which?".into(), choices: vec!["x".into(), "y".into()], multi: false };
        for invalid in
            [json!([0, 1]), json!([2]), json!({"outcome":"selected","optionId":"0"}), json!("я".repeat(2050))]
        {
            assert!(parse(&q, &invalid).is_none());
        }
        assert_eq!(parse(&q, &json!("1")).unwrap(), ["1"]);
        q.multi = true;
        assert_eq!(parse(&q, &json!([1, 0])).unwrap(), ["y", "x"]);
        assert!(parse(&q, &json!([0, 0])).is_none());
        for v in [None, Some(json!({"answers":[]})), Some(json!({"answers":[null]}))] {
            assert!(answers(std::slice::from_ref(&q), v.as_ref())[0].chosen.is_empty());
        }
    }
}
