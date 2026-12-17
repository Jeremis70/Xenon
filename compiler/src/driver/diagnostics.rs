use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use ariadne::{Color, Label, Report, ReportKind, Source};

use crate::driver::config::{ColorChoice, ErrorFormat};
use crate::driver::session::Session;
use crate::error::{LexError, ParseError, SemanticError};
use crate::middle::mir::analysis::{AnalysisErrors, KnownPanic};
use crate::source::{SourceMap, Span};

/// How bad a diagnostic is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

/// A single diagnostic to report.
struct Diagnostic {
    severity: Severity,
    /// Machine-readable category, reported as `code` in JSON output.
    code: &'static str,
    /// Human-readable category, e.g. `parse error`.
    kind: &'static str,
    /// What went wrong.
    message: String,
    /// The source range to underline, if the error has one.
    span: Option<Span>,
    /// Other source ranges that explain the error, each with what happens
    /// there. When there are any, they replace the label at `span`.
    labels: Vec<(Span, String)>,
    /// Label color in rendered reports.
    color: Color,
}

/// The source map of an emitter without sources.
static NO_SOURCES: std::sync::LazyLock<SourceMap> = std::sync::LazyLock::new(SourceMap::default);

/// The files of a source map as ariadne reads them, by the path shown,
/// borrowing their text.
struct SourceCache<'a> {
    files: HashMap<String, Source<&'a str>>,
}

impl<'a> SourceCache<'a> {
    fn new(sources: &'a SourceMap) -> Self {
        Self {
            files: sources
                .files()
                .map(|(_, file)| {
                    (
                        file.path.display().to_string(),
                        Source::from(file.text.as_str()),
                    )
                })
                .collect(),
        }
    }
}

impl<'a> ariadne::Cache<String> for SourceCache<'a> {
    type Storage = &'a str;

    fn fetch(&mut self, id: &String) -> Result<&Source<&'a str>, impl std::fmt::Debug> {
        self.files
            .get(id)
            .ok_or_else(|| format!("Failed to fetch source '{id}'"))
    }

    fn display<'b>(&self, id: &'b String) -> Option<impl std::fmt::Display + 'b> {
        Some(id)
    }
}

/// Reports diagnostics about the files of a source map in the session's
/// format. Each span is shown in the file it falls in.
pub struct Emitter<'a> {
    sources: &'a SourceMap,
    format: ErrorFormat,
    color: ColorChoice,
    /// What human reports read the files from: built at the first one,
    /// then shared by all.
    cache: RefCell<Option<SourceCache<'a>>>,
    /// How many times `cache` was built.
    cache_builds: Cell<usize>,
}

impl<'a> Emitter<'a> {
    /// An emitter for diagnostics located in the files of `sources`.
    pub fn new(session: &Session, sources: &'a SourceMap) -> Self {
        Self::with_format(sources, session.error_format, session.color)
    }

    fn with_format(sources: &'a SourceMap, format: ErrorFormat, color: ColorChoice) -> Self {
        Self {
            sources,
            format,
            color,
            cache: RefCell::new(None),
            cache_builds: Cell::new(0),
        }
    }

