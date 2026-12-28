//! Minimal S-expression parser with source positions.
//!
//! Supports lists, escaped strings (including R7RS-style line continuations),
//! raw block strings, resource literals `#"..."`, symbols, keywords (`:keyword`),
//! integers, boolean literals `#t` / `#f`, and `;` comments.

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Start position in source characters (0-based).
    pub start: usize,
    /// End position (exclusive) in source characters.
    pub end: usize,
    pub line: usize,
    pub col: usize,
}

impl Span {
    pub fn new(start: usize, end: usize, line: usize, col: usize) -> Self {
        Span {
            start,
            end,
            line,
            col,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SexpKind {
    Symbol(String),
    Keyword(String),
    String(String),
    /// `#"..."` path literal relative to the declaring DFL file.
    ResourcePath(String),
    Int(i64),
    Bool(bool),
    List(Vec<Sexp>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sexp {
    pub kind: SexpKind,
    pub span: Span,
}

impl Sexp {
    pub fn symbol(&self) -> Option<&str> {
        match &self.kind {
            SexpKind::Symbol(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn keyword(&self) -> Option<&str> {
        match &self.kind {
            SexpKind::Keyword(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

pub fn parse(source: &str) -> Result<Vec<Sexp>> {
    let mut parser = Parser {
        chars: source.chars().collect(),
        pos: 0,
        line: 1,
        col: 1,
    };
    let mut forms = Vec::new();
    parser.skip_trivia();
    while !parser.eof() {
        forms.push(parser.parse_form()?);
        parser.skip_trivia();
    }
    Ok(forms)
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    col: usize,
}

impl Parser {
    fn eof(&self) -> bool {
        self.pos >= self.chars.len()
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn here(&self) -> Span {
        Span::new(self.pos, self.pos, self.line, self.col)
    }

    fn span_from(&self, start: Span) -> Span {
        Span::new(start.start, self.pos, start.line, start.col)
    }

    fn skip_trivia(&mut self) {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.bump();
                }
                Some(';') => {
                    while let Some(c) = self.bump() {
                        if c == '\n' {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
    }

    fn parse_form(&mut self) -> Result<Sexp> {
        self.skip_trivia();
        let start = self.here();
        match self.peek() {
            None => Err(Error::parse("unexpected end of file", Some(start))),
            Some('(') => self.parse_list(start),
            Some(')') => {
                self.bump();
                Err(Error::parse("unmatched closing parenthesis", Some(start)))
            }
            Some('"') => self.parse_string(start),
            Some('#') if self.chars.get(self.pos + 1) == Some(&'"') => {
                self.parse_resource_string(start)
            }
            Some('\'') => Err(Error::parse("quote ' is not supported in DFL", Some(start))),
            Some('`') => Err(Error::parse(
                "quasiquote ` is not supported in DFL",
                Some(start),
            )),
            _ => self.parse_atom(start),
        }
    }

    fn parse_list(&mut self, start: Span) -> Result<Sexp> {
        self.bump(); // '('
        let mut items = Vec::new();
        loop {
            self.skip_trivia();
            match self.peek() {
                None => return Err(Error::parse("unclosed list: expected ')'", Some(start))),
                Some(')') => {
                    self.bump();
                    return Ok(Sexp {
                        kind: SexpKind::List(items),
                        span: self.span_from(start),
                    });
                }
                _ => items.push(self.parse_form()?),
            }
        }
    }

    fn parse_string(&mut self, start: Span) -> Result<Sexp> {
        if self.chars[self.pos..].starts_with(&['"'; 3]) {
            return self.parse_block_string(start);
        }
        self.bump(); // '"'
        let out = self.parse_string_body(start)?;
        Ok(Sexp {
            kind: SexpKind::String(out),
            span: self.span_from(start),
        })
    }

    fn parse_resource_string(&mut self, start: Span) -> Result<Sexp> {
        self.bump(); // '#'
        if self.chars[self.pos..].starts_with(&['"'; 3]) {
            return Err(Error::parse(
                "block strings are not supported for #\"...\" resource literals",
                Some(start),
            ));
        }
        self.bump(); // '"'
        let out = self.parse_string_body(start).map_err(|mut err| {
            if err.message == "unclosed string: expected '\"'" {
                err.message = "unclosed resource string: expected '\"'".to_string();
            }
            err
        })?;
        Ok(Sexp {
            kind: SexpKind::ResourcePath(out),
            span: self.span_from(start),
        })
    }

    fn parse_string_body(&mut self, start: Span) -> Result<String> {
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err(Error::parse("unclosed string: expected '\"'", Some(start))),
                Some('"') => return Ok(out),
                Some('\\') => match self.peek() {
                    Some('n') => {
                        self.bump();
                        out.push('\n');
                    }
                    Some('t') => {
                        self.bump();
                        out.push('\t');
                    }
                    Some('r') => {
                        self.bump();
                        out.push('\r');
                    }
                    Some('\\') => {
                        self.bump();
                        out.push('\\');
                    }
                    Some('"') => {
                        self.bump();
                        out.push('"');
                    }
                    Some('0') => {
                        self.bump();
                        out.push('\0');
                    }
                    Some(' ' | '\t' | '\n' | '\r') => {
                        self.consume_line_continuation()?;
                    }
                    Some(other) => {
                        self.bump();
                        return Err(Error::parse(
                            format!("unknown escape sequence: \\{other}"),
                            Some(self.here()),
                        ));
                    }
                    None => {
                        return Err(Error::parse("unclosed string: expected '\"'", Some(start)))
                    }
                },
                Some(c) => out.push(c),
            }
        }
    }

    fn parse_block_string(&mut self, start: Span) -> Result<Sexp> {
        for _ in 0..3 {
            self.bump();
        }
        if self.peek() == Some('\r') {
            self.bump();
        }
        if self.peek() != Some('\n') {
            return Err(Error::parse(
                "expected a newline immediately after opening block string delimiter",
                Some(start),
            ));
        }
        self.bump();
        let body = self.pos;
        loop {
            let line = self.pos;
            while matches!(self.peek(), Some(' ' | '\t')) {
                self.bump();
            }
            let rest = &self.chars[self.pos..];
            if rest.starts_with(&['"'; 3]) && rest.get(3).map_or(true, |&c| is_boundary(c)) {
                let indent = &self.chars[line..self.pos];
                let value = block_value(&self.chars[body..line], indent, body, start.line + 1)?;
                for _ in 0..3 {
                    self.bump();
                }
                return Ok(Sexp {
                    kind: SexpKind::String(value),
                    span: self.span_from(start),
                });
            }
            while self.bump() != Some('\n') {
                if self.eof() {
                    return Err(Error::parse("unclosed block string", Some(start)));
                }
            }
        }
    }

    /// Consume an R7RS-style line continuation: optional intraline whitespace
    /// before the line ending, the line ending itself, and optional
    /// intraline whitespace at the start of the next line.
    fn consume_line_continuation(&mut self) -> Result<()> {
        let start = self.here();
        let first = self.peek().unwrap_or(' ');
        while matches!(self.peek(), Some(' ') | Some('\t')) {
            self.bump();
        }
        match self.peek() {
            Some('\n') => {
                self.bump();
            }
            Some('\r') => {
                self.bump();
                if self.peek() != Some('\n') {
                    return Err(Error::parse(
                        format!("unknown escape sequence: \\{first}"),
                        Some(start),
                    ));
                }
                self.bump();
            }
            _ => {
                return Err(Error::parse(
                    format!("unknown escape sequence: \\{first}"),
                    Some(start),
                ));
            }
        }
        while matches!(self.peek(), Some(' ') | Some('\t')) {
            self.bump();
        }
        Ok(())
    }

    fn parse_atom(&mut self, start: Span) -> Result<Sexp> {
        let mut raw = String::new();
        while let Some(c) = self.peek() {
            if is_boundary(c) {
                break;
            }
            raw.push(c);
            self.bump();
        }
        if raw.is_empty() {
            return Err(Error::parse("expected atom", Some(start)));
        }
        let span = self.span_from(start);
        let kind = if let Some(rest) = raw.strip_prefix(':') {
            if rest.is_empty() {
                return Err(Error::parse("empty keyword ':'", Some(span)));
            }
            SexpKind::Keyword(rest.to_string())
        } else if raw == "#t" {
            SexpKind::Bool(true)
        } else if raw == "#f" {
            SexpKind::Bool(false)
        } else if raw.starts_with('#') {
            return Err(Error::parse(format!("unknown literal '{raw}'"), Some(span)));
        } else if is_integer(&raw) {
            match raw.parse::<i64>() {
                Ok(n) => SexpKind::Int(n),
                Err(_) => {
                    return Err(Error::parse(
                        format!("number out of range: '{raw}'"),
                        Some(span),
                    ))
                }
            }
        } else {
            SexpKind::Symbol(raw)
        };
        Ok(Sexp { kind, span })
    }
}

pub(crate) fn is_symbol_token(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.starts_with(['#', ':', '"', '\'', '`'])
        && !raw.contains(is_boundary)
        && !is_integer(raw)
}

fn is_boundary(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | ')' | ';')
}

// Only the closing line determines the prefix. Keep extra whitespace verbatim.
fn block_value(
    body: &[char],
    indent: &[char],
    mut pos: usize,
    first_line: usize,
) -> Result<String> {
    let mut value = String::new();
    for (i, raw) in body.split_inclusive(|&c| c == '\n').enumerate() {
        if i > 0 {
            value.push('\n');
        }
        let line = &raw[..raw.len() - 1]; // Every body line ends in LF or CRLF.
        let line = line.strip_suffix(&['\r']).unwrap_or(line);
        if !line.is_empty() {
            let content = line.strip_prefix(indent).ok_or_else(|| {
                Error::parse(
                    "block string line must match the closing delimiter's indentation",
                    Some(Span::new(pos, pos + line.len(), first_line + i, 1)),
                )
            })?;
            value.extend(content);
        }
        pos += raw.len();
    }
    Ok(value)
}

fn is_integer(raw: &str) -> bool {
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_forms() {
        let forms = parse("(dfl 1) ; comment\n(run a)").unwrap();
        assert_eq!(forms.len(), 2);
        assert_eq!(
            forms[0].kind,
            SexpKind::List(vec![
                Sexp {
                    kind: SexpKind::Symbol("dfl".into()),
                    span: Span::new(1, 4, 1, 2),
                },
                Sexp {
                    kind: SexpKind::Int(1),
                    span: Span::new(5, 6, 1, 6),
                },
            ])
        );
    }

    #[test]
    fn reports_unclosed_list() {
        let err = parse("(dfl 1").unwrap_err();
        assert!(err.message.contains("unclosed"));
        assert_eq!(err.span.unwrap().line, 1);
    }

    #[test]
    fn parses_keywords_strings_and_comments() {
        let forms = parse("(agent a :prompt \"hi\\n\\\"x\\\"\" ; tail\n :reads ())").unwrap();
        let list = match &forms[0].kind {
            SexpKind::List(items) => items,
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(list[2].kind, SexpKind::Keyword("prompt".into()));
        assert_eq!(list[3].kind, SexpKind::String("hi\n\"x\"".into()));
        assert_eq!(list[4].kind, SexpKind::Keyword("reads".into()));
        assert_eq!(list[5].kind, SexpKind::List(vec![]));
    }

    #[test]
    fn parses_resource_path_literals() {
        let forms =
            parse("(x #\"a/b.dfl\" #\"q\\n\\t\\r\\\\\\\"\\0\" #\"left \\\n  right\")").unwrap();
        let SexpKind::List(items) = &forms[0].kind else {
            panic!("expected list");
        };
        assert_eq!(items[1].kind, SexpKind::ResourcePath("a/b.dfl".into()));
        assert_eq!(
            items[2].kind,
            SexpKind::ResourcePath("q\n\t\r\\\"\0".into())
        );
        assert_eq!(items[3].kind, SexpKind::ResourcePath("left right".into()));
        assert_eq!(items[1].span, Span::new(3, 13, 1, 4));
    }

    #[test]
    fn rejects_malformed_resource_path_literals() {
        for (source, needle) in [
            ("#\"unterminated", "unclosed resource string"),
            ("#\"\"\"\nx\n  \"\"\"", "block strings are not supported"),
            ("#\"bad\\q\"", "unknown escape sequence"),
            ("#\"a\\ b\"", "unknown escape sequence"),
            ("#bogus", "unknown literal"),
        ] {
            let err = parse(source).unwrap_err();
            assert!(err.message.contains(needle), "{source}: {err}");
        }
        let forms = parse("#t #f").unwrap();
        assert_eq!(forms[0].kind, SexpKind::Bool(true));
        assert_eq!(forms[1].kind, SexpKind::Bool(false));
    }

    #[test]
    fn parses_line_continuations_in_strings() {
        let forms = parse("(x \"alpha \\\n  beta \\\n\tgamma\")").unwrap();
        let SexpKind::List(items) = &forms[0].kind else {
            panic!("expected list");
        };
        assert_eq!(items[1].kind, SexpKind::String("alpha beta gamma".into()));

        let forms = parse("(x \"a\\\r\n  b\")").unwrap();
        let SexpKind::List(items) = &forms[0].kind else {
            panic!("expected list");
        };
        assert_eq!(items[1].kind, SexpKind::String("ab".into()));
    }

    #[test]
    fn block_strings_are_raw_and_keep_extra_whitespace() {
        let source = concat!(
            "(x \"\"\"\n",
            "\n",
            "\t  \\n\\q\\\n",
            "\t  ; (\"quoted\")  \n",
            "\t  \"\"\"suffix and \"\"\" inside\n",
            "\t   \t\n",
            "\t  \n",
            "\t  \"\"\")",
        );
        let forms = parse(source).unwrap();
        let SexpKind::List(items) = &forms[0].kind else {
            panic!("expected list");
        };
        assert_eq!(
            items[1].kind,
            SexpKind::String(
                "\n\\n\\q\\\n; (\"quoted\")  \n\"\"\"suffix and \"\"\" inside\n \t\n".into()
            )
        );
    }

    #[test]
    fn block_string_spans_count_source_characters_before_normalization() {
        let forms = parse("é \"\"\"\r\n  α\r\n  β\n  \"\"\"; c\nnext").unwrap();
        assert_eq!(forms[1].kind, SexpKind::String("α\nβ".into()));
        assert_eq!(forms[1].span, Span::new(2, 21, 1, 3));
        assert_eq!(forms[2].span, Span::new(25, 29, 5, 1));
    }

    #[test]
    fn empty_blocks_and_blank_lines_have_no_implicit_newlines() {
        for (body, expected) in [("", ""), ("\n", ""), ("\n\n", "\n")] {
            let forms = parse(&format!("\"\"\"\n{body}  \"\"\"")).unwrap();
            assert_eq!(forms[0].kind, SexpKind::String(expected.into()));
        }
    }

    #[test]
    fn block_indent_must_match_exactly_even_on_whitespace_only_lines() {
        for line in [" x", "\tx", " "] {
            let err = parse(&format!("\"\"\"\r\n  é\r\n{line}\n  \"\"\"")).unwrap_err();
            assert!(err.message.contains("indentation"));
            assert_eq!(err.span, Some(Span::new(10, 10 + line.len(), 3, 1)));
        }
    }

    #[test]
    fn rejects_invalid_block_delimiters() {
        assert!(parse(r#"(concat """x")"#).is_err());
        for source in ["\"\"\"inline\"\"\"", "\"\"\" \n\"\"\"", "\"\"\"\r\"\"\""] {
            assert!(parse(source).unwrap_err().message.contains("newline"));
        }
        for source in ["\"\"\"\n", "\"\"\"\nx \"\"\"", "\"\"\"\n\"\"\"suffix"] {
            assert!(parse(source)
                .unwrap_err()
                .message
                .contains("unclosed block string"));
        }
    }

    #[test]
    fn ordinary_strings_preserve_literal_crlf_and_decode_escapes() {
        let forms = parse("\"\" \"a\r\n  b\\n\\\"\\\"\\\"\"").unwrap();
        assert_eq!(forms[0].kind, SexpKind::String(String::new()));
        assert_eq!(forms[1].kind, SexpKind::String("a\r\n  b\n\"\"\"".into()));
    }

    #[test]
    fn rejects_whitespace_escape_without_line_ending() {
        let err = parse("(x \"a\\ b\")").unwrap_err();
        assert!(err.message.contains("unknown escape sequence"));
        let err = parse("(x \"a\\").unwrap_err();
        assert!(err.message.contains("unclosed string"));
    }

    #[test]
    fn rejects_quote() {
        assert!(parse("'foo").is_err());
    }

    #[test]
    fn digit_prefixed_symbols_are_symbols() {
        let forms = parse("123abc -1worker 42 -7").unwrap();
        assert_eq!(forms[0].kind, SexpKind::Symbol("123abc".into()));
        assert_eq!(forms[1].kind, SexpKind::Symbol("-1worker".into()));
        assert_eq!(forms[2].kind, SexpKind::Int(42));
        assert_eq!(forms[3].kind, SexpKind::Int(-7));
    }
}
