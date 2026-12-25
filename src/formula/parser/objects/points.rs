//! Materialize coordinates at the drawing statement, never a mutable record
//! handle in a chart column. Both coordinate forms reuse ordered PUT/SET.
use super::{
    error, Compiler, Expr, FormulaError, ObjectAction, ObjectCommand, ObjectStyle, Scalar,
};

enum Anchor {
    Columns([usize; 2]),
    Point(super::super::records::Point),
}

impl Compiler<'_> {
    pub(super) fn point_columns(
        &mut self,
        pool: usize,
        expr: &Expr,
    ) -> Result<[usize; 2], FormulaError> {
        let indexed = self.objects.plan.pools[pool].index_base.is_some();
        let values = self.point_values(expr, indexed)?;
        Ok(values.map(|r| self.event_column(r, false, expr.span())))
    }

    pub(super) fn point_x_column(
        &mut self,
        point: super::super::records::Point,
        mode: super::Reg,
    ) -> Result<usize, FormulaError> {
        // BAR_INDEX = 0. Both exact and unrestricted UTC use TIME.
        let x = self.emit(
            super::IrOp::If {
                cond: mode,
                then_r: point.time,
                else_r: point.index,
            },
            point.span,
        )?;
        Ok(self.event_column(x, false, point.span))
    }

    pub(super) fn put_command(
        &mut self,
        pool: usize,
        when: usize,
        key: usize,
        points: bool,
        args: &[Expr],
    ) -> Result<ObjectCommand, FormulaError> {
        // The argument slice begins at the first coordinate or point.
        let label = matches!(
            self.objects.plan.pools[pool].style,
            ObjectStyle::Label { .. }
        );
        let area = matches!(self.objects.plan.pools[pool].style, ObjectStyle::Box { .. });
        let at = args[0].span();
        let at_option = args
            .iter()
            .position(|a| matches!(a, Expr::Named { .. }))
            .unwrap_or(args.len());
        let (args, options) = args.split_at(at_option);
        let n = if points { 1 } else { 2 };
        let valid = match self.objects.plan.pools[pool].style {
            ObjectStyle::Label { .. } => (n..=n + 3).contains(&args.len()),
            ObjectStyle::Line { .. } => (2 * n..=2 * n + 1).contains(&args.len()),
            ObjectStyle::Box { .. } => (2 * n..=2 * n + 2).contains(&args.len()),
            _ => false,
        };
        if !valid {
            return Err(error(
                at,
                "Expected coordinates or points, optional colors and named drawing options",
            ));
        }
        let choose_axis = options
            .iter()
            .any(|a| matches!(a, Expr::Named{name,..} if name=="XLOC"));
        let mut coordinate = |i: usize| -> Result<Anchor, FormulaError> {
            Ok(if points && choose_axis {
                Anchor::Point(self.variable_point(&args[i])?)
            } else if points {
                Anchor::Columns(self.point_columns(pool, &args[i])?)
            } else {
                Anchor::Columns([
                    self.object_column(&args[i], false)?,
                    self.object_column(&args[i + 1], false)?,
                ])
            })
        };
        let first = coordinate(0)?;
        let second = (!label).then(|| coordinate(n)).transpose()?;
        let next = if label { n } else { 2 * n };
        let mut text_color = None;
        let mut tooltip = None;
        let mut force_overlay = None;
        let mut text = if label {
            self.object_symbol(args.get(next), Scalar::Text)?
        } else {
            None
        };
        let ink = next + usize::from(label);
        let mut color = self.object_symbol(args.get(ink), Scalar::Color)?;
        let mut fill = self.object_symbol(args.get(ink + 1), Scalar::Color)?;
        let (mut width, mut extend) = (None, None);
        let mut style_code = None;
        let mut yloc_code = None;
        let mut xloc_code = None;
        let mut typography = super::Typography::default();
        for arg in options {
            let Expr::Named { name, value, span } = arg else {
                return Err(error(arg.span(), "Place named drawing options last"));
            };
            if (label || area) && typography.apply(name, value, area, Some(self))? {
                continue;
            }
            match name.as_str() {
                "FORCE_OVERLAY" if force_overlay.is_none() => {
                    force_overlay = Some(self.plot_bool(value, name)?);
                }
                "TOOLTIP" if label && tooltip.is_none() => {
                    tooltip = self.object_symbol(Some(value), Scalar::Text)?
                }
                "TEXT" if (area || label) && text.is_none() => {
                    text = self.object_symbol(Some(value), Scalar::Text)?
                }
                "COLOR" if color.is_none() => {
                    color = self.object_symbol(Some(value), Scalar::Color)?
                }
                "FILL" if (area || label) && fill.is_none() => {
                    fill = self.object_symbol(Some(value), Scalar::Color)?
                }
                "WIDTH" if !label && width.is_none() => {
                    if super::eval_const_number(value).is_ok() {
                        super::integer(value, 6, "Stroke width")?;
                    }
                    width = Some(self.object_column(value, false)?);
                }
                "EXTEND" if !label && extend.is_none() => {
                    extend = Some(self.extension_column(value)?)
                }
                "TEXT_COLOR" if area && text_color.is_none() => {
                    text_color = self.object_symbol(Some(value), Scalar::Color)?
                }
                "STYLE" if style_code.is_none() => {
                    style_code = Some(self.drawing_style_column(pool, value)?)
                }
                "XLOC" if xloc_code.is_none() => xloc_code = Some(self.xloc_column(pool, value)?),
                "YLOC" if label && yloc_code.is_none() => {
                    yloc_code = Some(self.style_column(super::Style::Location, value)?)
                }
                _ => {
                    return Err(error(
                        *span,
                        format!("Unknown or duplicate drawing option '{name}'"),
                    ))
                }
            }
        }
        let mut resolve = |anchor| -> Result<[usize; 2], FormulaError> {
            match anchor {
                Anchor::Columns(xy) => Ok(xy),
                Anchor::Point(p) => {
                    let mode = self.event_reg(xloc_code.expect("validated XLOC"), at)?;
                    Ok([
                        self.point_x_column(p, mode)?,
                        self.event_column(p.price, false, p.span),
                    ])
                }
            }
        };
        let [time, price] = resolve(first)?;
        let end = second.map(resolve).transpose()?;
        Ok(ObjectCommand {
            owners: None,
            style_code,
            xloc_code,
            yloc_code,
            typography,
            pool,
            when,
            action: ObjectAction::Put {
                key,
                time,
                price,
                end,
                width,
                extend,
            },
            text,
            text_color,
            tooltip,
            force_overlay,
            color,
            fill,
        })
    }
}

