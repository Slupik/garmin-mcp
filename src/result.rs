use serde::Serialize;
use serde_json::{Number, Value, json};

pub type Result<T> = std::result::Result<T, Failure>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<u64>,
}

impl Failure {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retry_after_seconds: None,
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_argument", message)
    }
}

#[derive(Clone)]
pub enum Missing {
    Empty,
    Upstream204,
    Error(Failure),
}

pub type Component<T> = std::result::Result<T, Missing>;

pub fn present(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Array(values) => values.iter().any(present),
        Value::Object(fields) => fields.values().any(present),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

pub fn finish(
    data: Option<Value>,
    missing: Vec<(&str, Missing)>,
    next: Option<String>,
) -> Result<Value> {
    if data.is_none()
        && let Some((_, Missing::Error(error))) = missing
            .iter()
            .find(|(_, value)| matches!(value, Missing::Error(_)))
    {
        return Err(error.clone());
    }
    let status = match (&data, missing.is_empty()) {
        (None, _) => "no_data",
        (Some(_), true) => "ok",
        (Some(_), false) => "partial",
    };
    let mut result = json!({"status": status});
    if let Some(data) = data {
        if data.to_string().len() > 16 * 1024 {
            return Err(Failure::new(
                "response_too_large",
                "Request summary detail or a smaller selection.",
            ));
        }
        result["data"] = data;
    }
    if !missing.is_empty() {
        result["missing"] = json!(
            missing
                .into_iter()
                .map(|(component, missing)| match missing {
                    Missing::Empty => json!({"component":component,"reason":"empty"}),
                    Missing::Upstream204 => json!({"component":component,"reason":"upstream_204"}),
                    Missing::Error(err) => {
                        let mut value = json!(err);
                        value["component"] = json!(component);
                        value["reason"] = json!("error");
                        value
                    }
                })
                .collect::<Vec<_>>()
        );
    }
    if let Some(next) = next {
        result["nextCursor"] = json!(next);
    }
    Ok(result)
}

pub fn normalize(mut value: Value) -> Value {
    normalize_fields(&mut value);
    value
}

pub fn compact_numbers(value: &mut Value) {
    const SCALE: f64 = 1000.0;
    match value {
        Value::Array(items) => items.iter_mut().for_each(compact_numbers),
        Value::Object(fields) => fields.values_mut().for_each(compact_numbers),
        Value::Number(number) if number.is_f64() => {
            let value = number.as_f64().unwrap();
            if value.abs() < (1u64 << 53) as f64 / SCALE {
                let rounded = (value * SCALE).round() / SCALE;
                *number = if rounded.fract() == 0.0 {
                    Number::from(rounded as i64)
                } else {
                    Number::from_f64(rounded).unwrap()
                };
            }
        }
        _ => {}
    }
}

fn normalize_fields(value: &mut Value) {
    match value {
        Value::Array(items) => {
            for item in items {
                normalize_fields(item);
            }
        }
        Value::Object(fields) => {
            fields.retain(|_, value| !value.is_null());
            for (key, value) in fields {
                let lower = key.to_ascii_lowercase();
                if (lower == "id"
                    || key.ends_with("Id")
                    || key.ends_with("ID")
                    || lower.ends_with("pk"))
                    && (value.is_i64() || value.is_u64())
                {
                    *value = Value::String(value.to_string());
                    continue;
                }

                let is_utc = lower.ends_with("gmt")
                    || lower.ends_with("utc")
                    || lower.contains("timestampgmt")
                    || matches!(lower.as_str(), "timecreated" | "logtimestamp");
                if is_utc {
                    if let Some(time) = utc_value(value) {
                        *value = json!(time);
                        continue;
                    }
                    if let Some(date) = value.get_mut("date")
                        && let Some(time) = utc_value(date)
                    {
                        *date = json!(time);
                    }
                } else if lower.ends_with("local")
                    && (value.is_string() || lower.contains("timestamp"))
                    && let Some(time) = local_value(value)
                {
                    *value = json!(time);
                    continue;
                }
                normalize_fields(value);
            }
        }
        _ => {}
    }
}

/// A Garmin UTC instant, given as text or as epoch milliseconds, in RFC 3339.
pub fn utc_value(value: &Value) -> Option<String> {
    if let Some(raw) = value.as_str() {
        return utc_timestamp(raw);
    }
    chrono::DateTime::from_timestamp_millis(milliseconds(value)?)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
}

/// A Garmin local wall-clock time, given as text or as epoch milliseconds of
/// that wall-clock time, without an offset.
pub fn local_value(value: &Value) -> Option<String> {
    let time = match value.as_str() {
        Some(raw) => {
            chrono::NaiveDateTime::parse_from_str(&raw.replace(' ', "T"), "%Y-%m-%dT%H:%M:%S%.f")
                .ok()?
        }
        None => chrono::DateTime::from_timestamp_millis(milliseconds(value)?)?.naive_utc(),
    };
    Some(time.format("%Y-%m-%dT%H:%M:%S%.f").to_string())
}

fn milliseconds(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|v| v.fract() == 0.0 && v.abs() < (1u64 << 53) as f64)
            .map(|milliseconds| milliseconds as i64)
    })
}

pub fn utc_timestamp(raw: &str) -> Option<String> {
    let time = chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|value| value.to_utc())
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(&raw.replace(' ', "T"), "%Y-%m-%dT%H:%M:%S%.f")
                .ok()
                .map(|value| value.and_utc())
        })?;
    Some(time.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
}
