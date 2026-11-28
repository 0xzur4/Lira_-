//! Dual GBNF Grammar & Incremental Streaming Speech Parser (Section 2.4 & Audit Fix #6).
//!
//! Resolves the Qwen3 `/no_think` vs `/think` GBNF collision:
//! - **Fast-Path (`/no_think`):** Strict GBNF forcing `"speech"` FIRST before `"tool_calls"`.
//!   [`SpeechStreamExtractor`] emits speech clauses incrementally as tokens arrive so
//!   `Piper`/`Kokoro` TTS begins speaking in `< 120 ms` while `"tool_calls"` still streams.
//! - **Slow-Path (`/think`):** GBNF allowing `<think>[^<]*</think>\n` followed by the JSON
//!   object (`{"speech": ..., "tool_calls": [...]}`), never colliding with `<think>` tags and
//!   never leaking internal reasoning into TTS speech chunks.

use lirai_proto::ToolCall;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Reasoning mode selecting which of the two GBNF grammars & Qwen3 suffixes to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingMode {
    /// Reflex fast-path (`/no_think`): immediate `"speech"`-first JSON, `< 350 ms` voice target.
    FastNoThink,
    /// Deep reasoning slow-path (`/think`): `<think>...</think>\n` + JSON, preceded by `< 150 ms` filler.
    SlowThink,
}

impl ThinkingMode {
    /// Qwen3 mode directive suffix appended to the user prompt (Section 2.4).
    #[must_use]
    pub const fn prompt_suffix(self) -> &'static str {
        match self {
            Self::FastNoThink => "/no_think",
            Self::SlowThink => "/think",
        }
    }

    /// Returns the exact GBNF grammar string for `llama-server` / `llama.cpp`.
    #[must_use]
    pub const fn gbnf_grammar(self) -> &'static str {
        match self {
            Self::FastNoThink => FAST_PATH_GBNF,
            Self::SlowThink => SLOW_PATH_GBNF,
        }
    }
}

/// Fast-Path (`/no_think`) GBNF Grammar: strictly forces `"speech"` BEFORE `"tool_calls"`.
pub const FAST_PATH_GBNF: &str = r#"root ::= json-obj
json-obj ::= "{" ws "\"speech\"" ws ":" ws string ws "," ws "\"tool_calls\"" ws ":" ws tool-call-array ws "}"
tool-call-array ::= "[" ws (tool-call (ws "," ws tool-call)*)? ws "]"
tool-call ::= "{" ws "\"tool\"" ws ":" ws string (ws "," ws "\"args\"" ws ":" ws value)? ws "}"
value ::= object | array | string | number | ("true" | "false" | "null")
object ::= "{" ws (string ws ":" ws value (ws "," ws string ws ":" ws value)*)? ws "}"
array ::= "[" ws (value (ws "," ws value)*)? ws "]"
string ::= "\"" ([^"\\\x7F\x00-\x1F] | "\\" (["\\bfnrt/] | "u" [0-9a-fA-F]{4}))* "\""
number ::= ("-"? ([0-9] | [1-9] [0-9]*)) ("." [0-9]+)? ([eE] [-+]? [0-9]+)?
ws ::= [ \t\n\r]*
"#;

/// Slow-Path (`/think`) GBNF Grammar: explicitly permits `<think>[^<]*</think>\n` before `json-obj`.
pub const SLOW_PATH_GBNF: &str = r#"root ::= "<think>" [^<]* "</think>\n" json-obj
json-obj ::= "{" ws "\"speech\"" ws ":" ws string ws "," ws "\"tool_calls\"" ws ":" ws tool-call-array ws "}"
tool-call-array ::= "[" ws (tool-call (ws "," ws tool-call)*)? ws "]"
tool-call ::= "{" ws "\"tool\"" ws ":" ws string (ws "," ws "\"args\"" ws ":" ws value)? ws "}"
value ::= object | array | string | number | ("true" | "false" | "null")
object ::= "{" ws (string ws ":" ws value (ws "," ws string ws ":" ws value)*)? ws "}"
array ::= "[" ws (value (ws "," ws value)*)? ws "]"
string ::= "\"" ([^"\\\x7F\x00-\x1F] | "\\" (["\\bfnrt/] | "u" [0-9a-fA-F]{4}))* "\""
number ::= ("-"? ([0-9] | [1-9] [0-9]*)) ("." [0-9]+)? ([eE] [-+]? [0-9]+)?
ws ::= [ \t\n\r]*
"#;

