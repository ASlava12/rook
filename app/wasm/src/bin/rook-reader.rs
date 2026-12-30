//! Parse one user-approved page under the same Windows isolation as Office.
//! Emit only text runs and candidate links. No resource loading or script engine.
use scraper::{ElementRef, Html};
use serde_json::{Value, json};
use std::io::{self, Read, Write};

const MAX: usize = 1024 * 1024;
#[derive(Default)]
struct Reader {
    rows: Vec<Value>,
    text: String,
    size: usize,
    truncated: bool,
}
impl Reader {
    fn flush(&mut self, kind: &str, link: Option<&str>) {
        let s = std::mem::take(&mut self.text);
        let text = if kind == "pre" {
            s.trim_matches('\n').to_owned()
        } else {
            s.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let href = link.filter(|h| h.len() <= 2048 && !h.is_empty());
        if text.is_empty() {
            return;
        }
        let mut chars = text.chars().peekable();
        while chars.peek().is_some() {
            let chunk: String = chars.by_ref().take(1200).collect();
            self.size += chunk.len() + href.map_or(0, str::len);
            if self.rows.len() >= 1500 || self.size > 384 * 1024 {
                self.truncated = true;
                return;
            }
            self.rows.push(json!({"text":chunk,"kind":kind,"href":href}));
        }
    }

    fn walk(&mut self, el: ElementRef<'_>, depth: usize, kind: &str, link: Option<&str>) {
        if self.truncated {
            return;
        }
        if depth > 80 {
            self.truncated = true;
            return;
        }
        let tag = el.value().name();
        if matches!(
            tag,
            "head"
                | "script"
                | "style"
                | "template"
                | "noscript"
                | "iframe"
                | "object"
                | "embed"
                | "svg"
                | "canvas"
                | "audio"
                | "video"
                | "button"
                | "select"
                | "textarea"
                | "input"
                | "dialog"
        ) || el.attr("hidden").is_some()
            || el.attr("aria-hidden") == Some("true")
        {
            return;
        }
        let block = matches!(
            tag,
            "main"
                | "article"
                | "aside"
                | "div"
                | "header"
                | "footer"
                | "nav"
                | "section"
                | "blockquote"
                | "p"
                | "li"
                | "br"
                | "hr"
                | "tr"
                | "dt"
                | "dd"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "pre"
                | "a"
        );
        if block {
            self.flush(kind, link);
        }
        if tag == "td" || tag == "th" {
            self.text.push(' ');
        }
        let style = match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading",
            "pre" => "pre",
            _ => kind,
        };
        let href = if tag == "a" { el.attr("href") } else { link };
        for child in el.children() {
            if self.truncated {
                break;
            }
            if let Some(text) = child.value().as_text() {
                self.text.extend(text.chars().filter(|c| {
                    !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                        && (!c.is_control() || c.is_whitespace())
                }));
            } else if let Some(nested) = ElementRef::wrap(child) {
                self.walk(nested, depth + 1, style, href);
            }
        }
        if block {
            self.flush(style, href);
        }
    }
}

fn extract(s: &str) -> Value {
    let doc = Html::parse_document(s);
    let mut reader = Reader::default();
    reader.walk(doc.root_element(), 0, "text", None);
    reader.flush("text", None);
    json!({"rows":reader.rows,"truncated":reader.truncated})
}
fn worker() {
    let mut input = String::new();
    if io::stdin().take(MAX as u64 + 1).read_to_string(&mut input).is_err() || input.len() > MAX {
        std::process::exit(1)
    }
    let bytes = serde_json::to_vec(&extract(&input)).unwrap();
    if bytes.len() > MAX || io::stdout().write_all(&bytes).is_err() {
        std::process::exit(1)
    }
}
fn main() {
    rook_wasm::isolated(worker);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inert_text_and_links() {
        let data = extract(
            "<title>skip</title><p hidden>skip</p><style>skip</style><script>skip</script><h2>Один &amp; два</h2><p>A <b>bold</b> <a href='../x'>go</a></p><pre>  code\n  next</pre><textarea>skip</textarea>",
        );
        assert!(!data.to_string().contains("skip"));
        assert_eq!(data["rows"][0]["text"], "Один & два");
        assert_eq!(data["rows"][1]["text"], "A bold");
        assert_eq!(data["rows"][2]["href"], "../x");
        assert_eq!(data["rows"][3]["text"], "  code\n  next");
    }
    #[test]
    fn caps() {
        assert_eq!(extract(&"<p>item</p>".repeat(1501))["truncated"], true);
        assert_eq!(extract(&"<div>".repeat(100))["truncated"], true);
        assert_eq!(extract(&"🪶".repeat(1201))["rows"][1]["text"], "🪶");
    }
}
