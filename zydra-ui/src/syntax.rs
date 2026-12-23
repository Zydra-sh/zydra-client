// SPDX-License-Identifier: AGPL-3.0-only
//! Syntax colours for code blocks and diffs: small hand lexers for a fixed
//! list of languages (no syntect in the guest image), plain text for every
//! other. A [`Lexer`] goes line by line and keeps what spans lines: block
//! comments (nested in Rust), Rust strings and raw strings, Python triple
//! quotes, TS template literals with their `${}` code, Go raw strings, TOML
//! multi-line strings, shell quotes and here-documents.
//!
//! Choices where a language has no obvious kind:
//! - JSON object keys and TOML keys are [`Tok::Type`]; their values keep
//!   their own kinds. TOML table headers (`[package]`, `[[bin]]`) are
//!   [`Tok::Keyword`].
//! - Shell variables (`$HOME`, `${x:-y}`, `$1`, also inside double quotes)
//!   and assigned names (`FOO=1`, `local x`) are [`Tok::Type`]; the command
//!   name of each command is [`Tok::Func`]; here-document words are
//!   [`Tok::Keyword`] and their bodies [`Tok::String`].
//! - Rust lifetimes and labels are [`Tok::Keyword`]; macro names (`vec!`)
//!   are [`Tok::Func`]; char and byte literals are [`Tok::String`].
//! - The `${` and `}` around a TS template's code are [`Tok::Keyword`];
//!   TS regular expression literals are [`Tok::String`].
//! - A capitalised name is a [`Tok::Type`] in Rust, TS, Python and Go, even
//!   when called (`Some(x)`, `new Map()`), except in Go, where a called
//!   capitalised name is an exported function ([`Tok::Func`]).

use std::ops::Range;

use crate::surface::St;
use crate::theme::Theme;

/// What a piece of code is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    Plain,
    Keyword,
    String,
    Number,
    /// A type or a constant-looking name.
    Type,
    /// A name being called.
    Func,
    Comment,
}

/// The languages with a lexer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Rust,
    /// TypeScript and JavaScript.
    Ts,
    Python,
    Sh,
    Json,
    Toml,
    Go,
}

impl Lang {
    /// The language of a fence's name (`rust`, `ts`, `bash`, ...) or of a
    /// file path by its extension (`src/lib.rs`).
    pub fn of(name: &str) -> Option<Lang> {
        let name = name.trim().to_ascii_lowercase();
        let ext = name.rsplit_once('.').map_or(name.as_str(), |(_, ext)| ext);
        Some(match ext {
            "rust" | "rs" => Lang::Rust,
            "ts" | "tsx" | "mts" | "cts" | "typescript" | "js" | "jsx" | "mjs" | "cjs" | "javascript" => Lang::Ts,
            "python" | "py" | "pyi" => Lang::Python,
            "sh" | "bash" | "shell" | "zsh" | "console" => Lang::Sh,
            "json" | "jsonc" | "jsonl" => Lang::Json,
            "toml" => Lang::Toml,
            "go" | "golang" => Lang::Go,
            _ => return None,
        })
    }
}

/// How a string closes: `n` times `q`, then `hashes` times `#`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Quote {
    q: u8,
    n: u8,
    hashes: u8,
    /// A `\` escapes the next character (and a last `\` carries a
    /// one-line string on to the next line).
    esc: bool,
    /// Goes on past the line's end without a `\` there.
    multi: bool,
    /// Shell `$name`s inside are variables.
    vars: bool,
}

impl Quote {
    const fn new(q: u8, n: u8, esc: bool, multi: bool) -> Self {
        Self { q, n, hashes: 0, esc, multi, vars: false }
    }
}

/// What an earlier line left open.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Open {
    /// A block comment this many deep.
    Comment(u32),
    Str(Quote),
    /// A shell here-document, until a line that is `word` (after leading
    /// tabs when `tabs`, for `<<-`).
    Heredoc { word: String, tabs: bool },
}

/// TS: a template literal's text, or the code in one of its `${}` with
/// this many `{` open inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Frame {
    Tpl,
    Code(u32),
}

/// A lexer for one block of code, fed its lines in order.
#[derive(Clone, Debug)]
pub struct Lexer {
    lang: Lang,
    open: Option<Open>,
    /// TS: the template literals open around here, innermost last.
    frames: Vec<Frame>,
    /// TOML: the open `[` and `{` of values, innermost last.
    nest: Vec<u8>,
    /// Shell: here-documents waiting for their turn, after the one open.
    heredocs: Vec<(String, bool)>,
    /// Shell: the last line ended in a `\`, so this one goes on its command.
    cont: bool,
}

type Toks = Vec<(Range<usize>, Tok)>;

impl Lexer {
    pub fn new(lang: Lang) -> Self {
        Self { lang, open: None, frames: Vec::new(), nest: Vec::new(), heredocs: Vec::new(), cont: false }
    }

    /// The pieces of `text`, one line, as byte ranges in order covering it,
    /// each on char boundaries, neighbours of one kind merged.
    pub fn line(&mut self, text: &str) -> Toks {
        let mut out = Vec::new();
        match self.lang {
            Lang::Sh => self.sh(text, &mut out),
            Lang::Toml => self.toml(text, &mut out),
            _ => self.code(text, &mut out),
        }
        out
    }

    /// Goes on with what the last line left open; where this line's own
    /// code starts (its end when it is still open after).
    fn resume(&mut self, t: &str, out: &mut Toks) -> usize {
        match self.open.take() {
            None => 0,
            Some(Open::Comment(depth)) => {
                let (end, depth) = comment_end(t.as_bytes(), 0, depth, self.lang == Lang::Rust);
                push(out, 0, end, Tok::Comment);
                if depth > 0 {
                    self.open = Some(Open::Comment(depth));
                }
                end
            }
            Some(Open::Str(q)) => self.string(t, 0, 0, q, out),
            Some(Open::Heredoc { word, tabs }) => {
                let body = if tabs { t.trim_start_matches('\t') } else { t };
                if body.trim_end_matches('\r') == word {
                    push(out, 0, t.len(), Tok::Keyword);
                    if !self.heredocs.is_empty() {
                        let (word, tabs) = self.heredocs.remove(0);
                        self.open = Some(Open::Heredoc { word, tabs });
                    }
                } else {
                    push(out, 0, t.len(), Tok::String);
                    self.open = Some(Open::Heredoc { word, tabs });
                }
                t.len()
            }
        }
    }