impl Compiler<'_> {
    fn path_option(
        &mut self,
        expr: Option<&Expr>,
        kind: Scalar,
    ) -> Result<Option<usize>, FormulaError> {
        let Some(expr) = expr else {
            return Ok(None);
        };
        let r = self.scalar_expr(expr)?;
        let r = self.checked_scalar("Polyline style", Some(kind), r, expr.span())?;
        Ok(Some(self.event_column(r, false, expr.span())))
    }

    pub(super) fn path_command(
        &mut self,
        pool: usize,
        key: usize,
        args: &[Expr],
    ) -> Result<ObjectCommand, FormulaError> {
        let span = args[0].span();
        let first_option = args
            .iter()
            .position(|a| matches!(a, Expr::Named { .. }))
            .unwrap_or(args.len());
        let (args, options) = args.split_at(first_option);
        if !(1..=7).contains(&args.len()) {
            return Err(error(span, "NEWPOLYLINE expects a LIST of chart points"));
        }
        let super::Binding::List(list) = self.binding(&args[0])? else {
            return Err(error(span, "NEWPOLYLINE expects a LIST of chart points"));
        };
        let records = self
            .list_pool(list)
            .ok_or_else(|| error(span, "NEWPOLYLINE expects a LIST of chart points"))?;
        let limit = self.storage_capacity(list);
        if limit > super::MAX_PATH_POINTS {
            return Err(error(
                span,
                format!(
                    "A polyline accepts at most {} points",
                    super::MAX_PATH_POINTS
                ),
            ));
        }
        if self.objects.path_points + limit > super::MAX_PATH_VERTICES {
            return Err(error(
                span,
                format!(
                    "Polyline point lists reserve at most {} vertices per formula",
                    super::MAX_PATH_VERTICES
                ),
            ));
        }
        self.objects.path_points += limit;
        let packed = self.objects.path_points > super::MAX_INLINE_PATH_POINTS;
        let indexed = self.objects.plan.pools[pool].index_base.is_some();
        let count = self.read_list(list, None, span)?;
        let count = self.event_column(count, false, span);
        let mut points = self.objects.plan.columns.len();
        let choose_axis = options
            .iter()
            .any(|a| matches!(a, Expr::Named{name,..} if name=="XLOC"));
        let mut frozen = Vec::new();
        // Snapshot fields before later calls can change a point, shift the
        // list, or clear and reuse the original allocation. The dynamic mode
        // is evaluated later, so retain both possible X registers for now.
        if packed {
            let r = self.path_snapshot(list, records, indexed, choose_axis, span)?;
            self.event_column(r, false, span);
        } else {
            for i in 0..limit {
                let index = self.emit_const(i as f64, span)?;
                let id = self.read_list(list, Some(index), span)?;
                if choose_axis {
                    frozen.push(self.variable_point_fields(records, id, span)?);
                } else {
                    for r in self.point_fields(records, id, indexed, span)? {
                        self.event_column(r, false, span);
                    }
                }
            }
        }
        let mut curved = self.path_option(args.get(1), Scalar::Bool)?;
        let mut closed = self.path_option(args.get(2), Scalar::Bool)?;
        let mut color = self.object_symbol(args.get(3), Scalar::Color)?;
        let mut fill = self.object_symbol(args.get(4), Scalar::Color)?;
        let mut width = self.path_option(args.get(5), Scalar::Int)?;
        let dashed = self.path_option(args.get(6), Scalar::Bool)?;
        let mut style_code = None;
        let mut xloc_code = None;
        let mut force_overlay = None;
        for arg in options {
            let Expr::Named { name, value, span } = arg else {
                return Err(error(arg.span(), "Place named drawing options last"));
            };
            match name.as_str() {
                "CURVED" if curved.is_none() => {
                    curved = self.path_option(Some(value), Scalar::Bool)?
                }
                "CLOSED" if closed.is_none() => {
                    closed = self.path_option(Some(value), Scalar::Bool)?
                }
                "COLOR" if color.is_none() => {
                    color = self.object_symbol(Some(value), Scalar::Color)?
                }
                "FILL" if fill.is_none() => {
                    fill = self.object_symbol(Some(value), Scalar::Color)?
                }
                "WIDTH" if width.is_none() => width = self.path_option(Some(value), Scalar::Int)?,
                "XLOC" if xloc_code.is_none() => {
                    xloc_code = Some(self.xloc_column(pool, value)?);
                }
                "STYLE" if style_code.is_none() => {
                    style_code = Some(self.drawing_style_column(pool, value)?);
                }
                "FORCE_OVERLAY" if force_overlay.is_none() => {
                    force_overlay = Some(self.plot_bool(value, name)?);
                }
                _ => {
                    return Err(error(
                        *span,
                        format!("Unknown or duplicate drawing option '{name}'"),
                    ))
                }
            }
        }
        if let Some(field) = xloc_code.filter(|_| !packed) {
            let mode = self.event_reg(field, span)?;
            points = self.objects.plan.columns.len();
            for point in frozen {
                self.point_x_column(point, mode)?;
                self.event_column(point.price, false, span);
            }
        }
        Ok(ObjectCommand {
            owners: None,
            style_code,
            pool,
            when: key,
            yloc_code: None,
            xloc_code,
            typography: Default::default(),
            action: ObjectAction::Path {
                key,
                points,
                packed,
                count,
                limit,
                curved,
                closed,
                width,
                dashed,
            },
            text: None,
            text_color: None,
            force_overlay,
            tooltip: None,
            color,
            fill,
        })
    }
}
