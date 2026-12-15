// SPDX-License-Identifier: GPL-3.0-or-later
//! csplit — split a file into sections determined by context lines.
//!
//! Faithful port of GNU coreutils `csplit.c` (9.4): line-count and
//! regexp patterns with offsets and repeat counts, `%` ignore
//! patterns, `-f/-b/-k/-n/-s/-z/--suppress-matched` options, GNU
//! `re_compile_pattern`-compatible BRE diagnostics, and byte-count
//! reporting per output piece.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::io::Write;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// BRE engine — POSIX basic syntax as compiled by GNU regex.c with
// RE_SYNTAX_POSIX_BASIC & ~RE_CONTEXT_INVALID_DUP & ~RE_NO_EMPTY_RANGES.
// Errors carry the same message strings re_compile_pattern produces.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Ast {
    Alt(Vec<Ast>),
    Cat(Vec<Ast>),
    Rep(Box<Ast>, u32, Option<u32>),
    Atom(Atom),
}

#[derive(Debug, Clone)]
enum Atom {
    Char(u8),
    Any,
    Class { neg: bool, items: Vec<ClassItem> },
    Group(usize, Box<Ast>),
    Backref(usize),
    Bol,
    Eol,
    BufStart,
    BufEnd,
    WordStart,
    WordEnd,
    WordChar,
    NotWordChar,
    SpaceChar,
    NotSpaceChar,
    WordBoundary,
    NotWordBoundary,
}

#[derive(Debug, Clone)]
enum ClassItem {
    Ch(u8),
    Range(u8, u8),
    Posix(String),
}

/// A compiled BRE pattern.
#[derive(Debug, Clone)]
pub struct Bre {
    ast: Ast,
}

/// RE_DUP_MAX — largest interval count GNU regex accepts.
const RE_DUP_MAX: u64 = 32767;

fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}
fn is_space_byte(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

struct BreParser<'a> {
    pat: &'a [u8],
    pos: usize,
    ngroups: usize,
    /// group number -> closed yet? (backrefs need closed groups)
    closed: Vec<bool>,
}

