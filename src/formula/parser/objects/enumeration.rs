//! Read-only live arrays of automatic drawing references. The first observation
//! creates the list. Subsequent membership changes refresh that same root, so
//! aliases, methods and loop headers always see the current membership.
use super::super::lists::{Change, Elements};
use super::{
    error, Binding, Compiler, Expr, FormulaError, ObjectAction, ObjectCommand, Owners, Reg, Scalar,
    Span,
};

impl Compiler<'_> {
    pub(super) fn all_owners(&self, expr: &Expr) -> Result<Owners, FormulaError> {
        if let Expr::Ident(name, _) = expr {
            let key = name.to_ascii_uppercase();
            if let Some(Binding::Drawing(pool)) = self.env.get(&key) {
                if self.objects.plan.pools[*pool].auto_ids {
                    return Ok(Owners::one(*pool));
                }
            } else if let Some(Scalar::Handle(owners)) = self.scalar_type(&key) {
                return Ok(owners);
            }
        }
        Err(error(
            expr.span(),
            "OBJALL expects a declared automatic pool or drawing type such as LINE_ID",
        ))
    }

    pub(in crate::formula::parser) fn all_drawings(
        &mut self,
        expr: &Expr,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        let owners = self.all_owners(expr)?;
        let root = self.drawing_keys(owners, span)?;
        Ok(Binding::List(root))
    }

    pub(super) fn key_list(&self, owners: Owners) -> Option<Reg> {
        self.objects
            .enumerations
            .iter()
            .find(|(set, _)| *set == owners)
            .map(|&(_, root)| root)
    }

    pub(super) fn drawing_keys(&mut self, owners: Owners, span: Span) -> Result<Reg, FormulaError> {
        let root = if let Some(root) = self.key_list(owners) {
            root
        } else {
            let capacity = owners.iter().map(|p| self.objects.pool_capacity(p)).sum();
            let first = self.ops.len();
            let root = self.list_storage(
                Elements::Scalar(Scalar::Handle(owners)),
                capacity,
                false,
                span,
            )?;
            // Only the backing store moves outside a runtime loop. The read
            // must still occur at the original point in the call sequence.
            self.request_loops.record(&self.ops, first, &[], span)?;
            self.lists.read_only.insert(root);
            self.objects.enumerations.push((owners, root));
            root
        };
        // A preceding reference might be inside a skipped loop.
        self.refresh_keys(owners, root, None, span)?;
        Ok(root)
    }

    fn refresh_keys(
        &mut self,
        owners: Owners,
        root: Reg,
        guard: Option<Reg>,
        span: Span,
    ) -> Result<(), FormulaError> {
        for pool in owners.iter() {
            let source = self.drawing_root(pool, span)?;
            self.sync_fills(pool, source, span)?;
            let change = Change::DrawingKeys {
                source: self.list_ref(source),
                reset: pool == owners.first(),
            };
            self.edit_list(root, change, guard, span)?;
        }
        Ok(())
    }

    pub(super) fn refresh_drawings(
        &mut self,
        cmd: ObjectCommand,
        accepted: Reg,
        span: Span,
    ) -> Result<(), FormulaError> {
        if matches!(
            cmd.action,
            ObjectAction::Grid { .. } | ObjectAction::Set { .. }
        ) {
            return Ok(());
        }
        let sources = cmd.sources();
        for n in 0..self.objects.enumerations.len() {
            let (owners, root) = self.objects.enumerations[n];
            let affected = owners.iter().any(|pool| {
                if sources.accepts(Owners::one(pool)) {
                    return true;
                }
                // A new line can evict an old one and invalidate its fills.
                self.objects.plan.pools[pool]
                    .style
                    .line_sources()
                    .is_some_and(|pair| pair.iter().any(|lines| sources.intersects(*lines)))
            });
            if affected {
                self.refresh_keys(owners, root, Some(accepted), span)?;
            }
        }
        Ok(())
    }
}
