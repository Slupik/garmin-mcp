use super::{date_schema, fields, trends::METRICS};
use serde_json::{Value, json};

const GARMIN_SWAGGER: &str =
    "https://developer.garmin.com/gc-developer-program/personal/swagger-docs/";

pub fn output(name: &str) -> Value {
    json!({
        "type":"object", "required":["status"], "additionalProperties":false,
        "properties":{
            "status":{"type":"string","enum":["ok","partial","no_data"]},
            "data":object(data_fields(name)),
            "missing":{"type":"array","minItems":1,"items":{
                "type":"object","required":["component","reason"],"properties":{
                    "component":string(),"reason":{"type":"string","enum":["upstream_204","empty","error"]},
                    "code":string(),"message":string(),"retryAfterSeconds":integer()
                }
            }},
            "nextCursor":{"type":"string","description":"Resume at the next record of the same selection."}
        },
        "allOf":[
            {"if":{"properties":{"status":{"const":"no_data"}}},
             "then":{"not":{"required":["data"]}},"else":{"required":["data"]}},
            {"if":{"properties":{"status":{"const":"partial"}}},"then":{"required":["missing"]}}
        ]
    })
}

fn data_fields(name: &str) -> Value {
    match name {
        "garmin_day" => fields(&[
            json!({
                "date":date_schema(),
                "lastSyncAt":described(instant(), "When Garmin last synchronized the daily summary."),
                "wellnessThrough":described(instant(), "End of the wellness coverage Garmin reports for this day. Individual measurements can end earlier."),
                "inProgress":described(json!({"type":"boolean"}), "True for the current date in the configured server timezone. Today's measurements may be incomplete."),
                "caloriesBurnedKcal":described(number(), "Total energy expenditure in kcal, including active and resting calories."),
                "activeCaloriesKcal":described(number(), "Active energy expenditure in kcal."),
                "restingCaloriesKcal":described(number(), "Garmin's basal metabolic rate energy expenditure in kcal."),
                "intensityMinutes":described(number(), "Intensity minutes credited for this day. Each vigorous minute counts twice."),
                "intensityMinutesGoal":described(number(), "Garmin's weekly target in credited intensity minutes.")
            }),
            numeric_fields(&[
                "steps",
                "stepsGoal",
                "distanceM",
                "restingHrBpm",
                "stressAvg",
                "bodyBatteryLatest",
                "bodyBatteryEnd",
                "hydrationMl",
                "hydrationGoalMl",
                "recordedActivityCount",
                "wellnessActivityCount",
            ]),
        ]),
        "garmin_recovery" => fields(&[
            json!({"date":date_schema(),"hrvStatus":string(),
                "overnightSpO2Pct":described(number(),
                    "Garmin's average SpO₂ during the main sleep session, in percent. Missing values are reported as component spo2. For Pulse Ox readings use garmin_wellness_detail with dataset spo2."),
                "sleep":object(fields(&[
                numeric_fields(&["durationSec","score","deepSec","lightSec","remSec","awakeSec","unmeasurableSec","napDurationSec",
                    "awakeCount","avgHeartRateBpm","avgStress","avgRespirationPerMin","lowestRespirationPerMin","highestRespirationPerMin"]),
                json!({"start":instant(),"end":instant(),"startLocal":string(),"endLocal":string(),
                       "subScores":described(json!({"type":"object","additionalProperties":
                           object(json!({"qualifier":string(),"value":number()}))}),
                           "Garmin sleep score components other than the overall score, such as restlessness, stress, awakeCount, totalDuration and stage percentages. qualifier is Garmin's rating code, such as EXCELLENT, GOOD, FAIR or POOR; value is present when Garmin scores the component."),
                       "naps":list(raw("DailyNapDTO", "Nap timing and feedback. napTimeSec is in seconds.")),
                       "sleepNeed":sleep_need(),"nextSleepNeed":sleep_need(),
                       "feedback":string(),"insight":string(),"personalizedInsight":string()})
            ]))}),
            numeric_fields(&[
                "overnightHrvMs",
                "restingHrBpm",
                "bodyBatteryCharged",
                "bodyBatteryDuringSleep",
                "bodyBatteryAtWake",
            ]),
        ]),
        "garmin_trends" => {
            let stats = Value::Object(
                METRICS
                    .iter()
                    .map(|name| ((*name).into(), metric_stats(name)))
                    .collect(),
            );
            let series_units = METRICS
                .iter()
                .map(|metric| format!("{metric} ({})", trend_unit(metric)))
                .collect::<Vec<_>>()
                .join(", ");
            json!({"range":range(),"stats":object(stats),"includesInProgressDay":{"type":"boolean"},
            "series":list(json!({"type":"object","required":["metric","date","value"],"properties":{
                "metric":{"enum":METRICS},"date":date_schema(),"category":string(),
                "value":described(number(), format!("Daily value by metric. {series_units}."))
            }}))})
        }
        "garmin_wellness_detail" => json!({
            "dataset":{"enum":super::wellness::DATASETS},"range":range(),
            "timeRange":object(json!({"startTime":instant(),"endTime":instant()})),
            "coverage":object(json!({"sampleCount":integer(),"firstSampleAt":instant(),"lastSampleAt":instant()})),
            "records":list(raw("wellness dataset record",
                "Fields depend on dataset. Calories use kcal, heart rate uses bpm, HRV uses milliseconds, SpO₂ uses percent, and hydration uses mL. Weigh-ins use kg and weight goals use grams. SpO₂ sample rows use the matching descriptor list to identify columns.")),
            "columns":{"type":"array","items":string()},
            "samples":list(json!({"type":"array","minItems":2,"maxItems":2,"prefixItems":[instant(),integer()]})),
            "abnormalSamples":list(json!({"type":"array","minItems":2,"prefixItems":[instant(),integer()]}))
        }),
        "garmin_nutrition" => {
            let macros = numeric_fields(&["kcal", "proteinG", "carbsG", "fatG"]);
            json!({"range":range(),"mealId":id(),
                "days":list(object(json!({"date":date_schema(),"intake":object(macros.clone()),"goals":object(macros),"meal":string()}))),
                "goalDays":{"type":"object","additionalProperties":comparison("atOrAbove")},
                "foodEntries":list(object(json!({"date":date_schema(),"id":id(),"mealId":id(),"foodId":id(),
                    "name":string(),"brand":string(),"meal":string(),"servings":number(),"loggedAt":instant(),
                    "nutrientsPerServing":raw("NutritionContentDTO",
                        "Per-serving calories are in kcal. Macros and fibre use grams, sodium uses milligrams, and vitamin units vary by nutrient.")
                })))
            })
        }
        "garmin_activities" => json!({"activities":list(activity())}),
        "garmin_activity" => fields(&[
            activity()["properties"].clone(),
            json!({"workouts":list(object(json!({"name":string(),"steps":list(object(json!({
                "index":integer(),"name":string(),"type":string(),"exercise":string(),"durationSec":number(),
                "details":raw("WorkoutStepDTO",
                    "Interpret durationValue with durationType: seconds for TIME, metres for DISTANCE, repetitions for REPS. Target values depend on targetType.")
            })))})))}),
        ]),
        "garmin_strength_sets" => json!({"activityId":id(),
            "totals":object(numeric_fields(&["workSets","restSets","reps","maxWeightKg","volumeKg"])),
            "sets":list(object(fields(&[
                json!({"index":integer(),"type":{"enum":["work","rest","unknown"]},"start":instant(),
                       "category":string(),"exercise":string()}),
                numeric_fields(&["durationSec","reps","weightKg","avgHrBpm","maxHrBpm"])
            ])))
        }),
        "garmin_reference" => json!({
            "section":{"enum":super::reference::SECTIONS},"date":date_schema(),
            "profile":object(json!({"displayName":string(),"preferredLocale":string(),"timeZone":string(),
                "measurementSystem":string(),"firstDayOfWeek":{},"wheelchairModeEnabled":{"type":"boolean"}})),
            "heartRateZones":list(object(fields(&[
                json!({"sport":string(),"trainingMethod":string(),"restingHrAutoUpdateUsed":{"type":"boolean"}}),
                numeric_fields(&["restingHeartRateUsed","maxHeartRateUsed","lactateThresholdHeartRateUsed",
                    "zone1Floor","zone2Floor","zone3Floor","zone4Floor","zone5Floor"])
            ]))),
            "activityTypes":list(object(json!({"key":string(),"parent":string()}))),
            "fitnessAgeYears":number(),"chronologicalAgeYears":number(),"achievableFitnessAgeYears":number(),
            "previousFitnessAgeYears":number(),"invalidReason":string(),
            "components":raw("FitnessAgeComponent records", "Current and target values by Fitness Age factor. The unit depends on the factor."),
            "summary":raw("MenstrualCycleSummaryDTO", "Current phase, cycle dates and predictions."),
            "dayView":raw("DetailedMenstrualCycleDayDTO", "Daily log, cycle summary and pregnancy weight goals when present.")
        }),
        _ => unreachable!("catalog output schema"),
    }
}

