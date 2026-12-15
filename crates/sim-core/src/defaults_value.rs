//! `defaults_write`'s typed value (#4202): the `defaults write` flag and argument for a type and a
//! JSON value, refusing one that isn't of the type. `defaults` itself stores an `int` it can't
//! parse as 0, so `"abc"` as an int used to be written as 0 and reported as done.

use serde_json::Value;

/// The flag (`-string`, `-int`, `-float`, `-bool`) and the value text `defaults write` takes for
/// `ty` (`string` when absent) and `value`.
pub fn args(ty: Option<&str>, value: &Value) -> Result<(&'static str, String), String> {
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    let bad = |ty: &str| format!("`value` {value} isn't {ty}: nothing was written");
    match ty.unwrap_or("string") {
        "string" => Ok(("-string", text(value))),
        "int" => match value {
            Value::Number(n) if n.is_i64() => Ok(("-int", n.to_string())),
            Value::String(s) if s.trim().parse::<i64>().is_ok() => Ok(("-int", s.trim().to_owned())),
            _ => Err(bad("a whole number")),
        },
        "float" => match value {
            Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => Ok(("-float", n.to_string())),
            Value::String(s) if s.trim().parse::<f64>().is_ok_and(f64::is_finite) => Ok(("-float", s.trim().to_owned())),
            _ => Err(bad("a number")),
        },
        "bool" => match value {
            Value::Bool(b) => Ok(("-bool", b.to_string())),
            // The spellings `defaults write -bool` takes.
            Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "yes" | "1" => Ok(("-bool", "true".to_owned())),
                "false" | "no" | "0" => Ok(("-bool", "false".to_owned())),
                _ => Err(bad("true or false")),
            },
            _ => Err(bad("true or false")),
        },
        other => Err(format!("unknown type `{other}` (string, int, float or bool)")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_value_of_its_type_goes_through() {
        assert_eq!(args(None, &json!("abc")), Ok(("-string", "abc".into())));
        assert_eq!(args(Some("string"), &json!(5)), Ok(("-string", "5".into())));
        assert_eq!(args(Some("int"), &json!(-7)), Ok(("-int", "-7".into())));
        assert_eq!(args(Some("int"), &json!(" 42 ")), Ok(("-int", "42".into())));
        assert_eq!(args(Some("float"), &json!(1.5)), Ok(("-float", "1.5".into())));
        assert_eq!(args(Some("float"), &json!(2)), Ok(("-float", "2".into())));
        assert_eq!(args(Some("bool"), &json!(true)), Ok(("-bool", "true".into())));
        assert_eq!(args(Some("bool"), &json!("false")), Ok(("-bool", "false".into())));
        for yes in ["YES", "yes", "1", "True"] {
            assert_eq!(args(Some("bool"), &json!(yes)), Ok(("-bool", "true".into())), "{yes}");
        }
        for no in ["NO", "no", "0", "FALSE"] {
            assert_eq!(args(Some("bool"), &json!(no)), Ok(("-bool", "false".into())), "{no}");
        }
    }

    #[test]
    fn a_value_that_is_not_of_its_type_is_refused_not_written_as_zero() {
        for (ty, bad) in [
            ("int", json!("abc")),
            ("int", json!(1.5)),
            ("int", json!(true)),
            ("float", json!("x")),
            ("bool", json!("maybe")),
            ("bool", json!(1)),
        ] {
            let err = args(Some(ty), &bad).expect_err(&bad.to_string());
            assert!(err.contains("nothing was written"), "{ty} {bad}: {err}");
        }
        assert!(args(Some("date"), &json!(1)).expect_err("type").contains("unknown type `date`"));
    }
}
