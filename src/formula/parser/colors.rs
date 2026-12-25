//! Typed, fixed-size color operators. Nonnegative values are literal slots.
//! The negative range -(1 + RRGGBBAA) transports all other colors exactly.
//! Reuse literal IDs so comparisons, list keys and record fields agree.
use super::{Compiler, Expr, FormulaError, IrOp, Qualifier, Reg, Scalar, Span};
use std::{collections::HashMap, sync::Arc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Palette {
    colors: Vec<u32>,
    ids: HashMap<u32, usize>,
}

impl Palette {
    pub(super) fn compile(compiler: &Compiler<'_>) -> Option<Arc<Self>> {
        needed(&compiler.ops).then(|| Arc::new(Self::new(&compiler.scalars.colors)))
    }

    fn new(colors: &[String]) -> Self {
        let colors: Vec<_> = colors
            .iter()
            .map(|hex| {
                let raw = u32::from_str_radix(&hex[1..], 16).expect("normalized RGB literal");
                if hex.len() == 7 {
                    raw << 8 | 0xff
                } else {
                    raw
                }
            })
            .collect();
        let ids = colors
            .iter()
            .enumerate()
            .map(|(i, &value)| (value, i + 1))
            .collect();
        Self { colors, ids }
    }

    fn encode(&self, rgba: [u8; 4]) -> f64 {
        let raw = u32::from_be_bytes(rgba);
        self.ids
            .get(&raw)
            .map_or(-1. - f64::from(raw), |&id| id as f64)
    }

    fn decode(&self, id: f64) -> Option<[u8; 4]> {
        if !id.is_finite() || id.fract() != 0. {
            return None;
        }
        if (-4294967296. ..=-1.).contains(&id) {
            Some(((-1. - id) as u32).to_be_bytes())
        } else {
            self.colors
                .get((id as usize).checked_sub(1)?)
                .map(|v| v.to_be_bytes())
        }
    }
}

pub(crate) fn needed(ops: &[IrOp]) -> bool {
    ops.iter().any(|op| matches!(op, IrOp::Color(_)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Op {
    Rgb([Reg; 4]),
    New([Reg; 2]),
    Channel(Reg, u8),
    Gradient([Reg; 5]),
}

fn byte(value: f64) -> Option<u8> {
    value
        .is_finite()
        .then(|| value.clamp(0., 255.).round() as u8)
}

fn alpha(transparency: f64) -> Option<u8> {
    byte((100. - transparency.clamp(0., 100.)) * 255. / 100.)
}

impl Op {
    pub(super) fn kind(self) -> Scalar {
        if matches!(self, Self::Channel(..)) {
            Scalar::Float
        } else {
            Scalar::Color
        }
    }

    pub(crate) fn inputs(&mut self) -> &mut [Reg] {
        match self {
            Self::Rgb(v) => v,
            Self::New(v) => v,
            Self::Gradient(v) => v,
            Self::Channel(r, _) => std::slice::from_mut(r),
        }
    }

    pub(super) fn qualifier(mut self, compiler: &super::scalars::Scalars) -> Qualifier {
        if matches!(self, Self::Gradient(_)) {
            return Qualifier::Series;
        }
        self.inputs()
            .iter()
            .map(|&r| compiler.qualifier(r))
            .max()
            .unwrap()
    }

    pub(crate) fn eval(self, colors: &Palette, read: impl Fn(Reg) -> f64) -> Option<f64> {
        match self {
            Self::Channel(src, component) => {
                let c = colors.decode(read(src))?;
                Some(if component == 3 {
                    100. * f64::from(255 - c[3]) / 255.
                } else {
                    f64::from(c[component as usize])
                })
            }
            Self::Rgb([r, g, b, t]) => Some(colors.encode([
                byte(read(r))?,
                byte(read(g))?,
                byte(read(b))?,
                alpha(read(t))?,
            ])),
            Self::New([src, t]) => {
                let mut c = colors.decode(read(src))?;
                c[3] = alpha(read(t))?;
                Some(colors.encode(c))
            }
            Self::Gradient([v, low, high, from, to]) => {
                let [v, low, high] = [v, low, high].map(&read);
                if !v.is_finite() || !low.is_finite() || !high.is_finite() || low >= high {
                    return None;
                }
                let x = read(from);
                let y = read(to);
                if v <= low {
                    return Some(x);
                }
                if v >= high {
                    return Some(y);
                }
                let (a, b) = match (colors.decode(x), colors.decode(y)) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(a), None) => (a, [a[0], a[1], a[2], 0]),
                    (None, Some(b)) => ([b[0], b[1], b[2], 0], b),
                    _ => return None,
                };
                let mix = (v - low) / (high - low);
                let mut rgba = [0; 4];
                for i in 0..4 {
                    rgba[i] = byte(f64::from(a[i]) + mix * (f64::from(b[i]) - f64::from(a[i])))?;
                }
                Some(colors.encode(rgba))
            }
        }
    }
}

impl Compiler<'_> {
    pub(super) fn color_call(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let mut regs = [0; 5];
        for (i, expr) in args.iter().enumerate() {
            let reg = self.scalar_expr(expr)?;
            let color = match name {
                "RGB" => false,
                "COLORNEW" => i == 0,
                "GRADIENT" => i >= 3,
                _ => true,
            };
            let kind = if color { Scalar::Color } else { Scalar::Float };
            regs[i] = self.checked_scalar(name, Some(kind), reg, expr.span())?;
        }
        let [a, b, c, d, _] = regs;
        let op = match name {
            "RGB" => Op::Rgb([
                a,
                b,
                c,
                if args.len() == 3 {
                    self.emit_const(0., span)?
                } else {
                    d
                },
            ]),
            "COLORNEW" => Op::New([a, b]),
            "COLORR" => Op::Channel(a, 0),
            "COLORG" => Op::Channel(a, 1),
            "COLORB" => Op::Channel(a, 2),
            "COLORT" => Op::Channel(a, 3),
            "GRADIENT" => Op::Gradient(regs),
            _ => unreachable!("checked color builtin"),
        };
        // INPUT must never change the catalog's literal dictionary order.
        let mut inputs = op;
        if op.qualifier(&self.scalars) == Qualifier::Const
            && inputs
                .inputs()
                .iter()
                .all(|&r| self.const_value(r).is_some())
        {
            let palette = Palette::new(&self.scalars.colors);
            let value = op
                .eval(&palette, |r| self.const_value(r).unwrap())
                .unwrap_or(f64::NAN);
            if op.kind() == Scalar::Color && value < 0. {
                return self.color_literal(&format!("#{:08x}", (-1. - value) as u32), span);
            }
            return self.typed_constant(value, op.kind(), span);
        }
        self.emit(IrOp::Color(op), span)
    }
}
