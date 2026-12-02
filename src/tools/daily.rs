use super::{Request, Tools, activity::search_query, empty_rows, take_fields};
use crate::result::{
    Component, Failure, Missing, Result, finish, local_value, normalize, present, utc_value,
};
use chrono::NaiveDate;
use serde_json::{Value, json};

pub const SUMMARY: &str = "/usersummary-service/usersummary/daily";
pub const SLEEP: &str = "/sleep-service/sleep/dailySleep";
pub const DAILY_SUMMARIES: &str = "/usersummary-service/v2/dailysummaries";
pub const SLEEP_SUMMARIES: &str = "/sleep-service/sleep/dailySleepSummariesByDate";

impl Tools {
    pub async fn day(&self, request: &Request<'_>) -> Result<Value> {
        let (date, _) = request.dates.closed();
        let hot = request.hot();
        let refresh = request.args["refresh"] == true;
        let mut query = search_query(request.dates, &Value::Null)?;
        query.push(("requiredField", "activityId".into()));
        let hydration = format!("/usersummary-service/stats/hydration/daily/{date}/{date}");
        let wellness = format!("/wellnessactivity-service/activity/summary/range/{date}/{date}");
        let (summary, hydration, recorded, wellness) = tokio::join!(
            self.daily_summary_with_refresh(date, hot, refresh),
            self.garmin.json_with_refresh(&hydration, &[], hot, refresh),
            self.search_count(&query, hot, refresh),
            self.garmin.json_with_refresh(&wellness, &[], hot, refresh),
        );
        let mut result = Daily::new(date);
        let mut hydrated = false;
        result.add(
            "daily_summary",
            summary.and_then(|row| {
                let mut fields = take_fields(
                    &row,
                    &[
                        ("totalSteps", "steps"),
                        ("dailyStepGoal", "stepsGoal"),
                        ("totalDistanceMeters", "distanceM"),
                        ("totalKilocalories", "caloriesBurnedKcal"),
                        ("activeKilocalories", "activeCaloriesKcal"),
                        ("bmrKilocalories", "restingCaloriesKcal"),
                        ("restingHeartRate", "restingHrBpm"),
                        ("averageStressLevel", "stressAvg"),
                        ("intensityMinutesGoal", "intensityMinutesGoal"),
                        (
                            "bodyBatteryMostRecentValue",
                            if hot {
                                "bodyBatteryLatest"
                            } else {
                                "bodyBatteryEnd"
                            },
                        ),
                        ("hydrationValueInML", "hydrationMl"),
                        ("hydrationGoalInML", "hydrationGoalMl"),
                    ],
                );
                if let Some((moderate, vigorous)) = intensity(&row) {
                    fields["intensityMinutes"] = json!(moderate + 2.0 * vigorous);
                }
                retain_nonnegative(&mut fields);
                for (source, target) in [
                    ("lastSyncTimestampGMT", "lastSyncAt"),
                    ("wellnessEndTimeGmt", "wellnessThrough"),
                ] {
                    if let Some(time) = utc_value(&row[source]) {
                        fields[target] = json!(time);
                    }
                }
                hydrated = fields.get("hydrationMl").is_some();
                available(fields)
            }),
        );
        let hydration = empty_rows(hydration).and_then(|rows| {
            let row = rows
                .iter()
                .find(|row| row["calendarDate"] == date.to_string())
                .or_else(|| rows.first())
                .ok_or(Missing::Empty)?;
            let mut fields = take_fields(
                row,
                &[
                    ("valueInML", "hydrationMl"),
                    ("goalInML", "hydrationGoalMl"),
                ],
            );
            retain_nonnegative(&mut fields);
            available(fields)
        });
        if !hydrated || hydration.is_ok() || matches!(hydration, Err(Missing::Upstream204)) {
            result.add("hydration", hydration);
        }
        result.add(
            "recorded_activities",
            recorded.map(|count| json!({"recordedActivityCount":count})),
        );
        result.add(
            "wellness_activities",
            empty_rows(wellness).map(|rows| json!({"wellnessActivityCount":rows.len()})),
        );
        result.finish(Some(hot))
    }

