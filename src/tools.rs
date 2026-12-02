mod activity;
mod daily;
mod nutrition;
mod paging;
mod reference;
mod schema;
mod strength;
pub use strength::FitLimits;
mod trends;
mod wellness;

use self::paging::Request;
use crate::{
    garmin::Garmin,
    result::{Component, Failure, Missing, Result, finish},
};
use chrono::{NaiveDate, Utc};
use chrono_tz::Tz;
use ring::hmac;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

pub struct Tools {
    pub garmin: Garmin,
    timezone: Tz,
    cursor_key: hmac::Key,
    strength_reader: strength::StrengthReader,
}

struct Definition {
    value: Value,
    validator: jsonschema::Validator,
}

static CATALOG: LazyLock<Vec<Definition>> = LazyLock::new(|| {
    vec![
        definition(
            "garmin_strength_sets",
            "Read the work and rest sets recorded by the watch, with heart rate per set when available.",
            fields(&[id_fields(), paging_fields(10, 50)]),
            &["activityId"],
        ),
        definition(
            "garmin_nutrition",
            "Compare logged intake with Garmin goals or inspect meals and food entries. Per-serving nutrients use Garmin's documented units.",
            fields(&[
                range_fields(),
                date_field(),
                list_fields(),
                json!({
                  "mealId":{"type":"string","pattern":"^[0-9]{1,19}$","description":"Exact Garmin meal ID. Supply a single day."}
                }),
            ]),
            &[],
        ),
        definition(
            "garmin_wellness_detail",
            "Inspect wellness data or get heart-rate samples for a day or between two times, including across midnight. Heart-rate samples are [RFC 3339 time, bpm]. Raw weight uses kg for weigh-ins and grams for goals.",
            fields(&[
                range_fields(),
                date_field(),
                detail_field(),
                json!({
                    "startTime":{"type":"string","format":"date-time","description":"Inclusive heart-rate window start in RFC 3339 with an offset. Use with endTime instead of dates."},
                    "endTime":{"type":"string","format":"date-time","description":"Inclusive heart-rate window end in RFC 3339 with an offset."},
                    "refresh":refresh_schema()
                }),
                json!({"pageSize":{"type":"integer","minimum":1,"maximum":500,"description":
                    "Lists default to 10 and allow up to 50. Full Body Battery, heart-rate, SpO₂ and HRV samples default to 100 and allow up to 500."},
                    "cursor":paging_fields(10,500)["cursor"]}),
                json!({
                  "dataset":{"enum":wellness::DATASETS},
                  "chunks":{"type":"integer","minimum":1,"maximum":2147483647,"description":"Number of intervals per day for body_battery only."}
                }),
            ]),
            &["dataset"],
        ),
        definition(
            "garmin_trends",
            "Compare selected measurements over a week, month, or custom period.",
            fields(&[
                range_fields(),
                list_fields(),
                json!({
                  "metrics":{"type":"array","minItems":1,"maxItems":6,"uniqueItems":true,"items":{"enum":trends::METRICS}},
                  "sports":{"type":"array","minItems":1,"maxItems":30,"uniqueItems":true,"items":{"type":"string","pattern":"^[A-Za-z0-9_]{1,60}$"},"description":"Garmin FIT sport keys for VO₂ max only."},
                  "activityType":{"type":"string","minLength":1,"maxLength":100,"description":activity::TYPE_FILTER_DESCRIPTION},
                  "activitySubType":{"type":"string","minLength":1,"maxLength":100,"description":activity::SUBTYPE_FILTER_DESCRIPTION}
                }),
            ]),
            &["metrics"],
        ),
        definition(
            "garmin_day",
            "Get a quick picture of one day, including Garmin's last sync and how far wellness measurements reach. Use refresh after syncing the watch to read Garmin again.",
            json!({"date":date_schema(),"refresh":refresh_schema()}),
            &[],
        ),
        definition(
            "garmin_recovery",
            "Review last night's sleep and the Garmin measurements that give it context. Use garmin_wellness_detail for readings.",
            fields(&[json!({"date":date_schema()}), detail_field()]),
            &[],
        ),
        definition(
            "garmin_reference",
            "Look up account settings, heart rate zones, Fitness Age, cycle data, or valid activity type keys.",
            fields(&[
                date_field(),
                list_fields(),
                json!({
                  "section":{"enum":reference::SECTIONS},
                  "generateDefaults":{"type":"boolean","description":"Heart rate zones only."},
                  "fullHistoryScan":{"type":"boolean","description":"Fitness Age only."},
                  "todayDate":date_schema(),
                  "reducedResponse":{"type":"boolean","description":"Full cycle day view only."},
                  "includeBabyMovement":{"type":"boolean","default":false,"description":"Opt in to baby movement in the full cycle day view."},
                  "includeAnalysis":{"type":"boolean","description":"Full cycle day view only."}
                }),
            ]),
            &["section"],
        ),
        definition(
            "garmin_activities",
            "Find workouts by date, sport, text, distance, or any of Garmin's documented search filters.",
            fields(&[
                range_fields(),
                list_fields(),
                json!({"filters":activity::filter_schema()}),
            ]),
            &[],
        ),
        definition(
            "garmin_activity",
            "Inspect one activity or the structured workout followed during it.",
            fields(&[
                list_fields(),
                id_fields(),
                json!({"view":{"enum":["overview","workout"],"default":"overview"}}),
            ]),
            &["activityId"],
        ),
    ]
});

