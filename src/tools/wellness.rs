use super::{
    Request, Tools,
    daily::{DAILY_SUMMARIES, SLEEP_SUMMARIES},
    paging::Dates,
    rows, take_fields,
};
use crate::result::{
    Component, Failure, Missing, Result, finish, normalize, present, utc_timestamp,
};
use chrono::{DateTime, Days, NaiveDate, SecondsFormat};
use serde_json::{Value, json};

pub const DATASETS: &[&str] = &[
    "daily_summary",
    "daily_summaries",
    "steps",
    "stress",
    "hydration",
    "body_battery",
    "heart_rate",
    "spo2",
    "wellness_activities",
    "sleep",
    "hrv",
    "weight",
    "weight_goals",
];

impl Tools {
    pub async fn wellness(&self, request: &Request<'_>) -> Result<Value> {
        let dataset = request.args["dataset"].as_str().unwrap();
        if request.args.get("chunks").is_some() && dataset != "body_battery" {
            return Err(Failure::invalid("chunks applies only to body_battery."));
        }
        if request.args["refresh"] == true && dataset != "heart_rate" {
            return Err(Failure::invalid(
                "refresh applies only to heart_rate in this tool.",
            ));
        }
        let (start, end) = request.dates.closed();
        let detailed_days = matches!(dataset, "daily_summary" | "heart_rate" | "spo2")
            || (start == end && matches!(dataset, "sleep" | "hrv"));
        let limit = if detailed_days {
            1
        } else if matches!(dataset, "steps" | "stress") {
            28
        } else {
            31
        };
        let mut missing = vec![];
        let mut values = Vec::new();
        let mut heart_samples = Vec::new();
        let mut current = start;
        loop {
            let last = (current + Days::new(limit - 1)).min(end);
            match self
                .wellness_records(dataset, current, last, request, detailed_days)
                .await
            {
                Ok(records) => {
                    for mut record in records {
                        if dataset == "heart_rate"
                            && request.full
                            && let Some(fields) = record.as_object_mut()
                        {
                            for (name, flagged) in
                                [("heartRateValues", false), ("abnormalHRValuesArray", true)]
                            {
                                if let Some(Value::Array(samples)) = fields.remove(name) {
                                    heart_samples.extend(samples.into_iter().filter_map(
                                        |sample| {
                                            heart_sample(sample, flagged).map(|row| (flagged, row))
                                        },
                                    ));
                                }
                            }
                        }
                        let mut record = normalize(record);
                        if !request.full && dataset != "weight_goals" {
                            trim_samples(dataset, &mut record);
                        }
                        if present(&record) {
                            if let Some(fields) = record.as_object_mut()
                                && !fields.get("date").is_some_and(Value::is_string)
                            {
                                let date = fields
                                    .get("calendarDate")
                                    .and_then(|value| {
                                        value.as_str().or_else(|| value["localDate"].as_str())
                                    })
                                    .or_else(|| fields.get("summaryDate").and_then(Value::as_str));
                                if let Some(date) = date
                                    .map(str::to_owned)
                                    .or_else(|| (current == last).then(|| current.to_string()))
                                {
                                    // DateWeightDTO also has a raw local date in epoch milliseconds.
                                    if let Some(raw) = fields
                                        .insert("date".into(), json!(date))
                                        .filter(Value::is_number)
                                    {
                                        fields.insert("dateEpochMs".into(), raw);
                                    }
                                }
                            }
                            values.push(record);
                        }
                    }
                }
                Err(reason) => missing.push((dataset, reason)),
            }
            if last == end {
                break;
            }
            current = last + Days::new(1);
        }
        if values.is_empty() && heart_samples.is_empty() {
            if missing.is_empty() {
                missing.push((dataset, Missing::Empty));
            }
            return finish(None, missing, None);
        }
        let mut data = json!({"dataset":dataset,"range":request.dates.json()});
        if let Some(window) = request.time_window {
            let time =
                |row: &Value| DateTime::parse_from_rfc3339(row[0].as_str().unwrap()).unwrap();
            heart_samples
                .retain(|(_, row)| (window.start..=window.end).contains(&time(row).to_utc()));
            heart_samples.sort_by_cached_key(|(_, row)| time(row));
            let mut measurements = heart_samples.iter().filter(|(flagged, _)| !flagged);
            let first = measurements.next();
            let mut coverage = json!({"sampleCount": 0});
            if let Some((_, first)) = first {
                let mut count = 1;
                let mut last = first;
                for (_, row) in measurements {
                    count += 1;
                    last = row;
                }
                coverage = json!({"sampleCount": count, "firstSampleAt": first[0], "lastSampleAt": last[0]});
            }
            data["timeRange"] = json!({
                "startTime": window.start.to_rfc3339_opts(SecondsFormat::AutoSi, true),
                "endTime": window.end.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            });
            data["coverage"] = coverage;
        }
        let time_window = request.time_window.is_some();
        if dataset == "heart_rate" && request.full && (time_window || !heart_samples.is_empty()) {
            data["columns"] = json!(["time", "bpm"]);
            if request.offset == 0 && !time_window {
                let info: Vec<_> = values
                    .into_iter()
                    .filter_map(|row| {
                        let info = take_fields(
                            &row,
                            &[
                                ("maxHeartRate", "maxHrBpm"),
                                ("minHeartRate", "minHrBpm"),
                                ("restingHeartRate", "restingHrBpm"),
                                (
                                    "lastSevenDaysAvgRestingHeartRate",
                                    "lastSevenDaysAvgRestingHrBpm",
                                ),
                            ],
                        );
                        present(&info).then(|| {
                            let mut info = info;
                            info["date"] = row["date"].clone();
                            info
                        })
                    })
                    .collect();
                if !info.is_empty() {
                    data["records"] = json!(info);
                }
            }
            return request.page(heart_samples.len(), missing, |range| {
                let mut payload = data.clone();
                let mut normal = Vec::new();
                let mut flagged = Vec::new();
                for (abnormal, sample) in &heart_samples[range.clone()] {
                    if *abnormal {
                        flagged.push(sample);
                    } else {
                        normal.push(sample);
                    }
                }
                if time_window || !normal.is_empty() {
                    payload["samples"] = json!(normal);
                }
                if !flagged.is_empty() {
                    payload["abnormalSamples"] = json!(flagged);
                }
                payload
            });
        }
        if request.full || dataset == "weight_goals" {
            return page_records(request, data, values, missing, sample_fields(dataset));
        }
        request.list(data, "records", values, missing)
    }

