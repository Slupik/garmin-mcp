# Garmin MCP contract

The tools, arguments and results that the `garmin-mcp` server provides. Changes to tool behaviour update this document and the offline tests.

## Tools

Arguments are optional unless marked **required**. Each description says when to use the tool and is suitable for the tool catalog.

| Tool | When to use it | Arguments | Result data |
|---|---|---|---|
| `garmin_day` | Get a quick picture of one day and see how recent Garmin's data is. | `date`, `refresh` | `date`, `inProgress`, `lastSyncAt`, `wellnessThrough`, steps and goal, daily intensity minutes and the weekly intensity-minutes goal, distance, total, active and resting calories burned, resting HR, stress, latest or end-of-day Body Battery, hydration and goal, plus recorded and wellness activity counts. |
| `garmin_recovery` | Review last night's sleep and the Garmin measurements that give it context. | `date` defaults to today, `detail` | Sleep duration, score and stages, awakenings, average heart rate, stress and respiration during sleep, HRV and Garmin's HRV status, resting HR, overnight SpO₂ if available, and Body Battery context. `full` adds sleep timing, the respiration range, sleep score components, naps, sleep need and Garmin feedback. Garmin's Personal API gives sleep as a nightly summary without a stage timeline; use `garmin_wellness_detail` for overnight readings such as heart rate, HRV, stress and SpO₂. |
| `garmin_trends` | Compare selected measurements over a week, month, or custom period. | `metrics` **required** (1–6 distinct values), `startDate`, `endDate`, `sports`, `activityType`, `activitySubType`, `detail`, paging | `range` and `stats` with the fields defined for each metric below. `full` adds paged daily values. |
| `garmin_wellness_detail` | Inspect an individual wellness dataset, individual weigh-ins, or all-day samples. | `dataset` **required**, `date` or `startDate` and `endDate`, `detail`, paging. `chunks` (positive integer) applies only to Body Battery reports. | `dataset`, `range`, and dated records with Garmin's documented details. `full` adds available samples or nested events. |
| `garmin_nutrition` | Compare logged intake with Garmin goals or inspect meals and food entries. | `date` or `startDate` and `endDate`, `mealId` (decimal string, single day only), `detail`, paging | Daily calories and macros alongside Garmin targets, plus `goalDays` by nutrient for ranges. `full` adds paged food entries with meal, servings, and available nutrients. A meal filter returns a meal-scoped comparison where Garmin supplies meal totals and goals. |
| `garmin_activities` | Find workouts by date, sport, text, distance, or any of Garmin's documented search filters. | `startDate`, `endDate`, `filters` (below), `detail`, paging | Matching activities in the requested order, with exact IDs, name, local start, type and key measures. `full` adds available search details, including Garmin's exercise-set summaries. |
| `garmin_activity` | Inspect one activity or the structured workout followed during it. | `activityId` **required**, `view` = `overview` (default) or `workout`, `detail`, paging | `activityId` and activity metrics, or linked workout names and steps. For workout view, `full` adds step targets, durations, and repeat structure when available. |
| `garmin_strength_sets` | Read the work and rest sets recorded by the watch, with HR per set. | `activityId` **required**, paging | `activityId`, session totals and ordered sets. Each set has an index, type, start, duration, available exercise category and name, reps, weight, and average and maximum HR when available. |
| `garmin_reference` | Look up account settings, HR zones, Fitness Age, cycle data, or valid activity type keys. | `section` **required** = `profile`, `heart_rate_zones`, `fitness_age`, `menstrual_cycle`, or `activity_types`. `date` applies to Fitness Age and cycle data. `detail`, paging. Section options below. | `section` and the selected data. Profile settings and zone definitions are passed through as typed records. Activity types include parent/child keys and can be paged. `full` adds Fitness Age components or the cycle day view, depending on section. |

