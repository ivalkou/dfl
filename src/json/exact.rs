//! Strict contract values share the JSON lexer, but never round numbers to f64.
use super::JsonParser;
use std::{cmp::Ordering, collections::BTreeMap};

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Value {
    Null,
    Bool(bool),
    Number(Decimal),
    String(String),
    Array(Vec<Value>),
    Object(BTreeMap<String, Value>),
}

// Normalized significant digits, and the decimal point relative to their start.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Decimal {
    sign: i8,
    point: i64,
    digits: String,
}
impl Decimal {
    fn parse(text: &str) -> Result<Self, &'static str> {
        let unsigned = text.trim_start_matches('-');
        let range = "decimal exponent out of range";
        let (mantissa, exp) = match unsigned.split_once(['e', 'E']) {
            Some((m, e)) => (m, e.parse::<i64>().map_err(|_| range)?),
            None => (unsigned, 0),
        };
        let raw = mantissa.replace('.', "");
        let significant = raw.trim_start_matches('0');
        if significant.is_empty() {
            return Ok(Self {
                sign: 0,
                point: 0,
                digits: String::new(),
            });
        }
        let shift = mantissa.find('.').unwrap_or(mantissa.len()) as i64
            - (raw.len() - significant.len()) as i64;
        Ok(Self {
            sign: if text.starts_with('-') { -1 } else { 1 },
            point: exp.checked_add(shift).ok_or(range)?,
            digits: significant.trim_end_matches('0').to_owned(),
        })
    }
    pub(crate) fn is_integer(&self) -> bool {
        self.point >= self.digits.len() as i64
    }
    pub(crate) fn as_usize(&self) -> Option<usize> {
        if self.sign == 0 {
            return Some(0);
        }
        if self.sign < 0 || !self.is_integer() {
            return None;
        }
        let zeros = u32::try_from(self.point - self.digits.len() as i64).ok()?;
        self.digits
            .parse::<usize>()
            .ok()?
            .checked_mul(10usize.checked_pow(zeros)?)
    }
}
impl std::fmt::Display for Decimal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.sign == 0 {
            return f.write_str("0");
        }
        if self.sign < 0 {
            f.write_str("-")?;
        }
        let power = i128::from(self.point) - self.digits.len() as i128;
        match power {
            0..=16 => write!(f, "{}{}", self.digits, "0".repeat(power as usize)),
            _ => write!(f, "{}e{power}", self.digits),
        }
    }
}
impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        self.sign.cmp(&other.sign).then_with(|| {
            let magnitude = (self.point, &self.digits).cmp(&(other.point, &other.digits));
            if self.sign < 0 {
                magnitude.reverse()
            } else {
                magnitude
            }
        })
    }
}
impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub(crate) fn parse(text: &str) -> Result<Value, String> {
    let mut p = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let result = p.exact_value(0).and_then(|v| {
        p.skip_ws();
        if p.peek().is_some() {
            Err("unexpected trailing data")
        } else {
            Ok(v)
        }
    });
    result.map_err(|reason| {
        let prefix = &p.bytes[..p.pos];
        let line = 1 + prefix.iter().filter(|&&b| b == b'\n').count();
        let col = 1 + prefix
            .iter()
            .rev()
            .take_while(|&&b| b != b'\n')
            .filter(|&&b| b & 0xc0 != 0x80)
            .count();
        format!("{line}:{col}: {reason}")
    })
}
impl JsonParser<'_> {
    fn exact_value(&mut self, depth: usize) -> Result<Value, &'static str> {
        self.skip_ws();
        match self.peek() {
            Some(b'{' | b'[') if depth >= 128 => Err("JSON nesting exceeds 128"),
            Some(b'{' | b'[') => {
                let object = self.next() == Some(b'{');
                let close = if object { b'}' } else { b']' };
                let mut fields = BTreeMap::new();
                let mut items = Vec::new();
                self.skip_ws();
                if self.peek() != Some(close) {
                    loop {
                        if object {
                            self.skip_ws();
                            let key = self.string().map_err(|_| "invalid object key")?;
                            if fields.contains_key(&key) {
                                return Err("duplicate object key");
                            }
                            self.skip_ws();
                            self.expect(b':').map_err(|_| "expected ':'")?;
                            fields.insert(key, self.exact_value(depth + 1)?);
                        } else {
                            items.push(self.exact_value(depth + 1)?)
                        }
                        self.skip_ws();
                        if self.peek() == Some(close) {
                            break;
                        }
                        if self.peek() != Some(b',') {
                            return Err(if object {
                                "expected ',' or '}'"
                            } else {
                                "expected ',' or ']'"
                            });
                        }
                        self.pos += 1;
                    }
                }
                self.pos += 1;
                Ok(if object {
                    Value::Object(fields)
                } else {
                    Value::Array(items)
                })
            }
            Some(b'"') => self
                .string()
                .map(Value::String)
                .map_err(|_| "invalid string"),
            Some(b'-' | b'0'..=b'9') => {
                Decimal::parse(self.number_text().map_err(|_| "invalid number")?).map(Value::Number)
            }
            Some(b't') => self
                .literal("true")
                .map(|_| Value::Bool(true))
                .map_err(|_| "invalid literal"),
            Some(b'f') => self
                .literal("false")
                .map(|_| Value::Bool(false))
                .map_err(|_| "invalid literal"),
            Some(b'n') => self
                .literal("null")
                .map(|_| Value::Null)
                .map_err(|_| "invalid literal"),
            _ => Err("expected a JSON value"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_values() {
        for bad in [
            "[1,]",
            "01",
            "-",
            "1.",
            "1e-",
            "true false",
            r#"{"a":0,"\u0061":2}"#,
            r#""\ud800""#,
        ] {
            assert!(parse(bad).is_err(), "{bad}")
        }
        assert!(parse("[\n  ?]").unwrap_err().starts_with("2:3:"));
        assert!(parse(&"[".repeat(5000)).is_err());
        assert_eq!(parse("-0"), parse("0.00"));
        assert_eq!(parse("-0.01020"), parse("-102e-4"));
        assert!(Decimal::parse("-1.11").unwrap() < Decimal::parse("-1.1").unwrap());
    }
}