    async fn wellness_records(
        &self,
        dataset: &str,
        start: NaiveDate,
        end: NaiveDate,
        request: &Request<'_>,
        detailed_days: bool,
    ) -> Component<Vec<Value>> {
        let hot = Dates {
            start: Some(start),
            end: Some(end),
        }
        .contains(request.today);
        let mut query = Vec::new();
        let mut wrapper = None;
        let mut singleton = false;
        let path = match dataset {
            "daily_summary" => return self.daily_summary(start, hot).await.map(|row| vec![row]),
            "daily_summaries" => {
                wrapper = Some("data");
                query.extend([
                    ("startDate", start.to_string()),
                    ("endDate", end.to_string()),
                ]);
                DAILY_SUMMARIES.to_owned()
            }
            "steps" | "stress" | "hydration" => {
                format!("/usersummary-service/stats/{dataset}/daily/{start}/{end}")
            }
            "body_battery" => {
                query.extend([
                    ("startDate", start.to_string()),
                    ("endDate", end.to_string()),
                ]);
                if let Some(chunks) = request.args["chunks"].as_u64() {
                    query.push(("chunks", chunks.to_string()));
                }
                "/wellness-service/wellness/bodyBattery/reports/daily".into()
            }
            "heart_rate" => {
                singleton = true;
                query.push(("date", start.to_string()));
                "/wellness-service/wellness/dailyHeartRate".into()
            }
            "spo2" => {
                singleton = true;
                format!("/wellness-service/wellness/daily/spo2acclimation/{start}")
            }
            "wellness_activities" => {
                format!("/wellnessactivity-service/activity/summary/range/{start}/{end}")
            }
            "sleep" if detailed_days => return self.sleep(start, hot).await.map(|row| vec![row]),
            "sleep" => {
                query.extend([
                    ("startDate", start.to_string()),
                    ("endDate", end.to_string()),
                ]);
                SLEEP_SUMMARIES.into()
            }
            "hrv" if detailed_days => {
                return self.hrv(start, hot).await.map(|row| {
                    vec![if request.full {
                        row
                    } else {
                        row.get("hrvSummary").cloned().unwrap_or(row)
                    }]
                });
            }
            "hrv" => {
                wrapper = Some("hrvSummaries");
                format!("/hrv-service/hrv/daily/{start}/{end}")
            }
            "weight" if request.full => format!("/weight-service/weight/all/{start}/{end}"),
            "weight" => {
                wrapper = Some("dailyWeightSummaries");
                format!("/weight-service/weight/range/{start}/{end}")
            }
            "weight_goals" => {
                singleton = true;
                format!("/goal-service/goal/user/effective/weightgoal/{start}/{end}")
            }
            _ => unreachable!("validated wellness dataset"),
        };
        let refresh = request.args["refresh"] == true && request.offset == 0;
        let mut response = self
            .garmin
            .json_with_refresh(&path, &query, hot, refresh)
            .await?;
        if singleton {
            return Ok(vec![response]);
        }
        if let Some(wrapper) = wrapper
            && response.is_object()
        {
            response = response
                .as_object_mut()
                .unwrap()
                .remove(wrapper)
                .ok_or(Missing::Empty)?;
        }
        if response.is_null() || response.as_array().is_some_and(Vec::is_empty) {
            return Err(Missing::Empty);
        }
        rows(response).map_err(Missing::Error)
    }
}

