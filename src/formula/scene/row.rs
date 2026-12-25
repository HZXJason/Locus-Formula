//! Read both ordinary event columns and the sparse, ordered LFE1 loop
//! packets emitted by the native runtime. Never interpret source text here.
use super::{reserve, Anchor, SceneError, SceneState};
use crate::{
    formula::parser::{
        objects::{MAX_PATH_BYTES, MAX_PATH_POINTS},
        ObjectColumn, ObjectPlan,
    },
    series::IndicatorPoint,
};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(super) enum History<'a> {
    Times(&'a [i64]),
    Points(&'a [IndicatorPoint]),
}

pub(super) fn integer(x: f64) -> Option<i64> {
    (x.fract() == 0. && x.abs() <= 9_007_199_254_740_991.).then_some(x as i64)
}

#[derive(Clone, Copy)]
pub(super) struct Row<'a> {
    pub plan: &'a ObjectPlan,
    point: &'a IndicatorPoint,
    history: History<'a>,
    index: usize,
    pub repeated: bool,
    fields: &'a [usize],
    values: &'a [Value],
}

impl<'a> Row<'a> {
    pub fn new(
        plan: &'a ObjectPlan,
        point: &'a IndicatorPoint,
        history: History<'a>,
        index: usize,
    ) -> Self {
        Self {
            plan,
            point,
            history,
            index,
            repeated: false,
            fields: &[],
            values: &[],
        }
    }

    fn event(&self, field: usize) -> Option<&Value> {
        self.fields
            .binary_search(&field)
            .ok()
            .and_then(|i| self.values.get(i))
    }

    pub fn at(&self, field: usize) -> f64 {
        if let Some(v) = self.event(field) {
            return v
                .as_f64()
                .unwrap_or_else(|| if v.is_string() { -1. } else { f64::NAN });
        }
        self.plan
            .columns
            .get(field)
            .map_or(f64::NAN, |col| col.value(self.point))
    }

    pub fn string(&self, field: usize) -> Option<&str> {
        if let Some(value) = self.event(field) {
            return value.as_str();
        }
        let index = integer(self.at(field))?;
        if index >= 0 {
            return self.plan.texts.get(index as usize).map(String::as_str);
        }
        let ObjectColumn::Slot { slot } = self.plan.columns.get(field)? else {
            return None;
        };
        self.point.text_at(*slot)
    }

    pub fn color(&self, field: usize) -> Arc<str> {
        match integer(self.at(field)) {
            Some(n @ -4_294_967_296..=-1) => format!("#{:08x}", -1 - n).into(),
            Some(i) if i >= 0 => self
                .plan
                .colors
                .get(i as usize)
                .map_or("#00000000", String::as_str)
                .into(),
            _ => "#00000000".into(),
        }
    }

    pub fn anchor(
        &self,
        x: f64,
        allow_missing: bool,
        base: Option<usize>,
        timestamp: bool,
    ) -> Option<Anchor> {
        if x.is_nan() && allow_missing {
            return Some(Anchor::Missing);
        }
        let t = integer(x)?;
        if let Some(field) = base {
            let delta = t - integer(self.at(field))?;
            return (-10_000..=500)
                .contains(&delta)
                .then_some(Anchor::BarIndex(t));
        }
        if timestamp {
            return Some(Anchor::Timestamp(t));
        }
        let row = match t.cmp(&self.point.time) {
            std::cmp::Ordering::Greater => return None,
            std::cmp::Ordering::Equal => self.index,
            std::cmp::Ordering::Less => match self.history {
                History::Times(times) => times.binary_search(&t).ok()?,
                History::Points(points) => points.binary_search_by_key(&t, |p| p.time).ok()?,
            },
        };
        Some(Anchor::BarTime { time: t, row })
    }

    pub fn apply(&self, state: &mut SceneState) -> Result<(), SceneError> {
        let mut cursor = 0;
        let mut dirty_lines = false;
        let mut remaining = 10_000usize;
        let mut bytes = MAX_PATH_BYTES;
        let mut apply = |row: &Row<'_>, i: usize| {
            let cmd = row.plan.commands.get(i).ok_or(SceneError::Layout)?;
            row.command(state, cmd, &mut dirty_lines)
        };
        for region in &self.plan.repeats {
            if region.first < cursor || region.first > self.plan.commands.len() {
                return Err(SceneError::Layout);
            }
            for i in cursor..region.first {
                apply(self, i)?;
            }
            cursor = region.first + region.fields.len();
            if cursor > self.plan.commands.len() {
                return Err(SceneError::Layout);
            }
            let Some(raw) = self.string(region.column) else {
                continue;
            };
            bytes = bytes.checked_sub(raw.len()).ok_or(SceneError::Layout)?;
            let raw = raw.strip_prefix("LFE1:").ok_or(SceneError::Layout)?;
            let _scratch = reserve(raw.len() * 24)?;
            let events: Vec<Vec<Value>> =
                serde_json::from_str(raw).map_err(|_| SceneError::Layout)?;
            remaining = remaining
                .checked_sub(events.len())
                .ok_or(SceneError::Layout)?;
            // Whole-frame publication is atomic. A malformed event never
            // publishes a prefix, even if it appears in the final region.
            for event in &events {
                let (id, values) = event.split_first().ok_or(SceneError::Layout)?;
                let i = id
                    .as_u64()
                    .and_then(|id| usize::try_from(id).ok())
                    .ok_or(SceneError::Layout)?;
                let fields = i
                    .checked_sub(region.first)
                    .and_then(|n| region.fields.get(n))
                    .ok_or(SceneError::Layout)?;
                if fields.len() != values.len()
                    || values.len() > 128
                    || values
                        .iter()
                        .any(|v| !(v.is_null() || v.is_string() || v.is_number()))
                {
                    return Err(SceneError::Layout);
                }
                let row = Row {
                    fields,
                    values,
                    repeated: true,
                    ..*self
                };
                apply(&row, i)?;
            }
        }
        for i in cursor..self.plan.commands.len() {
            apply(self, i)?;
        }
        if dirty_lines {
            state.retain_links(self.plan);
        }
        Ok(())
    }

    pub fn packed(&self, field: usize, n: usize) -> Option<Vec<Option<f64>>> {
        let raw = self.string(field)?;
        if n > 3 * MAX_PATH_POINTS || raw.len() > MAX_PATH_BYTES || !raw.starts_with('[') {
            return None;
        }
        // A malformed packet must not grow the vector beyond its reservation.
        if raw.bytes().filter(|&b| b == b',').count() != n.saturating_sub(1) {
            return None;
        }
        let coords: Vec<Option<f64>> = serde_json::from_str(raw).ok()?;
        (coords.len() == n).then_some(coords)
    }
}