impl<'a> BreParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.pat.get(self.pos).copied()
    }
    fn peek2(&self) -> Option<u8> {
        self.pat.get(self.pos + 1).copied()
    }
    fn next(&mut self) -> Option<u8> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }
    fn eat_escape(&self, e: u8) -> bool {
        self.peek() == Some(b'\\') && self.peek2() == Some(e)
    }

    // branch := cat (\| cat)*
    fn parse_alt(&mut self, nested: bool) -> Result<Ast, &'static str> {
        let mut branches = vec![self.parse_cat(nested)?];
        while self.eat_escape(b'|') {
            self.pos += 2;
            branches.push(self.parse_cat(nested)?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Ast::Alt(branches))
        }
    }

    // cat := piece* until end / \) / \|
    fn parse_cat(&mut self, nested: bool) -> Result<Ast, &'static str> {
        let mut items = Vec::new();
        let mut first = true;
        loop {
            match self.peek() {
                None => break,
                Some(b'\\') if self.peek2() == Some(b')') => {
                    if !nested {
                        return Err("Unmatched ) or \\)");
                    }
                    break;
                }
                Some(b'\\') if self.peek2() == Some(b'|') => break,
                _ => {}
            }
            // ^ is an anchor only as the first piece of a branch/group.
            // In GNU BRE it takes no repetition operator: "^*" is an
            // anchor followed by a literal '*'.
            if self.peek() == Some(b'^') && first {
                self.pos += 1;
                items.push(Ast::Atom(Atom::Bol));
                first = false;
                continue;
            }
            let atom = self.parse_piece()?;
            items.push(self.maybe_rep(Ast::Atom(atom))?);
            first = false;
        }
        match items.len() {
            0 => Ok(Ast::Cat(vec![])),
            1 => Ok(items.pop().unwrap()),
            _ => Ok(Ast::Cat(items)),
        }
    }

    // Interval after "\{": n | n, | n,m | ,m | ,  (",m" = {0,m}, "," = {0,})
    fn parse_interval(&mut self) -> Result<(u32, Option<u32>), &'static str> {
        let content_start = self.pos;
        let mut i = self.pos;
        let close = loop {
            match self.pat.get(i) {
                None => return Err("Unmatched \\{"),
                Some(b'\\') if self.pat.get(i + 1) == Some(&b'}') => break i,
                Some(_) => i += 1,
            }
        };
        let content = &self.pat[content_start..close];
        self.pos = close + 2;

        fn num(s: &[u8]) -> Option<u64> {
            if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
                return None;
            }
            let mut v: u64 = 0;
            for &d in s {
                v = v.saturating_mul(10).saturating_add(u64::from(d - b'0'));
            }
            Some(v)
        }

        let (min, max) = match content.iter().position(|&c| c == b',') {
            None => {
                let n = num(content).ok_or("Invalid content of \\{\\}")?;
                (n, Some(n))
            }
            Some(comma) => {
                let lo = &content[..comma];
                let hi = &content[comma + 1..];
                if hi.contains(&b',') {
                    return Err("Invalid content of \\{\\}");
                }
                let min = if lo.is_empty() {
                    0
                } else {
                    num(lo).ok_or("Invalid content of \\{\\}")?
                };
                let max = if hi.is_empty() {
                    None
                } else {
                    Some(num(hi).ok_or("Invalid content of \\{\\}")?)
                };
                (min, max)
            }
        };
        if min > RE_DUP_MAX || max.is_some_and(|m| m > RE_DUP_MAX) {
            return Err("Regular expression too big");
        }
        if let Some(m) = max {
            if m < min {
                return Err("Invalid content of \\{\\}");
            }
        }
        Ok((min as u32, max.map(|m| m as u32)))
    }

    // apply postfix *, \+, \?, \{m,n\}
    fn maybe_rep(&mut self, node: Ast) -> Result<Ast, &'static str> {
        let mut node = node;
        loop {
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    node = Ast::Rep(Box::new(node), 0, None);
                }
                Some(b'\\') if self.peek2() == Some(b'+') => {
                    self.pos += 2;
                    node = Ast::Rep(Box::new(node), 1, None);
                }
                Some(b'\\') if self.peek2() == Some(b'?') => {
                    self.pos += 2;
                    node = Ast::Rep(Box::new(node), 0, Some(1));
                }
                Some(b'\\') if self.peek2() == Some(b'{') => {
                    self.pos += 2;
                    let (min, max) = self.parse_interval()?;
                    node = Ast::Rep(Box::new(node), min, max);
                }
                _ => break,
            }
        }
        Ok(node)
    }

    fn parse_piece(&mut self) -> Result<Atom, &'static str> {
        let c = self.next().ok_or("Premature end of regular expression")?;
        match c {
            b'.' => Ok(Atom::Any),
            b'^' => Ok(Atom::Char(b'^')), // non-initial ^ is literal
            b'$' => {
                // $ is an anchor only at end of branch/group
                let anchor = match self.peek() {
                    None => true,
                    Some(b'\\') => matches!(self.peek2(), Some(b')') | Some(b'|')),
                    _ => false,
                };
                Ok(if anchor { Atom::Eol } else { Atom::Char(b'$') })
            }
            b'[' => self.parse_class(),
            b'\\' => {
                let e = self.next().ok_or("Trailing backslash")?;
                match e {
                    b'(' => {
                        self.ngroups += 1;
                        let g = self.ngroups;
                        self.closed.push(false);
                        let inner = self.parse_alt(true)?;
                        if self.eat_escape(b')') {
                            self.pos += 2;
                            self.closed[g] = true;
                            Ok(Atom::Group(g, Box::new(inner)))
                        } else {
                            Err("Unmatched ( or \\(")
                        }
                    }
                    b'1'..=b'9' => {
                        let g = usize::from(e - b'0');
                        if g >= self.closed.len() || !self.closed[g] {
                            return Err("Invalid back reference");
                        }
                        Ok(Atom::Backref(g))
                    }
                    b'`' => Ok(Atom::BufStart),
                    b'\'' => Ok(Atom::BufEnd),
                    b'<' => Ok(Atom::WordStart),
                    b'>' => Ok(Atom::WordEnd),
                    b'w' => Ok(Atom::WordChar),
                    b'W' => Ok(Atom::NotWordChar),
                    b's' => Ok(Atom::SpaceChar),
                    b'S' => Ok(Atom::NotSpaceChar),
                    b'b' => Ok(Atom::WordBoundary),
                    b'B' => Ok(Atom::NotWordBoundary),
                    _ => Ok(Atom::Char(e)),
                }
            }
            _ => Ok(Atom::Char(c)),
        }
    }

    fn parse_class(&mut self) -> Result<Atom, &'static str> {
        let mut neg = false;
        if self.peek() == Some(b'^') {
            neg = true;
            self.pos += 1;
        }
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let c = match self.next() {
                Some(c) => c,
                None => return Err("Invalid regular expression"),
            };
            if c == b']' && !first {
                break;
            }
            first = false;
            if c == b'[' && self.peek() == Some(b':') {
                self.pos += 1;
                let start = self.pos;
                while self.peek().is_some()
                    && !(self.peek() == Some(b':') && self.peek2() == Some(b']'))
                {
                    self.pos += 1;
                }
                if self.peek() == Some(b':') && self.peek2() == Some(b']') {
                    let name = String::from_utf8_lossy(&self.pat[start..self.pos]).into_owned();
                    self.pos += 2;
                    if !is_posix_class_name(&name) {
                        return Err("Invalid character class name");
                    }
                    items.push(ClassItem::Posix(name));
                    continue;
                }
                items.push(ClassItem::Ch(b'['));
                items.push(ClassItem::Ch(b':'));
                continue;
            }
            if c == b'-' && !items.is_empty() && self.peek().is_some_and(|p| p != b']') {
                if let Some(ClassItem::Ch(lo)) = items.pop() {
                    let hi = self.next().unwrap();
                    if hi == b']' {
                        items.push(ClassItem::Ch(lo));
                        items.push(ClassItem::Ch(b'-'));
                        break;
                    }
                    items.push(ClassItem::Range(lo, hi));
                    continue;
                }
                items.push(ClassItem::Ch(b'-'));
                continue;
            }
            items.push(ClassItem::Ch(c));
        }
        Ok(Atom::Class { neg, items })
    }
}

fn is_posix_class_name(name: &str) -> bool {
    matches!(
        name,
        "alnum"
            | "alpha"
            | "blank"
            | "cntrl"
            | "digit"
            | "graph"
            | "lower"
            | "print"
            | "punct"
            | "space"
            | "upper"
            | "xdigit"
    )
}

/// Compile a BRE pattern; Err carries the re_compile_pattern message.
pub fn compile_bre(pattern: &[u8]) -> Result<Bre, &'static str> {
    let mut p = BreParser {
        pat: pattern,
        pos: 0,
        ngroups: 0,
        closed: vec![false], // group numbers are 1-based
    };
    let ast = p.parse_alt(false)?;
    if p.pos != p.pat.len() {
        return Err("Unmatched ) or \\)");
    }
    Ok(Bre { ast })
}

