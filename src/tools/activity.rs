use super::{Request, Tools, empty_rows, paging::Dates, single, take_fields};
use crate::result::{
    Component, Failure, Missing, Result, compact_numbers, finish, normalize, present, utc_timestamp,
};
use serde_json::{Map, Value, json};

pub const SEARCH: &str = "/activitylist-service/activities/search/activities";
pub const TYPE_FILTER_DESCRIPTION: &str = "Garmin parent activity key, such as running or fitness_equipment. Use garmin_reference (activity_types) to look up keys.";
pub const SUBTYPE_FILTER_DESCRIPTION: &str = "Garmin child activity key, such as strength_training. If activityType is also set, use the parent of this child.";
const FILTER_BOOLEANS: &[&str] = &["excludeChildren", "decoDive"];
const FILTER_METRES: &[&str] = &["minDistance", "maxDistance", "minElevation", "maxElevation"];
const FILTER_SECONDS: &[&str] = &[
    "minDuration",
    "maxDuration",
    "minElapsedDuration",
    "maxElapsedDuration",
    "minBottomTime",
    "maxBottomTime",
];
const FILTER_ARRAYS: &[&str] = &["excludedActivitySubType", "requiredField"];
const FILTER_BOX: &[&str] = &[
    "upperLatitude",
    "lowerLatitude",
    "leftLongitude",
    "rightLongitude",
];
const METRICS: &[(&str, &str)] = &[
    ("distance", "distanceM"),
    ("duration", "durationSec"),
    ("elapsedDuration", "elapsedDurationSec"),
    ("movingDuration", "movingDurationSec"),
    ("elevationGain", "elevationGainM"),
    ("calories", "caloriesKcal"),
    ("averageHR", "avgHrBpm"),
    ("maxHR", "maxHrBpm"),
    ("avgPower", "avgPowerW"),
    ("steps", "steps"),
];

pub fn filter_schema() -> Value {
    let mut fields = Map::new();
    for (key, description) in [
        ("activityType", TYPE_FILTER_DESCRIPTION),
        ("activitySubType", SUBTYPE_FILTER_DESCRIPTION),
        ("eventType", "Garmin event type key."),
        ("search", "Text to find in activities."),
        ("sortBy", "Garmin field to sort by. Defaults to startLocal."),
    ] {
        fields.insert(
            key.into(),
            json!({"type":"string","minLength":1,"maxLength":512,"description":description}),
        );
    }
    for key in FILTER_BOOLEANS {
        fields.insert((*key).into(), json!({"type":"boolean"}));
    }
    for (keys, units) in [
        (FILTER_METRES, "metres"),
        (FILTER_SECONDS, "seconds"),
        (&["lowerMaxDepth", "upperMaxDepth"][..], "centimetres"),
        (&["minAvgPower"][..], "watts"),
    ] {
        for key in keys {
            fields.insert((*key).into(),json!({"type":"integer","minimum":0,"maximum":2147483647,"description":format!("Inclusive filter in {units}.")}));
        }
    }
    for key in FILTER_ARRAYS {
        fields.insert((*key).into(),json!({"type":"array","maxItems":50,"items":{"type":"string","minLength":1,"maxLength":100}}));
    }
    for key in FILTER_BOX {
        let limit = if key.ends_with("Latitude") { 90 } else { 180 };
        fields.insert((*key).into(),json!({"type":"number","minimum":-limit,"maximum":limit,"description":"Start-location bounding box, decimal degrees. Supply all four coordinates."}));
    }
    fields.insert("favorite".into(), json!({"enum":[-1,0,1],"default":-1}));
    fields.insert(
        "sortOrder".into(),
        json!({"enum":["asc","desc"],"default":"desc"}),
    );
    json!({"type":"object","properties":fields,"additionalProperties":false})
}

