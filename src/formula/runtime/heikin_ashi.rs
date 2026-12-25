//! One recurrence per synthetic target clock. The caller and every nested
//! request receive real candles. Only this program sees the derived prices.
use crate::model::Bar;

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct HeikinAshi {
    next_open: Option<f64>,
}

impl HeikinAshi {
    #[inline]
    pub(super) fn preview(&self, raw: &Bar) -> Bar {
        let open = self.next_open.unwrap_or((raw.open + raw.close) * 0.5);
        let close = (raw.open + raw.high + raw.low + raw.close) * 0.25;
        Bar {
            open,
            high: raw.high.max(open).max(close),
            low: raw.low.min(open).min(close),
            close,
            ..*raw
        }
    }

    #[inline]
    pub(super) fn commit(&mut self, raw: &Bar) -> Bar {
        let current = self.preview(raw);
        self.next_open = Some((current.open + current.close) * 0.5);
        current
    }
}
