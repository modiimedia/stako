use arri::{DecodeError, Decoder, Timestamp, Value};

use crate::yaml::{Entry, Node, NodeKind};

pub(crate) struct YamlDecoder<'a> {
    next: Option<&'a Node>,
    stack: Vec<Frame<'a>>,
}

enum Frame<'a> {
    Map(std::slice::Iter<'a, Entry>),
    List(std::slice::Iter<'a, Node>),
}

impl<'a> YamlDecoder<'a> {
    pub(crate) fn new(root: &'a Node) -> YamlDecoder<'a> {
        YamlDecoder {
            next: Some(root),
            stack: Vec::new(),
        }
    }

    fn peek(&self) -> Result<&'a Node, DecodeError> {
        self.next
            .ok_or_else(|| DecodeError::custom("there is no value to read here"))
    }

    fn take(&mut self) -> Result<&'a Node, DecodeError> {
        let node = self.peek()?;
        self.next = None;
        Ok(node)
    }

    fn take_text(&mut self, expected: &str) -> Result<&'a str, DecodeError> {
        let node = self.peek()?;
        match &node.kind {
            NodeKind::Scalar(text) => {
                self.next = None;
                Ok(text)
            }
            _ => Err(DecodeError::invalid_type(expected, node.describe())),
        }
    }

    fn take_integer(&mut self, expected: &str, min: i128, max: i128) -> Result<i128, DecodeError> {
        let text = self.take_text(expected)?;
        let value = parse_integer(text).ok_or_else(|| {
            DecodeError::invalid_value(format!("expected {expected} but found `{text}`"))
        })?;
        if value < min || value > max {
            return Err(DecodeError::invalid_value(format!(
                "expected {expected} from {min} to {max} but found {value}"
            )));
        }
        Ok(value)
    }

    fn take_float(&mut self) -> Result<f64, DecodeError> {
        let text = self.take_text("a number")?;
        parse_float(text).ok_or_else(|| {
            DecodeError::invalid_value(format!("expected a number but found `{text}`"))
        })
    }
}

pub(crate) fn parse_integer(text: &str) -> Option<i128> {
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let magnitude = if let Some(hex) = digits.strip_prefix("0x") {
        i128::from_str_radix(hex, 16).ok()?
    } else if let Some(octal) = digits.strip_prefix("0o") {
        i128::from_str_radix(octal, 8).ok()?
    } else if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        digits.parse().ok()?
    } else {
        return None;
    };
    Some(if negative { -magnitude } else { magnitude })
}

fn parse_float(text: &str) -> Option<f64> {
    let looks_numeric = text
        .bytes()
        .all(|byte| byte.is_ascii_digit() || b"+-.eE".contains(&byte));
    if looks_numeric {
        text.parse().ok()
    } else {
        None
    }
}

macro_rules! decode_integers {
    ($($method:ident => $ty:ty),* $(,)?) => {
        $(
            fn $method(&mut self) -> Result<$ty, DecodeError> {
                let value = self.take_integer("a whole number", <$ty>::MIN as i128, <$ty>::MAX as i128)?;
                Ok(value as $ty)
            }
        )*
    };
}

