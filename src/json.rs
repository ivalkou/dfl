//! Minimal JSON parser shared by adapters and run journals.

pub(crate) mod exact;

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    UInt(u64),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::UInt(value) => Some(*value as f64),
            Json::Number(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Json::UInt(value) => Some(*value),
            _ => self
                .as_f64()
                .filter(|value| value.is_finite() && *value >= 0.0)
                .map(|value| value as u64),
        }
    }

    pub(crate) fn string_list(&self) -> Option<Vec<String>> {
        self.as_array()?
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect()
    }

    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(values) => Some(values),
            _ => None,
        }
    }
}

pub fn parse_json_line(line: &str) -> Option<Json> {
    let mut parser = JsonParser {
        bytes: line.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.value(0).ok()?;
    parser.skip_ws();
    if parser.pos == parser.bytes.len() {
        Some(value)
    } else {
        None
    }
}

/// Format validated tokens rather than reprinting rounded floating-point values.
/// Return `None` for invalid input or when indentation exceeds the output budget.
pub fn pretty_json(text: &str, max_bytes: usize) -> Option<String> {
    parse_json_line(text)?;
    let mut parser = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let mut out = String::with_capacity(text.len());
    let mut depth = 0;
    let mut previous = None;
    loop {
        parser.skip_ws();
        let Some(token) = parser.peek() else {
            return Some(out);
        };
        let closing = matches!(token, b'}' | b']');
        let opened = matches!(previous, Some(b'{' | b'['));
        if closing {
            depth -= 1;
        }
        if previous == Some(b',') || opened != closing {
            out.push('\n');
            out.push_str(&"  ".repeat(depth));
        }
        match token {
            b'"' => out.push_str(&crate::report::json_string(&parser.string().ok()?)),
            b'-' | b'0'..=b'9' => out.push_str(parser.number_text().ok()?),
            _ => {
                parser.pos += 1;
                out.push(token as char);
                match token {
                    b'{' | b'[' => depth += 1,
                    b':' => out.push(' '),
                    _ => {}
                }
            }
        }
        if out.len() > max_bytes {
            return None;
        }
        previous = Some(token);
    }
}

#[test]
fn rejects_excessive_nesting() {
    let deep = format!("{}null{}", "[".repeat(10000), "]".repeat(10000));
    assert!(parse_json_line(&deep).is_none());
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl JsonParser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> std::result::Result<(), ()> {
        if self.next() == Some(byte) {
            Ok(())
        } else {
            Err(())
        }
    }

    fn value(&mut self, depth: usize) -> std::result::Result<Json, ()> {
        if depth > 128 {
            return Err(());
        }
        self.skip_ws();
        match self.peek().ok_or(())? {
            b'{' => self.object(depth + 1),
            b'[' => self.array(depth + 1),
            b'"' => self.string().map(Json::String),
            b't' => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            b'f' => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            b'n' => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(()),
        }
    }

    fn literal(&mut self, text: &str) -> std::result::Result<(), ()> {
        for byte in text.bytes() {
            self.expect(byte)?;
        }
        Ok(())
    }

    fn number(&mut self) -> std::result::Result<Json, ()> {
        let text = self.number_text()?;
        if let Ok(value) = text.parse::<u64>() {
            return Ok(Json::UInt(value));
        }
        text.parse::<f64>().map(Json::Number).map_err(|_| ())
    }

    fn number_text(&mut self) -> Result<&str, ()> {
        let start = self.pos;
        let negative = self.peek() == Some(b'-');
        if negative {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(());
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(()),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac {
                return Err(());
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp {
                return Err(());
            }
        }
        std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| ())
    }

    fn object(&mut self, depth: usize) -> std::result::Result<Json, ()> {
        self.expect(b'{')?;
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':')?;
            let value = self.value(depth)?;
            entries.push((key, value));
            self.skip_ws();
            match self.next().ok_or(())? {
                b',' => continue,
                b'}' => return Ok(Json::Object(entries)),
                _ => return Err(()),
            }
        }
    }

    fn array(&mut self, depth: usize) -> std::result::Result<Json, ()> {
        self.expect(b'[')?;
        self.skip_ws();
        let mut values = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(values));
        }
        loop {
            values.push(self.value(depth)?);
            self.skip_ws();
            match self.next().ok_or(())? {
                b',' => continue,
                b']' => return Ok(Json::Array(values)),
                _ => return Err(()),
            }
        }
    }

    fn string(&mut self) -> std::result::Result<String, ()> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            match self.next().ok_or(())? {
                b'"' => return Ok(out),
                b'\\' => match self.next().ok_or(())? {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{08}'),
                    b'f' => out.push('\u{0c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            self.expect(b'\\')?;
                            self.expect(b'u')?;
                            let low = self.hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(());
                            }
                            let combined =
                                0x10000 + (((code - 0xD800) as u32) << 10) + (low - 0xDC00) as u32;
                            out.push(char::from_u32(combined).ok_or(())?);
                        } else {
                            out.push(char::from_u32(code as u32).ok_or(())?);
                        }
                    }
                    _ => return Err(()),
                },
                byte => {
                    if byte < 0x20 {
                        return Err(());
                    }
                    if byte < 0x80 {
                        out.push(byte as char);
                        continue;
                    }
                    let start = self.pos - 1;
                    let width = match byte {
                        0xC2..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        0xF0..=0xF4 => 4,
                        _ => return Err(()),
                    };
                    let end = start.checked_add(width).ok_or(())?;
                    let slice = self.bytes.get(start..end).ok_or(())?;
                    let ch = std::str::from_utf8(slice)
                        .map_err(|_| ())?
                        .chars()
                        .next()
                        .ok_or(())?;
                    out.push(ch);
                    self.pos = end;
                }
            }
        }
    }

    fn hex4(&mut self) -> std::result::Result<u16, ()> {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self.next().ok_or(())?;
            let digit = match byte {
                b'0'..=b'9' => (byte - b'0') as u16,
                b'a'..=b'f' => (byte - b'a' + 10) as u16,
                b'A'..=b'F' => (byte - b'A' + 10) as u16,
                _ => return Err(()),
            };
            value = (value << 4) | digit;
        }
        Ok(value)
    }
}