pub fn search_query(dates: Dates, filters: &Value) -> Result<Vec<(&str, String)>> {
    if FILTER_BOX.iter().any(|key| filters.get(*key).is_some()) {
        if !FILTER_BOX.iter().all(|key| filters.get(*key).is_some()) {
            return Err(Failure::invalid(
                "Supply all four activity bounding box coordinates.",
            ));
        }
        if filters["lowerLatitude"].as_f64() > filters["upperLatitude"].as_f64() {
            return Err(Failure::invalid(
                "lowerLatitude must be at or below upperLatitude.",
            ));
        }
    }
    let mut query = Vec::new();
    for (name, date) in [("startDate", dates.start), ("endDate", dates.end)] {
        if let Some(date) = date {
            query.push((name, date.to_string()));
        }
    }
    for (key, default) in [
        ("favorite", "-1"),
        ("sortOrder", "desc"),
        ("sortBy", "startLocal"),
        ("excludeChildren", "true"),
    ] {
        if filters.get(key).is_none() {
            query.push((key, default.into()));
        }
    }
    if let Some(filters) = filters.as_object() {
        for (name, value) in filters {
            if let Some(items) = value.as_array() {
                query.extend(
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|item| (name.as_str(), item.to_owned())),
                );
            } else {
                query.push((
                    name.as_str(),
                    value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string()),
                ));
            }
        }
    }
    Ok(query)
}

impl Tools {
    pub async fn search_page(
        &self,
        query: &[(&str, String)],
        start: usize,
        limit: usize,
        hot: bool,
        refresh: bool,
    ) -> Component<Vec<Value>> {
        let mut page = query.to_vec();
        page.extend([("start", start.to_string()), ("limit", limit.to_string())]);
        let result = empty_rows(
            self.garmin
                .json_with_refresh(SEARCH, &page, hot, refresh)
                .await,
        );
        result.map_err(|mut reason| {
            if let Missing::Error(error) = &mut reason
                && error.code == "invalid_argument"
                && query.iter().any(|(key, _)| matches!(*key, "activityType" | "activitySubType"))
            {
                error.message.push_str(
                    " Use a Garmin parent key for activityType and a child key for activitySubType. For example, use activitySubType=strength_training. Look up keys with garmin_reference (activity_types).",
                );
            }
            reason
        })
    }

    pub async fn activities(&self, request: &Request<'_>) -> Result<Value> {
        let query = search_query(request.dates, &request.args["filters"])?;
        let source = match self
            .search_page(
                &query,
                request.offset,
                request.size + 1,
                request.hot(),
                false,
            )
            .await
        {
            Ok(source) if !source.is_empty() => source,
            Ok(_) => return finish(None, vec![("activities", Missing::Empty)], None),
            Err(missing) => return finish(None, vec![("activities", missing)], None),
        };
        let more = source.len() > request.size;
        let items: Vec<_> = source
            .into_iter()
            .take(request.size)
            .map(|row| overview(row, request.full))
            .collect();
        request.chunk(
            request.offset,
            items.len(),
            more,
            vec![],
            |range| json!({"activities":&items[range.clone()]}),
        )
    }

    pub async fn activity(&self, request: &Request<'_>) -> Result<Value> {
        let id = activity_id(&request.args)?;
        let path = format!("/activity-service/activity/{id}");
        if request.args["view"] == "workout" {
            return self
                .workouts(request, &id, &format!("{path}/workouts"))
                .await;
        }
        let response = self.garmin.json(&path, &[], true).await;
        let record = match response {
            Ok(row) => overview(row, request.full),
            Err(missing) => return finish(None, vec![("activity", missing)], None),
        };
        let mut record = record;
        record["activityId"] = json!(id);
        let splits = record["details"]
            .as_object_mut()
            .and_then(|object| object.remove("splitSummaries"))
            .and_then(|value| {
                if let Value::Array(records) = value {
                    Some(records)
                } else {
                    None
                }
            });
        if let Some(splits) = splits.filter(|rows| !rows.is_empty()) {
            return request.page(splits.len(), vec![], |range| {
                let mut payload = record.clone();
                payload["details"]["splitSummaries"] = json!(&splits[range.clone()]);
                payload
            });
        }
        single("activity", Ok(record))
    }