- `garmin_day` sets `inProgress` to `true` for the current date in the configured server timezone. Measurements for that day may be incomplete. `caloriesBurnedKcal` is Garmin's total expenditure, including active and resting calories. `activeCaloriesKcal` and `restingCaloriesKcal` use Garmin's active and basal metabolic rate values. Each field is returned when Garmin supplies a valid value.
- `lastSyncAt` is the sync timestamp Garmin reports for the daily summary. `wellnessThrough` is the end of reported wellness coverage. An individual metric can end earlier. Both use RFC 3339. After syncing the watch, pass `refresh: true` to fetch the day again and update the cache.
- Wellness datasets are `daily_summary` (Garmin single-day summary), `daily_summaries` (Garmin V2 range, including respiration and jet lag when present), `steps`, `stress`, `hydration`, `body_battery`, `heart_rate`, `spo2`, `wellness_activities`, `sleep`, `hrv`, `weight`, `weight_goals`. `heart_rate` with `detail: "full"` returns the all-day readings at Garmin's available resolution. Detailed `weight` returns every reading, with body composition when available. Raw weigh-ins use kilograms and weight goals use grams. The sleep and HRV views use Garmin's detailed single-day operations for full single-day records and their summary operations for ranges.
- For a heart-rate window, pass `startTime` and `endTime` as RFC 3339 timestamps with offsets, for example `2026-12-02T20:30:00+01:00` and `2026-12-03T00:15:00+01:00`. Both ends are inclusive. The timestamps replace date arguments and can span up to 31 Garmin local dates. The response includes the requested `timeRange` and `coverage` with the count and first and last time of ordinary readings across all pages. Samples stay at Garmin's original resolution. Pass `refresh: true` on a new query to fetch readings again after a sync.
- Recovery reports overnight SpO₂ from Garmin’s main sleep record. If the record has no valid average, `missing` includes `{"component":"spo2","reason":"empty"}`. If Garmin returns HTTP 204 or an error for the sleep record, the same reason applies to both `sleep` and `spo2`. For separate Pulse Ox readings, use the `spo2` wellness dataset.
- Nutrition `goalDays` reports `{atOrAbove, compared}` for calories and each macro. A day enters the denominator only when Garmin supplies a logged total and a positive target for that nutrient.
- Section options are `generateDefaults` for `heart_rate_zones`, `fullHistoryScan` for `fitness_age`, and `todayDate`, `reducedResponse`, `includeBabyMovement` and `includeAnalysis` for the full `menstrual_cycle` view. Baby-movement data is opt-in. Cycle data is fetched when the caller selects that section.

### Trend aggregations

| Metric | Daily value and unit | Summary fields |
|---|---|---|
| `steps` | Garmin daily step count | `total`, `avgPerDay`, `goalDays` |
| `hydration` | Logged daily intake, mL | `avgPerDay`, `goalDays` |
| `calories_burned` | Garmin's estimated daily total expenditure, kcal | `total`, `avgPerDay` |
| `active_calories` | Garmin's estimated daily activity expenditure, kcal | `total`, `avgPerDay` |
| `intensity_minutes` | Garmin goal credit, in minutes. One minute of moderate intensity earns one minute of credit and one minute of vigorous intensity earns two. | `total` (credited minutes), `moderateTotal`, `vigorousTotal` (unweighted minutes), `goalWeeks` when comparable |
| `activity_count` | Number of matching recorded activities by local start date | `total`, `activeDays` (dates with at least one match) |
| `activity_duration` | Sum of available timer times for matching activities, seconds | `total`, `activitiesWithValue`, `matchedActivities` |
| `activity_distance` | Sum of available distances for matching activities, metres | `total`, `activitiesWithValue`, `matchedActivities` |
| `stress` | Garmin's daily average stress score | `avg`, `highestDay` (highest daily average, most recent date on a tie) |
| `body_battery_end` | Garmin's end-of-day Body Battery, points. For a completed day without this field, use Garmin's latest reading for that day. | `avg` |
| `resting_hr` | Garmin's daily resting heart rate, bpm | `median`, `latest` |
| `sleep_duration` | Seconds asleep in the main sleep session | `avg` |
| `sleep_score` | Garmin's overall score for the main sleep session, points | `avg` |
| `overnight_hrv` | Garmin's mean HRV for that night, ms | `median`, `latest` |
| `sleep_spo2` | Garmin's average SpO₂ during the main sleep session, percent | `avg` |
| `sleep_respiration` | Garmin's average respiration during the main sleep session, breaths/min | `avg` |
| `weight` | Latest weigh-in on each local date, kg | `first`, `latest`, `change` |
| `vo2max` | Garmin daily VO₂ max estimate, mL/kg/min, per Garmin category (including `generic` when supplied) | `first`, `latest`, `change`, separately by category |

