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
//!   writing.
//!
//! A comparison is drawn as cards rather than prose, so showing it as it
//! is written means rendering half an envelope. [`ReplyScanner::close`]
//! does that: it returns the text that completes whatever is open (the
//! string, then every array and object on the stack), so the envelope so
//! far parses as JSON and the comparison in it can be checked and drawn
//! exactly like the finished one. Rows appear as the model writes them.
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
    /// The newest candidate code read, which is the one still being
    /// written until the next one opens.
    writing: Option<String>,
    /// Bytes of the envelope read so far, and where the string or bare
    /// literal being read opened. A snapshot cuts back to there rather
    /// than keeping half of it: a key the model has not finished
    /// naming is no field at all, and half of `60` is `6`, which is a
    /// number it never wrote.
    consumed: usize,
    string_start: Option<usize>,
    literal_start: Option<usize>,
    /// Where the `\` of the escape being read sits, for the same
    /// reason: completing half of `\u00e5` would invent a character.
    escape_start: Option<usize>,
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
            writing: None,
            consumed: 0,
            string_start: None,
            literal_start: None,
            escape_start: None,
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
            self.consumed += c.len_utf8();
        }
        // The answer goes out as it is written; one event per chunk
        // keeps the SSE traffic in step with the provider's deltas.
        if self.target == Some(Target::Answer) && !self.buf.is_empty() {
            events.push(ReplyEvent::Answer(std::mem::take(&mut self.buf)));
        }
        events
    }

    /// The plan code of the candidate being written, which is the newest
    /// one opened. Its card is the one still filling in.
    pub fn writing(&self) -> Option<&str> {
        self.writing.as_deref()
    }

    /// The envelope so far, completed so that it parses as JSON: the
    /// string the model is in the middle of is closed, a key with no
    /// value yet gets `null`, a trailing separator is dropped and every
    /// open array and object is closed. The result is what the model has
    /// actually written and nothing else, so a comparison read out of it
    /// is the real one, just short of its last rows.
    ///
    /// `None` when there is nothing to close yet. The text may still fail
    /// to parse (a number cut after its decimal point, say); the caller
    /// treats that as "no snapshot this time" and tries again on the next
    /// delta, a few characters later.
    pub fn close(&self, raw: &str) -> Option<String> {
        if self.stack.is_empty() {
            return None;
        }
        let mut out = String::with_capacity(raw.len() + self.stack.len() + 8);
        // A key with no value yet, or a number still being written, is
        // cut back to where it started; the `:` left behind becomes
        // `null` below, which reads as the field's default.
        let cut = match self.target {
            Some(_) if self.is_key => self.string_start,
            Some(_) if self.escape != Escape::None => self.escape_start,
            Some(_) => None,
            None => self.literal_start,
        };
        match cut {
            Some(at) if at <= raw.len() => out.push_str(&raw[..at]),
            _ => out.push_str(raw),
        }
        if self.target.is_some() && !self.is_key {
            out.push('"');
        }
        while out.ends_with(char::is_whitespace) {
            out.pop();
        }
        if out.ends_with(',') {
            out.pop();
        } else if out.ends_with(':') {
            out.push_str("null");
        }
        for frame in self.stack.iter().rev() {
            out.push(match frame {
                Frame::Object { .. } => '}',
                Frame::Array => ']',
            });
        }
        Some(out)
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
            '\\' => {
                self.escape = Escape::Slash;
                self.escape_start = Some(self.consumed);
            }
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
                    self.writing = Some(code.clone());
                    events.push(ReplyEvent::Candidate(code));
                }
            }
            Target::Ignore => {}
        }
    }

    /// A character outside any string: containers, separators, and the
    /// quote that opens the next string.
    fn in_structure(&mut self, c: char) {
        // Numbers, `true`, `false` and `null` carry nothing this reads,
        // but a snapshot has to know it is in the middle of one.
        if matches!(c, '{' | '[' | '}' | ']' | ',' | '"' | ':') || c.is_whitespace() {
            self.literal_start = None;
        } else if self.literal_start.is_none() {
            self.literal_start = Some(self.consumed);
        }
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
                self.string_start = Some(self.consumed);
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

    /// Every prefix of `raw` must close into parseable JSON, and what
    /// it parses to must be a prefix of the truth: never a row, code or
    /// character the model has not written.
    fn every_prefix_closes(raw: &str) {
        let whole: serde_json::Value = serde_json::from_str(raw).expect("the envelope is JSON");
        let mut scanner = ReplyScanner::new();
        let mut seen = String::new();
        for c in raw.chars() {
            scanner.push(&c.to_string());
            seen.push(c);
            let Some(closed) = scanner.close(&seen) else {
                continue;
            };
            let parsed: serde_json::Value = match serde_json::from_str(&closed) {
                Ok(v) => v,
                // A number cut mid-way is the one shape that cannot be
                // closed; the next character settles it.
                Err(_) => continue,
            };
            assert!(
                is_prefix_of(&parsed, &whole),
                "snapshot at {} characters is not part of the real envelope:\n{closed}",
                seen.chars().count()
            );
        }
        // The last one is the whole thing.
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&scanner.close(&seen).unwrap_or(seen)).ok(),
            Some(whole)
        );
    }

    /// Whether `part` is `whole` with trailing content not yet written:
    /// same values throughout, arrays possibly shorter, objects possibly
    /// missing keys, and the one string being written a prefix of its
    /// final text.
    fn is_prefix_of(part: &serde_json::Value, whole: &serde_json::Value) -> bool {
        use serde_json::Value;
        match (part, whole) {
            (Value::Object(p), Value::Object(w)) => p
                .iter()
                .all(|(k, v)| w.get(k).is_some_and(|wv| is_prefix_of(v, wv))),
            (Value::Array(p), Value::Array(w)) => {
                p.len() <= w.len() && p.iter().zip(w).all(|(a, b)| is_prefix_of(a, b))
            }
            (Value::String(p), Value::String(w)) => w.starts_with(p.as_str()),
            // A key reached before its value reads as null.
            (Value::Null, _) => true,
            (p, w) => p == w,
        }
    }

    #[test]
    fn a_comparison_closes_into_the_rows_written_so_far() {
        let raw = serde_json::json!({
            "answer": "",
            "comparison": {
                "candidates": [{
                    "code": "IB440C",
                    "content": [{"coverage": "covered", "dsv_page": 1,
                                 "dsv_topic": "Klasser och arv",
                                 "external_page": 2, "external_topic": "Classes",
                                 "overlap_percent": 0}],
                    "outcomes": [{"coverage": "partly", "dsv_outcome": "skriva program",
                                  "dsv_page": 1, "external_outcome": "write programs",
                                  "external_page": 2, "overlap_percent": 60}],
                    "verdict": "partial",
                    "verdict_reason": "Täcker programmeringen, \"men inte\" analysen.",
                }],
                "external_courses": [],
                "ruled_out": [],
                "rules": [],
                "summary": "En kandidat.",
            },
            "respond_with": "comparison",
        })
        .to_string();
        every_prefix_closes(&raw);
    }

    #[test]
    fn an_answer_closes_at_every_escape() {
        // A snapshot taken inside `\n`, `\u00e5` or `\"` must still close.
        let raw = r#"{"answer":"Rad\n\u00e5 \"citat\" \\ slut","comparison":{"candidates":[]},"respond_with":"answer"}"#;
        every_prefix_closes(raw);
    }

    #[test]
    fn the_candidate_being_written_is_the_newest_one() {
        let mut scanner = ReplyScanner::new();
        assert_eq!(scanner.writing(), None);
        scanner.push(r#"{"answer":"","comparison":{"candidates":[{"code":"IB130N","#);
        assert_eq!(scanner.writing(), Some("IB130N"));
        scanner.push(r#""verdict":"full"},{"code":"IB440C","#);
        assert_eq!(scanner.writing(), Some("IB440C"));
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
