#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
    pub fn join(self, other: Span) -> Span {
        Self { start: self.start.min(other.start), end: self.end.max(other.end) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

pub struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    pub fn new(source: &str) -> Self {
        let line_starts = std::iter::once(0).chain(source.bytes().enumerate().filter_map(|(i, b)| (b == b'\n').then_some(i + 1))).collect();
        Self { line_starts }
    }

    pub fn position(&self, source: &str, offset: usize) -> Position {
        let end = source.floor_char_boundary(offset);
        let line = self.line_starts.binary_search(&end).unwrap_or_else(|i| i - 1);
        Position { line: line as u32, character: source[self.line_starts[line]..end].encode_utf16().count() as u32 }
    }
}
