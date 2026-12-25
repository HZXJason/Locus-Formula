//! Project the possible results of a selector without evaluating its
//! conditions or replaying assignments. The original register still chooses
//! the result at runtime. Only pure operations can be distributed over arms.
use super::super::{strings::Op, BinaryOp, MathUnaryOp};
use super::{error, Compiler, FormulaError, IrOp, Reg, Span, MAX_TARGETS};

// Intern the path from a choice to the bar where its result is read.
// Only identical paths can exclude the opposite branch in a paired menu.
// At compile time there are no actual bar numbers or sample values yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Read {
    Lag(usize),
    Offset(Reg, usize),
    Event(Reg, usize),
    Held(Reg),
    SignedIndex(usize),
}

fn sampled(op: IrOp) -> Option<(Reg, Read)> {
    match op {
        IrOp::Ref { src, lag } => Some((src, Read::Lag(lag))),
        IrOp::History { src, index, limit } => Some((src, Read::Offset(index, limit))),
        IrOp::ValueWhen {
            src,
            cond,
            occurrence,
        } => Some((src, Read::Event(cond, occurrence))),
        IrOp::Hold { src, when } => Some((src, Read::Held(when))),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct ReadPaths(std::collections::HashMap<(usize, Read), usize>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Selector {
    Test(Reg, bool, usize),
    Index(Reg, u16, usize),
    Any,
}

impl Selector {
    pub(super) fn indexed(
        index: Reg,
        slot: u16,
        signed_size: Option<usize>,
        paths: &mut ReadPaths,
    ) -> Self {
        let key = Self::Index(index, slot, 0);
        // A negative index addresses different slots in two lists of
        // unequal lengths, even when both reads use the same expression.
        signed_size.map_or(key, |size| key.sampled(paths, Read::SignedIndex(size)))
    }

    fn sampled(mut self, paths: &mut ReadPaths, read: Read) -> Self {
        if let Self::Test(_, _, path) | Self::Index(_, _, path) = &mut self {
            let next = paths.0.len() + 1; // zero denotes the current observation
            *path = *paths.0.entry((*path, read)).or_insert(next);
        }
        self
    }

    // Preserve a common gate through conversions and concatenation. This
    // avoids opening nonexistent cross pairs from two parallel menus.
    pub(super) fn intersect(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Test(a, x, t), Self::Test(b, y, u)) if t == u && a == b && x != y => None,
            (Self::Index(a, x, t), Self::Index(b, y, u)) if t == u && a == b && x != y => None,
            (Self::Any, x) | (x, Self::Any) => Some(x),
            (a, b) if a == b => Some(a),
            _ => Some(Self::Any),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Leaf {
    pub reg: Reg,
    pub selector: Selector,
}

fn operands(op: IrOp) -> Option<(Reg, Option<Reg>)> {
    match op {
        IrOp::Nz { src, fallback } => Some((src, Some(fallback))),
        IrOp::If { then_r, else_r, .. } => Some((then_r, Some(else_r))),
        IrOp::Select {
            selected, fallback, ..
        } => Some((selected, Some(fallback))),
        IrOp::Text {
            op:
                Op::Symbol(_)
                | Op::Concat
                | Op::Replace { .. }
                | Op::Lower
                | Op::Upper
                | Op::Trim
                | Op::FromSeconds
                | Op::Number
                | Op::Parse,
            src,
            arg,
        } => Some((src, arg)),
        IrOp::MathUnary {
            op: MathUnaryOp::Int,
            src,
        } => Some((src, None)),
        IrOp::Binary {
            op:
                BinaryOp::Add
                | BinaryOp::Sub
                | BinaryOp::Mul
                | BinaryOp::Div
                | BinaryOp::Mod
                | BinaryOp::FloorMod,
            lhs,
            rhs,
        } => Some((lhs, Some(rhs))),
        _ => sampled(op).map(|(src, _)| (src, None)),
    }
}

impl Compiler<'_> {
    pub(super) fn request_leaves(
        &mut self,
        root: Reg,
        at: Span,
        paths: &mut ReadPaths,
    ) -> Result<Vec<Leaf>, FormulaError> {
        let mut selected = vec![false; usize::from(root) + 1];
        let split = |c: &Self, i: usize| {
            let op = c.ops[i];
            // Resolve chart-only intervals and ticker substitutions once at
            // binding. Splitting a target or its replacement here would also
            // subscribe to branches excluded by the chart symbol.
            if matches!(
                op,
                IrOp::Text {
                    op: Op::FromSeconds | Op::Replace { .. },
                    ..
                }
            ) && c.scalars.qualifier(i as Reg) != super::super::Qualifier::Series
            {
                None
            } else {
                operands(op)
            }
        };
        let mut menus = std::collections::HashMap::new();
        selected[usize::from(root)] = true;
        for i in (0..selected.len()).rev() {
            if !selected[i] {
                continue;
            }
            if let Some((a, b)) = split(self, i) {
                selected[usize::from(a)] = true;
                if let Some(b) = b {
                    selected[usize::from(b)] = true;
                }
                continue;
            }
            if let Some(menu) = self.request_menu(self.ops[i], at, paths, &mut menus)? {
                menus.insert(i, menu);
            }
            if let Some(menu) = menus.get(&i) {
                for leaf in menu {
                    // A seed or edit refers to an earlier SSA expression.
                    // STRSPLIT materializes fresh constants during planning.
                    if usize::from(leaf.reg) < i {
                        selected[usize::from(leaf.reg)] = true;
                    }
                }
            }
        }
        let mut values: Vec<Vec<Leaf>> = vec![Vec::new(); selected.len()];
        for (i, needed) in selected.into_iter().enumerate() {
            if !needed {
                continue;
            }
            let op = self.ops[i];
            let mut out: Vec<Leaf> = Vec::new();
            let mut add = |c: &Self, reg: Reg, selector: Selector| -> Result<(), FormulaError> {
                let def = c.ops[usize::from(reg)];
                if matches!(def,IrOp::Const(v) if !v.value().is_finite()) {
                    return Ok(());
                }
                if let Some(old) = out.iter_mut().find(|v| {
                    v.reg == reg
                        || (matches!(def, IrOp::Const(_) | IrOp::Bar(_))
                            && c.ops[usize::from(v.reg)] == def)
                }) {
                    if old.selector != selector {
                        old.selector = Selector::Any;
                    }
                    return Ok(());
                }
                if out.len() >= MAX_TARGETS {
                    return Err(error(at, "REQUEST has more than 128 target alternatives"));
                }
                out.push(Leaf { reg, selector });
                Ok(())
            };
            if let Some((a, b)) = split(self, i) {
                let left = &values[usize::from(a)];
                let right = b.map(|r| &values[usize::from(r)]);
                if let Some((_, read)) = sampled(op) {
                    // The original SSA read remains the runtime guard. Only
                    // enumerate possible values here, leaving missing history
                    // distinct from an empty (inherit-symbol) string.
                    for leaf in left {
                        add(self, leaf.reg, leaf.selector.sampled(paths, read))?;
                    }
                    values[i] = out;
                    continue;
                }
                match op {
                    IrOp::Nz { .. } => {
                        for leaf in left.iter().chain(right.unwrap()) {
                            add(self, leaf.reg, leaf.selector)?;
                        }
                    }
                    IrOp::If { cond, .. } => {
                        for (arm, flag) in [(left, true), (right.unwrap(), false)] {
                            for leaf in arm {
                                let gate = Selector::Test(cond, flag, 0);
                                if gate.intersect(leaf.selector).is_some() {
                                    add(self, leaf.reg, gate)?;
                                }
                            }
                        }
                    }
                    IrOp::Select { index, slot, .. } => {
                        for leaf in left {
                            add(self, leaf.reg, Selector::Index(index, slot, 0))?;
                        }
                        for leaf in right.unwrap() {
                            add(self, leaf.reg, leaf.selector)?;
                        }
                    }
                    _ => {
                        for x in left {
                            let mut emit =
                                |c: &mut Self, y: Option<Leaf>| -> Result<(), FormulaError> {
                                    let Some(gate) = x
                                        .selector
                                        .intersect(y.map_or(Selector::Any, |v| v.selector))
                                    else {
                                        return Ok(());
                                    };
                                    let rhs = y.map(|v| v.reg);
                                    let r = if x.reg == a && b == rhs {
                                        i as Reg
                                    } else {
                                        match op {
                                            IrOp::Text { op, .. } => {
                                                c.text_op(op, x.reg, rhs, at)?
                                            }
                                            IrOp::MathUnary { op, .. } => {
                                                c.emit_math_unary(op, x.reg, at)?
                                            }
                                            IrOp::Binary { op, .. } => {
                                                c.binary_expr(op, x.reg, rhs.unwrap(), at)?
                                            }
                                            _ => unreachable!(),
                                        }
                                    };
                                    add(c, r, gate)
                                };
                            if let Some(right) = right {
                                for &y in right {
                                    emit(self, Some(y))?;
                                }
                            } else {
                                emit(self, None)?;
                            }
                        }
                    }
                }
            } else if let Some(menu) = menus.remove(&i) {
                for item in menu {
                    let r = usize::from(item.reg);
                    if r < i {
                        // The original write may be from an older bar.
                        // A predicate at the write site is not a current gate.
                        for leaf in &values[r] {
                            add(self, leaf.reg, item.selector)?;
                        }
                    } else {
                        add(self, item.reg, item.selector)?;
                    }
                }
            } else {
                add(self, i as Reg, Selector::Any)?;
            }
            values[i] = out;
        }
        Ok(values.pop().unwrap())
    }
}
