//! Reads a credit transfer reply envelope while the model is still
//! writing it, so a turn is not a spinner until the last byte.
//!
//! The reply is one schema-bound call (`common::complete_reply`), which
//! used to be a blocking request: nothing reached the client until the
//! whole envelope had been generated, so a written answer that existed
//! token by token was shown all at once, tens of seconds late.
//!
//! The schema is serialised by `serde_json`, whose maps are ordered
//! (`preserve_order` is off, so a `Map` is a `BTreeMap`), and a strict
//! structured-output request is generated in schema order. The envelope
//! therefore arrives as
//!
//! ```text
//! {"answer":"...","comparison":{...},"respond_with":"answer"}
//! ```
//!
//! so the prose of a written answer is the *first* thing the model
//! writes, and each candidate of a comparison opens with its `code`
//! (alphabetically first of a candidate's fields). This scanner walks
//! the raw text as it arrives and reports both:
//!
//! - [`ReplyEvent::Answer`]: decoded text of the root `answer` string,
//!   streamed on to the client as ordinary tokens.
//! - [`ReplyEvent::Candidate`]: a plan code the comparison has started
//!   writing, which is the only progress a comparison can show (its
//!   cards are drawn from the finished structure, so there is nothing
//!   to render from half of it).
//!
//! It is a scanner, not a parser: it tracks just enough structure to
//! know which string it is inside, and never decides whether the
//! envelope is valid. `credit_transfer::read_reply` still parses the
//! completed text and remains the only thing that interprets it.

/// What the envelope has revealed so far.
#[derive(Debug, Clone, PartialEq)]
pub enum ReplyEvent {
    /// Decoded text of the root `answer` string, in the order written.
    Answer(String),
    /// Plan code of a candidate the comparison has begun.
    Candidate(String),
}

/// A container the scanner is inside.
#[derive(Debug)]
enum Frame {
    Object {
        /// Key whose value is being read, once the key itself is complete.
        key: Option<String>,
        /// The next string is this object's key, not a value.
        awaiting_key: bool,
    },
    Array,
}

/// Which string the scanner is inside, if any.
#[derive(Debug, PartialEq, Clone, Copy)]
enum Target {
    /// The root `answer`: streamed to the client as it arrives.
    Answer,
    /// `comparison.candidates[].code`: reported once it is complete.
    Candidate,
    /// Anything else, including every key.
    Ignore,
}

/// Half-read `\` escape; a chunk may end inside one.
#[derive(Debug, PartialEq)]
enum Escape {
    None,
    Slash,
    /// Hex digits of a `\uXXXX` collected so far.
    Unicode(String),
}

/// Incremental reader of the reply envelope. Feed it the raw text as it
/// streams; it holds whatever a chunk ended in the middle of.
#[derive(Debug)]
pub struct ReplyScanner {
    stack: Vec<Frame>,
    /// Set while inside a string.
    target: Option<Target>,
    is_key: bool,
    /// Decoded characters of the current string: emitted per chunk for
    /// the answer, at the closing quote for anything reported whole.
    buf: String,
    escape: Escape,
    /// A `\uD83D` waiting for its low surrogate.
    high_surrogate: Option<u16>,
}

impl Default for ReplyScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplyScanner {
    pub fn new() -> Self {
        Self {
            stack: Vec::new(),
            target: None,
            is_key: false,
            buf: String::new(),
            escape: Escape::None,
            high_surrogate: None,
        }
    }

    /// Read the next piece of the envelope.
    pub fn push(&mut self, chunk: &str) -> Vec<ReplyEvent> {
        let mut events = Vec::new();
        for c in chunk.chars() {
            if self.target.is_some() {
                self.in_string(c, &mut events);
            } else {
                self.in_structure(c);
            }
        }
        // The answer goes out as it is written; one event per chunk
        // keeps the SSE traffic in step with the provider's deltas.
        if self.target == Some(Target::Answer) && !self.buf.is_empty() {
            events.push(ReplyEvent::Answer(std::mem::take(&mut self.buf)));
        }
        events
    }

