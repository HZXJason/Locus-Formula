//! Pool defaults are static. Per-key changes can depend on a series of
//! direction strings. Lower them once to a small mask in ordinary SSA.
use super::queries::Axis;
use super::{error, BinaryOp, Compiler, Expr, FormulaError, IrOp, ObjectColumn, Scalar};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
/// How a renderer should extend a line or box. The discriminant is also the numeric value of
/// dynamic extension operands.
pub enum Extension {
    /// Draw only between the two anchors.
    None = 0,
    /// Continue past the leftmost anchor.
    Left = 1,
    /// Continue past the rightmost anchor.
    Right = 2,
    /// Continue in both directions.
    Both = 3,
}

impl Extension {
    const VALUES: [(&'static str, Self); 4] = [
        ("NONE", Self::None),
        ("LEFT", Self::Left),
        ("RIGHT", Self::Right),
        ("BOTH", Self::Both),
    ];

    pub(in super::super) fn literal(expr: &Expr) -> Option<Self> {
        let (Expr::Str(name, _) | Expr::Ident(name, _)) = expr else {
            return None;
        };
        Self::named(name)
    }

    fn named(name: &str) -> Option<Self> {
        Self::VALUES
            .into_iter()
            .find(|(s, _)| name.eq_ignore_ascii_case(s))
            .map(|(_, mode)| mode)
    }

    fn invalid(expr: &Expr) -> FormulaError {
        error(expr.span(), "EXTEND expects NONE, LEFT, RIGHT or BOTH")
    }
}

pub(super) struct Options<'a> {
    pub args: &'a [Expr],
    pub axis: Axis,
    pub extend: Option<Extension>,
    pub auto_ids: bool,
    pub style_code: Option<u8>,
    pub yloc: Option<u8>,
    pub typography: super::Typography,
    pub text: Option<String>,
    pub text_color: Option<String>,
    pub tooltip: Option<String>,
}

pub(super) fn options<'a>(kind: &str, args: &'a [Expr]) -> Result<Options<'a>, FormulaError> {
    let index = args
        .iter()
        .position(|e| matches!(e, Expr::Named { .. }))
        .unwrap_or(args.len());
    let mut axis = None;
    let mut auto = None;
    let mut extend = None;
    let mut style_code = None;
    let mut yloc = None;
    let mut typography = super::Typography::default();
    let (mut text, mut text_color) = (None, None);
    let mut tooltip = None;
    for arg in &args[index..] {
        let Expr::Named { name, value, span } = arg else {
            return Err(error(
                arg.span(),
                "Place drawing options after positional arguments",
            ));
        };
        if matches!(kind, "LABELS" | "BOXES")
            && typography.apply(name, value, kind == "BOXES", None)?
        {
            continue;
        }
        match name.as_str() {
            "TOOLTIP" if kind == "LABELS" => {
                if tooltip.is_some() {
                    return Err(error(*span, "Duplicate TOOLTIP option"));
                }
                let Expr::Str(s, _) = value.as_ref() else {
                    return Err(error(*span, "LABELS tooltip must be a string literal"));
                };
                tooltip = Some(s.clone());
            }
            "TEXT" if kind == "BOXES" && text.is_none() => {
                let Expr::Str(s, _) = value.as_ref() else {
                    return Err(error(*span, "BOXES text must be a string literal"));
                };
                text = Some(s.clone());
            }
            "TEXT_COLOR" if kind == "BOXES" && text_color.is_none() => {
                text_color = Some(super::color(value)?)
            }
            "TEXT" | "TEXT_COLOR" if kind == "BOXES" => {
                return Err(error(*span, format!("Duplicate {name} option")))
            }
            "YLOC" if kind == "LABELS" => {
                if yloc.is_some() {
                    return Err(error(*span, "Duplicate YLOC option"));
                }
                yloc = Some(super::styles::Style::Location.pool_style(value)?);
            }
            "STYLE" => {
                let group = super::styles::Style::for_kind(kind)
                    .ok_or_else(|| error(*span, format!("Unknown {kind} option 'STYLE'")))?;
                if style_code.is_some() {
                    return Err(error(*span, "Duplicate STYLE option"));
                }
                style_code = Some(group.pool_style(value)?);
            }
            "XLOC" if kind == "TABLES" => return Err(error(*span, "TABLES uses screen positions")),
            "XLOC" if axis.is_none() => {
                axis = Some(match super::pool_keyword(value).as_deref() {
                    Some("BAR_INDEX") => Axis::BarIndex,
                    Some("BAR_TIME") => Axis::BarTime,
                    Some("TIMESTAMP") => Axis::Timestamp,
                    _ => {
                        return Err(error(
                            value.span(),
                            "XLOC expects BAR_INDEX, BAR_TIME or TIMESTAMP",
                        ))
                    }
                });
            }
            "EXTEND" if matches!(kind, "LABELS" | "POLYLINES" | "TABLES") => {
                return Err(error(*span, "EXTEND only applies to LINES and BOXES"))
            }
            "EXTEND" if extend.is_none() => {
                let default = super::pool_keyword(value)
                    .as_deref()
                    .and_then(Extension::named);
                extend = Some(default.ok_or_else(|| Extension::invalid(value))?);
            }
            "IDS" if auto.is_none() => {
                auto = Some(match super::pool_keyword(value).as_deref() {
                    Some("AUTO") => true,
                    Some("MANUAL") => false,
                    _ => return Err(error(value.span(), "IDS expects AUTO or MANUAL")),
                });
            }
            "IDS" | "EXTEND" | "XLOC" => {
                return Err(error(*span, format!("Duplicate {name} option")))
            }
            _ => return Err(error(*span, format!("Unknown {kind} option '{name}'"))),
        }
    }
    Ok(Options {
        args: &args[..index],
        axis: axis.unwrap_or(if kind == "POLYLINES" {
            Axis::BarIndex
        } else {
            Axis::BarTime
        }),
        extend,
        style_code,
        yloc,
        typography,
        text,
        text_color,
        tooltip,
        auto_ids: auto.unwrap_or(matches!(kind, "LINEFILLS" | "POLYLINES" | "TABLES")),
    })
}

impl Compiler<'_> {
    pub(super) fn extension_column(&mut self, expr: &Expr) -> Result<usize, FormulaError> {
        if let Some(mode) = Extension::literal(expr) {
            let field = self.objects.plan.columns.len();
            self.objects
                .plan
                .columns
                .push(ObjectColumn::Literal(mode as u8 as f64));
            return Ok(field);
        }
        if matches!(expr, Expr::Str(..)) {
            return Err(Extension::invalid(expr));
        }
        let span = expr.span();
        let input = self.scalar_expr(expr)?;
        if !matches!(self.scalars.get(input), Scalar::Text | Scalar::Missing) {
            return Err(Extension::invalid(expr));
        }
        // Unknown directions reject the entire edit in the chart and the
        // native bank, even if other fields in the same command were valid.
        let mut result = self.emit_const(f64::NAN, span)?;
        for (name, mode) in Extension::VALUES {
            let text = self.string_literal(name, span)?;
            let cond = self.binary_expr(BinaryOp::Eq, input, text, span)?;
            let flag = self.emit_const(mode as u8 as f64, span)?;
            result = self.emit(
                IrOp::If {
                    cond,
                    then_r: flag,
                    else_r: result,
                },
                span,
            )?;
        }
        Ok(self.event_column(result, false, span))
    }
}