fn trim_samples(dataset: &str, record: &mut Value) {
    if let Some(fields) = record.as_object_mut() {
        for &name in sample_fields(dataset) {
            if let Some((parent, child)) = name.split_once('.') {
                if let Some(parent) = fields.get_mut(parent).and_then(Value::as_object_mut) {
                    parent.remove(child);
                }
            } else {
                fields.remove(name);
            }
        }
    }
}

fn sample_fields(dataset: &str) -> &'static [&'static str] {
    match dataset {
        "daily_summary" => &["bodyBatteryActivityEventList"],
        "daily_summaries" => &["bodyBattery.activityEvents"],
        "body_battery" => &["bodyBatteryValuesArray", "bodyBatteryActivityEvent"],
        "heart_rate" => &["heartRateValues", "abnormalHRValuesArray"],
        "spo2" => &[
            "spO2SingleValues",
            "spO2HourlyAverages",
            "monitoringEnvironmentValues",
        ],
        "wellness_activities" => &["summaryTypeDataList", "timeInZoneList"],
        "sleep" => &["dailyNapDTOS"],
        "hrv" => &["hrvReadings"],
        // Both collections constitute the primary data for this dataset.
        "weight_goals" => &["userGoals", "userGoalRanges"],
        _ => &[],
    }
}

fn heart_sample(sample: Value, flagged: bool) -> Option<Value> {
    let time = sample.get(0)?;
    let bpm = sample.get(1)?.as_u64().filter(|value| *value <= 254)?;
    let timestamp = if let Some(value) = time.as_i64() {
        DateTime::from_timestamp_millis(value)?.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
    } else {
        utc_timestamp(time.as_str()?)?
    };
    let mut sample = sample;
    if flagged {
        sample[0] = json!(timestamp);
        return Some(sample);
    }
    Some(json!([timestamp, bpm]))
}

fn array_slot<'a>(value: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    if let Some((parent, child)) = key.split_once('.') {
        return value.get_mut(parent)?.get_mut(child);
    }
    value.get_mut(key)
}

fn page_records(
    request: &Request<'_>,
    base: Value,
    mut records: Vec<Value>,
    missing: Vec<(&str, Missing)>,
    sample_keys: &[&str],
) -> Result<Value> {
    if sample_keys.is_empty() {
        return request.list(base, "records", records, missing);
    }
    let mut fragments = Vec::new();
    for (record_index, record) in records.iter_mut().enumerate() {
        let first = fragments.len();
        for &key in sample_keys {
            if let Some(slot) = array_slot(record, key).filter(|slot| slot.is_array())
                && let Value::Array(items) = slot.take()
            {
                fragments.extend(
                    items
                        .into_iter()
                        .map(|value| (record_index, Some((key, value)))),
                );
            }
        }
        if fragments.len() == first {
            fragments.push((record_index, None));
        }
    }
    request.page(fragments.len(), missing, |range| {
        let mut page: Vec<Value> = Vec::new();
        let mut previous = None;
        for (index, fragment) in &fragments[range.clone()] {
            if previous != Some(*index) {
                let mut record = records[*index].clone();
                for &key in sample_keys {
                    if let Some((parent, child)) = key.split_once('.') {
                        if record[parent].is_object() {
                            record[parent].as_object_mut().unwrap().remove(child);
                        }
                    } else if record[key].is_null() {
                        record.as_object_mut().unwrap().remove(key);
                    }
                }
                page.push(record);
                previous = Some(*index);
            }
            if let Some((key, value)) = fragment {
                let record = page.last_mut().unwrap();
                let slot = if let Some((parent, child)) = key.split_once('.') {
                    &mut record[parent][child]
                } else {
                    &mut record[*key]
                };
                if slot.is_null() {
                    *slot = json!([]);
                }
                slot.as_array_mut().unwrap().push(value.clone());
            }
        }
        let mut data = base.clone();
        data["records"] = json!(page);
        data
    })
}
