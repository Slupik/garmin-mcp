use super::{
    Request, Tools,
    activity::search_query,
    daily::{DAILY_SUMMARIES, SLEEP_SUMMARIES, multisport_child, nonnegative, score},
    paging::{Dates, parse_date},
    rows,
};
use crate::result::{Component, Failure, Missing, Result, compact_numbers, finish};
use chrono::{Datelike, Days, NaiveDate, Weekday};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub const METRICS: &[&str] = &[
    "steps",
    "hydration",
    "calories_burned",
    "active_calories",
    "intensity_minutes",
    "activity_count",
    "activity_duration",
    "activity_distance",
    "stress",
    "body_battery_end",
    "resting_hr",
    "sleep_duration",
    "sleep_score",
    "overnight_hrv",
    "sleep_spo2",
    "sleep_respiration",
    "weight",
    "vo2max",
];

type Series = BTreeMap<NaiveDate, f64>;

impl Tools {
    pub async fn trends(&self, request: &Request<'_>) -> Result<Value> {
        let metrics: Vec<_> = request.args["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        let wanted = |names: &[&str]| names.iter().any(|name| metrics.contains(name));
        if request.args.get("sports").is_some() && !wanted(&["vo2max"]) {
            return Err(Failure::invalid(
                "sports applies only when metrics includes vo2max.",
            ));
        }
        let activity_metrics = ["activity_count", "activity_duration", "activity_distance"];
        if (request.args.get("activityType").is_some()
            || request.args.get("activitySubType").is_some())
            && !wanted(&activity_metrics)
        {
            return Err(Failure::invalid(
                "Activity type filters require an activity trend metric.",
            ));
        }
        let fetch_if = |on, endpoint| async move {
            if on {
                self.trend_source(endpoint, request).await
            } else {
                Source::default()
            }
        };
        let activity = async {
            if !wanted(&activity_metrics) {
                return Ok(BTreeMap::new());
            }
            self.activity_days(request).await
        };
        let (steps, hydration, daily, sleep, hrv, weight, vo2max, activity) = tokio::join!(
            fetch_if(wanted(&["steps"]), SourceKind::Steps),
            fetch_if(wanted(&["hydration"]), SourceKind::Hydration),
            fetch_if(
                wanted(&[
                    "calories_burned",
                    "active_calories",
                    "intensity_minutes",
                    "stress",
                    "body_battery_end",
                    "resting_hr"
                ]),
                SourceKind::Daily
            ),
            fetch_if(
                wanted(&[
                    "sleep_duration",
                    "sleep_score",
                    "sleep_spo2",
                    "sleep_respiration"
                ]),
                SourceKind::Sleep
            ),
            fetch_if(wanted(&["overnight_hrv"]), SourceKind::Hrv),
            fetch_if(wanted(&["weight"]), SourceKind::Weight),
            fetch_if(wanted(&["vo2max"]), SourceKind::Vo2max),
            activity,
        );
        let mut stats = Map::new();
        let mut full_series = Vec::new();
        let mut missing = Vec::new();

        for metric in metrics {
            let source = match metric {
                "steps" => &steps,
                "hydration" => &hydration,
                "sleep_duration" | "sleep_score" | "sleep_spo2" | "sleep_respiration" => &sleep,
                "overnight_hrv" => &hrv,
                "weight" => &weight,
                "vo2max" => &vo2max,
                _ => &daily,
            };
            let detail = match metric {
                "vo2max" => vo2_stats(
                    &vo2max.records,
                    request.dates,
                    request.full,
                    &mut full_series,
                ),
                "activity_count" | "activity_duration" | "activity_distance" => match &activity {
                    Ok(days) => {
                        let (summary, series) = activity_stats(metric, days);
                        if request.full {
                            append_points(&mut full_series, metric, None, &series);
                        }
                        summary
                    }
                    Err(reason) => {
                        missing.push((metric, reason.clone()));
                        continue;
                    }
                },
                _ => {
                    let series = series_for(metric, &source.records, request);
                    let stats = summarize(metric, &series, &source.records, request);
                    if request.full {
                        append_points(&mut full_series, metric, None, &series);
                    }
                    stats
                }
            };
            if !activity_metrics.contains(&metric) {
                missing.extend(
                    source
                        .missing
                        .iter()
                        .cloned()
                        .map(|reason| (metric, reason)),
                );
            }
            if let Some(detail) = detail {
                stats.insert(metric.into(), detail);
            } else if activity_metrics.contains(&metric) || source.missing.is_empty() {
                missing.push((metric, Missing::Empty));
            }
        }
        if stats.is_empty() {
            return finish(None, missing, None);
        }
        let mut data = json!({"range":request.dates.json()});
        if request.hot() {
            data["includesInProgressDay"] = json!(true);
        }
        if request.offset == 0 {
            data["stats"] = Value::Object(stats);
            compact_numbers(&mut data["stats"]);
        }
        if !request.full {
            return finish(Some(data), missing, None);
        }
        full_series.sort_unstable_by(|a, b| {
            (
                a["date"].as_str(),
                a["metric"].as_str(),
                a["category"].as_str(),
            )
                .cmp(&(
                    b["date"].as_str(),
                    b["metric"].as_str(),
                    b["category"].as_str(),
                ))
        });
        full_series.iter_mut().for_each(compact_numbers);
        request.list(data, "series", full_series, missing)
    }

    async fn trend_source(&self, kind: SourceKind, request: &Request<'_>) -> Source {
        let (start, end) = request.dates.closed();
        let mut current = start;
        let mut source = Source::default();
        loop {
            let last = (current + Days::new(kind.limit() - 1)).min(end);
            let mut query = Vec::new();
            if matches!(kind, SourceKind::Daily | SourceKind::Sleep) {
                query.extend([
                    ("startDate", current.to_string()),
                    ("endDate", last.to_string()),
                ]);
            }
            if matches!(kind, SourceKind::Vo2max)
                && let Some(sports) = request.args["sports"].as_array()
            {
                query.extend(
                    sports
                        .iter()
                        .map(|sport| ("sport", sport.as_str().unwrap().to_ascii_uppercase())),
                );
            }
            let path = kind.path(current, last);
            let hot = (current..=last).contains(&request.today);
            let records = self
                .garmin
                .json(&path, &query, hot)
                .await
                .and_then(|mut response| {
                    let key = match kind {
                        SourceKind::Daily => Some("data"),
                        SourceKind::Hrv => Some("hrvSummaries"),
                        SourceKind::Weight => Some("dailyWeightSummaries"),
                        _ => None,
                    };
                    if let Some(key) = key
                        && let Some(value) = response
                            .as_object_mut()
                            .and_then(|object| object.remove(key))
                    {
                        response = value;
                    }
                    if response.is_null() || response.as_array().is_some_and(Vec::is_empty) {
                        return Err(Missing::Empty);
                    }
                    rows(response).map_err(Missing::Error)
                });
            match records {
                Ok(records) => source.records.extend(records),
                Err(Missing::Empty) => {}
                Err(reason) => source.mark_missing(reason),
            }
            if last == end {
                break;
            }
            current = last + Days::new(1);
        }
        source
    }

    async fn activity_days(
        &self,
        request: &Request<'_>,
    ) -> Component<BTreeMap<NaiveDate, ActivityDay>> {
        let filters = super::take_fields(
            &request.args,
            &[
                ("activityType", "activityType"),
                ("activitySubType", "activitySubType"),
            ],
        );
        let query = search_query(request.dates, &filters).map_err(Missing::Error)?;
        let mut days: BTreeMap<_, _> = request
            .dates
            .each()
            .map(|date| (date, ActivityDay::default()))
            .collect();
        self.search_all(&query, request.hot(), |row| {
            if multisport_child(&row) {
                return;
            }
            let date = row["startTimeLocal"]
                .as_str()
                .and_then(|value| value.get(..10))
                .and_then(|value| parse_date(value).ok());
            if let Some(day) = date.and_then(|date| days.get_mut(&date)) {
                day.count += 1;
                day.duration.add(&row["duration"]);
                day.distance.add(&row["distance"]);
            }
        })
        .await?;
        Ok(days)
    }
}

#[derive(Clone, Copy)]
enum SourceKind {
    Steps,
    Hydration,
    Daily,
    Sleep,
    Hrv,
    Weight,
    Vo2max,
}

impl SourceKind {
    fn limit(self) -> u64 {
        match self {
            Self::Steps => 28,
            Self::Hydration | Self::Sleep => 31,
            Self::Daily => 365,
            Self::Hrv | Self::Weight | Self::Vo2max => 366,
        }
    }

