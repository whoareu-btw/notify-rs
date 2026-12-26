//! A small JSON reader, just enough to look through `pw-dump` output.
//! Strict about structure, bounded in depth and size, and it never panics:
//! anything it does not understand is `None`.

/// Nesting deeper than this is refused (pw-dump is about 6 levels deep).
const MAX_DEPTH: usize = 48;

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(v) => v.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// A chain of keys: `v.path(&["info", "props"])`.
    pub fn path(&self, keys: &[&str]) -> Option<&Json> {
        keys.iter().try_fold(self, |v, k| v.get(k))
    }

    pub fn as_str(&self) -> Option<&str> {
        if let Json::Str(s) = self { Some(s) } else { None }
    }

    pub fn as_f64(&self) -> Option<f64> {
        if let Json::Num(n) = self { Some(*n) } else { None }
    }

    pub fn as_array(&self) -> Option<&[Json]> {
        if let Json::Arr(v) = self { Some(v) } else { None }
    }
}

pub fn parse(s: &str) -> Option<Json> {
    let mut p = P { b: s.as_bytes(), i: 0 };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    (p.i == p.b.len()).then_some(v)
}

struct P<'a> {
    b: &'a [u8],
    i: usize,
}

impl P<'_> {
    fn ws(&mut self) {
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        (self.b.get(self.i) == Some(&c)).then(|| self.i += 1)
    }

    fn lit(&mut self, word: &str, v: Json) -> Option<Json> {
        self.b[self.i..].starts_with(word.as_bytes()).then(|| {
            self.i += word.len();
            v
        })
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > MAX_DEPTH {
            return None;
        }
        match *self.b.get(self.i)? {
            b'{' => {
                self.i += 1;
                let mut out = Vec::new();
                self.ws();
                if self.eat(b'}').is_some() {
                    return Some(Json::Obj(out));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    self.ws();
                    self.eat(b':')?;
                    self.ws();
                    out.push((k, self.value(depth + 1)?));
                    self.ws();
                    if self.eat(b',').is_some() {
                        continue;
                    }
                    self.eat(b'}')?;
                    return Some(Json::Obj(out));
                }
            }
            b'[' => {
                self.i += 1;
                let mut out = Vec::new();
                self.ws();
                if self.eat(b']').is_some() {
                    return Some(Json::Arr(out));
                }
                loop {
                    self.ws();
                    out.push(self.value(depth + 1)?);
                    self.ws();
                    if self.eat(b',').is_some() {
                        continue;
                    }
                    self.eat(b']')?;
                    return Some(Json::Arr(out));
                }
            }
            b'"' => self.string().map(Json::Str),
            b't' => self.lit("true", Json::Bool(true)),
            b'f' => self.lit("false", Json::Bool(false)),
            b'n' => self.lit("null", Json::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    fn number(&mut self) -> Option<Json> {
        let start = self.i;
        while matches!(self.b.get(self.i), Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')) {
            self.i += 1;
        }
        let n: f64 = std::str::from_utf8(&self.b[start..self.i]).ok()?.parse().ok()?;
        n.is_finite().then_some(Json::Num(n))
    }

    fn hex4(&mut self) -> Option<u32> {
        let h = self.b.get(self.i..self.i + 4)?;
        self.i += 4;
        u32::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()
    }

    fn string(&mut self) -> Option<String> {
        self.eat(b'"')?;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let c = *self.b.get(self.i)?;
            self.i += 1;
            match c {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let e = *self.b.get(self.i)?;
                    self.i += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let hi = self.hex4()?;
                            let cp = if (0xD800..0xDC00).contains(&hi) {
                                // a surrogate pair: the low half must follow
                                if self.b.get(self.i..self.i + 2) != Some(b"\\u") {
                                    return None;
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return None;
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else {
                                hi
                            };
                            char::from_u32(cp)?
                        }
                        _ => return None,
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                0..=0x1f => return None, // raw control characters are not allowed in strings
                _ => out.push(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_pw_dump_prints() {
        let v = parse(r#" [ {"id": 78, "type": "PipeWire:Interface:Node", "info": {"state": "running", "props": {"application.name": "LibreWolf", "application.process.id": 1234, "x": null, "ok": true, "vol": -1.5e-1}}} ] "#).unwrap();
        let n = &v.as_array().unwrap()[0];
        assert_eq!(n.get("id").and_then(Json::as_f64), Some(78.0));
        assert_eq!(n.path(&["info", "state"]).and_then(Json::as_str), Some("running"));
        assert_eq!(n.path(&["info", "props", "application.name"]).and_then(Json::as_str), Some("LibreWolf"));
        assert_eq!(n.path(&["info", "props", "vol"]).and_then(Json::as_f64), Some(-0.15));
        assert_eq!(n.path(&["info", "props", "x"]), Some(&Json::Null));
        assert_eq!(n.path(&["info", "nope", "x"]), None);
        assert_eq!(parse("[]"), Some(Json::Arr(vec![])));
        assert_eq!(parse("{}"), Some(Json::Obj(vec![])));
    }

    #[test]
    fn strings_decode_escapes_and_utf8() {
        assert_eq!(parse(r#""a\"b\\c\/d\n\t""#), Some(Json::Str("a\"b\\c/d\n\t".into())));
        assert_eq!(parse(r#""\u00e9\u3042""#), Some(Json::Str("éあ".into())));
        assert_eq!(parse(r#""\ud83c\udfb5""#), Some(Json::Str("🎵".into())), "surrogate pair");
        assert_eq!(parse("\"星のカービィ - 夢\""), Some(Json::Str("星のカービィ - 夢".into())));
    }

    #[test]
    fn malformed_input_is_none_never_a_panic() {
        for bad in [
            "", " ", "[", "]", "{", "{\"a\"}", "{\"a\":}", "{\"a\":1,}", "[1,]", "[1 2]", "tru", "nul", "-", "1.2.3", "\"abc", "\"\\x\"", "\"\\u12\"", "\"\\ud800\"",
            "\"\\ud800\\u0041\"", "\"a\nb\"", "[1] x", "{'a':1}", "\u{0}", "1e999",
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
        // too deep is refused, not a stack overflow
        let deep = "[".repeat(100_000) + &"]".repeat(100_000);
        assert_eq!(parse(&deep), None);
        let ok = "[".repeat(40) + &"]".repeat(40);
        assert!(parse(&ok).is_some());
        // every prefix of a real document is an error, not a panic
        let doc = r#"[{"id":1,"info":{"props":{"a":"\u00e9\ud83c\udfb5","b":[1,2.5,-3e2,true,null]}}}]"#;
        for n in 0..doc.len() {
            if doc.is_char_boundary(n) {
                assert_eq!(parse(&doc[..n]), None, "prefix {n}");
            }
        }
        assert!(parse(doc).is_some());
    }
}