/// Decorates `prompt` with the exact Qwen3 `/no_think` or `/think` suffix if not already present.
#[must_use]
pub fn decorate_prompt(prompt: &str, mode: ThinkingMode) -> String {
    let suffix = mode.prompt_suffix();
    let trimmed = prompt.trim_end();
    if trimmed.ends_with(suffix) {
        trimmed.to_string()
    } else {
        format!("{trimmed}\n{suffix}")
    }
}

/// Errors produced while parsing or validating Dual GBNF SLM output.
#[derive(Debug, Error)]
pub enum GrammarError {
    #[error("Missing closing </think> tag in Slow-Path output")]
    UnclosedThinkBlock,
    #[error("Unexpected <think> block in Fast-Path (/no_think) output")]
    UnexpectedThinkBlockInFastPath,
    #[error("Missing JSON object in SLM output")]
    MissingJsonPayload,
    #[error("Fast-path violation: \"speech\" key must appear before \"tool_calls\"")]
    SpeechNotFirst,
    #[error("Invalid JSON payload: {0}")]
    InvalidJson(#[from] serde_json::Error),
}

/// Speech clause emitted incrementally during streaming before full generation completes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmittedSpeechClause {
    pub chunk_index: u32,
    pub text: String,
    pub is_final_speech: bool,
}

/// Fully parsed response after the token stream finishes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedSlmOutput {
    pub mode: ThinkingMode,
    pub thinking: Option<String>,
    pub speech: String,
    pub tool_calls: Vec<ToolCall>,
    pub speech_first_verified: bool,
    pub raw: String,
}

#[derive(Debug, Deserialize)]
struct WireSlmJson {
    speech: String,
    #[serde(default)]
    tool_calls: Vec<ToolCall>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtractStage {
    AwaitThinkOrJson,
    InsideThink,
    SeekSpeechKey,
    SeekSpeechColon,
    SeekSpeechOpenQuote,
    InsideSpeechString,
    DoneSpeech,
}

/// Incremental streaming parser that extracts `"speech"` clauses as tokens arrive,
/// letting `lirai-voice` start TTS in `< 120 ms` while `"tool_calls"` is still being generated.
#[derive(Debug)]
pub struct SpeechStreamExtractor {
    mode: ThinkingMode,
    raw: String,
    stage: ExtractStage,
    lookahead: String,
    in_escape: bool,
    unicode_buf: Option<String>,
    pending_clause: String,
    full_speech: String,
    chunk_index: u32,
    min_clause_chars: usize,
}

impl SpeechStreamExtractor {
    /// Creates a new incremental extractor for `mode`.
    #[must_use]
    pub fn new(mode: ThinkingMode) -> Self {
        Self {
            mode,
            raw: String::with_capacity(512),
            stage: if mode == ThinkingMode::SlowThink {
                ExtractStage::AwaitThinkOrJson
            } else {
                ExtractStage::SeekSpeechKey
            },
            lookahead: String::new(),
            in_escape: false,
            unicode_buf: None,
            pending_clause: String::new(),
            full_speech: String::new(),
            chunk_index: 0,
            min_clause_chars: 12,
        }
    }

