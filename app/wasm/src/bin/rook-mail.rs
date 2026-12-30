use mail_parser::MessageParser;
use serde_json::json;
use std::io::{self, Read};

const MAX: usize = 8 * 1024 * 1024;

fn parse(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.len() > MAX {
        return None;
    }
    let message = MessageParser::default().parse(bytes)?;
    if message.headers().is_empty() {
        return None;
    }
    let text = message.body_text(0).unwrap_or_default();
    let from = message.from().and_then(|a| a.first()).and_then(|a| a.address()).unwrap_or_default();
    let subject = message.subject().unwrap_or_default();
    if subject.len() > 4096 || from.len() > 512 || text.len() > 512 * 1024 {
        return None;
    }
    let data = json!({
        "from":from,"subject":subject,"date":message.date().map(|d| d.to_rfc3339()),
        "attachments":message.attachment_count(),"text":text
    })
    .to_string();
    (data.len() < 1024 * 1024).then_some(data)
}

fn worker() {
    let mut bytes = Vec::new();
    if io::stdin().take(MAX as u64 + 1).read_to_end(&mut bytes).is_ok()
        && let Some(data) = parse(&bytes)
    {
        println!("{data}");
        return;
    }
    std::process::exit(1)
}

fn main() {
    rook_wasm::isolated(worker);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mime() {
        let data=parse(b"From: Sender <one@example.org>\r\nSubject: =?utf-8?B?0KLQtdGB0YI=?=\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/html\r\n\r\n<b>body</b><img src='https://example.org/pixel'>\r\n--x\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=data.bin\r\n\r\nhidden\r\n--x--\r\n").unwrap();
        let v: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(v["subject"], "Тест");
        assert_eq!(v["from"], "one@example.org");
        assert_eq!(v["attachments"], 1);
        assert!(data.contains("body") && !data.contains("pixel") && !data.contains("hidden"));
    }
    #[test]
    fn limits() {
        assert!(parse(&[]).is_none());
        assert!(parse(&vec![0; MAX + 1]).is_none());
        assert!(parse(format!("Subject: hello\n\n{}", "a".repeat(512 * 1024 + 1)).as_bytes()).is_none());
    }
}
