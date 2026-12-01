use super::{Request, Tools, activity::activity_id};
use crate::{
    garmin::body,
    result::{Failure, Missing, Result, finish},
};
use chrono::{DateTime, SecondsFormat};
use fitparser::{
    FitDataRecord, Value as FitValue,
    de::{DecodeOption, FitObject, FitStreamProcessor},
    profile::{FieldDataType, MesgNum, field_types::ExerciseCategory, get_field_variant_as_string},
};
use serde_json::{Value, json};
use std::{
    io::{Cursor, Read},
    sync::Arc,
};
use tokio::sync::Semaphore;
use zip::unstable::read::ZipIterable;

const FIT_EPOCH: i64 = 631_065_600;
const MAX_HR_SAMPLES: usize = 1_000_000;
const MAX_SETS: usize = 25_000;
const MAX_ARCHIVE_ENTRIES: usize = 128;

pub struct FitLimits {
    pub zip: usize,
    pub extracted: usize,
}

impl FitLimits {
    pub const ZIP_CEILING: usize = 8 * 1024 * 1024;
    pub const EXTRACTED_CEILING: usize = 24 * 1024 * 1024;
}

pub struct StrengthReader {
    limits: FitLimits,
    lock: Arc<Semaphore>,
}

impl StrengthReader {
    pub fn new(limits: FitLimits) -> Self {
        Self {
            limits,
            lock: Arc::new(Semaphore::new(1)),
        }
    }
}

impl Tools {
    pub async fn strength(&self, request: &Request<'_>) -> Result<Value> {
        let id = activity_id(&request.args)?;
        let path = format!("/download-service/files/activity/{id}");
        let cache_key = self.garmin.cache_key(&path, &[], "fit");
        let reader = &self.strength_reader;
        let permit = Arc::new(
            reader
                .lock
                .clone()
                .acquire_owned()
                .await
                .expect("parse semaphore is never closed"),
        );
        let cache = self.garmin.cache_handle();
        let limit = reader.limits.extracted;
        let cached = {
            let (permit, cache, key) = (permit.clone(), cache.clone(), cache_key.clone());
            tokio::task::spawn_blocking(move || {
                // A cancelled tool call must not release the permit while its FIT is in use.
                let _permit = permit;
                cache
                    .get(&key, limit)
                    .and_then(|fit| Session::parse(&fit).ok())
            })
            .await
            .ok()
            .flatten()
        };
        let session = if let Some(session) = cached {
            session
        } else {
            let response = match self
                .garmin
                .get(&path, &[], "application/x-zip-compressed")
                .await
            {
                Ok(response) => response,
                Err(reason) => return finish(None, vec![("strength_sets", reason)], None),
            };
            let zipped = body(response, reader.limits.zip, "fit_too_large").await?;
            let blocking_permit = permit.clone();
            tokio::task::spawn_blocking(move || {
                let _permit = blocking_permit;
                let fit = extract(zipped, limit)?;
                let session = Session::parse(&fit)?;
                cache.put(&cache_key, &fit, false);
                Ok(session)
            })
            .await
            .map_err(|_| unreadable())??
        };
        if session.sets.is_empty() {
            return finish(None, vec![("strength_sets", Missing::Empty)], None);
        }
        let mut data = json!({"activityId":id});
        if request.offset == 0 {
            data["totals"] = session.totals.to_json();
        }
        request.page(session.sets.len(), vec![], |range| {
            let mut data = data.clone();
            data["sets"] = Value::Array(
                range
                    .clone()
                    .map(|index| session.sets[index].to_json(index + 1, &session.heart_rate))
                    .collect(),
            );
            data
        })
    }
}