impl Decoder for YamlDecoder<'_> {
    fn decode_null(&mut self) -> Result<bool, DecodeError> {
        if matches!(self.peek()?.kind, NodeKind::Null) {
            self.next = None;
            return Ok(true);
        }
        Ok(false)
    }

    fn decode_bool(&mut self) -> Result<bool, DecodeError> {
        match self.take_text("`true` or `false`")? {
            "true" | "True" | "TRUE" => Ok(true),
            "false" | "False" | "FALSE" => Ok(false),
            other => Err(DecodeError::invalid_value(format!(
                "expected `true` or `false` but found `{other}`"
            ))),
        }
    }

    fn decode_f32(&mut self) -> Result<f32, DecodeError> {
        self.take_float().map(|value| value as f32)
    }

    fn decode_f64(&mut self) -> Result<f64, DecodeError> {
        self.take_float()
    }

    decode_integers! {
        decode_i8 => i8,
        decode_u8 => u8,
        decode_i16 => i16,
        decode_u16 => u16,
        decode_i32 => i32,
        decode_u32 => u32,
        decode_i64 => i64,
        decode_u64 => u64,
    }

    fn decode_string(&mut self) -> Result<String, DecodeError> {
        self.take_text("text").map(str::to_owned)
    }

    fn decode_str(&mut self) -> Result<&str, DecodeError> {
        self.take_text("text")
    }

    fn decode_timestamp(&mut self) -> Result<Timestamp, DecodeError> {
        let text = self.take_text("a timestamp")?;
        Timestamp::parse(text).map_err(|error| DecodeError::invalid_value(error.to_string()))
    }

    fn decode_any(&mut self) -> Result<Value, DecodeError> {
        Ok(to_value(self.take()?))
    }

    fn begin_object(&mut self) -> Result<Option<usize>, DecodeError> {
        let node = self.peek()?;
        match &node.kind {
            NodeKind::Map(entries) => {
                self.next = None;
                self.stack.push(Frame::Map(entries.iter()));
                Ok(Some(entries.len()))
            }
            _ => Err(DecodeError::invalid_type("a map", node.describe())),
        }
    }

    fn next_key(&mut self) -> Result<Option<&str>, DecodeError> {
        match self.stack.last_mut() {
            Some(Frame::Map(entries)) => match entries.next() {
                Some(entry) => {
                    self.next = Some(&entry.value);
                    Ok(Some(&entry.key))
                }
                None => {
                    self.stack.pop();
                    Ok(None)
                }
            },
            _ => Err(DecodeError::custom("next_key() called outside of a map")),
        }
    }

    fn begin_list(&mut self) -> Result<Option<usize>, DecodeError> {
        let node = self.peek()?;
        match &node.kind {
            NodeKind::List(items) => {
                self.next = None;
                self.stack.push(Frame::List(items.iter()));
                Ok(Some(items.len()))
            }
            _ => Err(DecodeError::invalid_type("a list", node.describe())),
        }
    }

    fn next_element(&mut self) -> Result<bool, DecodeError> {
        match self.stack.last_mut() {
            Some(Frame::List(items)) => match items.next() {
                Some(item) => {
                    self.next = Some(item);
                    Ok(true)
                }
                None => {
                    self.stack.pop();
                    Ok(false)
                }
            },
            _ => Err(DecodeError::custom(
                "next_element() called outside of a list",
            )),
        }
    }

    fn skip_value(&mut self) -> Result<(), DecodeError> {
        self.take().map(|_| ())
    }
}

fn to_value(node: &Node) -> Value {
    match &node.kind {
        NodeKind::Null => Value::Null,
        NodeKind::Scalar(text) => Value::String(text.clone()),
        NodeKind::List(items) => Value::List(items.iter().map(to_value).collect()),
        NodeKind::Map(entries) => Value::Object(
            entries
                .iter()
                .map(|entry| (entry.key.clone(), to_value(&entry.value)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use arri::Decode;

    use super::*;
    use crate::yaml::parse;

    fn decode<T: Decode>(source: &str) -> Result<T, DecodeError> {
        let root = parse(source).unwrap();
        T::decode(&mut YamlDecoder::new(&root))
    }

    #[test]
    fn strings_take_scalar_text_as_written() {
        for text in ["y", "yes", "on", "no", "off", "123", "0755", "1.50", "true"] {
            assert_eq!(decode::<String>(text).unwrap(), text);
        }
    }

    #[test]
    fn null_is_not_a_string() {
        let error = decode::<String>("~").unwrap_err();
        assert_eq!(error.message(), "expected text but found an empty value");
    }

    #[test]
    fn integers_follow_the_core_schema() {
        assert_eq!(decode::<u16>("4000").unwrap(), 4000);
        assert_eq!(decode::<i32>("-0x10").unwrap(), -16);
        assert_eq!(decode::<u32>("0o17").unwrap(), 15);
        assert!(
            decode::<u16>("70000")
                .unwrap_err()
                .message()
                .contains("from 0 to 65535")
        );
        assert!(
            decode::<u16>("four")
                .unwrap_err()
                .message()
                .contains("`four`")
        );
        assert!(
            decode::<u16>("[1]")
                .unwrap_err()
                .message()
                .contains("found a list")
        );
    }

    #[test]
    fn only_core_schema_booleans_are_booleans() {
        assert!(decode::<bool>("true").unwrap());
        assert!(!decode::<bool>("False").unwrap());
        for text in ["y", "yes", "on", "off", "no"] {
            assert!(decode::<bool>(text).is_err(), "{text}");
        }
    }

    #[test]
    fn maps_and_lists_decode() {
        let map: std::collections::BTreeMap<String, Vec<String>> =
            decode("a: [x, 1]\nb: []\n").unwrap();
        assert_eq!(map["a"], vec!["x".to_owned(), "1".to_owned()]);
        assert!(map["b"].is_empty());
    }

    #[test]
    fn errors_carry_the_path() {
        let error =
            decode::<std::collections::BTreeMap<String, Vec<u16>>>("a: [1, x]\n").unwrap_err();
        let path: Vec<_> = error.path().cloned().collect();
        assert_eq!(
            path,
            vec![
                arri::PathSegment::Key("a".into()),
                arri::PathSegment::Index(1)
            ]
        );
    }
}
