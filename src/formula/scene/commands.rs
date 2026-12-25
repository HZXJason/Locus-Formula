use super::{
    row::{integer, Row},
    Anchor, Appearance, Drawing, Extension, Geometry, Handle, ObjectPlan, ObjectPool, ObjectStyle,
    SceneError, SceneState, Table, Vertex,
};
use crate::formula::parser::{objects::MAX_PATH_POINTS, ObjectAction, ObjectCommand};
use std::sync::Arc;

impl SceneState {
    fn index(&self, id: Handle) -> Option<usize> {
        self.pools
            .get(id.pool)?
            .iter()
            .position(|d| d.id.key == id.key)
    }

    fn owner(&self, pool: usize, mask: Option<u32>, key: i64) -> Option<Handle> {
        let pool = match mask {
            Some(bits) => (0..self.pools.len())
                .find(|&i| bits & (1 << i) != 0 && self.index(Handle { pool: i, key }).is_some())?,
            None if pool < self.pools.len() => pool,
            None => return None,
        };
        Some(Handle { pool, key })
    }

    fn put(&mut self, mut drawing: Drawing, pool: &ObjectPool) -> Result<(), SceneError> {
        drawing.charge()?;
        let id = drawing.id;
        let position = self.index(id);
        let items = Arc::make_mut(&mut self.pools[id.pool]);
        if let Some(i) = position {
            items[i] = Arc::new(drawing);
        } else {
            if items.len() >= pool.capacity {
                items.pop_front();
            }
            items.push_back(Arc::new(drawing));
        }
        Ok(())
    }

    pub(super) fn retain_links(&mut self, plan: &ObjectPlan) {
        for (i, pool) in plan.pools.iter().enumerate() {
            if !matches!(pool.style, ObjectStyle::Linefill { .. }) || self.pools[i].is_empty() {
                continue;
            }
            let mut links = std::mem::take(&mut self.pools[i]);
            let alive = |d: &Arc<Drawing>| matches!(d.geometry,Geometry::Linefill(a,b) if self.get(a).is_some() && self.get(b).is_some());
            if !links.iter().all(alive) {
                Arc::make_mut(&mut links).retain(alive);
            }
            self.pools[i] = links;
        }
    }
}

fn code(v: f64, max: u8) -> Option<u8> {
    let i = integer(v)?;
    (0..=i64::from(max)).contains(&i).then_some(i as u8)
}

