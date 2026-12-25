//! A chart snapshot owns a reduced, committed prefix. The replaceable last
//! bar is deliberately excluded. Replay uses its separate, cursor-aware wire.
use super::*;
use serde_json::{json, Value};

impl SceneTracker {
    /// Consume the private builder on failure. Unlike commit(), no outstanding
    /// preview or checkpoint needs to survive an error during initial loading.
    pub fn append_history(mut self, point: &IndicatorPoint) -> Result<Self, SceneError> {
        self.validate(point)?;
        self.ensure_clock(self.state.bars + 1)?;
        self.state.apply(
            &self.program.object_plan,
            point,
            row::History::Times(self.times.as_deref().unwrap_or_default()),
        )?;
        if let Some(times) = &mut self.times {
            times.push(point.time);
        }
        Ok(self)
    }

    /// Encode the committed prefix as JSON. Supply its first UTC millisecond timestamp and final
    /// committed point, excluding any replaceable candle. The last timestamp must match this
    /// tracker. Exact candle anchors and bar indices become local rows, while timestamp anchors
    /// remain in milliseconds.
    pub fn chart_prefix(&self, first: i64, last: &IndicatorPoint) -> Result<String, SceneError> {
        let plan = self.plan();
        if self.state.time() != Some(last.time) {
            return Err(SceneError::Time);
        }
        let mut pools = Vec::with_capacity(plan.pools.len());
        for (index, pool) in plan.pools.iter().enumerate() {
            let base = pool
                .index_base
                .or(pool.switch_base)
                .and_then(|col| plan.columns.get(col))
                .and_then(|col| row::integer(col.value(last)))
                .map_or(0, |n| n - (self.state.bars as i64 - 1));
            let defaults = Appearance::from_pool(pool);
            let objects = self
                .state
                .objects(index)
                .map(|d| d.snapshot(&defaults, base))
                .collect::<Vec<_>>();
            pools.push(objects);
        }
        #[derive(serde::Serialize)]
        struct Snapshot {
            bars: usize,
            first: i64,
            through: i64,
            pools: Vec<Vec<Value>>,
        }
        serde_json::to_string(&Snapshot {
            bars: self.state.bars,
            first,
            through: last.time,
            pools,
        })
        .map_err(|_| SceneError::Layout)
    }
}

fn x(anchor: Anchor, base: i64) -> Option<i64> {
    match anchor {
        Anchor::Missing => None,
        Anchor::BarTime { row, .. } => Some(row as i64),
        Anchor::Timestamp(time) => Some(time),
        Anchor::BarIndex(index) => Some(index - base),
    }
}

impl Drawing {
    fn snapshot(&self, defaults: &Appearance, base: i64) -> Value {
        let mut out = json!({"key":self.id.key, "forceOverlay": self.force_overlay});
        let a = &self.style;
        // Inherited attributes stay unset so the user's pool styles still apply.
        macro_rules! style {
            ($field:ident,$name:literal) => {
                if a.$field != defaults.$field {
                    out[$name] = json!(a.$field);
                }
            };
        }
        if a.color != defaults.color {
            out["color"] = json!(a.color.as_ref());
        }
        if a.fill != defaults.fill {
            out["fill"] = json!(a.fill.as_deref());
        }
        if a.text != defaults.text {
            out["text"] = json!(a.text.as_deref());
        }
        if a.text_color != defaults.text_color {
            out["textColor"] = json!(a.text_color.as_deref());
        }
        if a.tooltip != defaults.tooltip {
            out["tooltip"] = json!(a.tooltip.as_deref());
        }
        style!(dashed, "dashed");
        style!(above, "above");
        style!(width, "width");
        style!(extend, "extend");
        style!(label_style, "labelStyle");
        style!(stroke_style, "strokeStyle");
        style!(yloc, "yloc");
        style!(typography, "typography");
        if let Some(v) = self.xloc {
            out["xloc"] = json!(v);
        }
        match &self.geometry {
            Geometry::Line(p, q) | Geometry::Box(p, q) => {
                out["xy"] = json!([x(p.x, base), p.price, x(q.x, base), q.price])
            }
            Geometry::Label(p) => out["xy"] = json!([x(p.x, base), p.price, x(p.x, base), p.price]),
            Geometry::Linefill(p, q) => out["link"] = json!([p.key, q.key, p.pool, q.pool]),
            Geometry::Polyline {
                points,
                curved,
                closed,
            } => {
                out["curved"] = json!(curved);
                out["closed"] = json!(closed);
                out["path"] = Value::Array(
                    points
                        .iter()
                        .flat_map(|p| [json!(x(p.x, base)), json!(p.price)])
                        .collect(),
                );
            }
            Geometry::Table(t) => {
                let cells=t.snapshot_cells().map(|(col,row,c)|json!({
                    "col":col,"row":row,"active":c.active,"across":c.across,"down":c.down,
                    "text":c.text.as_ref(),"tooltip":c.tooltip.as_ref(),"color":c.color.as_deref(),"fill":c.fill.as_deref(),
                    "size":c.size,"width":c.width,"height":c.height,"horizontal":c.horizontal.as_ref(),
                    "vertical":c.vertical.as_ref(),"formatting":c.formatting.as_ref(),"mono":c.monospace,
                })).collect::<Vec<_>>();
                out["table"] = json!({"columns":t.columns,"rows":t.rows,"position":t.position.as_ref(),
                    "fill":t.fill.as_ref(),"frame":t.frame.as_ref(),"border":t.border.as_ref(),
                    "frameWidth":t.frame_width,"borderWidth":t.border_width,"cells":cells});
            }
        }
        out
    }
}