/// A match state: end position plus capture spans.
type State = (usize, Vec<Option<(usize, usize)>>);

impl Bre {
    /// Does the pattern match anywhere in `text`?
    pub fn is_match(&self, text: &[u8]) -> bool {
        let mut budget = 4_000_000usize;
        for start in 0..=text.len() {
            let caps = vec![None; 64];
            if !self
                .m(&self.ast, text, start, &caps, &mut budget)
                .is_empty()
            {
                return true;
            }
            if budget == 0 {
                return false;
            }
        }
        false
    }

    fn m(
        &self,
        node: &Ast,
        text: &[u8],
        pos: usize,
        caps: &[Option<(usize, usize)>],
        budget: &mut usize,
    ) -> Vec<State> {
        *budget = budget.saturating_sub(1);
        if *budget == 0 {
            return Vec::new();
        }
        match node {
            Ast::Atom(a) => self.m_atom(a, text, pos, caps, budget),
            Ast::Cat(items) => {
                let mut states: Vec<State> = vec![(pos, caps.to_vec())];
                for it in items {
                    let mut next = Vec::new();
                    for (p, c) in &states {
                        next.extend(self.m(it, text, *p, c, budget));
                        if *budget == 0 {
                            return Vec::new();
                        }
                    }
                    if next.is_empty() {
                        return Vec::new();
                    }
                    states = next;
                }
                states
            }
            Ast::Alt(branches) => {
                let mut out = Vec::new();
                for b in branches {
                    out.extend(self.m(b, text, pos, caps, budget));
                    if *budget == 0 {
                        return Vec::new();
                    }
                }
                out
            }
            Ast::Rep(inner, min, max) => {
                let max_k = max.unwrap_or(text.len() as u32 + 1);
                let mut states: Vec<State> = vec![(pos, caps.to_vec())];
                let mut results: Vec<State> = Vec::new();
                let mut k = 0u32;
                loop {
                    if k >= *min {
                        results.extend(states.iter().cloned());
                    }
                    if k >= max_k || states.is_empty() {
                        break;
                    }
                    let mut next = Vec::new();
                    for (p, c) in &states {
                        for (e, c2) in self.m(inner, text, *p, c, budget) {
                            if e != *p || k + 1 == *min {
                                next.push((e, c2));
                            }
                        }
                        if *budget == 0 {
                            return Vec::new();
                        }
                    }
                    next.sort_by_key(|(p, c)| (*p, format!("{:?}", c)));
                    next.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
                    states = next;
                    k += 1;
                    if k > text.len() as u32 + 2 {
                        break;
                    }
                }
                results
            }
        }
    }

    fn m_atom(
        &self,
        a: &Atom,
        text: &[u8],
        pos: usize,
        caps: &[Option<(usize, usize)>],
        budget: &mut usize,
    ) -> Vec<State> {
        *budget = budget.saturating_sub(1);
        let one = |e: usize| vec![(e, caps.to_vec())];
        let none: Vec<State> = Vec::new();
        match a {
            Atom::Char(c) => {
                if pos < text.len() && text[pos] == *c {
                    one(pos + 1)
                } else {
                    none
                }
            }
            Atom::Any => {
                if pos < text.len() && text[pos] != b'\n' {
                    one(pos + 1)
                } else {
                    none
                }
            }
            Atom::Class { neg, items } => {
                if pos >= text.len() {
                    return none;
                }
                let c = text[pos];
                let mut m = false;
                for it in items {
                    m |= match it {
                        ClassItem::Ch(x) => c == *x,
                        ClassItem::Range(lo, hi) => *lo <= c && c <= *hi,
                        ClassItem::Posix(name) => posix_class(name, c),
                    };
                    if m {
                        break;
                    }
                }
                if m != *neg {
                    one(pos + 1)
                } else {
                    none
                }
            }
            Atom::Group(g, inner) => {
                let mut out = Vec::new();
                for (e, mut c2) in self.m(inner, text, pos, caps, budget) {
                    if *g < c2.len() {
                        c2[*g] = Some((pos, e));
                    }
                    out.push((e, c2));
                }
                out
            }
            Atom::Backref(g) => {
                if let Some(Some((s, e))) = caps.get(*g) {
                    let (s, e) = (*s, *e);
                    let len = e.saturating_sub(s);
                    if pos + len <= text.len() && text[pos..pos + len] == text[s..e] {
                        one(pos + len)
                    } else {
                        none
                    }
                } else {
                    none
                }
            }
            Atom::Bol | Atom::BufStart => {
                if pos == 0 {
                    one(pos)
                } else {
                    none
                }
            }
            Atom::Eol | Atom::BufEnd => {
                if pos == text.len() {
                    one(pos)
                } else {
                    none
                }
            }
            Atom::WordStart => {
                let pw = pos > 0 && is_word_byte(text[pos - 1]);
                let cw = pos < text.len() && is_word_byte(text[pos]);
                if !pw && cw {
                    one(pos)
                } else {
                    none
                }
            }
            Atom::WordEnd => {
                let pw = pos > 0 && is_word_byte(text[pos - 1]);
                let cw = pos < text.len() && is_word_byte(text[pos]);
                if pw && !cw {
                    one(pos)
                } else {
                    none
                }
            }
            Atom::WordChar => {
                if pos < text.len() && is_word_byte(text[pos]) {
                    one(pos + 1)
                } else {
                    none
                }
            }
            Atom::NotWordChar => {
                if pos < text.len() && !is_word_byte(text[pos]) {
                    one(pos + 1)
                } else {
                    none
                }
            }
            Atom::SpaceChar => {
                if pos < text.len() && is_space_byte(text[pos]) {
                    one(pos + 1)
                } else {
                    none
                }
            }
            Atom::NotSpaceChar => {
                if pos < text.len() && !is_space_byte(text[pos]) {
                    one(pos + 1)
                } else {
                    none
                }
            }
            Atom::WordBoundary => {
                let pw = pos > 0 && is_word_byte(text[pos - 1]);
                let cw = pos < text.len() && is_word_byte(text[pos]);
                if pw != cw {
                    one(pos)
                } else {
                    none
                }
            }
            Atom::NotWordBoundary => {
                let pw = pos > 0 && is_word_byte(text[pos - 1]);
                let cw = pos < text.len() && is_word_byte(text[pos]);
                if pw == cw {
                    one(pos)
                } else {
                    none
                }
            }
        }
    }
}

