//! An automatic drawing ID is unique across the formula. Its compiler type
//! carries the possible issuing pools, even through history and collections.
//! Numeric, manually chosen keys never take part in this dispatch.
use super::queries::Query;
use super::{
    error, BinaryOp, Binding, Builder, Compiler, Expr, FormulaError, IrOp, ObjectCommand,
    ObjectStyle, Reg, Scalar, Span, MAX_POOLS,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::formula::parser) struct Owners(u32);

impl Owners {
    pub(in crate::formula::parser) fn one(pool: usize) -> Self {
        const { assert!(MAX_POOLS <= u32::BITS as usize) };
        debug_assert!(pool < MAX_POOLS);
        Self(1 << pool)
    }

    pub(in crate::formula::parser) fn first(self) -> usize {
        self.0.trailing_zeros() as usize
    }

    pub(in crate::formula::parser) fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub(super) fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub(in crate::formula::parser) fn accepts(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub(in crate::formula::parser) fn mask(self) -> Option<u32> {
        (!self.0.is_power_of_two()).then_some(self.0)
    }

    pub(super) fn iter(self) -> impl Iterator<Item = usize> {
        let mut bits = self.0;
        std::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let pool = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            Some(pool)
        })
    }
}

impl ObjectStyle {
    pub(super) fn line_sources(&self) -> Option<[Owners; 2]> {
        let Self::Linefill {
            first,
            second,
            line_owners,
        } = *self
        else {
            return None;
        };
        Some(match line_owners {
            Some(pair) => pair.map(Owners),
            None => [first, second].map(Owners::one),
        })
    }

    pub(super) fn line_fill(pair: [Owners; 2]) -> Self {
        Self::Linefill {
            first: pair[0].first(),
            second: pair[1].first(),
            line_owners: pair
                .iter()
                .any(|s| s.mask().is_some())
                .then(|| pair.map(|s| s.0)),
        }
    }
}

impl ObjectCommand {
    pub(super) fn sources(self) -> Owners {
        self.owners
            .map(Owners)
            .unwrap_or_else(|| Owners::one(self.pool))
    }
}

impl Builder {
    pub(in crate::formula::parser) fn group_type(&self, key: &str) -> Option<Scalar> {
        self.plan
            .pools
            .iter()
            .enumerate()
            .filter(|(i, p)| p.auto_ids && self.group_name(*i) == key)
            .map(|(i, _)| Owners::one(i))
            .reduce(Owners::union)
            .map(Scalar::Handle)
    }

    pub(in crate::formula::parser) fn group_name(&self, pool: usize) -> &'static str {
        match self.pool_type(pool) {
            "LINES" => "LINE_ID",
            "LABELS" => "LABEL_ID",
            "BOXES" => "BOX_ID",
            "LINEFILLS" => "LINEFILL_ID",
            "POLYLINES" => "POLYLINE_ID",
            "TABLES" => "TABLE_ID",
            _ => unreachable!("drawing type"),
        }
    }
}

impl Compiler<'_> {
    pub(super) fn drawing_reference(
        &mut self,
        name: &str,
        expr: &Expr,
    ) -> Result<(Reg, Owners), FormulaError> {
        if let Binding::Series(id) = self.binding(expr)? {
            if let Scalar::Handle(owners) = self.scalars.get(id) {
                return Ok((id, owners));
            }
        }
        Err(error(expr.span(),format!("{name} expects an automatic drawing reference here. With a collection, supply its key as well")))
    }

    // Coordinates, text and handles are missing in every non-owner pool.
    // Existence is boolean and must be combined with OR, not NZ.
    pub(super) fn read_owners(
        &mut self,
        owners: Owners,
        query: Query,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let mut iter = owners.iter();
        let mut value = self.drawing_query(iter.next().unwrap(), query, span)?;
        for pool in iter {
            let next = self.drawing_query(pool, query, span)?;
            value = if matches!(query, Query::Exists(_)) {
                self.binary_expr(BinaryOp::Or, value, next, span)?
            } else {
                self.emit(
                    IrOp::Nz {
                        src: value,
                        fallback: next,
                    },
                    span,
                )?
            };
        }
        Ok(value)
    }

    // Command arguments, including side effects, have already run once. Each
    // pool validates the same immutable operands against its current state.
    // Only the pool containing the key can accept a set, copy or delete.
    pub(super) fn edit_owners(
        &mut self,
        cmd: ObjectCommand,
        before: usize,
        guard: Option<Reg>,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let mut accepted = None;
        for pool in cmd.sources().iter() {
            let root = self.drawing_root_before(pool, before, span)?;
            let r = self.native_edit(root, ObjectCommand { pool, ..cmd }, guard, span)?;
            accepted = Some(match accepted {
                None => r,
                Some(last) => self.binary_expr(BinaryOp::Or, last, r, span)?,
            });
        }
        Ok(accepted.unwrap())
    }
}