    /// Feeds the next streamed token fragment and returns zero or more ready TTS speech clauses.
    pub fn push_token(&mut self, token: &str) -> Vec<EmittedSpeechClause> {
        self.raw.push_str(token);
        let mut emitted = Vec::new();

        for ch in token.chars() {
            match self.stage {
                ExtractStage::AwaitThinkOrJson => {
                    self.lookahead.push(ch);
                    if self.lookahead.ends_with("<think>") {
                        self.lookahead.clear();
                        self.stage = ExtractStage::InsideThink;
                    } else if ch == '{' && !self.lookahead.contains("<think") {
                        self.lookahead.clear();
                        self.stage = ExtractStage::SeekSpeechKey;
                    }
                }
                ExtractStage::InsideThink => {
                    self.lookahead.push(ch);
                    if self.lookahead.ends_with("</think>") {
                        self.lookahead.clear();
                        self.stage = ExtractStage::SeekSpeechKey;
                    } else if self.lookahead.len() > 32 {
                        let keep_from = self
                            .lookahead
                            .char_indices()
                            .rev()
                            .nth(10)
                            .map(|(i, _)| i)
                            .unwrap_or(0);
                        self.lookahead.drain(..keep_from);
                    }
                }
                ExtractStage::SeekSpeechKey => {
                    self.lookahead.push(ch);
                    if self.lookahead.ends_with("\"speech\"") {
                        self.lookahead.clear();
                        self.stage = ExtractStage::SeekSpeechColon;
                    } else if self.lookahead.len() > 64 {
                        let keep_from = self
                            .lookahead
                            .char_indices()
                            .rev()
                            .nth(16)
                            .map(|(i, _)| i)
                            .unwrap_or(0);
                        self.lookahead.drain(..keep_from);
                    }
                }
                ExtractStage::SeekSpeechColon => {
                    if ch == ':' {
                        self.stage = ExtractStage::SeekSpeechOpenQuote;
                    }
                }
                ExtractStage::SeekSpeechOpenQuote => {
                    if ch == '"' {
                        self.stage = ExtractStage::InsideSpeechString;
                    }
                }
                ExtractStage::InsideSpeechString => {
                    if let Some(ref mut hex_buf) = self.unicode_buf {
                        hex_buf.push(ch);
                        if hex_buf.len() == 4 {
                            if let Ok(code) = u32::from_str_radix(hex_buf, 16) {
                                if let Some(decoded) = char::from_u32(code) {
                                    self.push_speech_char(decoded, &mut emitted);
                                }
                            }
                            self.unicode_buf = None;
                        }
                        continue;
                    }

                    if self.in_escape {
                        self.in_escape = false;
                        match ch {
                            '"' => self.push_speech_char('"', &mut emitted),
                            '\\' => self.push_speech_char('\\', &mut emitted),
                            '/' => self.push_speech_char('/', &mut emitted),
                            'n' => self.push_speech_char('\n', &mut emitted),
                            'r' => self.push_speech_char('\r', &mut emitted),
                            't' => self.push_speech_char('\t', &mut emitted),
                            'u' => self.unicode_buf = Some(String::with_capacity(4)),
                            other => self.push_speech_char(other, &mut emitted),
                        }
                        continue;
                    }

                    match ch {
                        '\\' => self.in_escape = true,
                        '"' => {
                            let remainder = self.pending_clause.trim().to_string();
                            self.pending_clause.clear();
                            if !remainder.is_empty() || self.chunk_index == 0 {
                                emitted.push(EmittedSpeechClause {
                                    chunk_index: self.chunk_index,
                                    text: remainder,
                                    is_final_speech: true,
                                });
                                self.chunk_index += 1;
                            }
                            self.stage = ExtractStage::DoneSpeech;
                        }
                        normal => self.push_speech_char(normal, &mut emitted),
                    }
                }
                ExtractStage::DoneSpeech => {}
            }
        }

        emitted
    }

    fn push_speech_char(&mut self, ch: char, emitted: &mut Vec<EmittedSpeechClause>) {
        self.full_speech.push(ch);
        self.pending_clause.push(ch);

        let is_boundary = matches!(ch, '.' | '!' | '?' | ',' | ';' | '\n');
        let trimmed_len = self.pending_clause.trim().chars().count();
        if (is_boundary && trimmed_len >= self.min_clause_chars)
            || (ch == ' ' && trimmed_len >= 48)
        {
            let text = self.pending_clause.trim().to_string();
            self.pending_clause.clear();
            if !text.is_empty() {
                emitted.push(EmittedSpeechClause {
                    chunk_index: self.chunk_index,
                    text,
                    is_final_speech: false,
                });
                self.chunk_index += 1;
            }
        }
    }

    /// Returns `true` once the `"speech"` JSON value has completely closed.
    #[must_use]
    pub fn speech_finished(&self) -> bool {
        self.stage == ExtractStage::DoneSpeech
    }

