//! `_string`: the format-string tokenizers behind `string.Formatter`.

/// string helper module
#[lumen_bind::module(name = "_string")]
pub mod _string {
    use crate::object::*;
    use crate::vm::*;
    use lumen_common::braces::{self, Key};

    fn opt(s: Option<String>) -> Value {
        s.map(Value::string).unwrap_or(Value::None)
    }

    fn expected_str(it: &mut Interp, v: &Value) -> Obj {
        let t = it.type_name_of(v);
        it.type_error(&format!("expected str, got {}", t))
    }

    fn key_value(key: Key) -> Value {
        match key {
            Key::Index(n) => Value::Int(n),
            Key::Name(s) => Value::string(s),
        }
    }

    /// parse the argument as a format string
    #[op(hint(py(text_signature = "")))]
    fn formatter_parser(it: &mut Interp, src: &Value) -> R<Value> {
        let Some(src) = src.as_str() else {
            return Err(expected_str(it, src));
        };
        let pieces = braces::parse_pieces(src).map_err(|m| it.value_error(m))?;
        let out: Vec<Value> = pieces
            .into_iter()
            .map(|p| match p.field {
                None => Value::tuple(vec![Value::string(p.literal), Value::None, Value::None, Value::None]),
                Some(f) => Value::tuple(vec![
                    Value::string(p.literal),
                    Value::string(f.name),
                    Value::string(f.spec),
                    opt(f.conversion.map(|c| c.to_string())),
                ]),
            })
            .collect();
        it.native_get_iter(&Value::list(out))
    }

    /// split the argument as a field name
    #[op(hint(py(text_signature = "")))]
    fn formatter_field_name_split(it: &mut Interp, name: &Value) -> R<Value> {
        let Some(name) = name.as_str() else {
            return Err(expected_str(it, name));
        };
        let (first, rest) = braces::split_field_name(name).map_err(|m| it.value_error(m))?;
        let rest: Vec<Value> =
            rest.into_iter().map(|(attr, key)| Value::tuple(vec![Value::Bool(attr), key_value(key)])).collect();
        let iter = it.native_get_iter(&Value::list(rest))?;
        Ok(Value::tuple(vec![key_value(first), iter]))
    }
}
