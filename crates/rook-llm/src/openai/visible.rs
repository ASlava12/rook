//! Compatible models can echo the leading marker lines Rook uses for replay.
//! Never forward the echo as tool-bearing reasoning. Once the answer starts,
//! pass through every delta verbatim, including Markdown examples.

const OPEN: &str = "[thinking]";
const CLOSE: &str = "[/thinking]";
const MAX_LINE: usize = 256;

#[derive(Default)]
pub(super) struct Visible {
    buf: String,
    depth: usize,
    discard_line: bool,
    after_block: bool,
    started: bool,
}

pub(super) fn answer(text: String) -> crate::Result<String> {
    let mut visible = Visible::default();
    let mut answer = visible.push(text);
    answer.push_str(&visible.finish()?);
    Ok(answer)
}

impl Visible {
    pub(super) fn push(&mut self, text: String) -> String {
        if self.started {
            return text;
        }
        let mut out = String::new();
        let mut chars = text.chars();
        for c in chars.by_ref() {
            if self.discard_line {
                self.discard_line = c != '\n';
                continue;
            }
            self.buf.push(c);
            let line = self.buf.trim();
            if line.is_empty() && self.buf.len() >= MAX_LINE {
                // Long whitespace runs cannot disable recognition of the next marker.
                if self.depth == 0 && !self.after_block {
                    out.push_str(&self.buf);
                }
                self.buf.clear();
                continue;
            }
            if c == '\n' {
                match line {
                    OPEN => self.depth += 1,
                    CLOSE if self.depth > 0 => {
                        self.depth -= 1;
                        self.after_block = true;
                    }
                    "" if self.depth == 0 && !self.after_block => continue,
                    _ if self.depth > 0 || line.is_empty() => {}
                    _ => {
                        self.started = true;
                        break;
                    }
                }
                self.buf.clear();
            } else if self.buf.len() > MAX_LINE
                || !(OPEN.starts_with(line) || self.depth > 0 && CLOSE.starts_with(line))
            {
                if self.depth > 0 {
                    self.buf.clear();
                    self.discard_line = true;
                } else {
                    self.started = true;
                    break;
                }
            }
        }
        if self.started {
            out.push_str(&self.buf);
            self.buf.clear();
            out.push_str(chars.as_str());
        }
        out
    }

    pub(super) fn finish(self) -> crate::Result<String> {
        if self.depth == 1 && self.buf.trim() == CLOSE {
            return Ok(String::new());
        }
        if self.depth > 0 || self.buf.trim() == OPEN {
            return Err(crate::LlmError::Decode("unterminated [thinking] block in model content".into()));
        }
        Ok(self.buf)
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_LINE, Visible};

    fn run(chunks: &[&str]) -> String {
        let mut v = Visible::default();
        let mut out = String::new();
        for c in chunks {
            out.push_str(&v.push((*c).to_string()));
        }
        out.push_str(&v.finish().unwrap());
        out
    }

    #[test]
    fn hides_block_and_separator_blanks() {
        assert_eq!(run(&["[thinking]\nsecret\n[/thinking]\n\nhello\n"]), "hello\n");
    }

    #[test]
    fn blank_lines_before_block_are_omitted() {
        assert_eq!(run(&["\n\n[thinking]\nx\n[/thinking]\n\nbody"]), "body");
    }

    #[test]
    fn split_markers_across_deltas() {
        assert_eq!(run(&["[thin", "king]\nse", "cret\n[/thi", "nking]\nhi"]), "hi");
    }

    #[test]
    fn crlf_markers_and_content() {
        assert_eq!(run(&["[thinking]\r\nhidden\r\n[/thinking]\r\n\r\nvisible\r\n"]), "visible\r\n");
    }

    #[test]
    fn repeated_blocks() {
        assert_eq!(run(&["[thinking]\na\n[/thinking]\n\n[thinking]\nb\n[/thinking]\n\nok\n"]), "ok\n");
    }

    #[test]
    fn unicode_content_preserved() {
        assert_eq!(run(&["[thinking]\n秘密 🤫\n[/thinking]\n\n# 標題 café 🎉\n"]), "# 標題 café 🎉\n");
    }

    #[test]
    fn char_by_char_deltas_with_unicode() {
        let text = "[thinking]\n🤫 秘密\n[/thinking]\n\nnaïve 漢字\n";
        let mut v = Visible::default();
        let mut out = String::new();
        for c in text.chars() {
            out.push_str(&v.push(c.to_string()));
        }
        out.push_str(&v.finish().unwrap());
        assert_eq!(out, "naïve 漢字\n");
    }

    #[test]
    fn literal_marker_examples_survive() {
        for text in ["[thin\n", "[thinking] is a tag", "~~~\n[thinking]\nexample\n[/thinking]\n~~~"] {
            assert_eq!(run(&[text]), text);
        }
    }

    #[test]
    fn inline_markers_and_indentation_are_ordinary_markdown() {
        let md = "Use `[thinking]` inline.\n    indented code\n\t- item\n";
        assert_eq!(run(&[md]), md);
    }

    #[test]
    fn indented_marker_line_is_still_a_marker() {
        assert_eq!(run(&["  [thinking]  \nx\n\t[/thinking]\nhi"]), "hi");
    }

    #[test]
    fn unclosed_block_is_decode_error() {
        let mut v = Visible::default();
        assert_eq!(v.push("[thinking]\npartial".into()), "");
        assert!(matches!(v.finish(), Err(crate::LlmError::Decode(_))));
    }

    #[test]
    fn opener_without_newline_at_eof_is_unclosed() {
        let mut v = Visible::default();
        assert_eq!(v.push("[thinking]".into()), "");
        assert!(matches!(v.finish(), Err(crate::LlmError::Decode(_))));
    }

    #[test]
    fn closer_without_newline_at_eof_closes() {
        assert_eq!(run(&["[thinking]\nx\n[/thinking]"]), "");
    }

    #[test]
    fn long_blank_prefix_does_not_expose_a_hidden_block() {
        let prefix = "\n".repeat(2 * MAX_LINE);
        assert_eq!(run(&[&prefix, "[thinking]\nprivate\n[/thinking]\nDone"]), format!("{prefix}Done"));
    }

    #[test]
    fn long_visible_line_streams_before_newline() {
        let mut v = Visible::default();
        let big = "x".repeat(MAX_LINE + 1);
        assert_eq!(v.push(big.clone()), big);
        assert_eq!(v.push("tail\n".into()), "tail\n");
        assert_eq!(v.finish().unwrap(), "");
    }

    #[test]
    fn split_long_hidden_line_cannot_fake_a_closer() {
        let mut v = Visible::default();
        v.push("[thinking]\n".into());
        assert_eq!(v.push("x".repeat(MAX_LINE + 1)), "");
        // Suffix of the over-long line, not a standalone marker.
        assert_eq!(v.push("[/thinking]\n".into()), "");
        assert_eq!(v.push("secret\n[/thinking]\nok".into()), "ok");
        assert_eq!(v.finish().unwrap(), "");
    }
}
