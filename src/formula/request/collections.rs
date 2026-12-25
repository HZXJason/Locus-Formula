//! List results cross an evaluation boundary by value. No target register,
//! dictionary handle or storage reference can be used as a caller address.
use super::{CompiledFormula, IndicatorPoint, IrOp, ListEvent, Session};
use crate::formula::parser::lists::queries::{Query, RecordColumn};
use crate::series::IndicatorValues;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
/// Owned collection data crossing a request boundary. Numeric values and any
/// dynamic text are copied so the caller cannot mutate the source clock.
pub struct ListSnapshot {
    pub(crate) slot: u8,
    pub(crate) shape: [u16; 2],
    pub(crate) values: Box<[f64]>,
    // Dynamic strings have engine-local indices. Static strings share
    // the same program dictionary and need no per-element attachment.
    pub(crate) texts: Box<[(u32, Arc<str>)]>,
}

#[derive(Clone, Debug)]
pub(in crate::formula) struct Export {
    pub slot: u8,
    pub root: u16,
    pub text: bool,
    pub column: Option<RecordColumn>,
    pub path: Box<[(u16, u16)]>,
}

impl Export {
    pub fn at(program: &CompiledFormula, slot: usize) -> Option<Self> {
        let reg = program.output_regs[slot];
        let IrOp::ListQuery {
            list,
            query: Query::Snapshot { text, column, .. },
        } = program.ops[usize::from(reg)]
        else {
            return None;
        };
        // Resolve the projection once, after optimization and remapping.
        let mut path = Vec::new();
        let mut edge = column.and_then(|c| c.parent);
        while let Some((parent, offset)) = edge {
            let IrOp::ListQuery {
                query: Query::Snapshot {
                    column: Some(c), ..
                },
                ..
            } = program.ops[usize::from(parent)]
            else {
                unreachable!("nested request column");
            };
            path.push((c.records.root, offset));
            edge = c.parent;
        }
        path.reverse();
        Some(Self {
            slot: slot as u8,
            root: list.root,
            text,
            column,
            path: path.into_boxed_slice(),
        })
    }
}

impl Session {
    pub(super) fn write_snapshots(
        &self,
        point: Option<&IndicatorPoint>,
        opening: bool,
        updated: bool,
        write: &mut dyn FnMut(usize, ListEvent),
        intern: &mut dyn FnMut(&str) -> f64,
    ) {
        if self.snapshots.is_empty() {
            return;
        }
        for &(reg, i, merge) in &self.snapshots {
            if merge.at_open() == opening {
                import_snapshot(
                    point.filter(|_| updated || !merge.gaps()),
                    i,
                    reg,
                    None,
                    write,
                    intern,
                );
            }
        }
    }
}

pub(super) fn import_snapshot(
    point: Option<&IndicatorPoint>,
    slot: usize,
    reg: usize,
    child: Option<usize>,
    write: &mut dyn FnMut(usize, ListEvent),
    intern: &mut dyn FnMut(&str) -> f64,
) {
    let list = point.and_then(|p| match &p.values {
        IndicatorValues::WithLists { lists, .. } => {
            lists.iter().find(|v| usize::from(v.slot) == slot)
        }
        _ => None,
    });
    let reset = match child {
        Some(index) => ListEvent::Child(index, list.map(|v| v.shape)),
        None => list.map_or(ListEvent::Missing, |v| ListEvent::Reset(v.shape)),
    };
    write(reg, reset);
    let Some(list) = list else { return };
    let mut texts = list.texts.iter().peekable();
    for (j, &value) in list.values.iter().enumerate() {
        let value = if let Some((_, s)) = texts.next_if(|(pos, _)| *pos as usize == j) {
            intern(s)
        } else {
            value
        };
        write(
            reg,
            match child {
                Some(index) => ListEvent::ChildWrite(index, j, value),
                None => ListEvent::Write(j, value),
            },
        );
    }
}
