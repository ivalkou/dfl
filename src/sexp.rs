//! Минимальный парсер S-выражений с позициями.
//!
//! Поддерживаются списки, строки с экранированием, символы, ключевые слова
//! (`:keyword`), целые числа, булевы литералы `#t` / `#f` и комментарии `;`.

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Позиция начала в символах исходного текста (0-based).
    pub start: usize,
    /// Позиция конца (не включительно) в символах исходного текста.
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
            None => Err(Error::parse("неожиданный конец файла", Some(start))),
            Some('(') => self.parse_list(start),
            Some(')') => {
                self.bump();
                Err(Error::parse("лишняя закрывающая скобка", Some(start)))
            }
            Some('"') => self.parse_string(start),
            Some('\'') => Err(Error::parse(
                "цитата ' не поддерживается в DFL",
                Some(start),
            )),
            Some('`') => Err(Error::parse(
                "quasiquote ` не поддерживается в DFL",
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
                None => {
                    return Err(Error::parse(
                        "незакрытая скобка: ожидалось ')'",
                        Some(start),
                    ))
                }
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
        self.bump(); // '"'
        let mut out = String::new();
        loop {
            match self.bump() {
                None => {
                    return Err(Error::parse(
                        "незакрытая строка: ожидалось '\"'",
                        Some(start),
                    ))
                }
                Some('"') => {
                    return Ok(Sexp {
                        kind: SexpKind::String(out),
                        span: self.span_from(start),
                    })
                }
                Some('\\') => match self.bump() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('0') => out.push('\0'),
                    Some(other) => {
                        return Err(Error::parse(
                            format!("неизвестная escape-последовательность: \\{other}"),
                            Some(self.here()),
                        ))
                    }
                    None => {
                        return Err(Error::parse(
                            "незакрытая строка: ожидалось '\"'",
                            Some(start),
                        ))
                    }
                },
                Some(c) => out.push(c),
            }
        }
    }

    fn parse_atom(&mut self, start: Span) -> Result<Sexp> {
        let mut raw = String::new();
        while let Some(c) = self.peek() {
            if c.is_whitespace() || c == '(' || c == ')' || c == ';' {
                break;
            }
            raw.push(c);
            self.bump();
        }
        if raw.is_empty() {
            return Err(Error::parse("ожидался атом", Some(start)));
        }
        let span = self.span_from(start);
        let kind = if let Some(rest) = raw.strip_prefix(':') {
            if rest.is_empty() {
                return Err(Error::parse("пустое ключевое слово ':'", Some(span)));
            }
            SexpKind::Keyword(rest.to_string())
        } else if raw == "#t" {
            SexpKind::Bool(true)
        } else if raw == "#f" {
            SexpKind::Bool(false)
        } else if raw.starts_with('#') {
            return Err(Error::parse(
                format!("неизвестный литерал '{raw}'"),
                Some(span),
            ));
        } else if is_integer(&raw) {
            match raw.parse::<i64>() {
                Ok(n) => SexpKind::Int(n),
                Err(_) => {
                    return Err(Error::parse(
                        format!("число вне диапазона: '{raw}'"),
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

fn is_integer(raw: &str) -> bool {
    let mut chars = raw.chars();
    match chars.next() {
        Some('-') => chars
            .clone()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false),
        Some(c) => c.is_ascii_digit(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_forms() {
        let forms = parse("(dfl 1) ; comment\n(process \"p\" (run a))").unwrap();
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
        assert!(err.message.contains("незакрытая"));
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
    fn rejects_quote() {
        assert!(parse("'foo").is_err());
    }
}