impl Row<'_> {
    // Do all validations on a candidate. A failed SET never leaks a
    // partial coordinate, color or typography change to the live object.
    fn decorate(
        &self,
        cmd: &ObjectCommand,
        pool: &ObjectPool,
        style: &mut Appearance,
    ) -> Option<()> {
        if let Some(f) = cmd.color {
            style.color = self.color(f);
        }
        if let Some(f) = cmd.fill {
            style.fill = Some(self.color(f));
        }
        if let Some(f) = cmd.text_color {
            style.text_color = Some(self.color(f));
        }
        if let Some(f) = cmd.text {
            style.text = Some(self.string(f).unwrap_or("").into());
        }
        if let Some(f) = cmd.tooltip {
            style.tooltip = Some(self.string(f).unwrap_or("").into());
        }
        if let Some(f) = cmd.style_code {
            match pool.style {
                ObjectStyle::Label { .. } => style.label_style = Some(code(self.at(f), 20)?),
                _ => {
                    let max = if matches!(pool.style, ObjectStyle::Box { .. }) {
                        2
                    } else {
                        5
                    };
                    let n = code(self.at(f), max)?;
                    style.stroke_style = Some(n);
                    style.dashed = n == 2;
                }
            }
        }
        if let Some(f) = cmd.yloc_code {
            if !matches!(pool.style, ObjectStyle::Label { .. }) {
                return None;
            }
            style.yloc = Some(code(self.at(f), 2)?);
        }
        let t = cmd.typography;
        if t != Default::default()
            && !matches!(
                pool.style,
                ObjectStyle::Label { .. } | ObjectStyle::Box { .. }
            )
            || (t.valign.is_some() || t.wrap.is_some())
                && !matches!(pool.style, ObjectStyle::Box { .. })
        {
            return None;
        }
        let dest = &mut style.typography;
        for (field, slot, max) in [
            (t.size, &mut dest.size, usize::MAX),
            (t.align, &mut dest.align, 2),
            (t.family, &mut dest.family, 1),
            (t.format, &mut dest.format, 3),
            (t.valign, &mut dest.valign, 2),
            (t.wrap, &mut dest.wrap, 1),
        ] {
            if let Some(f) = field {
                let n = usize::try_from(integer(self.at(f))?).ok()?;
                if n > max {
                    return None;
                }
                *slot = Some(n);
            }
        }
        Some(())
    }

    fn vertices(&self, cmd: &ObjectCommand, pool: &ObjectPool, d: &mut Drawing) -> Option<()> {
        use ObjectAction::*;
        let label = matches!(pool.style, ObjectStyle::Label { .. });
        if let Some(f) = cmd.xloc_code {
            pool.switch_base?;
            if let Set { x1, x2, .. } = cmd.action {
                if x1.is_none() || !label && x2.is_none() {
                    return None;
                }
            }
            d.xloc = Some(code(self.at(f), 1)?);
        }
        let (base, timestamp) = match d.xloc {
            Some(0) => (pool.switch_base, false),
            Some(1) => (None, true),
            _ => (pool.index_base, pool.timestamp),
        };
        let can_hide =
            pool.auto_ids || (label && (cmd.yloc_code.is_some() || d.style.yloc.is_some()));
        let price = |f: usize| {
            let y = self.at(f);
            if y.is_finite() {
                Some(Some(y))
            } else if can_hide && y.is_nan() {
                Some(None)
            } else {
                None
            }
        };
        let at = |x: usize, y: usize| {
            Some(Vertex {
                x: self.anchor(self.at(x), pool.auto_ids, base, timestamp)?,
                price: price(y)?,
            })
        };
        match cmd.action {
            Put {
                time,
                price: y,
                end,
                width,
                extend,
                ..
            } => {
                if let Some(f) = width {
                    d.style.width = code(self.at(f), 6).filter(|&n| n > 0)?;
                }
                if let Some(f) = extend {
                    d.style.extend = [
                        Extension::None,
                        Extension::Left,
                        Extension::Right,
                        Extension::Both,
                    ][code(self.at(f), 3)? as usize];
                }
                let start = at(time, y)?;
                d.geometry = if let Some([x2, y2]) = end {
                    let last = at(x2, y2)?;
                    if matches!(pool.style, ObjectStyle::Box { .. }) {
                        Geometry::Box(start, last)
                    } else {
                        Geometry::Line(start, last)
                    }
                } else {
                    Geometry::Label(start)
                };
            }
            Set {
                x1,
                y1,
                x2,
                y2,
                width,
                dashed,
                above,
                extend,
                ..
            } => {
                let edit = |point: &mut Vertex, x: Option<usize>, y: Option<usize>| {
                    if let Some(f) = x {
                        point.x = self.anchor(self.at(f), pool.auto_ids, base, timestamp)?;
                    }
                    if let Some(f) = y {
                        point.price = price(f)?;
                    }
                    Some(())
                };
                match &mut d.geometry {
                    Geometry::Box(a, b) | Geometry::Line(a, b) => {
                        edit(a, x1, y1)?;
                        edit(b, x2, y2)?;
                    }
                    Geometry::Label(p) => edit(p, x1, y1)?,
                    Geometry::Linefill(..) => {}
                    _ => return None,
                }
                if let Some(f) = width {
                    d.style.width = code(self.at(f), 6).filter(|&n| n > 0)?;
                }
                if let Some(f) = dashed {
                    let v = self.at(f);
                    if !v.is_finite() {
                        return None;
                    }
                    d.style.dashed = v != 0.;
                    d.style.stroke_style = None;
                }
                if let Some(f) = above {
                    let v = self.at(f);
                    if !v.is_finite() {
                        return None;
                    }
                    d.style.above = v != 0.;
                }
                if let Some(f) = extend {
                    d.style.extend = [
                        Extension::None,
                        Extension::Left,
                        Extension::Right,
                        Extension::Both,
                    ][code(self.at(f), 3)? as usize];
                }
            }
            Path {
                points,
                packed,
                count,
                limit,
                curved,
                closed,
                width,
                dashed,
                ..
            } => {
                let count = usize::try_from(integer(self.at(count))?).ok()?;
                if count > limit.min(MAX_PATH_POINTS) {
                    return None;
                }
                let stride = if cmd.xloc_code.is_some() { 3 } else { 2 };
                let data = if packed {
                    Some(self.packed(points, count * stride)?)
                } else {
                    None
                };
                let mut path = Vec::with_capacity(count);
                for i in 0..count {
                    let (x, y) = match &data {
                        Some(values) => (
                            values[i * stride + usize::from(d.xloc == Some(1))].unwrap_or(f64::NAN),
                            values[i * stride + stride - 1].unwrap_or(f64::NAN),
                        ),
                        None => (
                            self.at(points.checked_add(i * 2)?),
                            self.at(points.checked_add(i * 2 + 1)?),
                        ),
                    };
                    path.push(Vertex {
                        x: self
                            .anchor(x, true, base, timestamp)
                            .unwrap_or(Anchor::Missing),
                        price: y.is_finite().then_some(y),
                    });
                }
                let flag = |f: usize| crate::formula::parser::is_truthy(self.at(f));
                if let Some(f) = dashed {
                    d.style.dashed = flag(f);
                }
                if let Some(n) = width.and_then(|f| code(self.at(f), 6)).filter(|&n| n > 0) {
                    d.style.width = n;
                }
                d.geometry = Geometry::Polyline {
                    points: path.into(),
                    curved: curved.is_some_and(flag),
                    closed: closed.is_some_and(flag),
                };
            }
            _ => return None,
        }
        self.decorate(cmd, pool, &mut d.style)
    }

    pub(super) fn command(
        &self,
        state: &mut SceneState,
        cmd: &ObjectCommand,
        dirty_lines: &mut bool,
    ) -> Result<(), SceneError> {
        use ObjectAction::*;
        if !self.repeated {
            let active = self.at(cmd.when);
            if !active.is_finite() || active == 0. {
                return Ok(());
            }
        }
        let key_field = match cmd.action {
            Clear => {
                let pool = self.plan.pools.get(cmd.pool).ok_or(SceneError::Layout)?;
                *dirty_lines |= matches!(pool.style, ObjectStyle::Line { .. });
                state.pools[cmd.pool] = Arc::new(Default::default());
                return Ok(());
            }
            Put { key, .. }
            | Path { key, .. }
            | Set { key, .. }
            | Copy { key, .. }
            | Delete { key }
            | Panel { key, .. }
            | Link { key, .. }
            | Grid { key, .. } => key,
        };
        let Some(key) = integer(self.at(key_field)) else {
            return Ok(());
        };
        let Some(id) = state.owner(cmd.pool, cmd.owners, key) else {
            return Ok(());
        };
        let pool = &self.plan.pools[id.pool];
        *dirty_lines |=
            matches!(pool.style, ObjectStyle::Line { .. }) && !matches!(cmd.action, Set { .. });
        let create = |geometry| Drawing {
            id,
            geometry,
            force_overlay: cmd.force_overlay.unwrap_or(false),
            style: Appearance::from_pool(pool),
            xloc: None,
            payload: None,
        };
        let drawing = match cmd.action {
            Clear => return Ok(()), // handled before key/owner lookup
            Delete { .. } => {
                if let Some(at) = state.index(id) {
                    Arc::make_mut(&mut state.pools[id.pool]).remove(at);
                }
                return Ok(());
            }
            Copy { target, .. } => {
                let Some(mut copy) = state.get(id).cloned() else {
                    return Ok(());
                };
                let Some(to) = integer(self.at(target)) else {
                    return Ok(());
                };
                if key == to {
                    return Ok(());
                }
                copy.id.key = to;
                copy
            }
            Panel {
                columns,
                rows,
                edit,
                ..
            } => {
                let Some(mut table) = Table::new(
                    &pool.style,
                    columns.map(|f| self.at(f)),
                    rows.map(|f| self.at(f)),
                ) else {
                    return Ok(());
                };
                if let Some(i) = edit {
                    table.apply(
                        self,
                        self.plan.table_edits.get(i).ok_or(SceneError::Layout)?,
                    )?;
                }
                create(Geometry::Table(Arc::new(table)))
            }
            Grid { edit, .. } => {
                let Some(i) = state.index(id) else {
                    return Ok(());
                };
                let d = Arc::make_mut(&mut Arc::make_mut(&mut state.pools[id.pool])[i]);
                if let Geometry::Table(t) = &mut d.geometry {
                    Arc::make_mut(t).apply(
                        self,
                        self.plan.table_edits.get(edit).ok_or(SceneError::Layout)?,
                    )?;
                }
                return Ok(());
            }
            Link { first, second, .. } => {
                let ObjectStyle::Linefill {
                    first: a,
                    second: b,
                    line_owners,
                } = pool.style
                else {
                    return Err(SceneError::Layout);
                };
                let endpoint = |pos, default, field| {
                    let h = state.owner(
                        default,
                        line_owners.map(|m| m[pos]),
                        integer(self.at(field))?,
                    )?;
                    state.get(h).map(|_| h)
                };
                let (Some(a), Some(b)) = (endpoint(0, a, first), endpoint(1, b, second)) else {
                    return Ok(());
                };
                if a.key == b.key {
                    return Ok(());
                }
                if *dirty_lines {
                    state.retain_links(self.plan);
                    *dirty_lines = false;
                }
                let mut d = create(Geometry::Linefill(a, b));
                if let Some(f) = cmd.color {
                    d.style.color = self.color(f);
                }
                Arc::make_mut(&mut state.pools[id.pool]).retain(|link|{
                    !matches!(link.geometry,Geometry::Linefill(x,y) if (a==x && b==y)||(a==y && b==x))
                });
                d
            }
            Set { .. } | Put { .. } | Path { .. } => {
                let mut d = if matches!(cmd.action, Set { .. }) {
                    let Some(old) = state.get(id) else {
                        return Ok(());
                    };
                    old.clone()
                } else {
                    create(Geometry::Label(Vertex {
                        x: Anchor::Missing,
                        price: None,
                    }))
                };
                // Include scratch storage and the temporary path before the
                // resulting Arc is charged by put(). Bound count before math.
                let _scratch = if let Path {
                    count,
                    limit,
                    packed,
                    ..
                } = cmd.action
                {
                    let Some(n) = integer(self.at(count))
                        .and_then(|n| usize::try_from(n).ok())
                        .filter(|&n| n <= limit.min(MAX_PATH_POINTS))
                    else {
                        return Ok(());
                    };
                    let stride = if cmd.xloc_code.is_some() { 3 } else { 2 };
                    let decoded = if packed {
                        (n * stride).max(4).next_power_of_two() * size_of::<Option<f64>>()
                    } else {
                        0
                    };
                    Some(super::reserve(decoded + 2 * n * size_of::<Vertex>())?)
                } else {
                    None
                };
                if self.vertices(cmd, pool, &mut d).is_none() {
                    return Ok(());
                }
                d
            }
        };
        state.put(drawing, pool)
    }
}