    fn path(self, start: NaiveDate, end: NaiveDate) -> String {
        match self {
            Self::Daily => DAILY_SUMMARIES.into(),
            Self::Sleep => SLEEP_SUMMARIES.into(),
            Self::Steps => format!("/usersummary-service/stats/steps/daily/{start}/{end}"),
            Self::Hydration => format!("/usersummary-service/stats/hydration/daily/{start}/{end}"),
            Self::Hrv => format!("/hrv-service/hrv/daily/{start}/{end}"),
            Self::Weight => format!("/weight-service/weight/range/{start}/{end}"),
            Self::Vo2max => format!("/metrics-service/metrics/maxmet/daily/{start}/{end}"),
        }
    }
}

#[derive(Default)]
struct Source {
    records: Vec<Value>,
    missing: Vec<Missing>,
}
impl Source {
    fn mark_missing(&mut self, reason: Missing) {
        if !self.missing.iter().any(|current| match (current, &reason) {
            (Missing::Upstream204, Missing::Upstream204) => true,
            (Missing::Error(a), Missing::Error(b)) => a.code == b.code,
            _ => false,
        }) {
            self.missing.push(reason);
        }
    }
}

fn record_date(row: &Value, key: &str, dates: Dates) -> Option<NaiveDate> {
    parse_date(row[key].as_str()?)
        .ok()
        .filter(|date| dates.contains(*date))
}

fn daily_point(row: &Value, metric: &str, completed: bool) -> Option<f64> {
    if metric == "intensity_minutes" {
        return Some(
            nonnegative(&row["intensityMinutes"]["moderate"])?
                + 2.0 * nonnegative(&row["intensityMinutes"]["vigorous"])?,
        );
    }
    if metric == "body_battery_end" {
        let battery = &row["bodyBattery"];
        return nonnegative(&battery["endOfDayValue"]).or_else(|| {
            if completed {
                nonnegative(&battery["latestValue"])
            } else {
                None
            }
        });
    }
    let raw = match metric {
        "steps" => &row["totalSteps"],
        "hydration" => &row["valueInML"],
        "calories_burned" => &row["calories"]["burnedTotal"],
        "active_calories" => &row["calories"]["burnedActive"],
        "stress" => &row["stress"]["avgLevel"],
        "resting_hr" => &row["heartRate"]["restingValue"],
        "sleep_duration" => &row["sleepTimeSeconds"],
        "sleep_score" => score(row)?,
        "overnight_hrv" => &row["lastNightAvg"],
        "sleep_spo2" => &row["averageSpO2Value"],
        "sleep_respiration" => &row["averageRespirationValue"],
        "weight" => &row["latestWeight"]["weight"],
        _ => return None,
    };
    nonnegative(raw).filter(|value| match metric {
        "resting_hr" | "weight" => *value > 0.0,
        "sleep_spo2" => (0.0..=100.0).contains(value),
        _ => true,
    })
}

fn series_for(metric: &str, rows: &[Value], request: &Request<'_>) -> Series {
    let date_key = if metric == "weight" {
        "summaryDate"
    } else {
        "calendarDate"
    };
    rows.iter()
        .filter_map(|row| {
            let date = record_date(row, date_key, request.dates)?;
            let value = daily_point(row, metric, date < request.anchor_today)?;
            Some((date, value))
        })
        .collect()
}

fn summarize(
    metric: &str,
    series: &Series,
    rows: &[Value],
    request: &Request<'_>,
) -> Option<Value> {
    if series.is_empty() {
        return None;
    }
    let count = series.len();
    let mut stats = json!({"coverageDays":count});
    let sum: f64 = series.values().sum();
    let average = sum / count as f64;
    match metric {
        "steps" | "hydration" => {
            if metric == "steps" {
                stats["total"] = json!(sum);
            }
            stats["avgPerDay"] = json!(average);
            let goal_key = if metric == "steps" {
                "stepGoal"
            } else {
                "goalInML"
            };
            let goals: BTreeMap<_, _> = rows
                .iter()
                .filter_map(|row| {
                    Some((
                        record_date(row, "calendarDate", request.dates)?,
                        positive(&row[goal_key])?,
                    ))
                })
                .collect();
            let compared = series
                .iter()
                .filter_map(|(date, value)| Some(*value >= *goals.get(date)?));
            apply_comparisons(&mut stats, "goalDays", compared);
        }
        "calories_burned" | "active_calories" => {
            if metric == "active_calories" {
                stats["total"] = json!(sum);
            }
            stats["avgPerDay"] = json!(average);
        }
        "intensity_minutes" => {
            let dates: BTreeMap<_, _> = rows
                .iter()
                .filter_map(|row| {
                    let date = record_date(row, "calendarDate", request.dates)?;
                    let d = &row["intensityMinutes"];
                    Some((
                        date,
                        (
                            nonnegative(&d["moderate"])?,
                            nonnegative(&d["vigorous"])?,
                            positive(&d["goal"]),
                        ),
                    ))
                })
                .collect();
            stats["total"] = json!(sum);
            stats["moderateTotal"] = json!(dates.values().map(|(m, _, _)| m).sum::<f64>());
            stats["vigorousTotal"] = json!(dates.values().map(|(_, v, _)| v).sum::<f64>());
            apply_comparisons(&mut stats, "goalWeeks", week_goals(request, &dates));
        }
        "stress" => {
            stats["avg"] = json!(average);
            let (date, value) = series
                .iter()
                .max_by(|a, b| a.1.total_cmp(b.1).then(a.0.cmp(b.0)))
                .unwrap();
            stats["highestDay"] = point(*date, *value);
        }
        "resting_hr" | "overnight_hrv" => {
            let mut values: Vec<_> = series.values().copied().collect();
            values.sort_unstable_by(f64::total_cmp);
            stats["median"] = json!((values[(count - 1) / 2] + values[count / 2]) / 2.0);
            let (date, value) = series.last_key_value().unwrap();
            stats["latest"] = point(*date, *value);
        }
        "weight" => return comparison(series),
        _ => stats["avg"] = json!(average),
    }
    Some(stats)
}

fn week_goals<'a>(
    request: &'a Request<'_>,
    dates: &'a BTreeMap<NaiveDate, (f64, f64, Option<f64>)>,
) -> impl Iterator<Item = bool> + 'a {
    request.dates.each().filter_map(move |start| {
        let end = start + Days::new(6);
        if start.weekday() != Weekday::Mon || end >= request.today || !request.dates.contains(end) {
            return None;
        }
        let primary_goal = dates.get(&start)?.2?;
        let mut credit = 0.0;
        for day in start.iter_days().take(7) {
            let (m, v, goal) = dates.get(&day)?;
            // A changed/missing daily snapshot cannot establish a goal for the entire week.
            if *goal != Some(primary_goal) {
                return None;
            }
            credit += m + 2.0 * v;
        }
        Some(credit >= primary_goal)
    })
}

