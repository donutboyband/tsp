//! Diagnostics located in the original `.ts` source.

use serde_json::{json, Value};

/// A byte range in the TS source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TsSpan {
    pub start: u32,
    pub end: u32,
}

impl TsSpan {
    pub fn new(start: u32, end: u32) -> TsSpan {
        TsSpan { start, end }
    }
}

impl From<oxc_span::Span> for TsSpan {
    fn from(s: oxc_span::Span) -> TsSpan {
        TsSpan {
            start: s.start,
            end: s.end,
        }
    }
}

/// A 1-based line and column (columns count characters).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCol {
    pub line: u32,
    pub col: u32,
}

/// Maps byte offsets of one file to lines and columns.
#[derive(Debug, Clone)]
pub struct LineIndex {
    starts: Vec<u32>,
    text: String,
}

impl LineIndex {
    pub fn new(text: &str) -> LineIndex {
        let mut starts = vec![0];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i as u32 + 1);
            }
        }
        LineIndex {
            starts,
            text: text.to_string(),
        }
    }

    pub fn line_col(&self, offset: u32) -> LineCol {
        let line = match self.starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let start = self.starts[line] as usize;
        let end = (offset as usize).min(self.text.len());
        let col = self
            .text
            .get(start..end)
            .map(|s| s.chars().count())
            .unwrap_or(0);
        LineCol {
            line: line as u32 + 1,
            col: col as u32 + 1,
        }
    }

    /// The text of 1-based line `line`, without its newline.
    pub fn line_text(&self, line: u32) -> &str {
        let i = (line as usize).saturating_sub(1);
        let Some(&start) = self.starts.get(i) else {
            return "";
        };
        let end = self
            .starts
            .get(i + 1)
            .map(|&e| e as usize - 1)
            .unwrap_or(self.text.len());
        self.text
            .get(start as usize..end)
            .unwrap_or("")
            .trim_end_matches('\r')
    }

    /// The byte offset of 1-based `line` and `col` (columns count characters).
    pub fn offset(&self, line: u32, col: u32) -> Option<u32> {
        let start = *self.starts.get((line as usize).checked_sub(1)?)?;
        let text = self.line_text(line);
        let byte = text
            .char_indices()
            .nth((col as usize).saturating_sub(1))
            .map(|(b, _)| b)
            .unwrap_or(text.len());
        Some(start + byte as u32)
    }
}

/// A located TS location, as printed to users.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub file: String,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

impl Location {
    pub fn from_span(file: &str, index: &LineIndex, span: TsSpan) -> Location {
        let a = index.line_col(span.start);
        let b = index.line_col(span.end);
        Location {
            file: file.to_string(),
            line: a.line,
            col: a.col,
            end_line: b.line,
            end_col: b.col,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({ "file": self.file, "line": self.line, "column": self.col, "endLine": self.end_line, "endColumn": self.end_col })
    }
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.col)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

/// One problem with a model, located in the TS source when possible.
#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub severity: Severity,
    /// A stable identifier, e.g. `tsp/no-async`.
    pub code: &'static str,
    /// What was found and why it can't be modeled.
    pub message: String,
    /// The allowed alternative.
    pub help: Option<String>,
    pub span: Option<TsSpan>,
}

impl Diagnostic {
    pub fn error(
        code: &'static str,
        span: impl Into<TsSpan>,
        message: impl Into<String>,
    ) -> Diagnostic {
        Diagnostic {
            severity: Severity::Error,
            code,
            message: message.into(),
            help: None,
            span: Some(span.into()),
        }
    }

    pub fn bare(code: &'static str, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            severity: Severity::Error,
            code,
            message: message.into(),
            help: None,
            span: None,
        }
    }

    pub fn help(mut self, help: impl Into<String>) -> Diagnostic {
        self.help = Some(help.into());
        self
    }

    pub fn location(&self, file: &str, index: &LineIndex) -> Option<Location> {
        self.span.map(|s| Location::from_span(file, index, s))
    }

    pub fn to_json(&self, file: &str, index: &LineIndex) -> Value {
        json!({
            "severity": match self.severity { Severity::Error => "error", Severity::Warning => "warning" },
            "code": self.code,
            "message": self.message,
            "help": self.help,
            "location": self.location(file, index).map(|l| l.to_json()),
        })
    }

    /// `file:line:col: error[code]: message`, the source line with a caret, and the help.
    pub fn render(&self, file: &str, index: &LineIndex, color: bool) -> String {
        let (red, bold, dim, cyan, reset) = if color {
            ("\x1b[31m", "\x1b[1m", "\x1b[2m", "\x1b[36m", "\x1b[0m")
        } else {
            ("", "", "", "", "")
        };
        let sev = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let mut out = String::new();
        match self.location(file, index) {
            Some(loc) => {
                out.push_str(&format!(
                    "{bold}{loc}: {red}{sev}{reset}{bold}[{}]: {}{reset}\n",
                    self.code, self.message
                ));
                let text = index.line_text(loc.line);
                let gutter = loc.line.to_string();
                out.push_str(&format!("{dim}{gutter} |{reset} {text}\n"));
                let width = if loc.end_line == loc.line {
                    (loc.end_col.saturating_sub(loc.col)).max(1)
                } else {
                    1
                };
                out.push_str(&format!(
                    "{dim}{} |{reset} {}{red}{}{reset}\n",
                    " ".repeat(gutter.len()),
                    " ".repeat(loc.col as usize - 1),
                    "^".repeat(width as usize)
                ));
            }
            None => out.push_str(&format!(
                "{bold}{file}: {red}{sev}{reset}{bold}[{}]: {}{reset}\n",
                self.code, self.message
            )),
        }
        if let Some(h) = &self.help {
            out.push_str(&format!("  {cyan}help:{reset} {h}\n"));
        }
        out
    }
}