fn extract(bytes: Vec<u8>, limit: usize) -> Result<Vec<u8>> {
    let source = Cursor::new(bytes.as_slice());
    let mut archive = ZipIterable::try_new(source.clone(), Default::default())
        .map_err(|_| unreadable())?
        .enforce_header_consistency(true);
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(too_large());
    }
    let mut found = None;
    for entry in archive.files().map_err(|_| unreadable())? {
        let entry = entry.map_err(|_| unreadable())?;
        let is_fit = entry.is_file()
            && entry.enclosed_name().is_some_and(|path| {
                path.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("fit"))
            });
        if is_fit && found.replace(entry).is_some() {
            return Err(unreadable());
        }
    }
    let entry = found.ok_or_else(unreadable)?;
    let size = usize::try_from(entry.size()).map_err(|_| too_large())?;
    if size > limit {
        return Err(too_large());
    }
    let mut reader = source;
    let mut file = entry
        .with_reader(&mut reader, Default::default())
        .map_err(|_| unreadable())?;
    let mut data = Vec::with_capacity(size);
    (&mut file)
        .take(size as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| unreadable())?;
    if data.len() > limit {
        return Err(too_large());
    }
    if data.len() != size {
        return Err(unreadable());
    }
    Ok(data)
}

fn unreadable() -> Failure {
    Failure::new(
        "fit_unreadable",
        "Garmin's original download did not contain a valid, unambiguous FIT file. Check the activity or retry.",
    )
}

fn too_large() -> Failure {
    Failure::new(
        "fit_too_large",
        "Garmin's original download exceeds this server's FIT processing limits.",
    )
}

struct Session {
    sets: Vec<Set>,
    heart_rate: HeartRate,
    totals: Totals,
}

impl Session {
    fn parse(mut input: &[u8]) -> Result<Self> {
        let mut processor = FitStreamProcessor::new();
        processor.add_option(DecodeOption::DropUnknownFields);
        processor.add_option(DecodeOption::ReturnNumericEnumValues);
        let mut samples = Vec::new();
        let mut sets = Vec::new();
        let mut totals = Totals::default();
        let mut has_final_checksum = false;
        while !input.is_empty() {
            let (next, message) = processor
                .deserialize_next(input)
                .map_err(|_| unreadable())?;
            if next.len() >= input.len() {
                return Err(unreadable());
            }
            has_final_checksum = false;
            match message {
                FitObject::Header(header) => {
                    let described =
                        usize::from(header.header_size()) + header.data_size() as usize + 2;
                    if described > input.len() {
                        return Err(unreadable());
                    }
                }
                FitObject::Crc(_) => {
                    has_final_checksum = true;
                    processor.reset();
                }
                FitObject::DataMessage(message) => {
                    let category = first_u16(message.fields().get(&7));
                    let subtype = first_u16(message.fields().get(&8));
                    let record = processor
                        .decode_message(message)
                        .map_err(|_| unreadable())?;
                    match record.kind() {
                        MesgNum::Record => {
                            if let Some(time) = timestamp(&record, "timestamp")
                                && let Some(bpm) = number(&record, "heart_rate")
                                    .filter(|bpm| (1.0..=254.0).contains(bpm))
                            {
                                if samples.len() >= MAX_HR_SAMPLES {
                                    return Err(too_large());
                                }
                                samples.push(Sample {
                                    time,
                                    bpm: bpm as u8,
                                });
                            }
                        }
                        MesgNum::Set => {
                            if sets.len() >= MAX_SETS {
                                return Err(too_large());
                            }
                            let set = Set::from_record(&record, category, subtype);
                            totals.include(&set);
                            sets.push(set);
                        }
                        _ => {}
                    }
                }
                FitObject::DefinitionMessage(_) => {}
            }
            input = next;
        }
        if !has_final_checksum {
            return Err(unreadable());
        }
        let heart_rate = if sets.is_empty() {
            HeartRate::new(vec![])
        } else {
            HeartRate::new(samples)
        };
        Ok(Self {
            sets,
            heart_rate,
            totals,
        })
    }
}

