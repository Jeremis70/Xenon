//! Source locations shared by every compiler stage.
//!
//! This module sits at the bottom of the dependency graph: the frontend,
//! the middle end (THIR/MIR), diagnostics, and backends may all depend on it,
//! but it depends on nothing else in the compiler.

use std::path::{Path, PathBuf};

/// A half-open byte range `start..end` into the compiled source text.
///
/// Every file of a compilation occupies its own range of offsets in one
/// [`SourceMap`], so a span says which file it is in without carrying a
/// file identity: [`SourceMap::locate`] finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    /// A zero-width span at position 0, used as a placeholder when no source
    /// location is available (e.g. synthetic nodes in tests).
    pub const ZERO: Span = Span { start: 0, end: 0 };

    /// Creates a span covering `start..end`.
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// Returns the smallest span covering both `self` and `other`.
    pub fn to(self, other: Span) -> Span {
        Span {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }
}

/// A file of a compilation, by its position in the [`SourceMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId(u32);

impl FileId {
    /// The position of the file in its map.
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A source file and where its text starts in the offsets of its map.
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// The path the file was read from, as diagnostics show it.
    pub path: PathBuf,
    pub text: String,
    /// The offset of the file's first byte.
    pub base: usize,
}

impl SourceFile {
    /// The offsets of the file: its text, plus the end-of-file position.
    fn contains(&self, offset: usize) -> bool {
        self.base <= offset && offset <= self.base + self.text.len()
    }

    /// The 1-based line of the byte at local offset `offset`.
    pub fn line_of(&self, offset: usize) -> usize {
        let offset = offset.min(self.text.len());
        self.text.as_bytes()[..offset]
            .iter()
            .filter(|&&byte| byte == b'\n')
            .count()
            + 1
    }
}

/// Every source file of one compilation. Each file gets the offsets
/// `base..=base + len`, one past the previous file's end-of-file position,
/// so no two files share an offset, not even an empty one.
#[derive(Debug, Clone, Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
}

impl SourceMap {
    /// Adds a file and returns its id. Its spans start at
    /// `self.file(id).base`.
    pub fn add(&mut self, path: impl Into<PathBuf>, text: String) -> FileId {
        let base = self
            .files
            .last()
            .map_or(0, |last| last.base + last.text.len() + 1);
        let id = FileId(u32::try_from(self.files.len()).expect("fewer than 2^32 files"));
        self.files.push(SourceFile {
            path: path.into(),
            text,
            base,
        });
        id
    }

    pub fn file(&self, id: FileId) -> &SourceFile {
        &self.files[id.index()]
    }

    pub fn files(&self) -> impl Iterator<Item = (FileId, &SourceFile)> {
        self.files
            .iter()
            .enumerate()
            .map(|(index, file)| (FileId(index as u32), file))
    }

    /// The file `span` starts in, and the span relative to that file's
    /// text. A span running past the end of its file is cut there.
    pub fn locate(&self, span: Span) -> Option<(FileId, Span)> {
        let index = self
            .files
            .partition_point(|file| file.base + file.text.len() < span.start);
        let file = self
            .files
            .get(index)
            .filter(|file| file.contains(span.start))?;
        let start = span.start - file.base;
        let end = span
            .end
            .saturating_sub(file.base)
            .clamp(start, file.text.len());
        Some((FileId(index as u32), Span::new(start, end)))
    }

    /// The path of the file `id`, as diagnostics show it.
    pub fn path(&self, id: FileId) -> &Path {
        &self.file(id).path
    }
}