    /// A character inside a string: decode escapes, and close the string
    /// on an unescaped quote.
    fn in_string(&mut self, c: char, events: &mut Vec<ReplyEvent>) {
        match std::mem::replace(&mut self.escape, Escape::None) {
            Escape::Slash => {
                match c {
                    'n' => self.buf.push('\n'),
                    't' => self.buf.push('\t'),
                    'r' => self.buf.push('\r'),
                    'b' => self.buf.push('\u{8}'),
                    'f' => self.buf.push('\u{c}'),
                    'u' => self.escape = Escape::Unicode(String::new()),
                    other => self.buf.push(other),
                }
                return;
            }
            Escape::Unicode(mut hex) => {
                hex.push(c);
                if hex.len() < 4 {
                    self.escape = Escape::Unicode(hex);
                    return;
                }
                self.push_code_unit(u16::from_str_radix(&hex, 16).unwrap_or(0));
                return;
            }
            Escape::None => {}
        }
        match c {
            '\\' => self.escape = Escape::Slash,
            '"' => self.close_string(events),
            _ => self.buf.push(c),
        }
    }

    /// One UTF-16 code unit of a `\uXXXX`, pairing surrogates.
    fn push_code_unit(&mut self, unit: u16) {
        if let Some(high) = self.high_surrogate.take() {
            let decoded = char::decode_utf16([high, unit])
                .flatten()
                .collect::<String>();
            self.buf.push_str(&decoded);
            return;
        }
        if (0xD800..0xDC00).contains(&unit) {
            self.high_surrogate = Some(unit);
            return;
        }
        self.buf
            .push(char::from_u32(u32::from(unit)).unwrap_or('\u{fffd}'));
    }

    /// The closing quote: a key names the value that follows, a value
    /// the scanner was watching is reported.
    fn close_string(&mut self, events: &mut Vec<ReplyEvent>) {
        let target = self.target.take().unwrap_or(Target::Ignore);
        let text = std::mem::take(&mut self.buf);
        self.high_surrogate = None;
        if self.is_key {
            if let Some(Frame::Object { key, awaiting_key }) = self.stack.last_mut() {
                *key = Some(text);
                *awaiting_key = false;
            }
            return;
        }
        match target {
            Target::Answer => {
                if !text.is_empty() {
                    events.push(ReplyEvent::Answer(text));
                }
            }
            Target::Candidate => {
                let code = text.trim().to_string();
                if !code.is_empty() {
                    events.push(ReplyEvent::Candidate(code));
                }
            }
            Target::Ignore => {}
        }
    }

    /// A character outside any string: containers, separators, and the
    /// quote that opens the next string.
    fn in_structure(&mut self, c: char) {
        match c {
            '{' => self.stack.push(Frame::Object {
                key: None,
                awaiting_key: true,
            }),
            '[' => self.stack.push(Frame::Array),
            '}' | ']' => {
                self.stack.pop();
            }
            ',' => {
                if let Some(Frame::Object { awaiting_key, key }) = self.stack.last_mut() {
                    *awaiting_key = true;
                    *key = None;
                }
            }
            '"' => {
                self.is_key = matches!(
                    self.stack.last(),
                    Some(Frame::Object {
                        awaiting_key: true,
                        ..
                    })
                );
                self.target = Some(if self.is_key {
                    Target::Ignore
                } else {
                    self.value_target()
                });
            }
            // `:` and whitespace separate; numbers, `true`, `false` and
            // `null` carry nothing this reads.
            _ => {}
        }
    }