    /// A string from `start` whose body starts at `from`; where it ends,
    /// leaving it open when it goes on to the next line.
    fn string(&mut self, t: &str, start: usize, from: usize, q: Quote, out: &mut Toks) -> usize {
        let (end, closed, escaped_end) = if q.vars {
            sh_string(t.as_bytes(), start, from, q, out)
        } else {
            let scan = scan_string(t.as_bytes(), from, q);
            push(out, start, scan.0, Tok::String);
            scan
        };
        if !closed && (q.multi || escaped_end) {
            self.open = Some(Open::Str(q));
        }
        end
    }

    /// The quote of a string opening at `i` (after any prefix).
    fn quote(&self, b: &[u8], i: usize) -> Quote {
        let q = b[i];
        match self.lang {
            Lang::Python if b[i..].starts_with(&[q, q, q]) => Quote::new(q, 3, true, true),
            Lang::Rust => Quote::new(q, 1, true, true),
            _ => Quote::new(q, 1, true, false),
        }
    }

    /// Rust, TS, Python, Go and JSON.
    fn code(&mut self, t: &str, out: &mut Toks) {
        let b = t.as_bytes();
        let lang = self.lang;
        let slashes = lang != Lang::Python;
        let mut i = self.resume(t, out);
        // The name after `fn`, `def`, `function`, `func` is a Func.
        let mut fn_next = false;
        // TS: a `/` here starts a regular expression, not a division.
        let mut regex_ok = true;
        while i < b.len() {
            if lang == Lang::Ts && self.frames.last() == Some(&Frame::Tpl) {
                i = self.template(b, i, out);
                fn_next = false;
                regex_ok = false;
                continue;
            }
            let c = b[i];
            let start = i;
            if is_space(c) {
                i = space_end(b, i);
                push(out, start, i, Tok::Plain);
                continue;
            }
            if (slashes && b[i..].starts_with(b"//")) || (lang == Lang::Python && c == b'#') {
                push(out, i, b.len(), Tok::Comment);
                return;
            }
            if slashes && b[i..].starts_with(b"/*") {
                let (end, depth) = comment_end(b, i + 2, 1, lang == Lang::Rust);
                push(out, i, end, Tok::Comment);
                if depth > 0 {
                    self.open = Some(Open::Comment(depth));
                }
                i = end;
                continue;
            }
            if ident_start(t, i, lang == Lang::Ts) {
                let (end, after_fn, after_regex) = self.word(t, i, fn_next, out);
                i = end;
                fn_next = after_fn;
                regex_ok = after_regex;
                continue;
            }
            let digit_at = |j: usize| b.get(j).is_some_and(u8::is_ascii_digit);
            let mut after_regex = false;
            match c {
                b'"' if lang == Lang::Json => {
                    let (end, ..) = scan_string(b, i + 1, Quote::new(b'"', 1, true, false));
                    let key = b.get(space_end(b, end)) == Some(&b':');
                    push(out, i, end, if key { Tok::Type } else { Tok::String });
                    i = end;
                }
                b'\'' if lang == Lang::Rust => {
                    let (end, tok) = rust_quote(t, i);
                    push(out, i, end, tok);
                    i = end;
                }
                b'"' | b'\'' if lang != Lang::Json => {
                    let q = self.quote(b, i);
                    i = self.string(t, i, i + q.n as usize, q, out);
                }
                b'`' if lang == Lang::Ts => {
                    push(out, i, i + 1, Tok::String);
                    self.frames.push(Frame::Tpl);
                    i += 1;
                }
                b'`' if lang == Lang::Go => i = self.string(t, i, i + 1, Quote::new(b'`', 1, false, true), out),
                _ if c.is_ascii_digit()
                    || (c == b'.' && matches!(lang, Lang::Ts | Lang::Python | Lang::Go) && digit_at(i + 1))
                    || (c == b'-' && lang == Lang::Json && digit_at(i + 1)) =>
                {
                    i = number_end(b, i);
                    push(out, start, i, Tok::Number);
                }
                b'/' if lang == Lang::Ts && regex_ok && regex_end(b, i).is_some() => {
                    i = regex_end(b, i).expect("checked");
                    push(out, start, i, Tok::String);
                }
                b'{' if lang == Lang::Ts => {
                    if let Some(Frame::Code(depth)) = self.frames.last_mut() {
                        *depth += 1;
                    }
                    push(out, i, i + 1, Tok::Plain);
                    i += 1;
                    after_regex = true;
                }
                b'}' if lang == Lang::Ts => {
                    let tok = match self.frames.last_mut() {
                        Some(Frame::Code(0)) => {
                            self.frames.pop();
                            Tok::Keyword
                        }
                        Some(Frame::Code(depth)) => {
                            *depth -= 1;
                            Tok::Plain
                        }
                        _ => Tok::Plain,
                    };
                    push(out, i, i + 1, tok);
                    i += 1;
                }
                _ => {
                    i += char_len(t, i);
                    push(out, start, i, Tok::Plain);
                    after_regex = !matches!(c, b')' | b']');
                }
            }
            fn_next = fn_next && c == b'*' && lang == Lang::Ts;
            regex_ok = after_regex;
        }
    }

    /// TS: template text from `i`, up to its closing backtick, a `${` or
    /// the line's end.
    fn template(&mut self, b: &[u8], i: usize, out: &mut Toks) -> usize {
        let mut j = i;
        while j < b.len() {
            match b[j] {
                b'\\' => j += escape_len(b, j),
                b'`' => {
                    push(out, i, j + 1, Tok::String);
                    self.frames.pop();
                    return j + 1;
                }
                b'$' if b.get(j + 1) == Some(&b'{') => {
                    push(out, i, j, Tok::String);
                    push(out, j, j + 2, Tok::Keyword);
                    self.frames.push(Frame::Code(0));
                    return j + 2;
                }
                _ => j += 1,
            }
        }
        push(out, i, b.len(), Tok::String);
        b.len()
    }

