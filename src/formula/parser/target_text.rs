//! Extract a pure target expression before opening any subscriptions.
//! Finite selector arms have already been separated by the caller. This
//! projection may read instrument and interval metadata, never a candle.
use super::{
    context::{Clock, Property},
    strings::{Value, MAX_BYTES, MAX_FOLDED_BYTES},
    BarField, Compiler, FormulaError, IrOp, Reg, Scalar, Span,
};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Step {
    Literal(Arc<str>),
    Op(IrOp),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(in crate::formula) struct TargetText(Arc<[Step]>);

#[derive(Default)]
struct Dictionary {
    entries: Vec<Arc<str>>,
    ids: HashMap<Arc<str>, usize>,
    bytes: usize,
}

impl Dictionary {
    fn id(&mut self, text: Arc<str>) -> Option<f64> {
        if let Some(id) = self.ids.get(&text) {
            return Some(*id as f64);
        }
        self.bytes += text.len();
        if text.len() > MAX_BYTES || self.bytes > MAX_FOLDED_BYTES {
            return None;
        }
        let id = self.entries.len();
        self.entries.push(Arc::clone(&text));
        self.ids.insert(text, id);
        Some(id as f64)
    }

    fn read(&self, value: f64) -> Option<&str> {
        if !value.is_finite() {
            return None;
        }
        self.entries.get(value as usize).map(AsRef::as_ref)
    }
}

impl TargetText {
    pub(super) fn compile(c: &Compiler<'_>, root: Reg, span: Span) -> Result<Self, FormulaError> {
        use IrOp::*;
        let fail = || {
            FormulaError::new(
                "REQUEST needs a finite target derived from settings, tickers or timeframes",
                span.line,
                span.col,
            )
        };
        let mut selected = vec![false; usize::from(root) + 1];
        selected[usize::from(root)] = true;
        for i in (0..selected.len()).rev() {
            if !selected[i] {
                continue;
            }
            let mut op = c.ops[i];
            match op {
                // The compact target dictionary remaps literal IDs and
                // owns no regex programs. Resolve these on a history clock.
                Text {
                    op: super::strings::Op::Date(_) | super::strings::Op::Match(_),
                    ..
                } => return Err(fail()),
                Const(_)
                | Unary { .. }
                | MathUnary { .. }
                | Binary { .. }
                | Max { .. }
                | Min { .. }
                | Nz { .. }
                | Select { .. }
                | If { .. }
                | Between { .. }
                | Clamp { .. }
                | Text { .. } => {}
                Bar(BarField::Property(_)) => {}
                _ => return Err(fail()),
            }
            op.inputs(|r| selected[usize::from(*r)] = true);
        }
        let mut remap = vec![0; selected.len()];
        let mut steps = Vec::new();
        let mut literals = HashMap::<usize, Arc<str>>::new();
        for (i, used) in selected.into_iter().enumerate() {
            if !used {
                continue;
            }
            let mut op = c.ops[i];
            op.inputs(|r| *r = remap[usize::from(*r)]);
            remap[i] = steps.len() as Reg;
            let step = match op {
                Const(v) if c.scalars.get(i as Reg) == Scalar::Text && v.value().is_finite() => {
                    let text = literals.entry(v.value() as usize);
                    let s = match text {
                        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                        std::collections::hash_map::Entry::Vacant(e) => e.insert(Arc::from(
                            c.scalars.literal_text(v.value()).ok_or_else(fail)?,
                        )),
                    };
                    Step::Literal(Arc::clone(s))
                }
                _ => Step::Op(op),
            };
            steps.push(step);
        }
        Ok(Self(steps.into()))
    }

    // Modifiers change the feed profile but never the market of an
    // explicit main-chart ID. A two-part string alone would lose it.
    pub(super) fn main_symbol(&self) -> bool {
        use super::tickers::SymbolOp;
        let mut step = self.0.last();
        loop {
            match step {
                Some(Step::Op(IrOp::Bar(BarField::Property(Property::MainTickerId)))) => {
                    return true
                }
                Some(Step::Op(IrOp::Text {
                    op:
                        super::strings::Op::Symbol(
                            SymbolOp::Modify
                            | SymbolOp::Adjust
                            | SymbolOp::Standard
                            | SymbolOp::HeikinAshi
                            | SymbolOp::LineBreak
                            | SymbolOp::Renko
                            | SymbolOp::Kagi
                            | SymbolOp::SizeStyle
                            | SymbolOp::RenkoWicks
                            | SymbolOp::PriceSource
                            | SymbolOp::PointFigure
                            | SymbolOp::BoxCount,
                        ),
                    src,
                    ..
                })) => {
                    step = self.0.get(usize::from(*src));
                }
                Some(Step::Op(IrOp::Text {
                    op: super::strings::Op::Symbol(SymbolOp::Inherit),
                    arg: Some(id),
                    ..
                })) => step = self.0.get(usize::from(*id)),
                _ => return false,
            }
        }
    }

    pub(super) fn literal(value: String) -> Self {
        Self(Arc::from([Step::Literal(Arc::from(value))]))
    }

    pub(super) fn is_literal(&self, value: &str) -> bool {
        matches!(self.0.as_ref(), [Step::Literal(text)] if text.eq_ignore_ascii_case(value))
    }

    pub(in crate::formula) fn len(&self) -> usize {
        self.0.len()
    }

    pub(in crate::formula) fn resolve(&self, clock: Clock<'_>) -> Option<String> {
        let mut regs = Vec::with_capacity(self.len());
        let mut dict = Dictionary::default();
        for step in self.0.iter() {
            let value = match step {
                Step::Literal(text) => dict.id(Arc::clone(text))?,
                Step::Op(IrOp::Const(v)) => v.value(),
                Step::Op(IrOp::Bar(BarField::Property(prop))) => {
                    if prop.kind() == Scalar::Text {
                        dict.id(prop.target_text(clock)?.into())?
                    } else {
                        prop.number(clock)
                    }
                }
                Step::Op(IrOp::Text { op, src, arg }) => {
                    let a = regs[usize::from(*src)];
                    let b = arg.map(|r| regs[usize::from(r)]);
                    match op.eval(a, b, &regs, |v| dict.read(v))? {
                        Value::Text(s) => dict.id(s.into())?,
                        Value::Numeric(n) => n,
                    }
                }
                Step::Op(op) => crate::formula::runtime::eval_numeric(op, &regs),
            };
            regs.push(value);
        }
        dict.read(*regs.last()?).map(str::to_owned)
    }
}