impl Tools {
    pub fn new(garmin: Garmin, timezone: Tz, key: &[u8], fit_limits: FitLimits) -> Self {
        Self {
            garmin,
            timezone,
            cursor_key: hmac::Key::new(hmac::HMAC_SHA256, key),
            strength_reader: strength::StrengthReader::new(fit_limits),
        }
    }

    fn today(&self) -> NaiveDate {
        Utc::now().with_timezone(&self.timezone).date_naive()
    }

    pub fn catalog(&self) -> Value {
        Value::Array(
            CATALOG
                .iter()
                .map(|definition| definition.value.clone())
                .collect(),
        )
    }

    pub async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        let definition = CATALOG
            .iter()
            .find(|def| def.value["name"] == name)
            .ok_or_else(|| {
                Failure::invalid("Unknown Garmin tool. Use tools/list for the catalog.")
            })?;
        if let Err(error) = definition.validator.validate(&arguments) {
            if error.instance_path().to_string() == "/cursor" {
                return Err(paging::invalid_cursor());
            }
            return Err(Failure::invalid(format!(
                "Arguments do not match {} inputSchema at '{}'.",
                name,
                error.instance_path()
            )));
        }
        let samples = name == "garmin_wellness_detail"
            && (arguments["detail"] == "full" || arguments.get("startTime").is_some())
            && matches!(
                arguments["dataset"].as_str(),
                Some("heart_rate" | "body_battery" | "spo2" | "hrv")
            );
        let request = Request::new(self, name, arguments, samples)?;
        match name {
            "garmin_strength_sets" => self.strength(&request).await,
            "garmin_reference" => self.reference(&request).await,
            "garmin_nutrition" => self.nutrition(&request).await,
            "garmin_wellness_detail" => self.wellness(&request).await,
            "garmin_trends" => self.trends(&request).await,
            "garmin_day" => self.day(&request).await,
            "garmin_recovery" => self.recovery(&request).await,
            "garmin_activities" => self.activities(&request).await,
            "garmin_activity" => self.activity(&request).await,
            _ => unreachable!("catalog and dispatch match"),
        }
    }
}

fn single(component: &str, payload: Component<Value>) -> Result<Value> {
    match payload {
        Ok(value) => finish(Some(value), vec![], None),
        Err(missing) => finish(None, vec![(component, missing)], None),
    }
}

fn rows(value: Value) -> Result<Vec<Value>> {
    match value {
        Value::Array(rows) => Ok(rows),
        _ => Err(Failure::new(
            "upstream_unavailable",
            "Garmin returned an unexpected record collection. Retry the request.",
        )),
    }
}

fn take_fields(value: &Value, mapping: &[(&str, &str)]) -> Value {
    Value::Object(
        mapping
            .iter()
            .filter_map(|(source, target)| {
                value
                    .get(source)
                    .filter(|v| !v.is_null())
                    .map(|value| ((*target).into(), value.clone()))
            })
            .collect(),
    )
}

fn date_field() -> Value {
    json!({"date":date_schema()})
}

fn range_fields() -> Value {
    json!({"startDate":date_schema(),"endDate":date_schema()})
}

fn date_schema() -> Value {
    json!({"type":"string","pattern":"^[0-9]{4}-[0-9]{2}-[0-9]{2}$","description":"Inclusive date on Garmin's local calendar (YYYY-MM-DD)."})
}

fn refresh_schema() -> Value {
    json!({"type":"boolean","default":false,"description":"Bypass cached data and read Garmin again."})
}

fn id_fields() -> Value {
    json!({"activityId":{"type":"string","pattern":"^[0-9]{1,20}$","description":"Exact Garmin activity ID as a decimal string."}})
}

fn list_fields() -> Value {
    fields(&[paging_fields(10, 50), detail_field()])
}

fn detail_field() -> Value {
    json!({"detail":{"enum":["summary","full"],"default":"summary"}})
}

fn paging_fields(default: u64, max: u64) -> Value {
    json!({"pageSize":{"type":"integer","minimum":1,"maximum":max,"default":default},
           "cursor":{"type":"string","maxLength":1024,"description":"Opaque nextCursor from the previous page of the same query."}})
}

fn fields(groups: &[Value]) -> Value {
    let mut properties = Map::new();
    for group in groups {
        properties.extend(group.as_object().expect("property group").clone());
    }
    Value::Object(properties)
}

fn definition(name: &str, description: &str, properties: Value, required: &[&str]) -> Definition {
    let value = json!({
        "name": name, "description": description,
        "annotations":{"readOnlyHint":true, "destructiveHint":false, "openWorldHint":true},
        "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
        "outputSchema":schema::output(name)
    });
    let validator =
        jsonschema::validator_for(&value["inputSchema"]).expect("valid tool input schema");
    Definition { value, validator }
}

fn empty_rows(component: Component<Value>) -> Component<Vec<Value>> {
    match component {
        Err(Missing::Empty) => Ok(vec![]),
        other => other.and_then(|value| rows(value).map_err(Missing::Error)),
    }
}
