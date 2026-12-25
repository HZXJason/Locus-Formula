//! Line fills reference two live lines. Only automatic line pools are
//! permitted, so a recycled drawing slot cannot revive a deleted link.
use super::super::lists::Change;
use super::queries::Query;
use super::{
    error, BinaryOp, Compiler, Expr, FormulaError, ObjectAction, ObjectCommand, ObjectStyle,
    Owners, Reg, Scalar, Span,
};

impl Compiler<'_> {
    pub(super) fn linefill_style(
        &mut self,
        args: &[Expr],
        span: Span,
    ) -> Result<ObjectStyle, FormulaError> {
        if !(3..=4).contains(&args.len()) {
            return Err(error(
                span,
                "Expected LINEFILLS(capacity, lines[, otherLines], color)",
            ));
        }
        let lines = |arg: &Expr| {
            self.all_owners(arg)
                .ok()
                .filter(|owners| self.objects.pool_type(owners.first()) == "LINES")
                .ok_or_else(|| {
                    error(
                        arg.span(),
                        "LINEFILLS expects LINE_ID or LINES declared with IDS := AUTO",
                    )
                })
        };
        let first = lines(&args[1])?;
        let second = if args.len() == 4 {
            lines(&args[2])?
        } else {
            first
        };
        // A pair has a single live fill even if a later call reverses the
        // endpoints. Reject overlapping domains before any calls are issued.
        for pool in &self.objects.plan.pools {
            if let Some([a, b]) = pool.style.line_sources() {
                if (a.intersects(first) && b.intersects(second))
                    || (b.intersects(first) && a.intersects(second))
                {
                    return Err(error(
                        span,
                        "Use one LINEFILLS collection per pair of line collections",
                    ));
                }
            }
        }
        // Register the shared ID list before any dependent fill can be
        // observed. A line edit then refreshes membership before pruning.
        for (i, owners) in [first, second].into_iter().enumerate() {
            if owners.mask().is_some() && (i == 0 || second != first) {
                self.drawing_keys(owners, span)?;
            }
        }
        Ok(ObjectStyle::line_fill([first, second]))
    }

    fn line_column(&mut self, owners: Owners, expr: &Expr) -> Result<usize, FormulaError> {
        if owners.mask().is_none() {
            return self.drawing_key_column(owners.first(), expr);
        }
        let id = self.scalar_expr(expr)?;
        // Do not widen a known reference just to test it. Reuse its column.
        if !matches!(self.scalars.get(id), Scalar::Handle(actual) if owners.accepts(actual)) {
            self.checked_scalar(
                "Line reference",
                Some(Scalar::Handle(owners)),
                id,
                expr.span(),
            )?;
        }
        Ok(self.handle_field(id, expr.span()))
    }

    pub(super) fn link_command(
        &mut self,
        pool: usize,
        key: usize,
        args: &[Expr],
    ) -> Result<ObjectCommand, FormulaError> {
        let [first, second] = self.objects.plan.pools[pool]
            .style
            .line_sources()
            .expect("checked collection type");
        let first = self.line_column(first, &args[0])?;
        let second = self.line_column(second, &args[1])?;
        let color = self.object_symbol(args.get(2), Scalar::Color)?;
        Ok(ObjectCommand {
            owners: None,
            style_code: None,
            yloc_code: None,
            xloc_code: None,
            text_color: None,
            force_overlay: None,
            tooltip: None,
            typography: Default::default(),
            pool,
            when: key,
            action: ObjectAction::Link { key, first, second },
            color,
            text: None,
            fill: None,
        })
    }

    // Prune at the first observation of each pair of parent versions. This
    // also works when a source command appears before the fill declaration
    // in a script and evicts an object created on a previous bar.
    pub(super) fn sync_fills(
        &mut self,
        pool: usize,
        root: Reg,
        span: Span,
    ) -> Result<(), FormulaError> {
        let Some(pair) = self.objects.plan.pools[pool].style.line_sources() else {
            return Ok(());
        };
        let mut parent = |owners: Owners| {
            if owners.mask().is_some() {
                Ok(self
                    .key_list(owners)
                    .expect("merged keys registered with fill"))
            } else {
                self.drawing_root(owners.first(), span)
            }
        };
        let roots = [parent(pair[0])?, parent(pair[1])?];
        let sources = roots.map(|r| self.list_ref(r));
        if self.objects.synced_fills.insert(pool, sources) != Some(sources)
            || self.request_loops.open.is_some()
        {
            let merged = pair.map(|s| s.mask().is_some());
            self.edit_list(root, Change::RetainFills { sources, merged }, None, span)?;
        }
        Ok(())
    }

    pub(super) fn live_pair(
        &mut self,
        pool: usize,
        a: Reg,
        b: Reg,
        span: Span,
    ) -> Result<Reg, FormulaError> {
        let [first, second] = self.objects.plan.pools[pool]
            .style
            .line_sources()
            .expect("checked link");
        // Evaluate both operands and color before testing either reference.
        let x = self.read_owners(first, Query::Exists(a), span)?;
        let y = self.read_owners(second, Query::Exists(b), span)?;
        self.binary_expr(BinaryOp::And, x, y, span)
    }
}