fn positive(value: &Value) -> Option<f64> {
    nonnegative(value).filter(|v| *v > 0.0)
}

fn apply_comparisons(stats: &mut Value, key: &str, days: impl Iterator<Item = bool>) {
    let (compared, met) = days.fold((0, 0), |(count, met), passed| {
        (count + 1, met + u32::from(passed))
    });
    if compared > 0 {
        stats[key] = json!({"compared":compared,"met":met});
    }
}

fn point(date: NaiveDate, value: f64) -> Value {
    json!({"date":date.to_string(),"value":value})
}

fn comparison(series: &Series) -> Option<Value> {
    let (&last, &latest) = series.last_key_value()?;
    let (&first, &initial) = series.first_key_value()?;
    let mut result = json!({"coverageDays":series.len(),"latest":point(last,latest)});
    if first != last {
        result["first"] = point(first, initial);
        result["change"] = json!(latest - initial);
    }
    Some(result)
}

fn vo2_stats(rows: &[Value], dates: Dates, full: bool, output: &mut Vec<Value>) -> Option<Value> {
    let mut series_by_category = BTreeMap::<&str, Series>::new();
    for row in rows.iter().filter_map(Value::as_object) {
        for (category, record) in row {
            if let Some(date) = record_date(record, "calendarDate", dates)
                && let Some(value) = positive(&record["vo2MaxPreciseValue"])
                    .or_else(|| positive(&record["vo2MaxValue"]))
            {
                series_by_category
                    .entry(category)
                    .or_default()
                    .insert(date, value);
            }
        }
    }
    if series_by_category.is_empty() {
        return None;
    }
    Some(Value::Object(
        series_by_category
            .into_iter()
            .filter_map(|(category, series)| {
                if full {
                    append_points(output, "vo2max", Some(category), &series);
                }
                Some((category.into(), comparison(&series)?))
            })
            .collect(),
    ))
}