fn activity() -> Value {
    object(fields(&[
        json!({"activityId":id(),"name":string(),"type":string(),"startLocal":string(),"start":instant(),
            "details":raw("SummarizedActivityDTO or ActivitySummaryDTO",
                "Distance and elevation are in metres, duration in seconds, speed in m/s, and heart rate in bpm. ActivitySummaryDTO groups these metrics under summaryDTO.")}),
        numeric_fields(&[
            "distanceM",
            "durationSec",
            "elapsedDurationSec",
            "movingDurationSec",
            "elevationGainM",
            "caloriesKcal",
            "avgHrBpm",
            "maxHrBpm",
            "avgPowerW",
            "steps",
        ]),
    ]))
}

fn metric_stats(metric: &str) -> Value {
    let unit = trend_unit(metric);
    let measurement = || described(number(), format!("Measured in {unit}."));
    let per_day = || described(number(), format!("Measured in {unit} per observed day."));
    let point = || object(json!({"date":date_schema(),"value":measurement()}));
    let comparison_fields = || json!({"first":point(),"latest":point(),"change":measurement()});
    let coverage = || json!({"coverageDays":described(integer(), "Number of days with a value.")});
    let goal_days = || {
        described(
            comparison("met"),
            "Counts days with a value and a positive daily goal.",
        )
    };
    let parts = match metric {
        "steps" => json!({"total":measurement(),"avgPerDay":per_day(),"goalDays":goal_days()}),
        "hydration" => json!({"avgPerDay":per_day(),"goalDays":goal_days()}),
        "calories_burned" | "active_calories" => json!({
            "total":described(number(), "Sum in kcal across days with a value."),
            "avgPerDay":per_day()
        }),
        "intensity_minutes" => {
            json!({
                "total":described(number(), "Credited minutes. Each vigorous minute counts twice."),
                "moderateTotal":described(number(), "Unweighted minutes of moderate intensity."),
                "vigorousTotal":described(number(), "Unweighted minutes of vigorous intensity."),
                "goalWeeks":described(comparison("met"), "Counts completed weeks with seven days of data and a positive weekly goal.")
            })
        }
        "activity_count" => json!({"total":described(integer(), "Number of matching activities."),
            "activeDays":described(integer(), "Number of days with at least one match.")}),
        "activity_duration" | "activity_distance" => {
            json!({"total":measurement(),
                "activitiesWithValue":described(integer(), "Number of activities contributing to the total."),
                "matchedActivities":described(integer(), "Number of activities matching the filters.")})
        }
        "stress" => json!({"avg":measurement(),"highestDay":point()}),
        "body_battery_end" => json!({"avg":described(number(),
            "Mean end-of-day Body Battery in points. For completed days without an end-of-day value, uses Garmin's latest reading for that day.")}),
        "resting_hr" | "overnight_hrv" => json!({"median":measurement(),"latest":point()}),
        "weight" => comparison_fields(),
        "vo2max" => {
            return json!({"type":"object","additionalProperties":
            object(fields(&[coverage(),comparison_fields()]))});
        }
        _ => json!({"avg":measurement()}),
    };
    object(fields(&[coverage(), parts]))
}

