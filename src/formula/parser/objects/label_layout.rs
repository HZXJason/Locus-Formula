use super::super::Qualifier;
use super::plots::plot_args;
use super::{error, Compiler, Expr, FormulaError, ObjectColumn, Scalar, Span};
use serde::{Deserialize, Serialize};

/// Instance-wide presentation. As with plot options, each setting indexes
/// ObjectPlan.columns so a shared catalog works for different input values.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelLayout {
    /// Boolean column requesting host-side overlap avoidance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_overlap: Option<usize>,
    /// Boolean column controlling whether the host should scale labels automatically.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_scale: Option<usize>,
    /// Corner radius operand, an integer from zero through 32 pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub radius: Option<usize>,
    /// Horizontal padding operand, an integer from zero through 32 pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub padding_x: Option<usize>,
    /// Vertical padding operand, an integer from zero through 32 pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub padding_y: Option<usize>,
    /// Outline width operand, an integer from zero through six pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border_width: Option<usize>,
    /// Color operand for the outline, using the plan's paint encoding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border_color: Option<usize>,
}

impl Compiler<'_> {
    pub(in super::super) fn label_layout(
        &mut self,
        args: &[Expr],
        at: Span,
    ) -> Result<(), FormulaError> {
        const KEYS: &[&str] = &[
            "AVOID_OVERLAP",
            "AUTO_SCALE",
            "RADIUS",
            "PADDING_X",
            "PADDING_Y",
            "BORDER_WIDTH",
            "BORDER_COLOR",
        ];
        if self.objects.plan.label_layout.is_some() {
            return Err(error(at, "Duplicate LABEL_LAYOUT"));
        }
        if args.is_empty() || args.iter().any(|e| !matches!(e, Expr::Named { .. })) {
            return Err(error(at, "LABEL_LAYOUT requires named arguments"));
        }
        let mut layout = LabelLayout::default();
        for (_, key, value) in plot_args("LABEL_LAYOUT", KEYS, args, 0, at)? {
            let (field, kind) = match key {
                "AVOID_OVERLAP" => (&mut layout.avoid_overlap, Scalar::Bool),
                "AUTO_SCALE" => (&mut layout.auto_scale, Scalar::Bool),
                "BORDER_COLOR" => (&mut layout.border_color, Scalar::Color),
                _ => {
                    let (target, max) = match key {
                        "RADIUS" => (&mut layout.radius, 32),
                        "PADDING_X" => (&mut layout.padding_x, 32),
                        "PADDING_Y" => (&mut layout.padding_y, 32),
                        "BORDER_WIDTH" => (&mut layout.border_width, 6),
                        _ => unreachable!(),
                    };
                    *target = Some(self.plot_integer(value, key, 0, max)?);
                    continue;
                }
            };
            let reg = self.scalar_expr(value)?;
            let q = self.scalars.qualifier(reg);
            if self.scalars.get(reg) != kind || q > Qualifier::Input {
                return Err(error(
                    value.span(),
                    format!("{key} expects a constant or INPUT {}", kind.name()),
                ));
            }
            *field = Some(match self.const_value(reg) {
                Some(n) if q == Qualifier::Const && n.is_finite() => {
                    let columns = &mut self.objects.plan.columns;
                    columns.push(ObjectColumn::Literal(n));
                    columns.len() - 1
                }
                _ => self.event_column(reg, false, value.span()),
            });
        }
        self.objects.plan.label_layout = Some(layout);
        Ok(())
    }
}