    pub async fn recovery(&self, request: &Request<'_>) -> Result<Value> {
        let (date, _) = request.dates.closed();
        let hot = request.hot();
        let (sleep, hrv, summary) = tokio::join!(
            self.sleep(date, hot),
            self.hrv(date, hot),
            self.daily_summary(date, hot),
        );
        let mut result = Daily::new(date);
        let spo2 = match &sleep {
            Ok(row) => overnight_spo2(row)
                .map(|value| json!({"overnightSpO2Pct":value}))
                .ok_or(Missing::Empty),
            Err(reason) => Err(reason.clone()),
        };
        result.add(
            "sleep",
            sleep
                .and_then(|row| available(recovery_sleep(row, request.full)))
                .map(|sleep| json!({"sleep":sleep})),
        );
        result.add("spo2", spo2);
        result.add(
            "hrv",
            hrv.and_then(|row| {
                let info = row.get("hrvSummary").unwrap_or(&row);
                available(take_fields(
                    info,
                    &[("lastNightAvg", "overnightHrvMs"), ("status", "hrvStatus")],
                ))
            }),
        );
        result.add(
            "daily_summary",
            summary.and_then(|row| {
                let mut fields = take_fields(
                    &row,
                    &[
                        ("restingHeartRate", "restingHrBpm"),
                        ("bodyBatteryChargedValue", "bodyBatteryCharged"),
                        ("bodyBatteryDuringSleep", "bodyBatteryDuringSleep"),
                        ("bodyBatteryAtWakeTime", "bodyBatteryAtWake"),
                    ],
                );
                retain_nonnegative(&mut fields);
                available(fields)
            }),
        );
        result.finish(None)
    }

    pub async fn daily_summary(&self, date: NaiveDate, hot: bool) -> Component<Value> {
        self.daily_summary_with_refresh(date, hot, false).await
    }

    pub async fn daily_summary_with_refresh(
        &self,
        date: NaiveDate,
        hot: bool,
        refresh: bool,
    ) -> Component<Value> {
        self.garmin
            .json_with_refresh(SUMMARY, &[("calendarDate", date.to_string())], hot, refresh)
            .await
    }

    pub async fn sleep(&self, date: NaiveDate, hot: bool) -> Component<Value> {
        self.garmin
            .json(SLEEP, &[("date", date.to_string())], hot)
            .await
    }

    pub async fn hrv(&self, date: NaiveDate, hot: bool) -> Component<Value> {
        self.garmin
            .json(&format!("/hrv-service/hrv/{date}"), &[], hot)
            .await
    }

    pub async fn search_count(
        &self,
        query: &[(&str, String)],
        hot: bool,
        refresh: bool,
    ) -> Component<usize> {
        let mut count = 0;
        self.search_all(query, hot, refresh, |row| {
            if !multisport_child(&row) {
                count += 1;
            }
        })
        .await?;
        Ok(count)
    }

    pub async fn search_all(
        &self,
        query: &[(&str, String)],
        hot: bool,
        refresh: bool,
        mut accept: impl FnMut(Value),
    ) -> Component<()> {
        const LIMIT: usize = 99;
        let mut start = 0;
        let mut last_id = None;
        loop {
            let page = self.search_page(query, start, LIMIT, hot, refresh).await?;
            let len = page.len();
            let id = page.last().and_then(|row| row.get("activityId")).cloned();
            if len >= LIMIT && id.is_some() && last_id == id {
                return Err(Missing::Error(Failure::new(
                    "upstream_unavailable",
                    "Garmin repeated an activity search page. Retry with a narrower range.",
                )));
            }
            last_id = id;
            for row in page {
                accept(row);
            }
            if len < LIMIT {
                return Ok(());
            }
            start += len;
        }
    }
}

pub fn multisport_child(row: &Value) -> bool {
    row.get("parentId").is_some_and(|id| {
        id.as_u64().is_some_and(|id| id > 0)
            || id
                .as_str()
                .is_some_and(|id| id.parse::<u64>().is_ok_and(|id| id > 0))
    })
}

pub fn nonnegative(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|value| *value >= 0.0 && value.is_finite())
}

pub fn intensity(row: &Value) -> Option<(f64, f64)> {
    Some((
        nonnegative(&row["moderateIntensityMinutes"])?,
        nonnegative(&row["vigorousIntensityMinutes"])?,
    ))
}

fn retain_nonnegative(fields: &mut Value) {
    fields
        .as_object_mut()
        .unwrap()
        .retain(|_, value| nonnegative(value).is_some());
}

pub fn score(row: &Value) -> Option<&Value> {
    let value = &row["sleepScores"]["overall"];
    value
        .get("value")
        .or_else(|| value.is_number().then_some(value))
        .filter(|value| nonnegative(value).is_some())
}

