use super::Tools;
use crate::result::{Failure, Missing, Result, finish};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Datelike, Days, NaiveDate, Utc};
use ring::{digest, hmac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PAYLOAD_LIMIT: usize = 16 * 1024;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Dates {
    pub start: Option<NaiveDate>,
    pub end: Option<NaiveDate>,
}

impl Dates {
    pub fn closed(self) -> (NaiveDate, NaiveDate) {
        (
            self.start.expect("closed start date"),
            self.end.expect("closed end date"),
        )
    }

    pub fn json(self) -> Value {
        let (start, end) = self.closed();
        json!({"startDate":start.to_string(),"endDate":end.to_string()})
    }

    pub fn contains(self, date: NaiveDate) -> bool {
        self.start.is_none_or(|start| date >= start) && self.end.is_none_or(|end| date <= end)
    }

    pub fn each(self) -> impl Iterator<Item = NaiveDate> {
        let (start, end) = self.closed();
        start.iter_days().take_while(move |date| *date <= end)
    }
}

#[derive(Serialize, Deserialize)]
struct Token {
    version: u8,
    signature: String,
    offset: usize,
    dates: Dates,
    anchor_today: NaiveDate,
}

#[derive(Clone, Copy)]
pub struct TimeWindow {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl TimeWindow {
    fn parse(args: &Value) -> Result<Option<Self>> {
        let (start, end) = (args["startTime"].as_str(), args["endTime"].as_str());
        if start.is_none() && end.is_none() {
            return Ok(None);
        }
        if args["dataset"] != "heart_rate"
            || ["date", "startDate", "endDate"]
                .iter()
                .any(|key| args.get(key).is_some())
        {
            return Err(Failure::invalid(
                "Use startTime and endTime only for heart_rate, without date arguments.",
            ));
        }
        let parse = |value: Option<&str>| {
            value
                .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
                .map(|time| time.to_utc())
                .ok_or_else(|| {
                    Failure::invalid("Supply both startTime and endTime in RFC 3339 with offsets.")
                })
        };
        let (start, end) = (parse(start)?, parse(end)?);
        if end < start {
            return Err(Failure::invalid("endTime must be on or after startTime."));
        }
        Ok(Some(Self { start, end }))
    }

    fn dates(self, timezone: chrono_tz::Tz) -> Result<Dates> {
        let start = self.start.with_timezone(&timezone).date_naive();
        let end = self.end.with_timezone(&timezone).date_naive();
        if start.year() < 1
            || end.year() > 9999
            || end.signed_duration_since(start).num_days() >= 31
        {
            return Err(Failure::invalid(
                "Supply a time window covering at most 31 Garmin local dates.",
            ));
        }
        Ok(Dates {
            start: Some(start),
            end: Some(end),
        })
    }
}

pub struct Request<'a> {
    pub args: Value,
    pub dates: Dates,
    pub today: NaiveDate,
    pub anchor_today: NaiveDate,
    pub full: bool,
    pub time_window: Option<TimeWindow>,
    pub offset: usize,
    pub size: usize,
    signature: String,
    key: &'a hmac::Key,
}

impl<'a> Request<'a> {
    pub fn new(tools: &'a Tools, name: &str, mut args: Value, samples: bool) -> Result<Self> {
        normalize_integers(&mut args);
        let fields = args
            .as_object_mut()
            .ok_or_else(|| Failure::invalid("Arguments must be an object."))?;
        let cursor = fields.remove("cursor");
        let (default, max) = if samples { (100, 500) } else { (10, 50) };
        let size = fields
            .remove("pageSize")
            .and_then(|v| v.as_u64())
            .unwrap_or(default) as usize;
        if size == 0 || size > max {
            return Err(Failure::invalid(format!(
                "pageSize must be between 1 and {max}."
            )));
        }
        let signature = URL_SAFE_NO_PAD.encode(digest::digest(
            &digest::SHA256,
            json!([name, args]).to_string().as_bytes(),
        ));
        let today = tools.today();
        let time_window = TimeWindow::parse(&args)?;
        let (dates, offset, anchor_today) = if let Some(cursor) = cursor {
            let token = decode(&tools.cursor_key, cursor.as_str().unwrap_or_default())?;
            if token.signature != signature || token.version != 1 {
                return Err(invalid_cursor());
            }
            (token.dates, token.offset, token.anchor_today)
        } else {
            let dates = match time_window {
                Some(window) => window.dates(tools.timezone)?,
                None => resolve_dates(name, &args, today)?,
            };
            (dates, 0, today)
        };
        let full = args["detail"] == "full" || time_window.is_some();
        Ok(Self {
            args,
            dates,
            today,
            anchor_today,
            offset,
            size,
            full,
            time_window,
            signature,
            key: &tools.cursor_key,
        })
    }

    pub fn hot(&self) -> bool {
        self.dates.contains(self.today)
    }

    fn next(&self, offset: usize) -> String {
        let token = Token {
            version: 1,
            signature: self.signature.clone(),
            offset,
            dates: self.dates,
            anchor_today: self.anchor_today,
        };
        let mut bytes = serde_json::to_vec(&token).expect("serializable cursor");
        bytes.extend_from_slice(hmac::sign(self.key, &bytes).as_ref());
        URL_SAFE_NO_PAD.encode(bytes)
    }

    pub fn page(
        &self,
        count: usize,
        missing: Vec<(&str, Missing)>,
        render: impl Fn(&std::ops::Range<usize>) -> Value,
    ) -> Result<Value> {
        let start = self.offset.min(count);
        self.chunk(start, count - start, false, missing, |range| {
            render(&(range.start + start..range.end + start))
        })
    }

    pub fn list(
        &self,
        base: Value,
        field: &str,
        rows: Vec<Value>,
        missing: Vec<(&str, Missing)>,
    ) -> Result<Value> {
        self.page(rows.len(), missing, |range| {
            let mut payload = base.clone();
            payload[field] = json!(&rows[range.clone()]);
            payload
        })
    }

    pub fn chunk(
        &self,
        offset: usize,
        count: usize,
        more: bool,
        missing: Vec<(&str, Missing)>,
        render: impl Fn(&std::ops::Range<usize>) -> Value,
    ) -> Result<Value> {
        let mut end = count.min(self.size);
        let mut data = render(&(0..end));
        if data.to_string().len() > PAYLOAD_LIMIT && end > 0 {
            let mut low = 0;
            let mut high = end;
            while low + 1 < high {
                let mid = low + (high - low) / 2;
                if render(&(0..mid)).to_string().len() <= PAYLOAD_LIMIT {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            if low == 0 {
                return Err(Failure::new(
                    "response_too_large",
                    "A record exceeds 16 KiB. Try summary detail when available.",
                ));
            }
            end = low;
            data = render(&(0..end));
        }
        let next = (end < count || more).then(|| self.next(offset + end));
        finish(Some(data), missing, next)
    }
}

fn normalize_integers(value: &mut Value) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(normalize_integers),
        Value::Object(fields) => fields.values_mut().for_each(normalize_integers),
        Value::Number(number) if number.is_f64() => {
            if let Some(integer) = number
                .as_f64()
                .filter(|value| value.fract() == 0.0 && value.abs() < (1u64 << 53) as f64)
            {
                *number = (integer as i64).into();
            }
        }
        _ => {}
    }
}

pub fn invalid_cursor() -> Failure {
    Failure::new(
        "invalid_cursor",
        "Use the nextCursor from the previous page with the same tool arguments.",
    )
}

fn decode(key: &hmac::Key, value: &str) -> Result<Token> {
    if value.len() > 1024 {
        return Err(invalid_cursor());
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| invalid_cursor())?;
    let split = bytes.len().checked_sub(32).ok_or_else(invalid_cursor)?;
    let (payload, tag) = bytes.split_at(split);
    hmac::verify(key, payload, tag).map_err(|_| invalid_cursor())?;
    serde_json::from_slice(payload).map_err(|_| invalid_cursor())
}

pub fn parse_date(value: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .filter(|date| {
            value.len() == 10
                && date.format("%Y-%m-%d").to_string() == value
                && !value.starts_with("0000")
        })
        .ok_or_else(|| Failure::invalid("Use a valid local date in YYYY-MM-DD format."))
}

fn resolve_dates(name: &str, args: &Value, today: NaiveDate) -> Result<Dates> {
    let parse = |field: &str| args[field].as_str().map(parse_date).transpose();
    let mut start = parse("startDate")?;
    let mut end = parse("endDate")?;
    let date = parse("date")?;
    if date.is_some() && (start.is_some() || end.is_some()) {
        return Err(Failure::invalid("Supply date or a date range."));
    }
    let max = match name {
        "garmin_trends" => {
            let last = end.unwrap_or_else(|| today - Days::new(1));
            let first = start
                .or_else(|| {
                    last.checked_sub_days(Days::new(29))
                        .filter(|date| date.year() > 0)
                })
                .ok_or_else(|| {
                    Failure::invalid("Trend start date is outside the supported calendar.")
                })?;
            start = Some(first);
            end = Some(last);
            366
        }
        "garmin_wellness_detail" | "garmin_nutrition" => {
            match (start, end) {
                (None, None) => {
                    start = Some(date.unwrap_or(today));
                    end = start;
                }
                (Some(_), Some(_)) => {}
                _ => {
                    return Err(Failure::invalid(
                        "Supply both startDate and endDate for a range.",
                    ));
                }
            }
            31
        }
        "garmin_day" | "garmin_recovery" | "garmin_reference" => {
            start = Some(date.unwrap_or(today));
            end = start;
            1
        }
        _ => i64::MAX,
    };
    if let (Some(start), Some(end)) = (start, end)
        && (start > end || end.signed_duration_since(start).num_days() >= max)
    {
        return Err(Failure::invalid(if max == i64::MAX {
            "startDate must be on or before endDate.".into()
        } else {
            format!("Supply ordered dates covering at most {max} days.")
        }));
    }
    Ok(Dates { start, end })
}
