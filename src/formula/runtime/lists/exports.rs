//! Pack the logical contents while this trial or commit still owns its
//! cells and dynamic text dictionary. Storage IDs never cross clocks.
use super::{address, Frame, IndicatorPoint, Ring};
use crate::formula::parser::lists::queries::RecordColumn;
use crate::formula::request::{Export, ListSnapshot};
use crate::series::IndicatorValues;

pub(super) fn attach(
    exports: &[Export],
    rings: &[Ring],
    cells: &[f64],
    regs: &[f64],
    text: &Frame<'_>,
    point: IndicatorPoint,
) -> IndicatorPoint {
    let mut point = text.attach(point);
    if exports.is_empty() {
        return point;
    }
    let mut lists = Vec::with_capacity(exports.len());
    // A plan can contain several calls on the same clock. Keep instances
    // private to the call and type, including when their addresses coincide.
    let mut first = std::collections::HashMap::new();
    for field in exports {
        let Some(ring) = address(field.root, regs).and_then(|id| Ring::resolve(rings, id)) else {
            continue;
        };
        if ring.missing {
            continue;
        }
        let mut texts = Vec::new();
        // The first occurrence gets a new caller row. Further references
        // point at that position, even if the ring has wrapped or is a slice.
        let values = ring
            .elements(cells)
            .enumerate()
            .map(|(i, value)| {
                let value = match field.column {
                    None => value,
                    Some(column) => {
                        let mut value = value;
                        for &(owner, offset) in &field.path {
                            let Some(slot) = rings[usize::from(owner)].field(value, offset) else {
                                return f64::NAN;
                            };
                            value = cells[slot];
                        }
                        let pool = &rings[usize::from(column.records.root)];
                        match column.offset {
                            Some(offset) => {
                                pool.field(value, offset).map_or(f64::NAN, |at| cells[at])
                            }
                            None if pool.field(value, 0).is_some() => {
                                let key = (column.scope, column.records.root, value as usize);
                                let ordinal = RecordColumn::start(usize::from(column.part)) + i;
                                *first.entry(key).or_insert(ordinal) as f64
                            }
                            None => f64::NAN,
                        }
                    }
                };
                if field.text {
                    if let Some(s) = text.dynamic(value) {
                        texts.push((i as u32, s.clone()));
                        return f64::NAN;
                    }
                    if value < 0. {
                        return f64::NAN;
                    }
                }
                value
            })
            .collect();
        lists.push(ListSnapshot {
            slot: field.slot,
            shape: ring.shape,
            values,
            texts: texts.into_boxed_slice(),
        });
    }
    if !lists.is_empty() {
        point.values = IndicatorValues::WithLists {
            values: Box::new(point.values),
            lists: lists.into(),
        };
    }
    point
}