    /// A name at `i` (or a prefixed string, `r#"`, `b'x'`, `f"`); its end,
    /// whether a function's name comes next, and whether a TS `/` after it
    /// starts a regular expression.
    fn word(&mut self, t: &str, i: usize, fn_next: bool, out: &mut Toks) -> (usize, bool, bool) {
        let b = t.as_bytes();
        let lang = self.lang;
        let end = ident_end(t, i, lang == Lang::Ts);
        let word = &t[i..end];
        let next = b.get(end).copied();
        match lang {
            Lang::Rust => {
                if matches!(word, "b" | "c") && next == Some(b'"') {
                    return (self.string(t, i, end + 1, Quote::new(b'"', 1, true, true), out), false, false);
                }
                if word == "b" && next == Some(b'\'') {
                    let (quote_end, tok) = rust_quote(t, end);
                    if tok == Tok::String {
                        push(out, i, quote_end, Tok::String);
                        return (quote_end, false, false);
                    }
                }
                if matches!(word, "r" | "br" | "cr") {
                    let hashes = b[end..].iter().take_while(|&&c| c == b'#').count();
                    if hashes <= usize::from(u8::MAX) && b.get(end + hashes) == Some(&b'"') {
                        let q = Quote { hashes: hashes as u8, ..Quote::new(b'"', 1, false, true) };
                        return (self.string(t, i, end + hashes + 1, q, out), false, false);
                    }
                    if word == "r" && hashes == 1 && ident_start(t, end + 1, false) {
                        let raw_end = ident_end(t, end + 1, false);
                        push(out, i, raw_end, Tok::Plain);
                        return (raw_end, false, false);
                    }
                }
            }
            Lang::Python if word.len() <= 2 && word.bytes().all(|c| b"rRbBuUfF".contains(&c)) && matches!(next, Some(b'"' | b'\'')) => {
                let q = self.quote(b, end);
                return (self.string(t, i, end + q.n as usize, q, out), false, false);
            }
            _ => {}
        }
        let capital = lang != Lang::Json && word.chars().next().is_some_and(char::is_uppercase);
        let tok = if keyword(lang, word) {
            Tok::Keyword
        } else if lang == Lang::Json {
            Tok::Plain
        } else if fn_next || (lang == Lang::Rust && next == Some(b'!') && b.get(end + 1) != Some(&b'=')) {
            Tok::Func
        } else if capital && lang != Lang::Go {
            Tok::Type
        } else if next == Some(b'(') {
            Tok::Func
        } else if capital || builtin_type(lang, word) {
            Tok::Type
        } else {
            Tok::Plain
        };
        push(out, i, end, tok);
        let kw = tok == Tok::Keyword;
        (
            end,
            kw && matches!(word, "fn" | "def" | "function" | "func"),
            kw && !matches!(word, "this" | "super" | "true" | "false" | "null" | "undefined"),
        )
    }

    fn sh(&mut self, t: &str, out: &mut Toks) {
        let b = t.as_bytes();
        let cont = std::mem::take(&mut self.cont);
        let mut i = self.resume(t, out);
        // The next word names a command.
        let mut cmd = i == 0 && !cont;
        // Inside an assignment's value: its quotes and `$`s leave `cmd`.
        let mut assigning = false;
        let mut fn_next = false;
        let mut expect_in = false;
        // After `export`, `local`, ...: names are being declared.
        let mut declaring = false;
        while i < b.len() {
            let c = b[i];
            let start = i;
            if is_space(c) {
                i = space_end(b, i);
                push(out, start, i, Tok::Plain);
                assigning = false;
                continue;
            }
            let word_start = i == 0 || is_space(b[i - 1]) || matches!(b[i - 1], b';' | b'&' | b'|' | b'(' | b')');
            match c {
                b'#' if word_start => {
                    push(out, i, b.len(), Tok::Comment);
                    i = b.len();
                }
                b'\'' => i = self.string(t, i, i + 1, Quote::new(b'\'', 1, false, true), out),
                b'"' => i = self.string(t, i, i + 1, Quote { vars: true, ..Quote::new(b'"', 1, true, true) }, out),
                b'$' if b.get(i + 1) == Some(&b'\'') => i = self.string(t, i, i + 2, Quote::new(b'\'', 1, true, true), out),
                b'$' if b.get(i + 1) == Some(&b'(') => {
                    push(out, i, i + 2, Tok::Plain);
                    i += 2;
                    cmd = true;
                    continue;
                }
                b'$' if var_len(b, i) > 0 => {
                    i += var_len(b, i);
                    push(out, start, i, Tok::Type);
                }
                b'\\' => {
                    if i + 1 == b.len() {
                        self.cont = true;
                    }
                    i += 1 + if i + 1 < b.len() { char_len(t, i + 1) } else { 0 };
                    push(out, start, i, Tok::Plain);
                }
                b'<' if b[i..].starts_with(b"<<") && b.get(i + 2) != Some(&b'<') => i = self.heredoc(t, i, out),
                b';' | b'|' | b'(' | b'`' | b'&' | b'{' | b'}' | b')' | b'<' | b'>' | b'$' => {
                    push(out, i, i + 1, Tok::Plain);
                    let redirect = c == b'&' && (matches!(b.get(i + 1), Some(b'>')) || (i > 0 && matches!(b[i - 1], b'>' | b'<')));
                    if matches!(c, b';' | b'|' | b'(' | b'`') || (c == b'&' && !redirect) || (c == b'{' && b.get(i + 1).is_none_or(|&n| is_space(n))) {
                        cmd = true;
                        expect_in = false;
                        declaring = false;
                    } else if matches!(c, b')' | b'}') {
                        cmd = false;
                    }
                    i += 1;
                    continue;
                }
                _ => {
                    let end = i + b[i..].iter().take_while(|&&c| !is_space(c) && !sh_special(c)).count();
                    let word = &t[i..end];
                    let name_len = word.bytes().take_while(|&c| c.is_ascii_alphanumeric() || c == b'_').count();
                    if (cmd || declaring) && name_len > 0 && !word.as_bytes()[0].is_ascii_digit() && word.as_bytes().get(name_len) == Some(&b'=') {
                        push(out, i, i + name_len, Tok::Type);
                        push(out, i + name_len, end, Tok::Plain);
                        i = end;
                        assigning = true;
                        continue;
                    }
                    let tok = if word.bytes().all(|c| c.is_ascii_digit()) {
                        Tok::Number
                    } else if sh_keyword(word) && (cmd || (word == "in" && expect_in)) {
                        match word {
                            "for" | "case" | "select" => expect_in = true,
                            "function" => fn_next = true,
                            "export" | "local" | "declare" | "readonly" | "typeset" => declaring = true,
                            _ => {}
                        }
                        cmd = matches!(word, "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "time");
                        if word == "in" {
                            expect_in = false;
                        }
                        i = end;
                        push(out, start, end, Tok::Keyword);
                        continue;
                    } else if fn_next || b[end..].starts_with(b"()") {
                        fn_next = false;
                        Tok::Func
                    } else if declaring && word.as_bytes()[0].is_ascii_alphabetic() {
                        Tok::Type
                    } else if cmd {
                        Tok::Func
                    } else {
                        Tok::Plain
                    };
                    push(out, i, end, tok);
                    i = end;
                }
            }
            if !assigning {
                cmd = false;
            }
        }
        if self.open.is_none() && !self.heredocs.is_empty() {
            let (word, tabs) = self.heredocs.remove(0);
            self.open = Some(Open::Heredoc { word, tabs });
        }
    }

    /// Shell: `<<WORD`, `<<-'WORD'`, ... at `i`; the body starts on the next
    /// line.
    fn heredoc(&mut self, t: &str, i: usize, out: &mut Toks) -> usize {
        let b = t.as_bytes();
        let mut j = i + 2;
        let tabs = b.get(j) == Some(&b'-');
        j = space_end(b, j + usize::from(tabs));
        let (word, end) = match b.get(j) {
            Some(&q @ (b'\'' | b'"')) => match b[j + 1..].iter().position(|&c| c == q) {
                Some(at) => (&t[j + 1..j + 1 + at], j + at + 2),
                None => ("", j),
            },
            _ => {
                let from = j + usize::from(b.get(j) == Some(&b'\\'));
                let end = from + b[from..].iter().take_while(|&&c| !is_space(c) && !sh_special(c)).count();
                (&t[from..end], end)
            }
        };
        if word.is_empty() {
            push(out, i, i + 2, Tok::Plain);
            return i + 2;
        }
        push(out, i, j, Tok::Plain);
        push(out, j, end, Tok::Keyword);
        self.heredocs.push((word.to_owned(), tabs));
        end
    }

    fn toml(&mut self, t: &str, out: &mut Toks) {
        let b = t.as_bytes();
        let mut i = self.resume(t, out);
        // Only spaces so far: a `[` here is a table header.
        let mut first = i == 0;
        // A key comes next.
        let mut key = i == 0 && self.nest.last() != Some(&b'[');
        while i < b.len() {
            let c = b[i];
            let start = i;
            if is_space(c) {
                i = space_end(b, i);
                push(out, start, i, Tok::Plain);
                continue;
            }
            if c == b'#' {
                push(out, i, b.len(), Tok::Comment);
                return;
            }
            if first && c == b'[' && self.nest.is_empty() {
                i = header_end(b, i);
                push(out, start, i, Tok::Keyword);
                first = false;
                key = false;
                continue;
            }
            first = false;
            if key && (bare_key(c) || c == b'"' || c == b'\'') {
                i = toml_key(b, i, out);
                key = false;
                continue;
            }
            match c {
                b'"' | b'\'' => {
                    let n = if b[i..].starts_with(&[c, c, c]) { 3 } else { 1 };
                    i = self.string(t, i, i + n as usize, Quote::new(c, n, c == b'"', n == 3), out);
                }
                b'[' | b'{' | b']' | b'}' | b',' => {
                    match c {
                        b'[' | b'{' => {
                            self.nest.push(c);
                            key = c == b'{';
                        }
                        b',' => key = self.nest.last() == Some(&b'{'),
                        _ => {
                            self.nest.pop();
                        }
                    }
                    push(out, i, i + 1, Tok::Plain);
                    i += 1;
                }
                _ if c.is_ascii_digit() || (matches!(c, b'+' | b'-') && b.get(i + 1).is_some_and(u8::is_ascii_alphanumeric)) => {
                    i += 1 + b[i + 1..].iter().take_while(|&&d| d.is_ascii_alphanumeric() || matches!(d, b'_' | b':' | b'.' | b'+' | b'-')).count();
                    push(out, start, i, Tok::Number);
                }
                _ if c.is_ascii_alphabetic() => {
                    i += b[i..].iter().take_while(|&&d| bare_key(d)).count();
                    let tok = match &t[start..i] {
                        "true" | "false" => Tok::Keyword,
                        "inf" | "nan" => Tok::Number,
                        _ => Tok::Plain,
                    };
                    push(out, start, i, tok);
                }
                _ => {
                    i += char_len(t, i);
                    push(out, start, i, Tok::Plain);
                }
            }
        }
    }
}

fn push(out: &mut Toks, start: usize, end: usize, tok: Tok) {
    if start >= end {
        return;
    }
    match out.last_mut() {
        Some((last, kind)) if *kind == tok && last.end == start => last.end = end,
        _ => out.push((start..end, tok)),
    }
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | 0x0b | 0x0c)
}

