use super::{Request, Tools, empty_rows, paging::parse_date, single, take_fields};
use crate::result::{Failure, Missing, Result, finish, normalize, present, utc_timestamp};
use serde_json::{Value, json};

pub const SECTIONS: &[&str] = &[
    "profile",
    "heart_rate_zones",
    "fitness_age",
    "menstrual_cycle",
    "activity_types",
];
const CYCLE_OPTIONS: &[&str] = &[
    "todayDate",
    "reducedResponse",
    "includeBabyMovement",
    "includeAnalysis",
];

impl Tools {
    pub async fn reference(&self, request: &Request<'_>) -> Result<Value> {
        let section = request.args["section"].as_str().unwrap();
        let option = |name| request.args.get(name).is_some();
        if (option("date") && !matches!(section, "fitness_age" | "menstrual_cycle"))
            || (option("generateDefaults") && section != "heart_rate_zones")
            || (option("fullHistoryScan") && section != "fitness_age")
            || (CYCLE_OPTIONS.iter().copied().any(option)
                && (section != "menstrual_cycle" || !request.full))
        {
            return Err(Failure::invalid(
                "Use the section options only with their matching reference section and detail.",
            ));
        }
        let (date, _) = request.dates.closed();
        match section {
            "profile" => {
                let profile = self
                    .garmin
                    .json("/userprofile-service/userprofile/settings", &[], false)
                    .await;
                single(
                    section,
                    profile.map(|row| json!({"section":section,"profile":normalize(row)})),
                )
            }
            "heart_rate_zones" | "activity_types" => {
                let mut query = Vec::new();
                if let Some(value) = request.args["generateDefaults"].as_bool() {
                    query.push(("generateDefaults", value.to_string()));
                }
                let (path, key) = if section == "heart_rate_zones" {
                    ("/biometric-service/heartRateZones/v2", "heartRateZones")
                } else {
                    (
                        "/activity-service/activity/activityTypes/simple",
                        "activityTypes",
                    )
                };
                match empty_rows(self.garmin.json(path, &query, false).await) {
                    Ok(rows) if !rows.is_empty() => request.list(
                        json!({"section":section}),
                        key,
                        rows.into_iter().map(normalize).collect(),
                        vec![],
                    ),
                    Ok(_) => finish(None, vec![(section, Missing::Empty)], None),
                    Err(reason) => finish(None, vec![(section, reason)], None),
                }
            }
            "fitness_age" => {
                let mut query = Vec::new();
                if let Some(value) = request.args["fullHistoryScan"].as_bool() {
                    query.push(("fullHistoryScan", value.to_string()));
                }
                let path = format!("/fitnessage-service/fitnessage/v2/{date}");
                let response = self.garmin.json(&path, &query, request.hot()).await;
                // Garmin can return one record directly, despite the documented array.
                let records = empty_rows(response.map(|value| match value {
                    Value::Object(_) => Value::Array(vec![value]),
                    _ => value,
                }));
                let payload = records.and_then(|rows| {
                    let row = rows
                        .iter()
                        .filter(|row| present(row))
                        .max_by_key(|row| row["lastUpdated"].as_str().and_then(utc_timestamp))
                        .ok_or(Missing::Empty)?;
                    let mut data = take_fields(
                        row,
                        &[
                            ("fitnessAge", "fitnessAgeYears"),
                            ("chronologicalAge", "chronologicalAgeYears"),
                            ("achievableFitnessAge", "achievableFitnessAgeYears"),
                            ("previousFitnessAge", "previousFitnessAgeYears"),
                            ("invalidReason", "invalidReason"),
                        ],
                    );
                    if request.full
                        && let Some(components) = row.get("components").filter(|row| present(row))
                    {
                        data["components"] = normalize(components.clone());
                    }
                    if !present(&data) {
                        return Err(Missing::Empty);
                    }
                    data["section"] = json!(section);
                    data["date"] = json!(date.to_string());
                    Ok(data)
                });
                single(section, payload)
            }
            "menstrual_cycle" => self.cycle(request, date).await,
            _ => unreachable!("validated reference section"),
        }
    }

    async fn cycle(&self, request: &Request<'_>, date: chrono::NaiveDate) -> Result<Value> {
        let summary_path = format!("/periodichealth-service/menstrualcycle/summary/{date}");
        let mut data = json!({"section":"menstrual_cycle","date":date.to_string()});
        let mut missing = vec![];
        let summary = self.garmin.json(&summary_path, &[], request.hot());
        if !request.full {
            return single(
                "menstrual_cycle",
                summary.await.map(|row| {
                    data["summary"] = normalize(row);
                    data
                }),
            );
        }
        let today = request.args["todayDate"]
            .as_str()
            .map(parse_date)
            .transpose()?
            .unwrap_or(request.anchor_today);
        let mut query = vec![
            ("todayDate", today.to_string()),
            (
                "skipbm",
                (!request.args["includeBabyMovement"]
                    .as_bool()
                    .unwrap_or(false))
                .to_string(),
            ),
        ];
        for name in ["reducedResponse", "includeAnalysis"] {
            if let Some(value) = request.args[name].as_bool() {
                query.push((name, value.to_string()));
            }
        }
        let view_path = format!("/periodichealth-service/menstrualcycle/dayview/{date}");
        let (summary, view) = tokio::join!(summary, self.garmin.json(&view_path, &query, true));
        for (component, key, result) in [
            ("cycle_summary", "summary", summary),
            ("cycle_day_view", "dayView", view),
        ] {
            match result {
                Ok(row) => data[key] = normalize(row),
                Err(reason) => missing.push((component, reason)),
            }
        }
        let available = data.get("summary").is_some() || data.get("dayView").is_some();
        finish(available.then_some(data), missing, None)
    }
}