fn append_points(output: &mut Vec<Value>, metric: &str, category: Option<&str>, series: &Series) {
    output.extend(series.iter().map(|(&date, &value)| {
        let mut row = point(date, value);
        row["metric"] = json!(metric);
        if let Some(category) = category {
            row["category"] = json!(category);
        }
        row
    }));
}

#[derive(Default)]
struct ActivityDay {
    count: usize,
    duration: Sum,
    distance: Sum,
}
#[derive(Default)]
struct Sum {
    total: f64,
    observed: usize,
}
impl Sum {
    fn add(&mut self, value: &Value) {
        if let Some(number) = nonnegative(value) {
            self.total += number;
            self.observed += 1;
        }
    }
}

fn activity_stats(
    metric: &str,
    days: &BTreeMap<NaiveDate, ActivityDay>,
) -> (Option<Value>, Series) {
    if metric == "activity_count" {
        let series = days
            .iter()
            .map(|(&date, val)| (date, val.count as f64))
            .collect();
        return (
            Some(
                json!({"coverageDays":days.len(),"total":days.values().map(|v|v.count).sum::<usize>(),
                            "activeDays":days.values().filter(|v| v.count > 0).count()}),
            ),
            series,
        );
    }
    let mut series = Series::new();
    let mut matched = 0;
    let mut observed = 0;
    for (&date, day) in days {
        matched += day.count;
        let value = if metric == "activity_duration" {
            &day.duration
        } else {
            &day.distance
        };
        if day.count == 0 || value.observed > 0 {
            observed += value.observed;
            series.insert(date, value.total);
        }
    }
    if matched > 0 && observed == 0 {
        return (None, Series::new());
    }
    let result = json!({"coverageDays":series.len(),"total":series.values().sum::<f64>(),
                        "activitiesWithValue":observed,"matchedActivities":matched});
    (Some(result), series)
}