fn space_end(b: &[u8], i: usize) -> usize {
    i + b[i.min(b.len())..].iter().take_while(|&&c| is_space(c)).count()
}

/// The length of the char at `i`, a char boundary.
fn char_len(t: &str, i: usize) -> usize {
    t[i..].chars().next().map_or(1, char::len_utf8)
}

/// How far a `\` at `j` and what it escapes reach; a non-ASCII char after
/// it is left to the byte scan, which never stops inside one.
fn escape_len(b: &[u8], j: usize) -> usize {
    if b.get(j + 1).is_some_and(u8::is_ascii) { 2 } else { 1 }
}

fn ident_start(t: &str, i: usize, dollar: bool) -> bool {
    match t.as_bytes().get(i) {
        Some(&c) if c.is_ascii() => c.is_ascii_alphabetic() || c == b'_' || (dollar && c == b'$'),
        Some(_) => t[i..].chars().next().is_some_and(char::is_alphabetic),
        None => false,
    }
}

fn ident_end(t: &str, mut i: usize, dollar: bool) -> usize {
    let b = t.as_bytes();
    while let Some(&c) = b.get(i) {
        if c.is_ascii_alphanumeric() || c == b'_' || (dollar && c == b'$') {
            i += 1;
        } else if !c.is_ascii() && t[i..].chars().next().is_some_and(char::is_alphanumeric) {
            i += char_len(t, i);
        } else {
            break;
        }
    }
    i
}

/// A string body from `j`: where it ends (past its closing, or the line's
/// end), whether it closed, and whether the line ends in an escaping `\`.
fn scan_string(b: &[u8], mut j: usize, q: Quote) -> (usize, bool, bool) {
    while j < b.len() {
        let c = b[j];
        if q.esc && c == b'\\' {
            if j + 1 == b.len() {
                return (b.len(), false, true);
            }
            j += escape_len(b, j);
        } else if c == q.q && closes(b, j, q) {
            return (j + usize::from(q.n) + usize::from(q.hashes), true, false);
        } else {
            j += 1;
        }
    }
    (b.len(), false, false)
}

fn closes(b: &[u8], j: usize, q: Quote) -> bool {
    let (n, h) = (usize::from(q.n), usize::from(q.hashes));
    b.len() >= j + n + h && b[j..j + n].iter().all(|&c| c == q.q) && b[j + n..j + n + h].iter().all(|&c| c == b'#')
}

