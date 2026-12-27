use std::collections::HashMap;
use std::fmt;

#[derive(Default)]
pub struct CodeWriter {
    pub(super) buf: String,
    pub indent: usize,
}

impl CodeWriter {
    pub fn write(&mut self, s: &str) {
        for _ in 0..self.indent {
            self.buf.push_str("    ");
        }
        self.buf.push_str(s);
    }
    pub fn line(&mut self, s: &str) {
        self.write(s);
        self.blank();
    }
    pub(super) fn lines(&mut self, text: &str) {
        for line in text.split('\n') {
            if line.is_empty() {
                self.blank();
            } else {
                self.line(line);
            }
        }
    }

    pub(crate) fn ln(&mut self, args: fmt::Arguments<'_>) {
        self.lines(&args.to_string());
    }

    pub fn blank(&mut self) {
        self.buf.push('\n');
    }
    pub(super) fn append(&mut self, code: &str) {
        self.buf.push_str(code);
    }
    pub fn indent(&mut self) {
        self.indent += 1;
    }
    pub fn dedent(&mut self) {
        self.indent = self.indent.saturating_sub(1);
    }

    pub fn finish(self) -> String {
        self.buf
    }
}

#[derive(Default)]
pub(super) struct VersionBodies(HashMap<String, Vec<i128>>);

impl VersionBodies {
    pub(super) fn insert(&mut self, version: i128, body: super::Gen<'_>) {
        self.0.entry(body.w.finish()).or_default().push(version);
    }
    pub(super) fn into_groups(self) -> Vec<(String, Vec<i128>)> {
        let mut g: Vec<_> = self.0.into_iter().collect();
        g.sort_by_key(|(_, vs)| vs[0]);
        g
    }
}

pub(super) fn version_pattern(versions: &[i128]) -> String {
    let (mut out, mut it) = (Vec::new(), versions.iter().copied().peekable());
    while let Some(first) = it.next() {
        let mut last = first;
        while it.peek().is_some_and(|&n| last.checked_add(1) == Some(n)) {
            last = it.next().unwrap();
        }
        out.push(if first == last { first.to_string() } else { format!("{first}..={last}") });
    }
    out.join(" | ")
}