fn field<'a>(record: &'a FitDataRecord, name: &str) -> Option<&'a FitValue> {
    record
        .fields()
        .iter()
        .find(|field| field.name() == name)
        .map(|field| field.value())
}

fn first_u16(value: Option<&FitValue>) -> Option<u16> {
    match value? {
        FitValue::Array(items) => first_u16(items.first()),
        FitValue::UInt16(value) if *value != u16::MAX => Some(*value),
        _ => None,
    }
}

fn timestamp(record: &FitDataRecord, name: &str) -> Option<u32> {
    let FitValue::Timestamp(time) = field(record, name)? else {
        return None;
    };
    u32::try_from(time.timestamp() - FIT_EPOCH)
        .ok()
        .filter(|value| *value >= 0x1000_0000)
}

fn number(record: &FitDataRecord, name: &str) -> Option<f64> {
    let value = field(record, name)?;
    match value {
        FitValue::UInt8(v) | FitValue::Enum(v) => Some(f64::from(*v)),
        FitValue::UInt16(v) => Some(f64::from(*v)),
        FitValue::UInt32(v) => Some(f64::from(*v)),
        FitValue::SInt64(v) if *v >= 0 => Some(*v as f64),

        FitValue::Float64(v) if v.is_finite() && *v >= 0.0 => Some(*v),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Work,
    Rest,
    Unknown,
}

struct Set {
    kind: Kind,
    start: Option<u32>,
    length_ms: Option<u32>,
    weight_units: Option<u16>,
    reps: Option<u16>,
    category: Option<u16>,
    subtype: Option<u16>,
}

impl Set {
    fn from_record(record: &FitDataRecord, category: Option<u16>, subtype: Option<u16>) -> Self {
        let kind = match number(record, "set_type") {
            Some(0.0) => Kind::Rest,
            Some(1.0) => Kind::Work,
            _ => Kind::Unknown,
        };
        Self {
            kind,
            start: timestamp(record, "start_time"),
            length_ms: number(record, "duration").map(|sec| (sec * 1000.0).round() as u32),
            weight_units: number(record, "weight").map(|weight| (weight * 16.0).round() as u16),
            reps: number(record, "repetitions").map(|reps| reps as u16),
            category,
            subtype,
        }
    }

    fn to_json(&self, index: usize, heart_rate: &HeartRate) -> Value {
        let mut data = json!({"index":index,"type":match self.kind { Kind::Work=>"work",Kind::Rest=>"rest",Kind::Unknown=>"unknown" }});
        if let Some(start) = self
            .start
            .and_then(|ts| DateTime::from_timestamp(i64::from(ts) + FIT_EPOCH, 0))
        {
            data["start"] = json!(start.to_rfc3339_opts(SecondsFormat::Secs, true));
        }
        if let Some(length) = self.length_ms {
            data["durationSec"] = json!(f64::from(length) / 1000.0);
        }
        if let Some(weight) = self.weight_units {
            data["weightKg"] = json!(f64::from(weight) / 16.0);
        }
        if let Some(reps) = self.reps {
            data["reps"] = json!(reps);
        }
        if let Some(category) = self
            .category
            .map(|value| ExerciseCategory::from(i64::from(value)))
            && !matches!(
                category,
                ExerciseCategory::Unknown | ExerciseCategory::Value(_)
            )
        {
            data["category"] = json!(category.to_string());
            if let Some(exercise) = self.subtype.and_then(|subtype| exercise(category, subtype)) {
                data["exercise"] = json!(exercise);
            }
        }
        if let (Some(start), Some(duration)) = (self.start, self.length_ms)
            && let Some((mean, max)) = heart_rate.interval(start, duration)
        {
            data["avgHrBpm"] = json!((mean * 100.0).round() / 100.0);
            data["maxHrBpm"] = json!(max);
        }
        data
    }
}

#[derive(Default)]
struct Totals {
    work: usize,
    rest: usize,
    reps: Option<u64>,
    max_weight: Option<u16>,
    volume: Option<u64>,
}

impl Totals {
    fn include(&mut self, set: &Set) {
        match set.kind {
            Kind::Rest => self.rest += 1,
            Kind::Work => {
                self.work += 1;
                if let Some(reps) = set.reps {
                    *self.reps.get_or_insert(0) += u64::from(reps);
                }
                if let Some(weight) = set.weight_units {
                    self.max_weight = self.max_weight.max(Some(weight));
                }
                if let (Some(reps), Some(weight)) = (set.reps, set.weight_units) {
                    *self.volume.get_or_insert(0) += u64::from(reps) * u64::from(weight);
                }
            }
            Kind::Unknown => {}
        }
    }
    fn to_json(&self) -> Value {
        let mut value = json!({"workSets":self.work,"restSets":self.rest});
        if let Some(reps) = self.reps {
            value["reps"] = json!(reps);
        }
        if let Some(weight) = self.max_weight {
            value["maxWeightKg"] = json!(f64::from(weight) / 16.0);
        }
        if let Some(volume) = self.volume {
            value["volumeKg"] = json!(volume as f64 / 16.0);
        }
        value
    }
}

struct Sample {
    time: u32,
    bpm: u8,
}

struct HeartRate {
    samples: Vec<Sample>,
    sums: Vec<u32>,
    max_tree: Vec<u8>,
    leaf: usize,
}

impl HeartRate {
    fn new(mut samples: Vec<Sample>) -> Self {
        samples.sort_unstable_by_key(|sample| sample.time);
        let mut sums = Vec::with_capacity(samples.len() + 1);
        sums.push(0);
        let leaf = samples.len().next_power_of_two();
        let mut max_tree = vec![0; 2 * leaf];
        for (index, sample) in samples.iter().enumerate() {
            sums.push(sums[index] + u32::from(sample.bpm));
            max_tree[leaf + index] = sample.bpm;
        }
        for index in (1..leaf).rev() {
            max_tree[index] = max_tree[2 * index].max(max_tree[2 * index + 1]);
        }
        Self {
            samples,
            sums,
            max_tree,
            leaf,
        }
    }
    fn interval(&self, start: u32, duration_ms: u32) -> Option<(f64, u8)> {
        let from = self.samples.partition_point(|sample| sample.time < start);
        let end_ms = u64::from(start) * 1000 + u64::from(duration_ms);
        let until = self
            .samples
            .partition_point(|sample| u64::from(sample.time) * 1000 < end_ms);
        if from == until {
            return None;
        }
        let mean = f64::from(self.sums[until] - self.sums[from]) / (until - from) as f64;
        let (mut left, mut right) = (self.leaf + from, self.leaf + until);
        let mut max = 0;
        while left < right {
            if left % 2 == 1 {
                max = max.max(self.max_tree[left]);
                left += 1;
            }
            if right % 2 == 1 {
                right -= 1;
                max = max.max(self.max_tree[right]);
            }
            left /= 2;
            right /= 2;
        }
        Some((mean, max))
    }
}

fn exercise(category: ExerciseCategory, subtype: u16) -> Option<String> {
    let field_type = match category {
        ExerciseCategory::BenchPress => FieldDataType::BenchPressExerciseName,
        ExerciseCategory::CalfRaise => FieldDataType::CalfRaiseExerciseName,
        ExerciseCategory::Cardio => FieldDataType::CardioExerciseName,
        ExerciseCategory::Carry => FieldDataType::CarryExerciseName,
        ExerciseCategory::Chop => FieldDataType::ChopExerciseName,
        ExerciseCategory::Core => FieldDataType::CoreExerciseName,
        ExerciseCategory::Crunch => FieldDataType::CrunchExerciseName,
        ExerciseCategory::Curl => FieldDataType::CurlExerciseName,
        ExerciseCategory::Deadlift => FieldDataType::DeadliftExerciseName,
        ExerciseCategory::Flye => FieldDataType::FlyeExerciseName,
        ExerciseCategory::HipRaise => FieldDataType::HipRaiseExerciseName,
        ExerciseCategory::HipStability => FieldDataType::HipStabilityExerciseName,
        ExerciseCategory::HipSwing => FieldDataType::HipSwingExerciseName,
        ExerciseCategory::Hyperextension => FieldDataType::HyperextensionExerciseName,
        ExerciseCategory::LateralRaise => FieldDataType::LateralRaiseExerciseName,
        ExerciseCategory::LegCurl => FieldDataType::LegCurlExerciseName,
        ExerciseCategory::LegRaise => FieldDataType::LegRaiseExerciseName,
        ExerciseCategory::Lunge => FieldDataType::LungeExerciseName,
        ExerciseCategory::OlympicLift => FieldDataType::OlympicLiftExerciseName,
        ExerciseCategory::Plank => FieldDataType::PlankExerciseName,
        ExerciseCategory::Plyo => FieldDataType::PlyoExerciseName,
        ExerciseCategory::PullUp => FieldDataType::PullUpExerciseName,
        ExerciseCategory::PushUp => FieldDataType::PushUpExerciseName,
        ExerciseCategory::Row => FieldDataType::RowExerciseName,
        ExerciseCategory::ShoulderPress => FieldDataType::ShoulderPressExerciseName,
        ExerciseCategory::ShoulderStability => FieldDataType::ShoulderStabilityExerciseName,
        ExerciseCategory::Shrug => FieldDataType::ShrugExerciseName,
        ExerciseCategory::SitUp => FieldDataType::SitUpExerciseName,
        ExerciseCategory::Squat => FieldDataType::SquatExerciseName,
        ExerciseCategory::TotalBody => FieldDataType::TotalBodyExerciseName,
        ExerciseCategory::TricepsExtension => FieldDataType::TricepsExtensionExerciseName,
        ExerciseCategory::WarmUp => FieldDataType::WarmUpExerciseName,
        ExerciseCategory::Run => FieldDataType::RunExerciseName,
        ExerciseCategory::Bike => FieldDataType::BikeExerciseName,
        ExerciseCategory::Move => FieldDataType::MoveExerciseName,
        ExerciseCategory::Pose => FieldDataType::PoseExerciseName,
        ExerciseCategory::BandedExercises => FieldDataType::BandedExercisesExerciseName,
        ExerciseCategory::BattleRope => FieldDataType::BattleRopeExerciseName,
        ExerciseCategory::Elliptical => FieldDataType::EllipticalExerciseName,
        ExerciseCategory::FloorClimb => FieldDataType::FloorClimbExerciseName,
        ExerciseCategory::IndoorBike => FieldDataType::IndoorBikeExerciseName,
        ExerciseCategory::IndoorRow => FieldDataType::IndoorRowExerciseName,
        ExerciseCategory::Ladder => FieldDataType::LadderExerciseName,
        ExerciseCategory::Sandbag => FieldDataType::SandbagExerciseName,
        ExerciseCategory::Sled => FieldDataType::SledExerciseName,
        ExerciseCategory::SledgeHammer => FieldDataType::SledgeHammerExerciseName,
        ExerciseCategory::StairStepper => FieldDataType::StairStepperExerciseName,
        ExerciseCategory::Suspension => FieldDataType::SuspensionExerciseName,
        ExerciseCategory::Tire => FieldDataType::TireExerciseName,
        ExerciseCategory::RunIndoor => FieldDataType::RunIndoorExerciseName,
        ExerciseCategory::BikeOutdoor => FieldDataType::BikeOutdoorExerciseName,
        _ => return None,
    };
    let subtype = i64::from(subtype);
    field_type
        .is_named_variant(subtype)
        .then(|| get_field_variant_as_string(field_type, subtype))
        .filter(|name| name != "unknown")
}