fn trend_unit(metric: &str) -> &'static str {
    match metric {
        "steps" => "steps",
        "hydration" => "mL",
        "calories_burned" | "active_calories" => "kcal",
        "intensity_minutes" => "credited minutes",
        "activity_count" => "activities",
        "activity_duration" | "sleep_duration" => "seconds",
        "activity_distance" => "metres",
        "stress" | "body_battery_end" | "sleep_score" => "points",
        "resting_hr" => "bpm",
        "overnight_hrv" => "milliseconds",
        "sleep_spo2" => "percent",
        "sleep_respiration" => "breaths/min",
        "weight" => "kg",
        "vo2max" => "mL/kg/min",
        _ => unreachable!("catalog trend metric"),
    }
}

fn described(mut schema: Value, description: impl Into<String>) -> Value {
    schema["description"] = json!(description.into());
    schema
}

fn comparison(success: &str) -> Value {
    let mut schema = object(json!({"compared":integer()}));
    schema["properties"][success] = integer();
    schema["required"] = json!(["compared", success]);
    schema
}

fn numeric_fields(names: &[&str]) -> Value {
    Value::Object(
        names
            .iter()
            .map(|name| ((*name).into(), number()))
            .collect(),
    )
}

fn range() -> Value {
    json!({"type":"object","required":["startDate","endDate"],"properties":super::range_fields()})
}

fn sleep_need() -> Value {
    raw(
        "SleepNeedDTO",
        "baseline and actual are the baseline and recommended sleep need. Adjustment fields contain Garmin codes.",
    )
}

fn raw(garmin_type: &str, description: &str) -> Value {
    described(
        json!({"type":"object"}),
        format!("Garmin {garmin_type}. {description} Garmin field reference {GARMIN_SWAGGER}"),
    )
}

fn id() -> Value {
    json!({"type":"string","pattern":"^[0-9]+$"})
}

fn instant() -> Value {
    json!({"type":"string","format":"date-time"})
}

fn string() -> Value {
    json!({"type":"string"})
}
fn integer() -> Value {
    json!({"type":"integer"})
}
fn number() -> Value {
    json!({"type":"number"})
}
fn list(items: Value) -> Value {
    json!({"type":"array","items":items})
}
fn object(properties: Value) -> Value {
    json!({"type":"object","properties":properties})
}