    /// Validates and parses the complete raw SLM output once streaming finishes.
    pub fn finalize(self) -> Result<ParsedSlmOutput, GrammarError> {
        parse_complete_output(&self.raw, self.mode)
    }
}

/// Parses and validates a complete SLM response produced under `mode`.
pub fn parse_complete_output(raw: &str, mode: ThinkingMode) -> Result<ParsedSlmOutput, GrammarError> {
    let trimmed = raw.trim();

    let (thinking, json_slice) = match mode {
        ThinkingMode::FastNoThink => {
            if trimmed.starts_with("<think>") {
                return Err(GrammarError::UnexpectedThinkBlockInFastPath);
            }
            let start = trimmed.find('{').ok_or(GrammarError::MissingJsonPayload)?;
            (None, &trimmed[start..])
        }
        ThinkingMode::SlowThink => {
            if let Some(after_open) = trimmed.strip_prefix("<think>") {
                let close_idx = after_open
                    .find("</think>")
                    .ok_or(GrammarError::UnclosedThinkBlock)?;
                let think_text = after_open[..close_idx].trim().to_string();
                let after_close = &after_open[close_idx + "</think>".len()..];
                let start = after_close
                    .find('{')
                    .ok_or(GrammarError::MissingJsonPayload)?;
                (Some(think_text), &after_close[start..])
            } else {
                let start = trimmed.find('{').ok_or(GrammarError::MissingJsonPayload)?;
                (None, &trimmed[start..])
            }
        }
    };

    let speech_first_verified = validate_speech_before_tool_calls(json_slice);
    if !speech_first_verified {
        return Err(GrammarError::SpeechNotFirst);
    }

    let parsed: WireSlmJson = serde_json::from_str(json_slice)?;
    Ok(ParsedSlmOutput {
        mode,
        thinking,
        speech: parsed.speech,
        tool_calls: parsed.tool_calls,
        speech_first_verified,
        raw: raw.to_string(),
    })
}

/// Checks that `"speech"` appears strictly before `"tool_calls"` at the top level of the JSON payload.
#[must_use]
pub fn validate_speech_before_tool_calls(json_str: &str) -> bool {
    let Some(speech_idx) = json_str.find("\"speech\"") else {
        return false;
    };
    match json_str.find("\"tool_calls\"") {
        Some(tools_idx) => speech_idx < tools_idx,
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_path_gbnf_and_incremental_speech_streaming_before_tool_calls() {
        assert!(FAST_PATH_GBNF.contains(r#"\"speech\""#));
        assert!(
            FAST_PATH_GBNF.find(r#"\"speech\""#).unwrap()
                < FAST_PATH_GBNF.find(r#"\"tool_calls\""#).unwrap()
        );
        assert!(SLOW_PATH_GBNF.contains("<think>"));
        assert!(SLOW_PATH_GBNF.contains("</think>"));

        let mut extractor = SpeechStreamExtractor::new(ThinkingMode::FastNoThink);
        let tokens = [
            "{\"spe",
            "ech\": \"Siap, ",
            "saya ubah tema senja sekarang.",
            "\" , \"tool_calls\": [",
            "{\"tool\": \"ThemeUndo\"}",
            "]}",
        ];

        let mut early_clauses = Vec::new();
        for (idx, tok) in tokens.iter().enumerate() {
            let chunks = extractor.push_token(tok);
            if idx <= 2 {
                early_clauses.extend(chunks);
            }
        }

        // Speech clause MUST have streamed BEFORE tool_calls tokens arrived!
        assert!(
            !early_clauses.is_empty(),
            "expected incremental speech clause before tool_calls"
        );
        assert!(early_clauses[0].text.contains("tema senja"));

        let final_out = extractor.finalize().expect("finalize fast path");
        assert!(final_out.thinking.is_none());
        assert!(final_out.speech_first_verified);
        assert_eq!(final_out.tool_calls, vec![ToolCall::ThemeUndo]);
    }

    #[test]
    fn slow_path_parses_think_block_without_gbnf_collision_or_tts_leak() {
        let mut extractor = SpeechStreamExtractor::new(ThinkingMode::SlowThink);
        let stream = [
            "<think>",
            "Analisis langkah 1: cek jendela aktif. Langkah 2: buka Blender.",
            "</think>\n",
            "{\"speech\": \"Baik, saya siapkan proyek Blender Anda.\", ",
            "\"tool_calls\": [{\"tool\": \"WmAction\", \"args\": {\"action\": \"focus\", \"target_window\": \"blender\", \"layout\": null}}]}",
        ];

        let mut spoken_chunks = Vec::new();
        for tok in stream {
            spoken_chunks.extend(extractor.push_token(tok));
        }

        // Ensure zero thinking content leaked into spoken TTS chunks
        for chunk in &spoken_chunks {
            assert!(!chunk.text.contains("Analisis langkah 1"));
            assert!(!chunk.text.contains("<think>"));
        }
        assert!(spoken_chunks.iter().any(|c| c.text.contains("proyek Blender")));

        let parsed = extractor.finalize().expect("finalize slow path");
        assert!(parsed
            .thinking
            .as_deref()
            .unwrap()
            .contains("Analisis langkah 1"));
        assert_eq!(parsed.speech, "Baik, saya siapkan proyek Blender Anda.");
        assert_eq!(parsed.tool_calls.len(), 1);
    }

    #[test]
    fn rejects_tool_calls_before_speech_order() {
        let bad = r#"{"tool_calls": [], "speech": "terbalik"}"#;
        let err = parse_complete_output(bad, ThinkingMode::FastNoThink).unwrap_err();
        assert!(matches!(err, GrammarError::SpeechNotFirst));
    }
}