fn posix_class(name: &str, c: u8) -> bool {
    match name {
        "alnum" => c.is_ascii_alphanumeric(),
        "alpha" => c.is_ascii_alphabetic(),
        "blank" => c == b' ' || c == b'\t',
        "cntrl" => c.is_ascii_control(),
        "digit" => c.is_ascii_digit(),
        "graph" => c.is_ascii_graphic(),
        "lower" => c.is_ascii_lowercase(),
        "print" => c.is_ascii_graphic() || c == b' ',
        "punct" => c.is_ascii_punctuation(),
        "space" => is_space_byte(c),
        "upper" => c.is_ascii_uppercase(),
        "xdigit" => c.is_ascii_hexdigit(),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Quoting helpers — the quotearg styles csplit uses.
// ---------------------------------------------------------------------------

/// Escape one byte the way quotearg's locale style does.
fn escape_locale_byte(out: &mut String, b: u8) {
    match b {
        b'\\' => out.push_str("\\\\"),
        0x07 => out.push_str("\\a"),
        0x08 => out.push_str("\\b"),
        b'\t' => out.push_str("\\t"),
        b'\n' => out.push_str("\\n"),
        0x0b => out.push_str("\\v"),
        0x0c => out.push_str("\\f"),
        b'\r' => out.push_str("\\r"),
        0x20..=0x7e => out.push(b as char),
        _ => out.push_str(&format!("\\{:03o}", b)),
    }
}

/// quote(): locale quoting style — ‘…’ under a UTF-8 locale.
pub fn lquote(arg: &[u8]) -> String {
    let mut inner = String::new();
    for &b in arg {
        escape_locale_byte(&mut inner, b);
    }
    format!("‘{inner}’")
}

fn shell_quote_always(arg: &[u8]) -> String {
    let s = String::from_utf8_lossy(arg);
    let mut out = String::from("'");
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// quoteaf(): shell-escape-always — '…' (used for the input file name).
pub fn aquote(arg: &[u8]) -> String {
    shell_quote_always(arg)
}

/// quotef(): shell-escape — bare unless the name needs quoting.
pub fn fquote(arg: &[u8]) -> String {
    let s = String::from_utf8_lossy(arg);
    let safe = !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./+@%,:=".contains(&b));
    if safe {
        s.into_owned()
    } else {
        shell_quote_always(arg)
    }
}

// ---------------------------------------------------------------------------
// Suffix format (-b): a sprintf subset producing one integer conversion.
// ---------------------------------------------------------------------------

/// Validate a -b suffix format; Ok(()) or the GNU diagnostic text.
pub fn validate_suffix(format: &[u8]) -> Result<(), String> {
    let mut percent = false;
    let mut i = 0;
    while i < format.len() {
        if format[i] != b'%' {
            i += 1;
            continue;
        }
        i += 1;
        if i < format.len() && format[i] == b'%' {
            i += 1;
            continue;
        }
        if percent {
            return Err("too many % conversion specifications in suffix".into());
        }
        percent = true;
        let mut thousands = false;
        let mut alt = false;
        while i < format.len() {
            match format[i] {
                b'-' | b'0' => i += 1,
                b'\'' => {
                    thousands = true;
                    i += 1;
                }
                b'#' => {
                    alt = true;
                    i += 1;
                }
                _ => break,
            }
        }
        while i < format.len() && format[i].is_ascii_digit() {
            i += 1;
        }
        if i < format.len() && format[i] == b'.' {
            i += 1;
            while i < format.len() && format[i].is_ascii_digit() {
                i += 1;
            }
        }
        if i >= format.len() {
            return Err("missing conversion specifier in suffix".into());
        }
        let conv = format[i];
        i += 1;
        let int_conv = matches!(conv, b'd' | b'i' | b'u');
        match conv {
            b'd' | b'i' | b'u' | b'o' | b'x' | b'X' => {}
            c if c == b' ' || c.is_ascii_graphic() => {
                return Err(format!(
                    "invalid conversion specifier in suffix: {}",
                    c as char
                ));
            }
            c => {
                return Err(format!(
                    "invalid conversion specifier in suffix: \\{:03o}",
                    c
                ));
            }
        }
        if (thousands && !int_conv) || (alt && int_conv) {
            let shown = if alt && int_conv { '#' } else { '\'' };
            return Err(format!(
                "invalid flags in conversion specification: %{}{}",
                shown, conv as char
            ));
        }
    }
    if !percent {
        return Err("missing % conversion specification in suffix".into());
    }
    Ok(())
}

/// Render a validated suffix format with `num` (C sprintf semantics for
/// d i u o x X, %% escapes, width/precision/flags).
pub fn fmt_suffix(format: &[u8], num: i64) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < format.len() {
        if format[i] != b'%' {
            out.push(format[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i < format.len() && format[i] == b'%' {
            out.push(b'%');
            i += 1;
            continue;
        }
        let mut minus = false;
        let mut zero = false;
        let mut alt = false;
        loop {
            match format.get(i) {
                Some(b'-') => {
                    minus = true;
                    i += 1;
                }
                Some(b'0') => {
                    zero = true;
                    i += 1;
                }
                Some(b'\'') => i += 1, // C locale: no grouping
                Some(b'#') => {
                    alt = true;
                    i += 1;
                }
                _ => break,
            }
        }
        let mut width = 0usize;
        while let Some(d) = format.get(i) {
            if d.is_ascii_digit() {
                width = width
                    .saturating_mul(10)
                    .saturating_add(usize::from(d - b'0'));
                i += 1;
            } else {
                break;
            }
        }
        let mut prec = None;
        if format.get(i) == Some(&b'.') {
            i += 1;
            let mut p = 0usize;
            while let Some(d) = format.get(i) {
                if d.is_ascii_digit() {
                    p = p.saturating_mul(10).saturating_add(usize::from(d - b'0'));
                    i += 1;
                } else {
                    break;
                }
            }
            prec = Some(p);
        }
        let conv = format[i];
        i += 1;
        let mag = num.unsigned_abs();
        let neg = num < 0 && matches!(conv, b'd' | b'i' | b'u');
        let mut digits = match conv {
            b'd' | b'i' | b'u' => mag.to_string(),
            b'o' => format!("{mag:o}"),
            b'x' => format!("{mag:x}"),
            b'X' => format!("{mag:X}"),
            _ => unreachable!(),
        };
        if alt {
            match conv {
                b'o' if mag != 0 && !digits.starts_with('0') => digits.insert(0, '0'),
                b'x' if mag != 0 => digits = format!("0x{digits}"),
                b'X' if mag != 0 => digits = format!("0X{digits}"),
                _ => {}
            }
        }
        // precision pads the digit string (the 0x prefix is added by '#'
        // above and counts toward width but not precision in C; our order
        // above already folded the prefix into `digits`, so measure the
        // numeric part separately for precision)
        if let Some(p) = prec {
            let num_start = if matches!(conv, b'x' | b'X') && alt && mag != 0 {
                2
            } else {
                0
            };
            while digits.len() - num_start < p {
                digits.insert(num_start, '0');
            }
        }
        let body = if neg { format!("-{digits}") } else { digits };
        let pad = width.saturating_sub(body.len());
        if pad == 0 || minus {
            out.extend_from_slice(body.as_bytes());
            out.extend(std::iter::repeat(b' ').take(pad));
        } else if zero && prec.is_none() {
            // zero padding goes after sign and any 0x/0X prefix
            let (sign, rest) = if neg {
                ("-", &body[1..])
            } else {
                ("", body.as_str())
            };
            let (pfx, digs) = if matches!(conv, b'x' | b'X') && alt && mag != 0 {
                rest.split_at(2)
            } else {
                ("", rest)
            };
            out.extend_from_slice(sign.as_bytes());
            out.extend_from_slice(pfx.as_bytes());
            out.extend(std::iter::repeat(b'0').take(pad));
            out.extend_from_slice(digs.as_bytes());
        } else {
            out.extend(std::iter::repeat(b' ').take(pad));
            out.extend_from_slice(body.as_bytes());
        }
    }
    out
}

/// Maximum rendered length of a validated suffix (snprintf INT_MAX).
pub fn suffix_max_len(format: &[u8]) -> usize {
    fmt_suffix(format, i64::from(i32::MAX)).len()
}

// ---------------------------------------------------------------------------
// Pattern parsing — parse_patterns / extract_regexp / repeat counts.
// ---------------------------------------------------------------------------

/// One compiled control record.
#[derive(Debug)]
pub struct Control {
    /// Offset from the regexp match line.
    pub offset: i64,
    /// Line number (INTEGER pattern) to cut before.
    pub lines_required: i64,
    /// Repeat count.
    pub repeat: i64,
    /// Pattern-argument index (for diagnostics).
    pub argnum: usize,
    /// `*` repeat.
    pub repeat_forever: bool,
    /// `%` pattern: produce no output for this section.
    pub ignore: bool,
    /// True for a regexp pattern.
    pub regexpr: bool,
    /// Compiled regexp (regexpr only).
    pub bre: Option<Bre>,
}

/// Options affecting splitting and output.
#[derive(Debug, Clone)]
pub struct CsplitOpts {
    /// -f/--prefix (default "xx").
    pub prefix: Vec<u8>,
    /// -b/--suffix-format.
    pub suffix: Option<Vec<u8>>,
    /// -n/--digits.
    pub digits: usize,
    /// -s/--quiet/--silent.
    pub suppress_count: bool,
    /// -z/--elide-empty-files.
    pub elide_empty: bool,
    /// -k/--keep-files.
    pub keep_files: bool,
    /// --suppress-matched.
    pub suppress_matched: bool,
}

impl Default for CsplitOpts {
    fn default() -> Self {
        CsplitOpts {
            prefix: b"xx".to_vec(),
            suffix: None,
            digits: 2,
            suppress_count: false,
            elide_empty: false,
            keep_files: false,
            suppress_matched: false,
        }
    }
}

/// Result of parsing pattern arguments.
#[derive(Debug)]
pub struct Patterns {
    /// Compiled controls in order.
    pub controls: Vec<Control>,
    /// Non-fatal diagnostics (already fully formatted, one per line
    /// without trailing newline) to emit on stderr.
    pub warnings: Vec<String>,
}

/// xstrtoumax(arg, 10, "") — full consumption, leading ws and sign ok.
fn parse_uint(arg: &[u8]) -> Option<u64> {
    let mut i = 0;
    while i < arg.len() && arg[i].is_ascii_whitespace() {
        i += 1;
    }
    let mut neg = false;
    if i < arg.len() && (arg[i] == b'+' || arg[i] == b'-') {
        neg = arg[i] == b'-';
        i += 1;
    }
    let start = i;
    let mut v: u64 = 0;
    let mut overflow = false;
    while i < arg.len() && arg[i].is_ascii_digit() {
        let d = u64::from(arg[i] - b'0');
        match v.checked_mul(10).and_then(|x| x.checked_add(d)) {
            Some(x) => v = x,
            None => overflow = true,
        }
        i += 1;
    }
    if i == start || i != arg.len() || overflow {
        return None;
    }
    Some(if neg { 0u64.wrapping_sub(v) } else { v })
}

/// xstrtoimax for regexp offsets.
fn parse_offset(num: &[u8]) -> Option<i64> {
    parse_uint(num).map(|v| v as i64)
}

fn extract_regexp(argnum: usize, ignore: bool, arg: &[u8], prog: &str) -> Result<Control, String> {
    let delim = arg[0];
    // strrchr: last occurrence of delim after position 0
    let close = arg[1..]
        .iter()
        .rposition(|&c| c == delim)
        .map(|p| p + 1)
        .ok_or_else(|| {
            format!(
                "{}: {}: closing delimiter '{}' missing",
                prog,
                String::from_utf8_lossy(arg),
                delim as char
            )
        })?;
    let bre = compile_bre(&arg[1..close]).map_err(|msg| {
        format!(
            "{}: {}: invalid regular expression: {}",
            prog,
            lquote(arg),
            msg
        )
    })?;
    let mut offset = 0i64;
    if close + 1 < arg.len() {
        offset = parse_offset(&arg[close + 1..]).ok_or_else(|| {
            format!(
                "{}: {}: integer expected after delimiter",
                prog,
                lquote(arg)
            )
        })?;
    }
    Ok(Control {
        offset,
        lines_required: 0,
        repeat: 0,
        argnum,
        repeat_forever: false,
        ignore,
        regexpr: true,
        bre: Some(bre),
    })
}

/// '{...}' repeat count argument.
fn parse_repeat_count(arg: &[u8], prog: &str) -> Result<(bool, i64), String> {
    if arg.len() < 2 || arg.last() != Some(&b'}') {
        return Err(format!(
            "{}: {}: '}}' is required in repeat count",
            prog,
            lquote(arg)
        ));
    }
    let inner = &arg[1..arg.len() - 1];
    if inner == b"*" {
        return Ok((true, 0));
    }
    match parse_uint(inner) {
        Some(v) if v <= i64::MAX as u64 => Ok((false, v as i64)),
        _ => {
            // GNU quotes the arg with the trailing '}' removed, then
            // the format string appends a literal '}'.
            let quoted = format!("{}}}", lquote(&arg[..arg.len() - 1]));
            Err(format!(
                "{}: {}: integer required between '{{' and '}}'",
                prog, quoted
            ))
        }
    }
}

/// Parse the pattern arguments (everything after FILE).
/// Err carries a complete diagnostic line (without trailing newline).
pub fn parse_patterns(args: &[Vec<u8>], prog: &str) -> Result<Patterns, String> {
    let mut controls = Vec::new();
    let mut warnings = Vec::new();
    let mut last_val: i64 = 0;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let mut p: Control;
        if arg.first() == Some(&b'/') || arg.first() == Some(&b'%') {
            p = extract_regexp(i, arg[0] == b'%', arg, prog)?;
        } else {
            match parse_uint(arg) {
                Some(v) if v <= i64::MAX as u64 => {
                    let v = v as i64;
                    if v == 0 {
                        return Err(format!(
                            "{}: {}: line number must be greater than zero",
                            prog,
                            String::from_utf8_lossy(arg)
                        ));
                    }
                    if v < last_val {
                        return Err(format!(
                            "{}: line number {} is smaller than preceding line number, {}",
                            prog,
                            lquote(arg),
                            last_val
                        ));
                    }
                    if v == last_val {
                        warnings.push(format!(
                            "{}: warning: line number {} is the same as preceding line number",
                            prog,
                            lquote(arg)
                        ));
                    }
                    last_val = v;
                    p = Control {
                        offset: 0,
                        lines_required: v,
                        repeat: 0,
                        argnum: i,
                        repeat_forever: false,
                        ignore: false,
                        regexpr: false,
                        bre: None,
                    };
                }
                _ => {
                    return Err(format!("{}: {}: invalid pattern", prog, lquote(arg)));
                }
            }
        }
        // repeat count in the following argument?
        if i + 1 < args.len() && args[i + 1].first() == Some(&b'{') {
            i += 1;
            let (forever, rep) = parse_repeat_count(&args[i], prog)?;
            p.repeat_forever = forever;
            p.repeat = rep;
        }
        controls.push(p);
        i += 1;
    }
    Ok(Patterns { controls, warnings })
}

// ---------------------------------------------------------------------------
// The splitter — mirrors split_file/process_regexp/process_line_count.
// ---------------------------------------------------------------------------

/// Split `data` into lines: (offset, length) pairs where each line
/// includes its trailing '\n'; a final unterminated line counts.
pub fn split_lines(data: &[u8]) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, &b) in data.iter().enumerate() {
        if b == b'\n' {
            lines.push((start, i + 1 - start));
            start = i + 1;
        }
    }
    if start < data.len() {
        lines.push((start, data.len() - start));
    }
    lines
}

/// Runtime state for one csplit invocation.
pub struct Csplit<'a> {
    data: &'a [u8],
    lines: Vec<(usize, usize)>,
    /// next line index to emit (0-based) — GNU first_available - 1.
    avail: usize,
    /// current_line — 1-based line number being examined.
    cur: i64,
    files_created: i64,
    output: Option<OutFile>,
    opts: &'a CsplitOpts,
    prog: String,
    workdir: PathBuf,
}

struct OutFile {
    name: String,
    file: std::fs::File,
    bytes: i64,
}

/// Fatal outcome of a split. `msg` is a complete diagnostic without a
/// trailing newline; `None` means the diagnostic was already emitted.
#[derive(Debug)]
pub enum CsplitFatal {
    /// cleanup_fatal: files removed unless -k; exit 1.
    Fatal(Option<String>),
    /// repeat_forever regexp hit EOF with !ignore: exit 0 mid-split.
    ExitZero,
    /// get_first_line_in_buffer at EOF: "input disappeared", hard
    /// exit(1) — files are NOT cleaned up and no count is printed.
    Disappeared,
}

impl<'a> Csplit<'a> {
    /// Create a splitter over `data`.
    pub fn new(data: &'a [u8], opts: &'a CsplitOpts, prog: &str, workdir: &Path) -> Self {
        Csplit {
            data,
            lines: split_lines(data),
            avail: 0,
            cur: 0,
            files_created: 0,
            output: None,
            opts,
            prog: prog.to_string(),
            workdir: workdir.to_path_buf(),
        }
    }

    fn line_bytes(&self, idx: usize) -> &'a [u8] {
        let (s, l) = self.lines[idx];
        &self.data[s..s + l]
    }

    /// find_line(linenum): 1-based; None past EOF.
    fn find_line(&self, linenum: i64) -> Option<usize> {
        if linenum < 1 || linenum as usize > self.lines.len() {
            None
        } else {
            Some((linenum - 1) as usize)
        }
    }

    /// remove_line(): next emittable line; also floors cur.
    fn remove_line(&mut self) -> Option<&'a [u8]> {
        if self.avail >= self.lines.len() {
            return None;
        }
        let ln = self.avail + 1;
        if self.cur < ln as i64 {
            self.cur = ln as i64;
        }
        let idx = self.avail;
        self.avail += 1;
        let (s, l) = self.lines[idx];
        Some(&self.data[s..s + l])
    }

    fn no_more_lines(&self) -> bool {
        self.find_line(self.cur + 1).is_none()
    }

    fn make_filename(&self, num: i64) -> String {
        let mut name = String::from_utf8_lossy(&self.opts.prefix).into_owned();
        if let Some(suf) = &self.opts.suffix {
            name.push_str(&String::from_utf8_lossy(&fmt_suffix(suf, num)));
        } else {
            name.push_str(&format!("{:0width$}", num, width = self.opts.digits));
        }
        name
    }

    fn create_output_file(&mut self) -> Result<(), String> {
        let name = self.make_filename(self.files_created);
        match std::fs::File::create(self.workdir.join(&name)) {
            Ok(f) => {
                self.files_created += 1;
                self.output = Some(OutFile {
                    name,
                    file: f,
                    bytes: 0,
                });
                Ok(())
            }
            Err(e) => Err(format!(
                "{}: {}: {}",
                self.prog,
                fquote(name.as_bytes()),
                os_err(&e)
            )),
        }
    }

    fn close_output_file(&mut self, out: &mut dyn Write) -> Result<(), CsplitFatal> {
        let Some(of) = self.output.take() else {
            return Ok(());
        };
        if of.bytes == 0 && self.opts.elide_empty {
            let _ = std::fs::remove_file(self.workdir.join(&of.name));
            self.files_created -= 1;
        } else if !self.opts.suppress_count {
            let _ = writeln!(out, "{}", of.bytes);
        }
        Ok(())
    }

    fn save_line(&mut self, line: &[u8]) -> Result<(), CsplitFatal> {
        let Some(of) = self.output.as_mut() else {
            return Ok(());
        };
        if of.file.write_all(line).is_err() {
            let name = of.name.clone();
            return Err(CsplitFatal::Fatal(Some(format!(
                "{}: write error for {}",
                self.prog,
                aquote(name.as_bytes())
            ))));
        }
        of.bytes += line.len() as i64;
        Ok(())
    }

    /// cleanup(): close output (printing its count), then delete
    /// created files unless -k.
    fn cleanup(&mut self, out: &mut dyn Write) {
        let _ = self.close_output_file(out);
        if self.opts.keep_files {
            return;
        }
        for i in (0..self.files_created).rev() {
            let name = self.make_filename(i);
            let _ = std::fs::remove_file(self.workdir.join(&name));
        }
        self.files_created = 0;
    }

    /// cleanup_fatal(): cleanup then report msg (already-emitted → None).
    fn fatal(&mut self, msg: Option<String>, out: &mut dyn Write) -> CsplitFatal {
        self.cleanup(out);
        CsplitFatal::Fatal(msg)
    }

    fn write_to_file(
        &mut self,
        last_line: i64,
        ignore: bool,
        argnum: usize,
        args: &[Vec<u8>],
        out: &mut dyn Write,
    ) -> Result<(), CsplitFatal> {
        if self.avail >= self.lines.len() {
            return Err(CsplitFatal::Disappeared);
        }
        let first_line = self.avail as i64 + 1;
        let count = last_line - first_line;
        if count < 0 {
            return Err(self.fatal(
                Some(format!(
                    "{}: {}: line number out of range",
                    self.prog,
                    lquote(&args[argnum])
                )),
                out,
            ));
        }
        for _ in 0..count {
            let Some(line) = self.remove_line() else {
                return Err(self.fatal(
                    Some(format!(
                        "{}: {}: line number out of range",
                        self.prog,
                        lquote(&args[argnum])
                    )),
                    out,
                ));
            };
            if !ignore {
                self.save_line(line)?;
            }
        }
        Ok(())
    }

    fn dump_rest(&mut self) -> Result<(), CsplitFatal> {
        while let Some(line) = self.remove_line() {
            self.save_line(line)?;
        }
        Ok(())
    }

    fn handle_line_error(
        &mut self,
        lines_required: i64,
        repetition: i64,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> CsplitFatal {
        let mut msg = format!(
            "{}: {}: line number out of range",
            self.prog,
            lquote(lines_required.to_string().as_bytes())
        );
        if repetition != 0 {
            msg.push_str(&format!(" on repetition {}", repetition));
        }
        let _ = writeln!(err, "{msg}");
        self.fatal(None, out)
    }

    fn regexp_error(
        &mut self,
        arg: &[u8],
        repetition: i64,
        ignore: bool,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> CsplitFatal {
        let mut msg = format!("{}: {}: match not found", self.prog, lquote(arg));
        if repetition != 0 {
            msg.push_str(&format!(" on repetition {}", repetition));
        }
        let _ = writeln!(err, "{msg}");
        if !ignore {
            let _ = self.dump_rest();
            let _ = self.close_output_file(out);
        }
        self.fatal(None, out)
    }

    fn process_line_count(
        &mut self,
        p: &Control,
        repetition: i64,
        _args: &[Vec<u8>],
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<(), CsplitFatal> {
        let last_line_to_save = p.lines_required * (repetition + 1);
        self.create_output_file()
            .map_err(|m| self.fatal(Some(m), out))?;
        if self.no_more_lines() && self.opts.suppress_matched {
            return Err(self.handle_line_error(p.lines_required, repetition, out, err));
        }
        if self.avail >= self.lines.len() {
            return Err(CsplitFatal::Disappeared);
        }
        let mut linenum = self.avail as i64 + 1;
        while linenum < last_line_to_save {
            linenum += 1;
            let Some(line) = self.remove_line() else {
                return Err(self.handle_line_error(p.lines_required, repetition, out, err));
            };
            self.save_line(line)?;
        }
        self.close_output_file(out)?;
        if self.opts.suppress_matched {
            let _ = self.remove_line();
        }
        if self.no_more_lines() && !self.opts.suppress_matched {
            return Err(self.handle_line_error(p.lines_required, repetition, out, err));
        }
        Ok(())
    }

    fn process_regexp(
        &mut self,
        p: &Control,
        repetition: i64,
        args: &[Vec<u8>],
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<(), CsplitFatal> {
        let ignore = p.ignore;
        let bre = p.bre.as_ref().unwrap();
        if !ignore {
            self.create_output_file()
                .map_err(|m| self.fatal(Some(m), out))?;
        }
        if p.offset >= 0 {
            loop {
                self.cur += 1;
                let Some(idx) = self.find_line(self.cur) else {
                    if p.repeat_forever {
                        if !ignore {
                            let _ = self.dump_rest();
                            let _ = self.close_output_file(out);
                        }
                        return Err(CsplitFatal::ExitZero);
                    }
                    return Err(self.regexp_error(&args[p.argnum], repetition, ignore, out, err));
                };
                let line = self.line_bytes(idx);
                let mut len = line.len();
                if len > 0 && line[len - 1] == b'\n' {
                    len -= 1;
                }
                if bre.is_match(&line[..len]) {
                    break;
                }
                let Some(l) = self.remove_line() else { break };
                if !ignore {
                    self.save_line(l)?;
                }
            }
        } else {
            loop {
                self.cur += 1;
                let Some(idx) = self.find_line(self.cur) else {
                    if p.repeat_forever {
                        if !ignore {
                            let _ = self.dump_rest();
                            let _ = self.close_output_file(out);
                        }
                        return Err(CsplitFatal::ExitZero);
                    }
                    return Err(self.regexp_error(&args[p.argnum], repetition, ignore, out, err));
                };
                let line = self.line_bytes(idx);
                let mut len = line.len();
                if len > 0 && line[len - 1] == b'\n' {
                    len -= 1;
                }
                if bre.is_match(&line[..len]) {
                    break;
                }
            }
        }
        let break_line = self.cur + p.offset;
        self.write_to_file(break_line, ignore, p.argnum, args, out)?;
        if !ignore {
            self.close_output_file(out)?;
        }
        if p.offset > 0 {
            self.cur = break_line;
        }
        if self.opts.suppress_matched {
            let _ = self.remove_line();
        }
        Ok(())
    }

    /// split_file(): run all controls, then dump the remainder.
    pub fn split_file(
        &mut self,
        controls: &[Control],
        args: &[Vec<u8>],
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<(), CsplitFatal> {
        for p in controls {
            let mut j = 0i64;
            while p.repeat_forever || j <= p.repeat {
                if p.regexpr {
                    self.process_regexp(p, j, args, out, err)?;
                } else {
                    self.process_line_count(p, j, args, out, err)?;
                }
                j += 1;
            }
        }
        self.create_output_file()
            .map_err(|m| self.fatal(Some(m), out))?;
        self.dump_rest()?;
        self.close_output_file(out)?;
        Ok(())
    }
}

/// os error text without Rust's " (os error N)" suffix.
pub fn os_err(e: &std::io::Error) -> String {
    e.to_string()
        .split(" (os error")
        .next()
        .unwrap_or("")
        .to_string()
}
