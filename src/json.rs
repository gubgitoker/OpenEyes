//! 极简 JSON 值类型与解析器（零依赖）。
//! 只覆盖内核/桥接/DSL 所需：null/bool/number/string/array/object。
//! 不追求严格 JSON 规范，追求小而快、无外部 crate。

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

impl Json {
    pub fn as_str(&self) -> Option<&str> {
        if let Json::Str(s) = self { Some(s) } else { None }
    }
    pub fn as_f64(&self) -> Option<f64> {
        if let Json::Num(n) = self { Some(*n) } else { None }
    }
    pub fn as_bool(&self) -> Option<bool> {
        if let Json::Bool(b) = self { Some(*b) } else { None }
    }
    pub fn as_arr(&self) -> Option<&Vec<Json>> {
        if let Json::Arr(a) = self { Some(a) } else { None }
    }
    pub fn as_obj(&self) -> Option<&BTreeMap<String, Json>> {
        if let Json::Obj(o) = self { Some(o) } else { None }
    }
    pub fn as_obj_mut(&mut self) -> Option<&mut BTreeMap<String, Json>> {
        if let Json::Obj(o) = self { Some(o) } else { None }
    }
    pub fn get(&self, key: &str) -> Option<&Json> {
        self.as_obj().and_then(|o| o.get(key))
    }
    /// 取字符串，缺省返回 default
    pub fn str_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.get(key).and_then(|v| v.as_str()).unwrap_or(default)
    }
    /// 紧凑序列化
    pub fn dump(&self) -> String {
        let mut s = String::with_capacity(64);
        self.write(&mut s);
        s
    }
    fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Num(n) => {
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    out.push_str(&format!("{}", *n as i64));
                } else {
                    out.push_str(&format!("{}", n));
                }
            }
            Json::Str(s) => write_str(s, out),
            Json::Arr(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 { out.push(','); }
                    v.write(out);
                }
                out.push(']');
            }
            Json::Obj(o) => {
                out.push('{');
                for (i, (k, v)) in o.iter().enumerate() {
                    if i > 0 { out.push(','); }
                    write_str(k, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// 轻量解析：返回 (值, 剩余字节位置)
pub fn parse(input: &str) -> Result<Json, String> {
    let b = input.as_bytes();
    let mut i = 0;
    skip_ws(b, &mut i);
    let (v, ni) = parse_value(b, i)?;
    i = ni;
    skip_ws(b, &mut i);
    if i != b.len() {
        return Err(format!("JSON 尾部多余字符 at {}", i));
    }
    Ok(v)
}

fn skip_ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && b[*i].is_ascii_whitespace() { *i += 1; }
}

fn parse_value(b: &[u8], i: usize) -> Result<(Json, usize), String> {
    if i >= b.len() { return Err("意外的 JSON 结尾".into()); }
    match b[i] {
        b'n' => { expect(b, i, b"null")?; Ok((Json::Null, i + 4)) }
        b't' => { expect(b, i, b"true")?; Ok((Json::Bool(true), i + 4)) }
        b'f' => { expect(b, i, b"false")?; Ok((Json::Bool(false), i + 5)) }
        b'"' => {
            let (s, ni) = parse_string(b, i)?;
            Ok((Json::Str(s), ni))
        }
        b'[' => parse_array(b, i),
        b'{' => parse_object(b, i),
        b'-' | b'0'..=b'9' => parse_number(b, i),
        c => Err(format!("无法识别的 JSON 字符 '{}' at {}", c as char, i)),
    }
}

fn expect(b: &[u8], i: usize, word: &[u8]) -> Result<(), String> {
    if i + word.len() <= b.len() && &b[i..i + word.len()] == word {
        Ok(())
    } else {
        Err(format!("期望 {:?} at {}", String::from_utf8_lossy(word), i))
    }
}

fn parse_string(b: &[u8], mut i: usize) -> Result<(String, usize), String> {
    if b[i] != b'"' { return Err("字符串缺少起始引号".into()); }
    i += 1;
    let mut out = String::new();
    while i < b.len() {
        match b[i] {
            b'"' => return Ok((out, i + 1)),
            b'\\' => {
                i += 1;
                if i >= b.len() { return Err("转义字符不完整".into()); }
                match b[i] {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        if i + 4 >= b.len() { return Err("unicode 转义不完整".into()); }
                        let hex = std::str::from_utf8(&b[i + 1..i + 5]).map_err(|e| e.to_string())?;
                        let cp = u32::from_str_radix(hex, 16).map_err(|e| e.to_string())?;
                        if let Some(c) = char::from_u32(cp) { out.push(c); }
                        i += 4;
                    }
                    c => out.push(c as char),
                }
                i += 1;
            }
            c if c < 0x80 => { out.push(c as char); i += 1; }
            _ => {
                // 处理 UTF-8 多字节
                let rest = std::str::from_utf8(&b[i..]).map_err(|e| e.to_string())?;
                let c = rest.chars().next().unwrap();
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
    Err("字符串未闭合".into())
}

fn parse_array(b: &[u8], mut i: usize) -> Result<(Json, usize), String> {
    i += 1; // [
    let mut arr = Vec::new();
    skip_ws(b, &mut i);
    if i < b.len() && b[i] == b']' { return Ok((Json::Arr(arr), i + 1)); }
    loop {
        skip_ws(b, &mut i);
        let (v, ni) = parse_value(b, i)?;
        arr.push(v);
        i = ni;
        skip_ws(b, &mut i);
        if i >= b.len() { return Err("数组未闭合".into()); }
        if b[i] == b',' { i += 1; continue; }
        if b[i] == b']' { return Ok((Json::Arr(arr), i + 1)); }
        return Err(format!("数组意外字符 at {}", i));
    }
}

fn parse_object(b: &[u8], mut i: usize) -> Result<(Json, usize), String> {
    i += 1; // {
    let mut obj = BTreeMap::new();
    skip_ws(b, &mut i);
    if i < b.len() && b[i] == b'}' { return Ok((Json::Obj(obj), i + 1)); }
    loop {
        skip_ws(b, &mut i);
        let (key, ni) = parse_string(b, i)?;
        i = ni;
        skip_ws(b, &mut i);
        if i >= b.len() || b[i] != b':' { return Err("对象缺少冒号".into()); }
        i += 1;
        skip_ws(b, &mut i);
        let (v, ni) = parse_value(b, i)?;
        obj.insert(key, v);
        i = ni;
        skip_ws(b, &mut i);
        if i >= b.len() { return Err("对象未闭合".into()); }
        if b[i] == b',' { i += 1; continue; }
        if b[i] == b'}' { return Ok((Json::Obj(obj), i + 1)); }
        return Err(format!("对象意外字符 at {}", i));
    }
}

fn parse_number(b: &[u8], mut i: usize) -> Result<(Json, usize), String> {
    let start = i;
    if b[i] == b'-' { i += 1; }
    while i < b.len() && b[i].is_ascii_digit() { i += 1; }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() { i += 1; }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') { i += 1; }
        while i < b.len() && b[i].is_ascii_digit() { i += 1; }
    }
    let s = std::str::from_utf8(&b[start..i]).map_err(|e| e.to_string())?;
    let n = s.parse::<f64>().map_err(|e| e.to_string())?;
    Ok((Json::Num(n), i))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let src = r#"{"a":1,"b":"中文","c":[true,null,2.5],"d":{"x":"y"}}"#;
        let v = parse(src).unwrap();
        assert_eq!(v.get("a").unwrap().as_f64().unwrap(), 1.0);
        assert_eq!(v.get("b").unwrap().as_str().unwrap(), "中文");
        assert_eq!(v.get("c").unwrap().as_arr().unwrap().len(), 3);
        assert_eq!(v.get("d").unwrap().get("x").unwrap().as_str().unwrap(), "y");
        let dumped = v.dump();
        assert_eq!(parse(&dumped).unwrap(), v);
    }
}
