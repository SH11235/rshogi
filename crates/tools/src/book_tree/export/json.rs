use std::borrow::Cow;

pub(super) enum Json<'a> {
    String(Cow<'a, str>),
    Number(String),
    Null,
    Array(Vec<Self>),
    Object(Vec<(&'a str, Self)>),
}
impl<'a> Json<'a> {
    pub fn string(s: impl Into<Cow<'a, str>>) -> Self {
        Self::String(s.into())
    }
    pub fn integer(n: impl ToString) -> Self {
        Self::Number(n.to_string())
    }
    pub fn object(fields: impl IntoIterator<Item = (&'a str, Self)>) -> Self {
        Self::Object(fields.into_iter().collect())
    }
    pub fn render(&self) -> Vec<u8> {
        let mut text = Vec::new();
        self.write(&mut text, 0);
        text.push(b'\n');
        text
    }
    fn write(&self, out: &mut Vec<u8>, level: usize) {
        match self {
            Self::String(s) => serde_json::to_writer(out, s.as_ref()).expect("文字列"),
            Self::Number(s) => out.extend_from_slice(s.as_bytes()),
            Self::Null => out.extend_from_slice(b"null"),
            Self::Array(items) => {
                out.push(b'[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    newline(out, level + 1);
                    item.write(out, level + 1);
                }
                if !items.is_empty() {
                    newline(out, level);
                }
                out.push(b']');
            }
            Self::Object(items) => {
                out.push(b'{');
                for (i, (key, item)) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    newline(out, level + 1);
                    serde_json::to_writer(&mut *out, key).expect("文字列");
                    out.extend_from_slice(b": ");
                    item.write(out, level + 1);
                }
                if !items.is_empty() {
                    newline(out, level);
                }
                out.push(b'}');
            }
        }
    }
}

fn newline(out: &mut Vec<u8>, level: usize) {
    out.push(b'\n');
    out.resize(out.len() + level * 2, b' ');
}

#[cfg(test)]
mod tests {
    use super::Json;

    #[test]
    fn render_keeps_field_order_escaping_and_integer_digits() {
        let text = String::from("日本語\n\"\\\u{1}");
        let json = Json::object([
            ("z", Json::string(text.as_str())),
            ("a", Json::Array(vec![Json::Null, Json::integer(u128::MAX)])),
            ("empty", Json::object([])),
        ]);
        assert_eq!(
            json.render(),
            concat!(
                "{\n",
                "  \"z\": \"日本語\\n\\\"\\\\\\u0001\",\n",
                "  \"a\": [\n    null,\n    340282366920938463463374607431768211455\n  ],\n",
                "  \"empty\": {}\n",
                "}\n",
            )
            .as_bytes()
        );
    }
}
