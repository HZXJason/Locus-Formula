//! The moment belongs to the input event, not to a rolling operator's
//! sample counter. Historical blocks never infer a boundary from chunk size.
use super::super::parser::BarStatus;

#[derive(Clone, Copy, Debug)]
pub(in crate::formula) enum Phase {
    History,
    HistoryEnd {
        closed_chart: bool,
    },
    Realtime {
        first_update: bool,
        confirmed: bool,
        // A receipt bounds live descendants. A replay cutoff also
        // prevents access to provisional data on independent feeds.
        as_of: Option<i64>,
        replay: bool,
    },
}

#[derive(Clone, Copy)]
pub(super) struct Execution {
    pub index: usize,
    pub phase: Phase,
}

impl Phase {
    pub fn cutoff(self) -> Option<i64> {
        match self {
            // A late closing receipt is useful to TIMENOW but must not admit
            // prices or publications from beyond the closed candle.
            Self::Realtime {
                confirmed: false,
                as_of,
                ..
            } => as_of,
            _ => None,
        }
    }

    /// No wall clock in a formula. A caller-supplied receipt (or the recorded
    /// seek position) wins. An open bar without one cannot know its close yet.
    pub(super) fn observed_time(self, open: i64, close: impl FnOnce() -> Option<i64>) -> i64 {
        match self {
            Self::Realtime {
                as_of: Some(at), ..
            } if at >= open => at,
            Self::Realtime {
                confirmed: false, ..
            } => open,
            _ => close().unwrap_or(open),
        }
    }

    pub fn accepts_ticks(self) -> bool {
        matches!(self, Self::Realtime { replay: false, .. })
    }
}

impl Execution {
    pub fn history(index: usize) -> Self {
        Self {
            index,
            phase: Phase::History,
        }
    }

    pub fn continuing(self) -> bool {
        matches!(
            self.phase,
            Phase::Realtime {
                first_update: false,
                ..
            }
        )
    }

    pub fn read(self, flag: BarStatus) -> f64 {
        use Phase::*;
        let value = match flag {
            BarStatus::First => self.index == 0,
            BarStatus::Last => matches!(
                self.phase,
                Realtime { .. } | HistoryEnd { closed_chart: true }
            ),
            BarStatus::History => !matches!(self.phase, Realtime { .. }),
            BarStatus::Realtime => matches!(self.phase, Realtime { .. }),
            BarStatus::New => !self.continuing(),
            BarStatus::Confirmed => !matches!(
                self.phase,
                Realtime {
                    confirmed: false,
                    ..
                }
            ),
            BarStatus::LastConfirmedHistory => matches!(self.phase, HistoryEnd { .. }),
        };
        f64::from(value)
    }
}

impl super::FormulaStreamingIndicator {
    /// Replay a partial parent only through the known child close. Repeated
    /// seeks are read-only and independent of any later cursor position.
    pub fn preview_at(&self, bar: &crate::model::Bar, as_of: i64) -> crate::IndicatorPoint {
        self.preview_phase(
            bar,
            Phase::Realtime {
                first_update: self.last_tick != Some(bar.time),
                confirmed: false,
                as_of: Some(as_of),
                replay: true,
            },
        )
    }

    /// Alternative closing points for a replay cursor share the immutable
    /// pre-bar state. They never become inputs of the next historical row.
    pub fn preview_history_end(&self, bar: &crate::model::Bar) -> crate::IndicatorPoint {
        self.preview_close(bar, Phase::HistoryEnd { closed_chart: true })
    }

    pub(in crate::formula) fn preview_close(
        &self,
        bar: &crate::model::Bar,
        phase: Phase,
    ) -> crate::IndicatorPoint {
        if !self.requests.is_empty() {
            // An alternate history endpoint closes both clocks, but must
            // never move the live cursor or double-commit the next event.
            let mut trial = self.clone();
            if matches!(phase, Phase::History) {
                // This evaluation only produces an interior row. Its
                // descendants do not need their own alternate endpoints.
                for request in &mut trial.requests {
                    request.mark_stream(false);
                }
            }
            return trial.commit_at(bar, phase);
        }
        self.preview_phase(bar, phase)
    }

    /// An expanded loop allowance implicitly reads islast, even if no
    /// instruction in the source reads that flag. An open tail is different.
    pub fn uses_history_end(&self, closed_chart: bool) -> bool {
        if closed_chart
            && self
                .lists
                .as_ref()
                .is_some_and(|b| !b.endpoint_loops.is_empty())
        {
            return true;
        }
        self.program.ops.iter().any(|op| match op {
            super::IrOp::Bar(super::BarField::State(BarStatus::LastConfirmedHistory)) => true,
            super::IrOp::Bar(super::BarField::State(BarStatus::Last)) => closed_chart,
            _ => false,
        }) || self
            .requests
            .iter()
            .any(|r| r.uses_history_end(closed_chart))
    }
}