    async fn workouts(&self, request: &Request<'_>, id: &str, path: &str) -> Result<Value> {
        let workout_records = match empty_rows(self.garmin.json(path, &[], true).await) {
            Ok(rows) if !rows.is_empty() => rows,
            Ok(_) => return finish(None, vec![("workouts", Missing::Empty)], None),
            Err(missing) => return finish(None, vec![("workouts", missing)], None),
        };
        let mut metadata = Vec::with_capacity(workout_records.len());
        let mut entries = Vec::new();
        for (index, workout) in workout_records.into_iter().map(normalize).enumerate() {
            let mut info = take_fields(&workout, &[("workoutName", "name")]);
            if request.full {
                let fields = take_fields(
                    &workout,
                    &[
                        ("index", "index"),
                        ("timeCreated", "timeCreated"),
                        ("sport", "sport"),
                        ("manufacturer", "manufacturer"),
                        ("multisportSet", "multisportSet"),
                        ("workoutPhrase", "workoutPhrase"),
                    ],
                );
                info.as_object_mut()
                    .unwrap()
                    .extend(fields.as_object().unwrap().clone());
            }
            metadata.push(info);
            if let Some(steps) = workout["steps"]
                .as_array()
                .filter(|steps| !steps.is_empty())
            {
                entries.extend(
                    steps
                        .iter()
                        .map(|step| (index, Some(workout_step(step, request.full)))),
                );
            } else {
                entries.push((index, None));
            }
        }
        request.page(entries.len(), vec![], |range| {
            let mut workouts: Vec<Value> = Vec::new();
            let mut previous = None;
            for (index, step) in &entries[range.clone()] {
                if previous != Some(*index) {
                    let mut workout = metadata[*index].clone();
                    workout["steps"] = json!([]);
                    workouts.push(workout);
                    previous = Some(*index);
                }
                if let Some(step) = step {
                    workouts.last_mut().unwrap()["steps"]
                        .as_array_mut()
                        .unwrap()
                        .push(step.clone());
                }
            }
            json!({"activityId":id,"workouts":workouts})
        })
    }
}

pub fn activity_id(args: &Value) -> Result<String> {
    args["activityId"]
        .as_str()
        .and_then(|id| id.parse::<i64>().ok())
        .filter(|id| *id > 0)
        .map(|id| id.to_string())
        .ok_or_else(|| Failure::invalid("activityId must be a positive decimal integer string."))
}

fn overview(row: Value, full: bool) -> Value {
    let row = normalize(row);
    let summary = row.get("summaryDTO").unwrap_or(&row);
    let mut output = take_fields(
        &row,
        &[("activityId", "activityId"), ("activityName", "name")],
    );
    let fields = take_fields(summary, METRICS);
    output
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    if let Some(value) = summary.get("averagePower").filter(|v| v.is_number()) {
        output["avgPowerW"] = value.clone();
    }
    let activity_type = row.get("activityTypeDTO").unwrap_or(&row["activityType"]);
    if let Some(value) = activity_type
        .as_str()
        .or_else(|| activity_type["typeKey"].as_str())
    {
        output["type"] = json!(value);
    }
    if let Some(value) = summary["startTimeLocal"].as_str() {
        output["startLocal"] = json!(value.replace(' ', "T"));
    }
    if let Some(value) = summary["startTimeGMT"].as_str().and_then(utc_timestamp) {
        output["start"] = json!(value);
    }
    compact_numbers(&mut output);
    if full && present(&row) {
        output["details"] = row;
    }
    output
}

fn workout_step(step: &Value, full: bool) -> Value {
    let mut output = take_fields(step, &[("stepIndex", "index"), ("name", "name")]);
    if let Some(value) = step["intensity"].as_str() {
        output["type"] = json!(match value.to_ascii_lowercase().as_str() {
            "active" | "interval" => "work".to_owned(),
            other => other.to_owned(),
        });
    }
    if let Some(exercise) = step["exerciseName"].as_str() {
        output["exercise"] = json!(exercise.to_ascii_lowercase());
    }
    if step["durationType"]
        .as_str()
        .is_some_and(|v| v.eq_ignore_ascii_case("time"))
        && step["durationValue"].is_number()
    {
        output["durationSec"] = step["durationValue"].clone();
    }
    compact_numbers(&mut output);
    if full {
        output["details"] = step.clone();
    }
    output
}
