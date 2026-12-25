//! Display data is bound only to a pane's private root program. The cache,
//! requested clocks, alerts and research have no access to a chart window.
use super::{Arc, Bar, BarField, CompiledFormula, FormulaStreamingIndicator, IrOp};
use crate::formula::parser::DisplayField::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
/// Dependencies that require replay when a host view changes.
pub struct ChartContextUsage {
    /// Whether calculations read the visible time bounds.
    pub visible: bool,
    /// Whether calculations read the final bar time or index.
    pub end: bool,
}

impl ChartContextUsage {
    pub(crate) fn from_ops(ops: &[IrOp]) -> Option<Self> {
        let mut usage = ChartContextUsage::default();
        for op in ops {
            match op {
                IrOp::Bar(BarField::Display(LeftTime | RightTime, _)) => usage.visible = true,
                IrOp::Bar(BarField::Display(LastTime | LastIndex, _)) => usage.end = true,
                _ => {}
            }
        }
        (usage.visible || usage.end).then_some(usage)
    }
}

impl CompiledFormula {
    /// Exact dependencies of this parameterized, optimized root.
    pub fn chart_context(&self) -> Option<ChartContextUsage> {
        ChartContextUsage::from_ops(&self.ops)
    }

    /// Bind the visible range to actual candle openings, including across
    /// gaps. Do not infer an end from the wall clock or a projected candle.
    pub fn bind_chart_display(program: &mut Arc<Self>, visible: Option<(i64, i64)>, bars: &[Bar]) {
        let Some(usage) = program.chart_context() else {
            return;
        };
        let bounds = visible.filter(|_| usage.visible).and_then(|(left, right)| {
            let start = bars.partition_point(|b| b.time < left);
            let end = bars.partition_point(|b| b.time <= right);
            (start < end).then(|| (bars[start].time, bars[end - 1].time))
        });
        for op in &mut Arc::make_mut(program).ops {
            if let IrOp::Bar(BarField::Display(field, value)) = op {
                *value = match field {
                    LeftTime => bounds.map(|b| b.0),
                    RightTime => bounds.map(|b| b.1),
                    LastTime => bars.last().map(|b| b.time),
                    LastIndex => bars.len().checked_sub(1).map(|n| n as i64),
                };
            }
        }
    }
}

impl FormulaStreamingIndicator {
    /// Bind after discovering dynamic targets, and before the first row
    /// of a fresh replay. Only the root's private program may be edited.
    pub fn bind_chart_display(&mut self, visible: Option<(i64, i64)>, bars: &[Bar]) {
        CompiledFormula::bind_chart_display(&mut self.program, visible, bars);
    }

    /// A forward replay has a different end at every cursor. Never reuse
    /// the live chart's end or its visible range in that stream.
    pub fn clear_chart_display(&mut self) {
        self.bind_chart_display(None, &[]);
    }
}
