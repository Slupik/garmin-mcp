use super::{date_schema, fields, trends::METRICS};
use serde_json::{Value, json};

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
            json!({"date":date_schema()}),
            numeric_fields(&[
                "steps",
                "stepsGoal",
                "intensityMinutes",
                "intensityMinutesGoal",
                "distanceM",
                "caloriesBurnedKcal",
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
            json!({"date":date_schema(),"hrvStatus":string(),"sleep":object(fields(&[
                numeric_fields(&["durationSec","score","deepSec","lightSec","remSec","awakeSec","unmeasurableSec","napDurationSec"]),
                json!({"start":instant(),"end":instant(),"startLocal":string(),"endLocal":string(),
                       "naps":list(raw("DailyNapDTO")),"sleepNeed":raw("SleepNeedDTO"),"nextSleepNeed":raw("SleepNeedDTO"),
                       "feedback":string(),"insight":string(),"personalizedInsight":string()})
            ]))}),
            numeric_fields(&[
                "overnightHrvMs",
                "restingHrBpm",
                "overnightSpO2Pct",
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
            json!({"range":range(),"stats":object(stats),"includesInProgressDay":{"type":"boolean"},
            "series":list(json!({"type":"object","required":["metric","date","value"],"properties":{
                "metric":{"enum":METRICS},"date":date_schema(),"value":number(),"category":string()
            }}))})
        }
        "garmin_wellness_detail" => json!({
            "dataset":{"enum":super::wellness::DATASETS},"range":range(),
            "records":list(raw("the selected wellness dataset")),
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
                    "nutrientsPerServing":raw("NutritionContentDTO")
                })))
            })
        }
        "garmin_activities" => json!({"activities":list(activity())}),
        "garmin_activity" => fields(&[
            activity()["properties"].clone(),
            json!({"workouts":list(object(json!({"name":string(),"steps":list(object(json!({
                "index":integer(),"name":string(),"type":string(),"exercise":string(),"durationSec":number(),
                "details":raw("WorkoutStepDTO")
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
            "previousFitnessAgeYears":number(),"invalidReason":string(),"components":raw("FitnessAgeComponent"),
            "summary":raw("MenstrualCycleSummaryDTO"),"dayView":raw("DetailedMenstrualCycleDayDTO")
        }),
        _ => unreachable!("catalog output schema"),
    }
}

fn activity() -> Value {
    object(fields(&[
        json!({"activityId":id(),"name":string(),"type":string(),"startLocal":string(),"start":instant(),
            "details":raw("SummarizedActivityDTO or ActivitySummaryDTO")}),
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
    let point = || object(json!({"date":date_schema(),"value":number()}));
    let comparison_fields = || json!({"first":point(),"latest":point(),"change":number()});
    let coverage = || json!({"coverageDays":integer()});
    let parts = match metric {
        "steps" => json!({"total":number(),"avgPerDay":number(),"goalDays":comparison("met")}),
        "hydration" => json!({"avgPerDay":number(),"goalDays":comparison("met")}),
        "calories_burned" => json!({"avgPerDay":number()}),
        "active_calories" => numeric_fields(&["total", "avgPerDay"]),
        "intensity_minutes" => {
            json!({"total":number(),"moderateTotal":number(),"vigorousTotal":number(),
            "goalWeeks":comparison("met")})
        }
        "activity_count" => json!({"total":integer(),"activeDays":integer()}),
        "activity_duration" | "activity_distance" => {
            json!({"total":number(),"activitiesWithValue":integer(),
            "matchedActivities":integer()})
        }
        "stress" => json!({"avg":number(),"highestDay":point()}),
        "body_battery_end" => json!({"avg":{"type":"number","description":
            "Mean end-of-day Body Battery. For completed days without an end-of-day value, uses Garmin's latest reading for that day."}}),
        "resting_hr" | "overnight_hrv" => json!({"median":number(),"latest":point()}),
        "weight" => comparison_fields(),
        "vo2max" => {
            return json!({"type":"object","additionalProperties":
            object(fields(&[coverage(),comparison_fields()]))});
        }
        _ => json!({"avg":number()}),
    };
    object(fields(&[coverage(), parts]))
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

fn raw(garmin_type: &str) -> Value {
    json!({"type":"object","description":format!("Garmin {garmin_type} record. Raw fields keep Garmin units as documented in api/openapi.json.")})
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