/// Shell double quotes from `start`, body from `from`, with their variables.
fn sh_string(b: &[u8], start: usize, from: usize, q: Quote, out: &mut Toks) -> (usize, bool, bool) {
    let mut seg = start;
    let mut j = from;
    while j < b.len() {
        match b[j] {
            b'\\' if j + 1 == b.len() => {
                push(out, seg, b.len(), Tok::String);
                return (b.len(), false, true);
            }
            b'\\' => j += escape_len(b, j),
            c if c == q.q => {
                push(out, seg, j + 1, Tok::String);
                return (j + 1, true, false);
            }
            b'$' if var_len(b, j) > 0 => {
                let n = var_len(b, j);
                push(out, seg, j, Tok::String);
                push(out, j, j + n, Tok::Type);
                j += n;
                seg = j;
            }
            _ => j += 1,
        }
    }
    push(out, seg, b.len(), Tok::String);
    (b.len(), false, false)
}

/// The length of a shell variable at `i` (a `$`): `$name`, `${...}`, `$1`,
/// `$@`, ...; 0 when the `$` is just a `$`.
fn var_len(b: &[u8], i: usize) -> usize {
    match b.get(i + 1) {
        Some(b'{') => {
            let mut depth = 0usize;
            for (at, &c) in b[i + 1..].iter().enumerate() {
                match c {
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            return at + 2;
                        }
                    }
                    _ => {}
                }
            }
            b.len() - i
        }
        Some(&c) if c.is_ascii_alphabetic() || c == b'_' => 1 + b[i + 1..].iter().take_while(|&&c| c.is_ascii_alphanumeric() || c == b'_').count(),
        Some(&c) if c.is_ascii_digit() || matches!(c, b'@' | b'*' | b'#' | b'?' | b'$' | b'!' | b'-') => 2,
        _ => 0,
    }
}

/// Bytes that end a shell word.
fn sh_special(c: u8) -> bool {
    matches!(c, b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' | b'\'' | b'"' | b'$' | b'\\' | b'`' | b'{' | b'}')
}

/// The end of a block comment whose body starts at `j`, `depth` deep, and
/// the depth left open at the line's end.
fn comment_end(b: &[u8], mut j: usize, mut depth: u32, nests: bool) -> (usize, u32) {
    while j < b.len() {
        if b[j..].starts_with(b"*/") {
            depth -= 1;
            j += 2;
            if depth == 0 {
                return (j, 0);
            }
        } else if nests && b[j..].starts_with(b"/*") {
            depth = depth.saturating_add(1);
            j += 2;
        } else {
            j += 1;
        }
    }
    (b.len(), depth)
}

/// A number at `i`: `0x1F_u8`, `1_000`, `2.5e-3f64`, `.5`, `-1` (JSON),
/// `10n`, `1.5i`, with any suffix.
fn number_end(b: &[u8], i: usize) -> usize {
    let digits = |j: usize| j + b[j..].iter().take_while(|&&c| c.is_ascii_digit() || c == b'_').count();
    let mut j = i + usize::from(b[i] == b'-');
    if b[j] == b'0' && matches!(b.get(j + 1), Some(b'x' | b'X' | b'o' | b'O' | b'b' | b'B')) && b.get(j + 2).is_some_and(|c| c.is_ascii_hexdigit()) {
        j += 2;
    } else {
        j = digits(j);
        if b.get(j) == Some(&b'.') && b.get(j + 1).is_some_and(u8::is_ascii_digit) {
            j = digits(j + 1);
        }
        if matches!(b.get(j), Some(b'e' | b'E')) {
            let k = j + 1 + usize::from(matches!(b.get(j + 1), Some(b'+' | b'-')));
            if b.get(k).is_some_and(u8::is_ascii_digit) {
                j = digits(k);
            }
        }
    }
    j + b[j..].iter().take_while(|&&c| c.is_ascii_alphanumeric() || c == b'_').count()
}

/// Rust: a `'` at `i` opens a char literal (`'x'`, `'\n'`, `'é'`), a
/// lifetime or label (`'a`), or neither.
fn rust_quote(t: &str, i: usize) -> (usize, Tok) {
    let b = t.as_bytes();
    if b.get(i + 1) == Some(&b'\\') {
        return (scan_string(b, i + 1, Quote::new(b'\'', 1, true, false)).0, Tok::String);
    }
    if let Some(c) = t[i + 1..].chars().next() {
        let after = i + 1 + c.len_utf8();
        if b.get(after) == Some(&b'\'') {
            return (after + 1, Tok::String);
        }
        if ident_start(t, i + 1, false) {
            return (ident_end(t, i + 1, false), Tok::Keyword);
        }
    }
    (i + 1, Tok::Plain)
}

/// TS: the end of a regular expression opening at `i` (with its flags), if
/// it closes on this line.
fn regex_end(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    let mut class = false;
    while j < b.len() {
        match b[j] {
            b'\\' => j += escape_len(b, j),
            b'[' => {
                class = true;
                j += 1;
            }
            b']' => {
                class = false;
                j += 1;
            }
            b'/' if !class => return Some(j + 1 + b[j + 1..].iter().take_while(|c| c.is_ascii_alphabetic()).count()),
            _ => j += 1,
        }
    }
    None
}