pub fn overnight_spo2(row: &Value) -> Option<f64> {
    nonnegative(&row["averageSpO2Value"]).filter(|value| *value <= 100.0)
}

fn recovery_sleep(row: Value, full: bool) -> Value {
    let mut sleep = take_fields(
        &row,
        &[
            ("sleepTimeSeconds", "durationSec"),
            ("deepSleepSeconds", "deepSec"),
            ("lightSleepSeconds", "lightSec"),
            ("remSleepSeconds", "remSec"),
            ("awakeSleepSeconds", "awakeSec"),
            ("unmeasurableSleepSeconds", "unmeasurableSec"),
            ("awakeCount", "awakeCount"),
            ("avgHeartRate", "avgHeartRateBpm"),
            ("avgSleepStress", "avgStress"),
            ("averageRespirationValue", "avgRespirationPerMin"),
        ],
    );
    if full {
        sleep.as_object_mut().unwrap().extend(
            take_fields(
                &row,
                &[
                    ("lowestRespirationValue", "lowestRespirationPerMin"),
                    ("highestRespirationValue", "highestRespirationPerMin"),
                ],
            )
            .as_object()
            .unwrap()
            .clone(),
        );
    }
    retain_nonnegative(&mut sleep);
    if let Some(score) = score(&row) {
        sleep["score"] = score.clone();
    }
    if full {
        for (src, dst) in [
            ("sleepStartTimestampGMT", "start"),
            ("sleepEndTimestampGMT", "end"),
        ] {
            if let Some(timestamp) = utc_value(&row[src]) {
                sleep[dst] = json!(timestamp);
            }
        }
        for (src, dst) in [
            ("sleepStartTimestampLocal", "startLocal"),
            ("sleepEndTimestampLocal", "endLocal"),
        ] {
            if let Some(timestamp) = local_value(&row[src]) {
                sleep[dst] = json!(timestamp);
            }
        }
        if let Some(scores) = sub_scores(&row["sleepScores"]) {
            sleep["subScores"] = scores;
        }
        let extras = take_fields(
            &row,
            &[
                ("napTimeSeconds", "napDurationSec"),
                ("dailyNapDTOS", "naps"),
                ("sleepNeed", "sleepNeed"),
                ("nextSleepNeed", "nextSleepNeed"),
                ("sleepScoreFeedback", "feedback"),
                ("sleepScoreInsight", "insight"),
                ("sleepScorePersonalizedInsight", "personalizedInsight"),
            ],
        );
        sleep
            .as_object_mut()
            .unwrap()
            .extend(normalize(extras).as_object().unwrap().clone());
    }
    sleep
}

/// Garmin's sleep score components other than the overall score, each with
/// its qualifier and, where Garmin gives one, its value.
fn sub_scores(scores: &Value) -> Option<Value> {
    let scores: serde_json::Map<String, Value> = scores
        .as_object()?
        .iter()
        .filter(|(name, _)| name.as_str() != "overall")
        .filter_map(|(name, score)| {
            let qualifier = score["qualifierKey"].as_str()?;
            let mut entry = json!({"qualifier": qualifier});
            if let Some(value) = score.get("value").filter(|v| nonnegative(v).is_some()) {
                entry["value"] = value.clone();
            }
            Some((name.clone(), entry))
        })
        .collect();
    (!scores.is_empty()).then_some(Value::Object(scores))
}

pub fn available(value: Value) -> Component<Value> {
    if present(&value) {
        Ok(value)
    } else {
        Err(Missing::Empty)
    }
}

struct Daily<'a> {
    date: NaiveDate,
    data: Value,
    missing: Vec<(&'a str, Missing)>,
}

impl<'a> Daily<'a> {
    fn new(date: NaiveDate) -> Self {
        Self {
            date,
            data: json!({}),
            missing: vec![],
        }
    }
    fn add(&mut self, component: &'a str, result: Component<Value>) {
        match result {
            Ok(Value::Object(value)) => self.data.as_object_mut().unwrap().extend(value),
            Ok(_) => unreachable!("daily component is an object"),
            Err(missing) => self.missing.push((component, missing)),
        }
    }
    fn finish(mut self, in_progress: Option<bool>) -> Result<Value> {
        let payload = if present(&self.data) {
            self.data["date"] = json!(self.date.to_string());
            if let Some(in_progress) = in_progress {
                self.data["inProgress"] = json!(in_progress);
            }
            Some(self.data)
        } else {
            None
        };
        finish(payload, self.missing, None)
    }
}