- Each summary includes `coverageDays`, the number of dates with a valid daily value. Calorie totals sum values over those dates. Averages give equal weight to observed dates and divide by `coverageDays`. Medians use those same dates. `first`, `latest`, and `highestDay` are `{date, value}`. `change` is the latest value minus the first and requires two distinct dates. For weight and VO₂ max with a single observed date, the only comparison field is `latest`.
- `goalDays: {met, compared}` counts dates with both a daily value and a positive same-day goal. For intensity minutes use dates with both moderate and vigorous minutes and compute all three totals over those same dates. `goalWeeks: {met, compared}` counts completed Garmin calendar weeks fully inside the request, with daily credit for all seven dates and a positive Garmin goal known to apply to that week. In both fields, reaching or exceeding the target counts as `met`. Omit a goal comparison with zero eligible periods. [Garmin activity goals](https://support.garmin.com/en-AU/?faq=LbmCWXit2h5eY4ytvUUeT6), [Garmin intensity minutes](https://support.garmin.com/zh-HK/?faq=pNU9nnDzzGAHmEavp9rpY8)
- `sports` takes Garmin FIT sport keys and applies to `vo2max` only. `activityType` and `activitySubType` take the same Garmin activity keys as `garmin_activities` and apply to the three activity metrics only. Use all matching search pages and exclude multisport child activities to avoid double counting. After a successful search, dates with no matches have zero activity count, duration and distance. For dates with matches, sum the available duration or distance and omit the daily value when every matching record lacks that field. If matches exist but none have the requested field across the period, return the metric as missing. A failed search page fails the affected metrics. [Garmin Personal API Swagger](https://developer.garmin.com/gc-developer-program/personal/swagger-docs/)
- `detail: "full"` adds `data.series` rows as `{metric, date, value, category?}`, ordered by date, metric and category. `category` is present for VO₂ max. Return the summary for the whole selection on the first page. A range including today can include observations so far and reports `data.includesInProgressDay: true`.

### Activity filters

The `filters` object accepts the Garmin query names below. `startDate` and `endDate` are top-level arguments. `pageSize` and `cursor` handle Garmin's `limit` and `start`.

| Filters | Accepted values |
|---|---|
| `activityType`, `activitySubType` | Garmin activity keys from the `activity_types` section of `garmin_reference`. Use a parent key for `activityType` and a child key for `activitySubType`. If both are supplied, the child must belong to that parent. |
| `eventType`, `search`, `sortBy` | Strings. Default sort is `startLocal`. |
| `sortOrder`, `favorite`, `excludeChildren`, `decoDive` | `asc\|desc`, `-1\|0\|1`, boolean, boolean. Defaults are descending, any favorite status, and child activities excluded. Dives are unfiltered by decompression status by default. |
| `minDistance`, `maxDistance`, `minElevation`, `maxElevation` | Inclusive integers in metres. Elevation refers to total gain. |
| `minDuration`, `maxDuration`, `minElapsedDuration`, `maxElapsedDuration`, `minBottomTime`, `maxBottomTime` | Inclusive integers in seconds. |
| `lowerMaxDepth`, `upperMaxDepth`, `minAvgPower` | Inclusive integers. Dive depth is in centimetres and power is in watts. |
| `upperLatitude`, `lowerLatitude`, `leftLongitude`, `rightLongitude` | Decimal degrees. Supply all four to filter by a start-location bounding box. |
| `excludedActivitySubType`, `requiredField` | String arrays, sent as repeated Garmin query parameters. |

## Responses and limits

- Dates use inclusive `YYYY-MM-DD` on Garmin's local calendar. To resolve omitted dates, use the server timezone set by `GARMIN_TIMEZONE` (default `Europe/Warsaw`). Single-day tools default to today. Trends default to the last 30 completed days and accept up to 366 days. On trends, a start alone ends yesterday, and an end alone selects the 30 days ending on that date. Wellness and nutrition ranges require both bounds and accept up to 31 days per call. Activity search defaults to the latest page across history and accepts open date bounds.
- Every successful tool result has `status: "ok" | "partial" | "no_data"` and optional `data`, `missing`, and `nextCursor`. An all-empty result is `no_data` and omits `data`. Garmin HTTP 204 always appears as `reason: "upstream_204"` for the affected component. An empty successful upstream response uses `empty`. When several components are requested and some are available, return `partial` with a `missing` entry for each unavailable component. Failed components use `reason: "error"` and include `code` and an actionable `message`. If nothing is available and any component failed, return a call failure. Missing values are omitted. Measured zero is retained.
- IDs, including `activityId` and full-detail Garmin integer IDs, are decimal strings when numeric in Garmin. Timestamps are RFC 3339 when the source provides a UTC instant or offset. Garmin local-only timestamps use `startLocal` or another `Local`-suffixed field without inventing an offset. Normalized units appear in field names or the dataset schema. Normalized activity measurements and trend results use up to three decimal places. Trend calculations use the original precision. Raw fields keep Garmin units as documented in the tool schema.
- `detail` accepts `summary` (default) or `full` on tools that declare it. Paginated tools take `pageSize` and `cursor`, with default/max of 10/50 on lists and 100/500 on samples. `nextCursor` is opaque, tied to the same query, and omitted on the last page. Summary statistics and totals cover the full requested selection and appear on the first page. Cursors carry the resolved dates so paging across midnight keeps the same window. Pages reflect Garmin data at retrieval time.
- Aim for at most 2 KiB of compact JSON on default day, recovery, activity-search and trend calls. Bound each serialized data payload to 16 KiB, excluding the MCP envelope and any legacy text copy. Large collections, including nested samples, workout steps and food entries, end at record boundaries and return a cursor. An individually oversized record returns `response_too_large` with a smaller view to request when one exists.
- Call failures use MCP `isError: true` and `{code, message, retryAfterSeconds?}`. Stable codes include `invalid_argument`, `invalid_cursor`, `key_invalid`, `auth_failed`, `access_denied`, `activity_not_found`, `rate_limited`, `upstream_unavailable`, `response_too_large`, `fit_too_large`, and `fit_unreadable`. A 400/401/403 in key exchange returns `key_invalid` with the Garmin key setup link. Rate limits include a retry delay when Garmin supplies one. [Garmin Personal API key settings](https://connect.garmin.com/app/settings/personalApiToken)

## Strength semantics

Sets are ordered as recorded in the FIT file. Use FIT `start_time` and `duration` for each set. Resolve the first category through Garmin's FIT profile and use the matching `category_subtype` name when available. If only the category is known, return only the category. A FIT unknown or invalid category yields neither field. Use the arithmetic mean and maximum of valid HR readings in the interval `[start, end)`. Omit HR for windows with no valid samples. Session totals include work and rest set counts, known work reps, maximum known work weight, and the sum of reps × weight over work sets where both are recorded. Compute totals from FIT precision before rounding. ZIP extraction and FIT parsing run in memory. The disk cache can supply a previously validated FIT file. [Garmin FIT profile and protocol](https://developer.garmin.com/fit/protocol/)

## Disk cache

Persist successful Garmin GET JSON responses and validated, extracted FIT files in a private, configurable service cache directory. Scope entries to the Garmin host, credential and normalized request. Use a shorter TTL for requests that include today. On a miss or an unreadable cache entry, fetch from Garmin. Cache files use service-only permissions. ZIP archives and the exchanged JWT stay in memory.

JSON and FIT share a configurable maximum of 5 GB (5,000,000,000 bytes) and a configurable cleanup target of 4 GB (4,000,000,000 bytes). The cleanup target must be below the maximum. If a pending write would reach the maximum, evict expired entries first, then evict the least recently used entries in batches until the projected size including that write is at or below the cleanup target. Account for concurrent writes and their temporary files before admitting a new entry. If cleanup cannot make enough room, serve the response from memory.

## Examples

The examples show synthetic tool result bodies, before the MCP envelope.

`garmin_day({"date":"2026-11-30"})`

```json
{"status":"ok","data":{"date":"2026-11-30","inProgress":false,"steps":8421,"stepsGoal":10000,"intensityMinutes":34,"intensityMinutesGoal":150,"distanceM":6200,"caloriesBurnedKcal":2350,"activeCaloriesKcal":550,"restingCaloriesKcal":1800,"restingHrBpm":52,"stressAvg":24,"bodyBatteryEnd":35,"hydrationMl":1800,"hydrationGoalMl":2400,"recordedActivityCount":1,"wellnessActivityCount":2}}
```

`garmin_recovery({"date":"2026-11-30"})`

```json
{"status":"partial","data":{"date":"2026-11-30","sleep":{"durationSec":26520,"score":84,"deepSec":4800,"lightSec":15000,"remSec":6720},"restingHrBpm":52,"overnightSpO2Pct":96,"bodyBatteryCharged":54},"missing":[{"component":"hrv","reason":"upstream_204"}]}
```

`garmin_trends({"startDate":"2026-11-01","endDate":"2026-11-30","metrics":["steps","activity_count","activity_distance","vo2max"],"activityType":"running"})`

```json
{"status":"ok","data":{"range":{"startDate":"2026-11-01","endDate":"2026-11-30"},"stats":{"steps":{"coverageDays":28,"total":231000,"avgPerDay":8250,"goalDays":{"met":12,"compared":27}},"activity_count":{"coverageDays":30,"total":12,"activeDays":11},"activity_distance":{"coverageDays":29,"total":96200,"activitiesWithValue":11,"matchedActivities":12},"vo2max":{"generic":{"coverageDays":8,"first":{"date":"2026-11-02","value":47},"latest":{"date":"2026-11-29","value":49},"change":2}}}}}
```

`garmin_wellness_detail({"date":"2026-11-30","dataset":"heart_rate","detail":"full","pageSize":2})`

```json
{"status":"ok","data":{"dataset":"heart_rate","range":{"startDate":"2026-11-30","endDate":"2026-11-30"},"columns":["time","bpm"],"samples":[["2026-11-29T23:00:00Z",58],["2026-11-29T23:02:00Z",57]]},"nextCursor":"example-hr-cursor"}
```

`garmin_nutrition({"date":"2026-11-30"})`

```json
{"status":"ok","data":{"days":[{"date":"2026-11-30","intake":{"kcal":2130,"proteinG":121,"carbsG":240,"fatG":76},"goals":{"kcal":2200,"proteinG":130,"carbsG":250,"fatG":80}}]}}
```

`garmin_activities({"filters":{"activitySubType":"strength_training"},"pageSize":1})`

```json
{"status":"ok","data":{"activities":[{"activityId":"9007199254740993","name":"Lower body","type":"strength_training","startLocal":"2026-11-28T17:10:00","durationSec":2410}]},"nextCursor":"example-activity-cursor"}
```

`garmin_activity({"activityId":"9007199254740993","view":"workout"})`

```json
{"status":"ok","data":{"activityId":"9007199254740993","workouts":[{"name":"Lower body A","steps":[{"index":1,"type":"work","exercise":"barbell_back_squat"},{"index":2,"type":"rest","durationSec":90}]}]}}
```

`garmin_strength_sets({"activityId":"9007199254740993","pageSize":2})`

```json
{"status":"ok","data":{"activityId":"9007199254740993","totals":{"workSets":13,"restSets":13,"reps":95,"maxWeightKg":80,"volumeKg":3450},"sets":[{"index":1,"type":"work","start":"2026-11-28T16:12:10Z","durationSec":31.4,"category":"squat","exercise":"barbell_back_squat","reps":8,"weightKg":60,"avgHrBpm":118,"maxHrBpm":131},{"index":2,"type":"rest","start":"2026-11-28T16:12:42Z","durationSec":88.6,"avgHrBpm":110,"maxHrBpm":125}]},"nextCursor":"example-set-cursor"}
```

`garmin_reference({"section":"fitness_age","date":"2026-11-30"})`

```json
{"status":"ok","data":{"section":"fitness_age","date":"2026-11-30","fitnessAgeYears":35,"chronologicalAgeYears":39}}
```

Garmin 204 on a standalone HRV query

```json
{"status":"no_data","missing":[{"component":"hrv","reason":"upstream_204"}]}
```

## API coverage and transport

All 28 published Personal API GET operations are accounted for. The dedicated single-day and range summary, steps, hydration, stress, Body Battery, HR, SpO₂, wellness activity, sleep, HRV, weight and weight-goal operations are available through the wellness and trend tools. VO₂ max uses `/metrics-service/metrics/maxmet/daily/{startDate}/{endDate}`. Food logs, activity search, activity details, workouts, the activity type catalog, profiles, HR zones, Fitness Age and both cycle reads have explicit views. The original activity download feeds the strength-set tool. [Garmin Personal API Swagger](https://developer.garmin.com/gc-developer-program/personal/swagger-docs/)

Expose the same nine read-only tools over stateless Streamable HTTP at `/mcp` and stdio. The catalog advertises input and output schemas and `readOnlyHint: true` for every tool. Support `server/discover` with `2026-07-28` and the `initialize` handshake for `2025-11-25` and `2025-06-18`. Results use `structuredContent` with a compact JSON text representation for legacy clients. [MCP discovery](https://modelcontextprotocol.io/specification/2026-07-28/server/discover), [MCP tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