fn bare_key(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

/// TOML: a key at `i`, dotted (`a."b c".d`), each part a Type.
fn toml_key(b: &[u8], mut i: usize, out: &mut Toks) -> usize {
    loop {
        let start = i;
        i = match b.get(i) {
            Some(&q @ (b'"' | b'\'')) => scan_string(b, i + 1, Quote::new(q, 1, q == b'"', false)).0,
            _ => i + b[i..].iter().take_while(|&&c| bare_key(c)).count(),
        };
        if i == start {
            return i;
        }
        push(out, start, i, Tok::Type);
        let dot = space_end(b, i);
        if b.get(dot) != Some(&b'.') {
            return i;
        }
        let next = space_end(b, dot + 1);
        push(out, i, next, Tok::Plain);
        i = next;
    }
}

/// TOML: the end of a `[table]` or `[[array]]` header at `i`.
fn header_end(b: &[u8], mut j: usize) -> usize {
    while j < b.len() {
        match b[j] {
            q @ (b'"' | b'\'') => j = scan_string(b, j + 1, Quote::new(q, 1, q == b'"', false)).0,
            b']' => return j + 1 + usize::from(b.get(j + 1) == Some(&b']')),
            _ => j += 1,
        }
    }
    j
}

fn keyword(lang: Lang, w: &str) -> bool {
    match lang {
        Lang::Rust => matches!(
            w,
            "as" | "async" | "await" | "break" | "const" | "continue" | "crate" | "dyn" | "else" | "enum" | "extern" | "false" | "fn" | "for" | "if" | "impl" | "in" | "let" | "loop" | "match" | "mod" | "move" | "mut" | "pub" | "ref" | "return" | "self" | "static" | "struct" | "super" | "trait" | "true" | "type" | "unsafe" | "use" | "where" | "while"
        ),
        Lang::Ts => matches!(
            w,
            "abstract" | "as" | "async" | "await" | "break" | "case" | "catch" | "class" | "const" | "continue" | "debugger" | "declare" | "default" | "delete" | "do" | "else" | "enum" | "export" | "extends" | "false" | "finally" | "for" | "from" | "function" | "if" | "implements" | "import" | "in" | "instanceof" | "interface" | "keyof" | "let" | "namespace" | "new" | "null" | "of" | "private" | "protected" | "public" | "readonly" | "return" | "satisfies" | "static" | "super" | "switch" | "this" | "throw" | "true" | "try" | "type" | "typeof" | "undefined" | "var" | "void" | "while" | "yield"
        ),
        Lang::Python => matches!(
            w,
            "and" | "as" | "assert" | "async" | "await" | "break" | "class" | "continue" | "def" | "del" | "elif" | "else" | "except" | "False" | "finally" | "for" | "from" | "global" | "if" | "import" | "in" | "is" | "lambda" | "None" | "nonlocal" | "not" | "or" | "pass" | "raise" | "return" | "True" | "try" | "while" | "with" | "yield"
        ),
        Lang::Go => matches!(
            w,
            "break" | "case" | "chan" | "const" | "continue" | "default" | "defer" | "else" | "fallthrough" | "false" | "for" | "func" | "go" | "goto" | "if" | "import" | "interface" | "iota" | "map" | "nil" | "package" | "range" | "return" | "select" | "struct" | "switch" | "true" | "type" | "var"
        ),
        Lang::Json => matches!(w, "true" | "false" | "null"),
        Lang::Sh | Lang::Toml => false,
    }
}

fn builtin_type(lang: Lang, w: &str) -> bool {
    match lang {
        Lang::Rust => matches!(w, "bool" | "char" | "str" | "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "f32" | "f64"),
        Lang::Ts => matches!(w, "string" | "number" | "boolean" | "any" | "unknown" | "never" | "object" | "bigint" | "symbol"),
        Lang::Python => matches!(w, "int" | "float" | "complex" | "str" | "bytes" | "bool" | "list" | "dict" | "set" | "tuple" | "object"),
        Lang::Go => matches!(
            w,
            "any" | "bool" | "byte" | "comparable" | "complex64" | "complex128" | "error" | "float32" | "float64" | "int" | "int8" | "int16" | "int32" | "int64" | "rune" | "string" | "uint" | "uint8" | "uint16" | "uint32" | "uint64" | "uintptr"
        ),
        Lang::Sh | Lang::Json | Lang::Toml => false,
    }
}

fn sh_keyword(w: &str) -> bool {
    matches!(
        w,
        "if" | "then" | "else" | "elif" | "fi" | "case" | "esac" | "for" | "select" | "while" | "until" | "do" | "done" | "in" | "function" | "time" | "return" | "exit" | "break" | "continue" | "export" | "local" | "declare" | "readonly" | "typeset"
    )
}

/// How `tok` reads on the theme's sunken ground.
pub fn style(t: &Theme, tok: Tok) -> St {
    match tok {
        Tok::Plain => St::fg(t.text),
        Tok::Keyword => St::fg(t.keyword),
        Tok::String => St::fg(t.string),
        Tok::Number => St::fg(t.number),
        Tok::Type => St::fg(t.kind),
        Tok::Func => St::fg(t.func),
        Tok::Comment => St::fg(t.comment).italic(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Tok::*;
    // `String` here is `Tok::String`.
    use std::string::String as Text;

    const ALL: [Lang; 7] = [Lang::Rust, Lang::Ts, Lang::Python, Lang::Sh, Lang::Json, Lang::Toml, Lang::Go];

    /// The ranges cover `line` exactly, in order, none empty, each on char
    /// boundaries.
    fn assert_covers(lang: Lang, line: &str, toks: &[(Range<usize>, Tok)]) {
        let mut at = 0;
        for (range, _) in toks {
            assert!(range.start == at && range.end > range.start, "{lang:?}: {toks:?} do not tile {line:?}");
            assert!(line.is_char_boundary(range.start) && line.is_char_boundary(range.end), "{lang:?}: {range:?} splits a char of {line:?}");
            at = range.end;
        }
        assert_eq!(at, line.len(), "{lang:?}: {toks:?} stop short of {line:?}");
    }

    struct Lexed(Vec<(Text, Vec<(Range<usize>, Tok)>)>);

    fn lex(lang: Lang, src: &str) -> Lexed {
        let mut lexer = Lexer::new(lang);
        Lexed(
            src.split('\n')
                .map(|line| {
                    let toks = lexer.line(line);
                    assert_covers(lang, line, &toks);
                    (line.to_owned(), toks)
                })
                .collect(),
        )
    }

    impl Lexed {
        /// The one kind of the first `needle` on line `n`, or of its part
        /// between `«` and `»` when it has them.
        fn at(&self, n: usize, needle: &str) -> Result<Tok, Text> {
            let (line, toks) = &self.0[n];
            let (before, part, after) = needle.split_once('«').and_then(|(a, rest)| rest.split_once('»').map(|(p, b)| (a, p, b))).unwrap_or(("", needle, ""));
            let at = line.find(&format!("{before}{part}{after}")).ok_or_else(|| format!("{needle:?} is not on line {n}: {line:?}"))? + before.len();
            let kinds: Vec<Tok> = toks.iter().filter(|(r, _)| r.start < at + part.len() && at < r.end).map(|(_, k)| *k).collect();
            match kinds[..] {
                [kind] => Ok(kind),
                _ => Err(format!("{needle:?} on line {n} is split into {kinds:?}: {toks:?}")),
            }
        }

        fn check(&self, cases: &[(usize, &str, Tok)]) {
            let wrong: Vec<Text> = cases
                .iter()
                .filter_map(|&(n, needle, want)| match self.at(n, needle) {
                    Ok(got) if got == want => None,
                    Ok(got) => Some(format!("line {n} {needle:?}: {got:?}, want {want:?} in {:?}", self.0[n].1)),
                    Err(e) => Some(e),
                })
                .collect();
            assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        }
    }

    #[test]
    fn rust() {
        let src = r####"/// Doc comment
pub fn parse<'a>(input: &'a str) -> Result<Vec<u8>, Error> {
    let raw = r#"he said "hi"
and left"#; let s = "first
second \" still
third";
    let n = 0x1F_u8 + 1_000 + 2.5e-3f64 as u8 + (1..2).len() + t.0;
    /* outer /* inner */ still comment
    */ let c = 'x'; let e = '\n'; let u = 'é'; let k = b'\'';
    println!("{} \"q\" {}", n, x.len()); 'outer: loop { break 'outer; }
    Ok(Some(br##"raw "# bytes"##.to_vec())) // done
}"####;
        lex(Lang::Rust, src).check(&[
            (0, "/// Doc comment", Comment),
            (1, "pub", Keyword),
            (1, "parse", Func),
            (1, "'a", Keyword),
            (1, "input", Plain),
            (1, "str", Type),
            (1, "Result", Type),
            (1, "Vec", Type),
            (1, "u8", Type),
            (1, "Error", Type),
            (2, "let", Keyword),
            (2, r#"r#"he said "hi""#, String),
            (3, "and left\"#", String),
            (3, ";", Plain),
            (3, "\"first", String),
            (4, "second \\\" still", String),
            (5, "third\"", String),
            (5, ";", Plain),
            (6, "0x1F_u8", Number),
            (6, "1_000", Number),
            (6, "2.5e-3f64", Number),
            (6, "as", Keyword),
            (6, "(«1»..", Number),
            (6, "..", Plain),
            (6, "..«2»)", Number),
            (6, "len", Func),
            (6, "t.", Plain),
            (6, "t.«0»;", Number),
            (7, "/* outer /* inner */ still comment", Comment),
            (8, "*/", Comment),
            (8, "let", Keyword),
            (8, "'x'", String),
            (8, r"'\n'", String),
            (8, "'é'", String),
            (8, r"b'\''", String),
            (9, "println", Func),
            (9, r#""{} \"q\" {}""#, String),
            (9, "len", Func),
            (9, "'outer", Keyword),
            (9, "loop", Keyword),
            (10, "Ok", Type),
            (10, "Some", Type),
            (10, r###"br##"raw "# bytes"##"###, String),
            (10, "to_vec", Func),
            (10, "// done", Comment),
            (11, "}", Plain),
        ]);
    }

    #[test]
    fn typescript() {
        let src = r##"import { readFile } from "node:fs";
export async function load(path: string): Promise<number> {
  const re = /a\/b[/]c/gi, half = total / 2 / count;
  const t = `head ${items.map((x) => `inner ${x + 1}`).join(",")} mid
tail ${n} \${not}`;
  /* block
     comment */ return new Map<string, number>() ?? 1_000n; // done
}"##;
        lex(Lang::Ts, src).check(&[
            (0, "import", Keyword),
            (0, "readFile", Plain),
            (0, "\"node:fs\"", String),
            (1, "export", Keyword),
            (1, "function", Keyword),
            (1, "load", Func),
            (1, "string", Type),
            (1, "Promise", Type),
            (1, "number", Type),
            (2, r"/a\/b[/]c/gi", String),
            (2, "total / ", Plain),
            (2, "/ count", Plain),
            (2, "2", Number),
            (3, "`head ", String),
            (3, "${", Keyword),
            (3, "map", Func),
            (3, "`inner ", String),
            (3, "1", Number),
            (3, "1«}»`", Keyword),
            (3, "}«`»)", String),
            (3, "join", Func),
            (3, "\",\"", String),
            (3, ")«}» mid", Keyword),
            (3, " mid", String),
            (4, "tail ", String),
            (4, "n", Plain),
            (4, r" \${not}`", String),
            (4, ";", Plain),
            (5, "/* block", Comment),
            (6, "comment */", Comment),
            (6, "return", Keyword),
            (6, "new", Keyword),
            (6, "Map", Type),
            (6, "1_000n", Number),
            (6, "// done", Comment),
        ]);
    }

    #[test]
    fn python() {
        let src = r#"@dataclass
class Point(Base):
    def norm(self, k=0x10, eps=1_0.5e-3j, n=.5) -> float:
        """Docstring with 'quotes'
        and a second line"""
        s = f"x={self.x!r}" + rb'\d' + 'it\'s' + str(k) + "tail \
still"
        return math.sqrt(self.x ** 2) if n is not None else 0  # comment"#;
        lex(Lang::Python, src).check(&[
            (0, "dataclass", Plain),
            (1, "class", Keyword),
            (1, "Point", Type),
            (1, "Base", Type),
            (2, "def", Keyword),
            (2, "norm", Func),
            (2, "self", Plain),
            (2, "0x10", Number),
            (2, "1_0.5e-3j", Number),
            (2, "=«.5»)", Number),
            (2, "float", Type),
            (3, "\"\"\"Docstring with 'quotes'", String),
            (4, "        and a second line\"\"\"", String),
            (5, "f\"x={self.x!r}\"", String),
            (5, r"rb'\d'", String),
            (5, r"'it\'s'", String),
            (5, "str", Func),
            (5, "\"tail \\", String),
            (6, "still\"", String),
            (7, "return", Keyword),
            (7, "sqrt", Func),
            (7, "2", Number),
            (7, "is", Keyword),
            (7, "None", Keyword),
            (7, "# comment", Comment),
        ]);
    }

    #[test]
    fn shell() {
        let src = r##"#!/usr/bin/env bash
export PATH="$HOME/bin:$PATH" # comment
for f in *.rs; do
  RUST_LOG=debug cargo test --offline -p "$f" 2>&1 | grep -c ok
done
cat <<'EOF' > out.txt
literal $NOT_A_VAR "unclosed
EOF
greet() { echo "hi ${USER:-you}" 'single $x' a#b $1; }
cargo build \
  --release && echo 'two
lines' done"##;
        lex(Lang::Sh, src).check(&[
            (0, "#!/usr/bin/env bash", Comment),
            (1, "export", Keyword),
            (1, "PATH", Type),
            (1, "\"", String),
            (1, "$HOME", Type),
            (1, "/bin:", String),
            (1, "$PATH", Type),
            (1, "# comment", Comment),
            (2, "for", Keyword),
            (2, "for «f» in", Plain),
            (2, "in", Keyword),
            (2, "*.rs", Plain),
            (2, "do", Keyword),
            (3, "RUST_LOG", Type),
            (3, "=debug", Plain),
            (3, "cargo", Func),
            (3, "test", Plain),
            (3, "--offline", Plain),
            (3, "$f", Type),
            (3, "2", Number),
            (3, "grep", Func),
            (3, "-c ok", Plain),
            (4, "done", Keyword),
            (5, "cat", Func),
            (5, "'EOF'", Keyword),
            (5, "out.txt", Plain),
            (6, "literal $NOT_A_VAR \"unclosed", String),
            (7, "EOF", Keyword),
            (8, "greet", Func),
            (8, "echo", Func),
            (8, "\"hi ", String),
            (8, "${USER:-you}", Type),
            (8, "'single $x'", String),
            (8, "a#b", Plain),
            (8, "$1", Type),
            (9, "cargo", Func),
            (9, "build", Plain),
            (10, "--release", Plain),
            (10, "echo", Func),
            (10, "'two", String),
            (11, "lines'", String),
            (11, "done", Plain),
        ]);
    }

    #[test]
    fn json() {
        let src = r#"{
  "name": "zydra", "n": -1.5e3, "ok" : true,
  // jsonc comment
  "list": [null, "a:b", "esc\"aped": 1], /* block
  */ "é": "日本"
}"#;
        lex(Lang::Json, src).check(&[
            (1, "\"name\"", Type),
            (1, "\"zydra\"", String),
            (1, "\"n\"", Type),
            (1, "-1.5e3", Number),
            (1, "\"ok\"", Type),
            (1, "true", Keyword),
            (2, "// jsonc comment", Comment),
            (3, "\"list\"", Type),
            (3, "null", Keyword),
            (3, "\"a:b\"", String),
            (3, r#""esc\"aped""#, Type),
            (3, "/* block", Comment),
            (4, "*/", Comment),
            (4, "\"é\"", Type),
            (4, "\"日本\"", String),
        ]);
    }

    #[test]
    fn toml() {
        let src = r#"[package]
name = "zydra-ui" # trailing
version.workspace = true
[[bin]]
deps = [
  "a = b",
  1_000, -inf,
]
point = { x = 1, "y z" = 0x1F, on = false }
when = 1979-05-27T07:32:00Z
text = """
multi "line" = no key
"""
lit = '''raw \n'''
[target."cfg(unix)".dependencies]"#;
        lex(Lang::Toml, src).check(&[
            (0, "[package]", Keyword),
            (1, "name", Type),
            (1, "\"zydra-ui\"", String),
            (1, "# trailing", Comment),
            (2, "version", Type),
            (2, ".", Plain),
            (2, "workspace", Type),
            (2, "true", Keyword),
            (3, "[[bin]]", Keyword),
            (4, "deps", Type),
            (4, "[", Plain),
            (5, "\"a = b\"", String),
            (6, "1_000", Number),
            (6, "-inf", Number),
            (7, "]", Plain),
            (8, "point", Type),
            (8, "x", Type),
            (8, "1", Number),
            (8, "\"y z\"", Type),
            (8, "0x1F", Number),
            (8, "on", Type),
            (8, "false", Keyword),
            (9, "when", Type),
            (9, "1979-05-27T07:32:00Z", Number),
            (10, "text", Type),
            (10, "\"\"\"", String),
            (11, "multi \"line\" = no key", String),
            (12, "\"\"\"", String),
            (13, "lit", Type),
            (13, r"'''raw \n'''", String),
            (14, r#"[target."cfg(unix)".dependencies]"#, Keyword),
        ]);
    }

    #[test]
    fn go() {
        let src = "package main

// Sum adds.
func (s *Set) Sum(xs []int) (total int64, err error) {
\tq := `raw \\ \"
line`
\tr := 'x' + '\\n'
\tfmt.Println(\"hi\\t\", 1_000, 0x1F, 1.5i, os.Args)
\t/* block
\t end */ return
}";
        lex(Lang::Go, src).check(&[
            (0, "package", Keyword),
            (2, "// Sum adds.", Comment),
            (3, "func", Keyword),
            (3, "s", Plain),
            (3, "Set", Type),
            (3, "Sum", Func),
            (3, "int", Type),
            (3, "int64", Type),
            (3, "error", Type),
            (4, "`raw \\ \"", String),
            (5, "line`", String),
            (6, "'x'", String),
            (6, "'\\n'", String),
            (7, "fmt", Plain),
            (7, "Println", Func),
            (7, "\"hi\\t\"", String),
            (7, "1_000", Number),
            (7, "0x1F", Number),
            (7, "1.5i", Number),
            (7, "Args", Type),
            (8, "/* block", Comment),
            (9, "\t end */", Comment),
            (9, "return", Keyword),
        ]);
    }

    #[test]
    fn lang_of_fences_and_paths() {
        let cases = [
            ("rust", Some(Lang::Rust)),
            ("src/lib.rs", Some(Lang::Rust)),
            (" TSX ", Some(Lang::Ts)),
            ("web/app.mjs", Some(Lang::Ts)),
            ("py", Some(Lang::Python)),
            ("bash", Some(Lang::Sh)),
            ("data.jsonc", Some(Lang::Json)),
            ("Cargo.toml", Some(Lang::Toml)),
            ("main.go", Some(Lang::Go)),
            ("markdown", None),
            ("", None),
        ];
        for (name, want) in cases {
            assert_eq!(Lang::of(name), want, "{name:?}");
        }
    }

    #[test]
    fn unicode_never_splits_a_char() {
        for lang in ALL {
            lex(lang, "é = \"\\é日本\" + 'ü' // 😀 \\😀\n$é ${é} `é${ü}` r#\"😀\n\"# '''\n日'''\n# ü = [\"é\"]");
        }
        lex(Lang::Rust, "let ünï = 'é' + '\\😀';").check(&[(0, "ünï", Plain), (0, "'é'", String), (0, "'\\😀'", String)]);
    }

    #[test]
    fn arbitrary_input_never_panics_and_tiles_every_line() {
        let pieces = [
            "\"", "'", "`", "#", "/", "*", "\\", "$", "{", "}", "(", ")", "[", "]", "r#", "b'", "<<", "<<-'E'", "E", "\t\tE", "\"\"\"", "'''", "${", "*/", "/*", "//", "é", "日", "😀", " ", "\t", "\r", "fn", "def", "func", "x", "Ab", "0x", "1", "_", ".", "=", ",", "-", "e", ";", "|", "&", ":", "\0",
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for lang in ALL {
            for _ in 0..300 {
                let mut lexer = Lexer::new(lang);
                for _ in 0..8 {
                    let line: Text = (0..next(24)).map(|_| pieces[next(pieces.len())]).collect();
                    assert_covers(lang, &line, &lexer.line(&line));
                    let bytes: Vec<u8> = (0..next(40)).map(|_| next(256) as u8).collect();
                    let line = Text::from_utf8_lossy(&bytes);
                    assert_covers(lang, &line, &lexer.line(&line));
                }
            }
        }
    }
}
