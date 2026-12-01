use super::{Request, Tools, daily::nonnegative, take_fields};
use crate::result::{Failure, Missing, Result, finish, normalize, present, utc_timestamp};
use chrono::NaiveDate;
use serde_json::{Value, json};

const NUTRIENTS: &[(&str, &str, &str)] = &[
    ("calories", "adjustedCalories", "kcal"),
    ("protein", "adjustedProtein", "proteinG"),
    ("carbs", "adjustedCarbs", "carbsG"),
    ("fat", "adjustedFat", "fatG"),
];

impl Tools {
    pub async fn nutrition(&self, request: &Request<'_>) -> Result<Value> {
        let (start, end) = request.dates.closed();
        let meal_id = request.args["mealId"]
            .as_str()
            .map(|value| {
                value
                    .parse::<i64>()
                    .ok()
                    .filter(|value| *value > 0)
                    .map(|id| id.to_string())
                    .ok_or_else(|| {
                        Failure::invalid("mealId must be a positive decimal integer string.")
                    })
            })
            .transpose()?;
        if meal_id.is_some() && start != end {
            return Err(Failure::invalid("mealId requires a single day."));
        }
        let mut query = vec![
            ("includeGoals", "true".into()),
            ("includeNutrition", "true".into()),
            ("includeMedia", "false".into()),
        ];
        if let Some(id) = &meal_id {
            query.push(("mealId", id.clone()));
        }
        let mut days = Vec::new();
        let mut food = Vec::new();
        let mut missing = Vec::new();
        for date in request.dates.each() {
            let path = format!("/nutrition-service/food/logs/{date}");
            match self.garmin.json(&path, &query, date == request.today).await {
                Err(reason) => missing.push((date, reason)),
                Ok(response) => {
                    let before = food.len();
                    let day =
                        nutrition_day(date, response, meal_id.as_deref(), request.full, &mut food);
                    if let Some(day) = day {
                        days.push(day);
                    } else if food.len() == before {
                        missing.push((date, Missing::Empty));
                    }
                }
            }
        }
        let labels: Vec<_> = missing
            .iter()
            .map(|(date, _)| {
                if start == end {
                    "nutrition".to_owned()
                } else {
                    format!("nutrition/{date}")
                }
            })
            .collect();
        let missing: Vec<_> = labels
            .iter()
            .zip(missing)
            .map(|(name, (_, reason))| (name.as_str(), reason))
            .collect();
        if days.is_empty() && food.is_empty() {
            return finish(None, missing, None);
        }

        let mut data = json!({});
        if let Some(id) = meal_id {
            data["mealId"] = json!(id);
        }
        if start != end {
            data["range"] = request.dates.json();
            if request.offset == 0 {
                let goals = goal_days(&days);
                if present(&goals) {
                    data["goalDays"] = goals;
                }
            }
        }
        if request.full {
            if request.offset == 0 && !days.is_empty() {
                data["days"] = json!(days);
            }
            return request.list(data, "foodEntries", food, missing);
        }
        request.list(data, "days", days, missing)
    }
}

fn nutrition_day(
    date: NaiveDate,
    response: Value,
    meal_filter: Option<&str>,
    full: bool,
    output: &mut Vec<Value>,
) -> Option<Value> {
    let date = date.to_string();
    let mut response = normalize(response);
    let meals = response["mealDetails"]
        .as_array_mut()
        .map(std::mem::take)
        .unwrap_or_default();
    let mut scoped = None;
    for meal in meals {
        let id = meal["meal"]["mealId"].as_str();
        if meal_filter.is_some() && id != meal_filter {
            continue;
        }
        if full && let Some(entries) = meal["loggedFoods"].as_array() {
            output.extend(
                entries
                    .iter()
                    .filter(|entry| present(entry))
                    .map(|entry| food_entry(entry, &meal["meal"], &date)),
            );
        }
        if meal_filter.is_some() {
            scoped = Some(meal);
            break;
        }
    }

    let (intake, goals, meal) = if let Some(meal) = scoped.as_ref() {
        (
            &meal["mealNutritionContent"],
            &meal["mealNutritionGoals"],
            &meal["meal"],
        )
    } else if meal_filter.is_some() {
        return None;
    } else {
        (
            &response["dailyNutritionContent"],
            &response["dailyNutritionGoals"],
            &Value::Null,
        )
    };
    let intake = nutrients(intake, false);
    let goals = nutrients(goals, true);
    if !present(&intake) && !present(&goals) {
        return None;
    }
    let mut day = json!({"date":date});
    if present(&intake) {
        day["intake"] = intake;
    }
    if present(&goals) {
        day["goals"] = goals;
    }
    if let Some(name) = meal["mealName"].as_str() {
        day["meal"] = json!(name);
    }
    Some(day)
}

fn nutrients(source: &Value, goals: bool) -> Value {
    Value::Object(
        NUTRIENTS
            .iter()
            .filter_map(|(name, adjusted, label)| {
                let value = goals
                    .then(|| {
                        source
                            .get(adjusted)
                            .filter(|v| nonnegative(v).is_some_and(|n| n > 0.0))
                    })
                    .flatten()
                    .or_else(|| source.get(name))?;
                nonnegative(value)?;
                Some(((*label).into(), value.clone()))
            })
            .collect(),
    )
}

fn goal_days(days: &[Value]) -> Value {
    let mut goals = json!({});
    for &(_, _, name) in NUTRIENTS {
        let (compared, at_or_above) = days
            .iter()
            .filter_map(|day| {
                let goal = day["goals"][name].as_f64().filter(|goal| *goal > 0.0)?;
                Some(day["intake"][name].as_f64()? >= goal)
            })
            .fold((0, 0), |(count, met), passed| {
                (count + 1, met + u32::from(passed))
            });
        if compared > 0 {
            goals[name] = json!({"atOrAbove":at_or_above,"compared":compared});
        }
    }
    goals
}

fn food_entry(entry: &Value, meal: &Value, date: &str) -> Value {
    let mut result = take_fields(
        entry,
        &[
            ("id", "id"),
            ("logId", "logId"),
            ("servingQty", "servings"),
            ("mealTime", "mealTimeLocal"),
            ("mealDateTimeWithOffset", "mealTime"),
            ("logTimestamp", "loggedAt"),
            ("type", "type"),
            ("logCategory", "logCategory"),
            ("customMealId", "customMealId"),
        ],
    );
    if let Some(timestamp) = result["loggedAt"].as_str().and_then(utc_timestamp) {
        result["loggedAt"] = json!(timestamp);
    }
    result["date"] = json!(date);
    if let Some(id) = entry.get("mealId").or_else(|| meal.get("mealId")) {
        result["mealId"] = id.clone();
    }
    if let Some(name) = meal["mealName"].as_str() {
        result["meal"] = json!(name);
    }
    let metadata = take_fields(
        &entry["foodMetaData"],
        &[
            ("foodId", "foodId"),
            ("foodName", "name"),
            ("brandName", "brand"),
        ],
    );
    result
        .as_object_mut()
        .unwrap()
        .extend(metadata.as_object().unwrap().clone());
    if let Some(values) = entry
        .get("nutritionContent")
        .filter(|values| present(values))
    {
        result["nutrientsPerServing"] = values.clone();
    }
    result
}