    /// An emitter for errors that are not located in any source.
    pub fn without_source(session: &Session) -> Emitter<'static> {
        Emitter::with_format(&NO_SOURCES, session.error_format, session.color)
    }

    /// Reports a warning at `span`.
    pub fn warning(&self, code: &'static str, message: String, span: Span) {
        self.emit(Diagnostic {
            severity: Severity::Warning,
            code,
            kind: "warning",
            message,
            span: Some(span),
            labels: Vec::new(),
            color: Color::Yellow,
        });
    }

    /// Reports at `span` a warning that `--warnings-as-errors` makes fail
    /// the build: an error, so that tools reading `"type"` see why.
    pub fn warning_as_error(&self, code: &'static str, message: String, span: Span) {
        self.emit(Diagnostic {
            severity: Severity::Error,
            code,
            kind: "warning treated as error",
            message,
            span: Some(span),
            labels: Vec::new(),
            color: Color::Red,
        });
    }

    pub fn lex_error(&self, err: &LexError) {
        self.emit(Diagnostic {
            severity: Severity::Error,
            code: "lex",
            kind: "lexing error",
            message: "invalid token".to_owned(),
            span: Some(err.span),
            labels: Vec::new(),
            color: Color::Red,
        });
    }

    pub fn parse_error(&self, err: &ParseError) {
        self.emit(Diagnostic {
            severity: Severity::Error,
            code: "parse",
            kind: "parse error",
            message: err.message.clone(),
            span: Some(err.span),
            labels: Vec::new(),
            color: Color::Red,
        });
    }

    /// Reports a file that could not be found or read, at the import that
    /// needs it if there is one.
    pub fn load_error(&self, err: &crate::loader::LoadError, span: Option<Span>) {
        self.emit(Diagnostic {
            severity: Severity::Error,
            code: "load",
            kind: "module error",
            message: err.to_string(),
            span,
            labels: Vec::new(),
            color: Color::Red,
        });
    }

    pub fn semantic_error(&self, err: &SemanticError) {
        self.emit(Diagnostic {
            severity: Severity::Error,
            code: "semantic",
            kind: "semantic error",
            message: err.to_string(),
            span: err.span(),
            labels: err.labels(),
            color: Color::Yellow,
        });
    }

    /// Reports every MIR flow error, each at its own source location.
    pub fn analysis_errors(&self, errors: &AnalysisErrors) {
        for error in &errors.0 {
            self.emit(Diagnostic {
                severity: Severity::Error,
                code: "mir-analysis",
                kind: "flow error",
                message: format!("in `{}`: {}", error.function, error.kind),
                span: Some(error.span),
                labels: error
                    .labels
                    .iter()
                    .map(|label| (label.span, label.message.clone()))
                    .collect(),
                color: Color::Red,
            });
        }
    }

    /// Reports every operation known to trap at runtime, each at its own
    /// source location.
    pub fn known_panics(&self, panics: &[KnownPanic]) {
        for panic in panics {
            self.emit(Diagnostic {
                severity: Severity::Error,
                code: "known-panic",
                kind: "known panic",
                message: format!("in `{}`: {panic}", panic.function),
                span: Some(panic.span),
                labels: Vec::new(),
                color: Color::Red,
            });
        }
    }

    /// Reports a failure of the compiler itself (an unsupported request, a
    /// backend or I/O error) rather than of the program being compiled.
    pub fn internal_error(&self, message: &str, code: &'static str) {
        self.emit(Diagnostic {
            severity: Severity::Error,
            code,
            kind: "compiler error",
            message: message.to_owned(),
            span: None,
            labels: Vec::new(),
            color: Color::Red,
        });
    }

    fn emit(&self, diagnostic: Diagnostic) {
        match self.format {
            ErrorFormat::Human => self.emit_human(diagnostic),
            ErrorFormat::Json => self.emit_json(diagnostic),
        }
    }

    /// The path of the file `span` is in, and the span within that file
    /// in characters. Human reports count characters: ariadne places the
    /// labels of other files wrongly when it counts bytes.
    fn locate(&self, span: Span) -> Option<(String, std::ops::Range<usize>)> {
        let (file, local) = self.sources.locate(span)?;
        let text = &self.sources.file(file).text;
        let chars = |byte: usize| {
            text.get(..byte)
                .map_or(byte, |before| before.chars().count())
        };
        Some((
            self.sources.path(file).display().to_string(),
            chars(local.start)..chars(local.end),
        ))
    }

    fn emit_human(&self, diagnostic: Diagnostic) {
        let report_kind = match diagnostic.severity {
            Severity::Error => ReportKind::Error,
            Severity::Warning => ReportKind::Warning,
        };
        // ariadne already writes "Warning:"; an error names its kind.
        let headline = match diagnostic.severity {
            Severity::Error => format!("{}: {}", diagnostic.kind, diagnostic.message),
            Severity::Warning => diagnostic.message.clone(),
        };
        let Some(primary) = diagnostic.span.and_then(|span| self.locate(span)) else {
            eprintln!("{headline}");
            return;
        };
        let Diagnostic {
            message,
            labels,
            color,
            ..
        } = diagnostic;
        let builder = Report::build(report_kind, primary.clone())
            .with_config(self.config())
            .with_message(headline);
        let report = if labels.is_empty() {
            builder.with_label(Label::new(primary).with_message(message).with_color(color))
        } else {
            builder.with_labels(labels.into_iter().enumerate().filter_map(
                |(order, (span, text))| {
                    let location = self.locate(span)?;
                    let label_color = if location == primary {
                        color
                    } else {
                        Color::Blue
                    };
                    Some(
                        Label::new(location)
                            .with_message(text)
                            .with_order(order as i32)
                            .with_color(label_color),
                    )
                },
            ))
        }
        .finish();
        let mut cache = self.cache.borrow_mut();
        let cache = cache.get_or_insert_with(|| {
            self.cache_builds.set(self.cache_builds.get() + 1);
            SourceCache::new(self.sources)
        });
        if report.eprint(cache).is_err() {
            eprintln!("error: (failed to render rich diagnostic)");
        }
    }

    /// A span as JSON: offsets within its file, its file, and its line.
    fn json_span(&self, span: Span) -> JsonSpan {
        match self.sources.locate(span) {
            Some((file, local)) => JsonSpan {
                start: local.start,
                end: local.end,
                file: Some(self.sources.path(file).display().to_string()),
                line: Some(self.sources.file(file).line_of(local.start)),
            },
            None => JsonSpan {
                start: span.start,
                end: span.end,
                file: None,
                line: None,
            },
        }
    }

    /// Writes `diagnostic` as one JSON line on stderr.
    fn emit_json(&self, diagnostic: Diagnostic) {
        let json = JsonDiagnostic {
            kind: match diagnostic.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            },
            message: diagnostic.message,
            span: diagnostic.span.map(|span| self.json_span(span)),
            labels: diagnostic
                .labels
                .into_iter()
                .map(|(span, message)| JsonLabel {
                    span: self.json_span(span),
                    message,
                })
                .collect(),
            code: diagnostic.code,
        };
        match serde_json::to_string(&json) {
            Ok(line) => eprintln!("{line}"),
            Err(e) => {
                eprintln!(r#"{{"type":"error","message":"failed to serialize diagnostic: {e}"}}"#)
            }
        }
    }

    /// Configures colour output based on the session's colour preference.
    fn config(&self) -> ariadne::Config {
        // `locate` gives character offsets.
        let config = ariadne::Config::default()
            .with_char_set(ariadne::CharSet::Unicode)
            .with_index_type(ariadne::IndexType::Char);
        match self.color {
            ColorChoice::Always => config.with_color(true),
            ColorChoice::Never => config.with_color(false),
            ColorChoice::Auto => config,
        }
    }
}

#[derive(serde::Serialize)]
struct JsonDiagnostic {
    #[serde(rename = "type")]
    kind: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    span: Option<JsonSpan>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    labels: Vec<JsonLabel>,
    code: &'static str,
}

#[derive(serde::Serialize)]
struct JsonLabel {
    span: JsonSpan,
    message: String,
}

#[derive(serde::Serialize)]
struct JsonSpan {
    /// Byte offsets within `file`.
    start: usize,
    end: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    /// The 1-based line of `start`.
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Human reports share one source cache, however many there are.
    #[test]
    fn human_reports_build_the_source_cache_once() {
        let mut sources = SourceMap::default();
        let text = "import a;\n".repeat(50);
        let file = sources.add("main.xe", text);
        let base = sources.file(file).base;
        let emitter = Emitter::with_format(&sources, ErrorFormat::Human, ColorChoice::Never);
        assert_eq!(emitter.cache_builds.get(), 0);
        for line in 0..50 {
            let start = base + line * 10;
            let span = Span::new(start, start + 8);
            emitter.warning("unused-import", "unused import `a`".to_owned(), span);
        }
        assert_eq!(emitter.cache_builds.get(), 1);
    }
}