    /// Which string is about to be read, by where it sits in the
    /// envelope: the root `answer`, a candidate's `code`, or neither.
    fn value_target(&self) -> Target {
        fn key(frame: &Frame) -> Option<&str> {
            match frame {
                Frame::Object { key, .. } => key.as_deref(),
                Frame::Array => None,
            }
        }
        match self.stack.as_slice() {
            [root] if key(root) == Some("answer") => Target::Answer,
            [comparison, candidates, Frame::Array, candidate]
                if key(comparison) == Some("comparison")
                    && key(candidates) == Some("candidates")
                    && key(candidate) == Some("code") =>
            {
                Target::Candidate
            }
            _ => Target::Ignore,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed `raw` one character at a time, the worst case a provider's
    /// deltas can produce, and collect everything reported.
    fn scan_by_char(raw: &str) -> Vec<ReplyEvent> {
        let mut scanner = ReplyScanner::new();
        let mut events = Vec::new();
        for c in raw.chars() {
            events.extend(scanner.push(&c.to_string()));
        }
        events
    }

    fn answer_of(events: &[ReplyEvent]) -> String {
        events
            .iter()
            .filter_map(|e| match e {
                ReplyEvent::Answer(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }

    fn candidates_of(events: &[ReplyEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                ReplyEvent::Candidate(c) => Some(c.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_written_answer_is_read_as_it_arrives() {
        let raw = r#"{"answer":"Ja, det går att ansöka.","comparison":{"candidates":[]},"respond_with":"answer"}"#;
        let events = scan_by_char(raw);
        assert_eq!(answer_of(&events), "Ja, det går att ansöka.");
        assert!(candidates_of(&events).is_empty());
    }

    #[test]
    fn escapes_survive_a_chunk_boundary() {
        // Every escape the provider may send, split at every byte.
        let text = "line\nquote\" slash\\ tab\tbell\u{8} unicode \u{e5} emoji \u{1f600}";
        let raw = serde_json::json!({
            "answer": text,
            "comparison": {"candidates": []},
            "respond_with": "answer",
        })
        .to_string();
        assert_eq!(answer_of(&scan_by_char(&raw)), text);
    }

    #[test]
    fn a_comparison_reports_its_candidates_and_no_prose() {
        let raw = serde_json::json!({
            "answer": "",
            "comparison": {
                "candidates": [
                    {"code": "IB440C", "verdict": "partial", "outcomes": [{"dsv_outcome": "x"}]},
                    {"code": "IB130N", "verdict": "none", "outcomes": []},
                ],
                "external_courses": [{"code": "DD1337", "name": "Programmeringsteknik"}],
                "ruled_out": [{"code": "ML012D", "reason": "Other topic."}],
                "summary": "One partial match.",
            },
            "respond_with": "comparison",
        })
        .to_string();
        let events = scan_by_char(&raw);
        // Only the candidates' own codes: not the external course's, not
        // a ruled out plan's.
        assert_eq!(candidates_of(&events), vec!["IB440C", "IB130N"]);
        assert_eq!(answer_of(&events), "");
    }

    #[test]
    fn an_empty_answer_reports_nothing() {
        // The caller counts what it has sent to decide whether the turn
        // still owes the client an answer, so an empty one must report
        // no event rather than an empty one.
        let mut seen = ReplyScanner::new();
        assert!(seen.push(r#"{"answer":"","comparison":{}}"#).is_empty());

        let mut written = ReplyScanner::new();
        assert_eq!(answer_of(&written.push(r#"{"answer":"hi"}"#)), "hi");
    }

    #[test]
    fn a_key_is_never_read_as_a_value() {
        // "answer" also appears as a value elsewhere and as a key inside
        // the comparison; neither is the root answer.
        let raw = serde_json::json!({
            "answer": "real",
            "comparison": {"candidates": [{"code": "IB440C", "notes": [{"label": "answer", "value": "decoy"}]}]},
            "respond_with": "answer",
        })
        .to_string();
        assert_eq!(answer_of(&scan_by_char(&raw)), "real");
    }

    #[test]
    fn chunking_does_not_change_what_is_read() {
        let raw = serde_json::json!({
            "answer": "A reply of some length, with \"quotes\" and a newline.\nDone.",
            "comparison": {"candidates": [{"code": "IB440C"}]},
            "respond_with": "answer",
        })
        .to_string();
        let whole = {
            let mut s = ReplyScanner::new();
            s.push(&raw)
        };
        let by_char = scan_by_char(&raw);
        assert_eq!(answer_of(&whole), answer_of(&by_char));
        assert_eq!(candidates_of(&whole), candidates_of(&by_char));
        // Split at a few sizes, including inside the escape sequences.
        for size in [2, 3, 7, 16, 64] {
            let mut scanner = ReplyScanner::new();
            let mut events = Vec::new();
            let chars: Vec<char> = raw.chars().collect();
            for part in chars.chunks(size) {
                events.extend(scanner.push(&part.iter().collect::<String>()));
            }
            assert_eq!(answer_of(&events), answer_of(&by_char), "size {size}");
            assert_eq!(
                candidates_of(&events),
                candidates_of(&by_char),
                "size {size}"
            );
        }
    }
}
