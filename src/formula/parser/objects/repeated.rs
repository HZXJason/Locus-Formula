//! Repeated drawing commands retain one static definition, with an ordered
//! sequence of accepted invocations in the outer region's sparse row.
use super::super::Repeat;
use super::{
    Compiler, FormulaError, IrOp, ObjectAction, ObjectColumn, ObjectPlan, Reg, Scalar, Span,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
/// Layout for an ordered sequence of repeated drawing events. Each `LFE1:` packet contains a JSON
/// array of command indices and their runtime operands.
pub struct DrawingRegion {
    /// First command index covered by this contiguous region.
    pub first: usize,
    /// Operand column carrying the packet for the current point.
    pub column: usize,
    // Each command owns a layout. Literal operands remain in ObjectPlan.
    /// Sorted dynamic field indices for each command, relative to `first`. Literal operands remain
    /// in the shared plan.
    pub fields: Vec<Vec<usize>>,
}

impl ObjectPlan {
    fn command_fields(&self, index: usize) -> Vec<usize> {
        let c = self.commands[index];
        let t = c.typography;
        let mut cols: Vec<_> = [
            c.text,
            c.tooltip,
            c.text_color,
            c.color,
            c.fill,
            c.style_code,
            c.yloc_code,
            c.xloc_code,
            t.size,
            t.align,
            t.family,
            t.format,
            t.valign,
            t.wrap,
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut table = None;
        use ObjectAction::*;
        match c.action {
            Panel {
                key,
                columns,
                rows,
                edit,
            } => {
                cols.push(key);
                cols.extend([columns, rows].into_iter().flatten());
                table = edit;
            }
            Grid { key, edit } => {
                cols.push(key);
                table = Some(edit);
            }
            Path {
                key,
                points,
                packed,
                count,
                limit,
                curved,
                closed,
                width,
                dashed,
            } => {
                cols.extend([key, count]);
                cols.extend([curved, closed, width, dashed].into_iter().flatten());
                cols.extend(points..points + if packed { 1 } else { 2 * limit });
            }
            Link { key, first, second } => cols.extend([key, first, second]),
            Put {
                key,
                time,
                price,
                end,
                width,
                extend,
            } => {
                cols.extend([key, time, price]);
                cols.extend([width, extend].into_iter().flatten());
                cols.extend(end.into_iter().flatten());
            }
            Set {
                key,
                x1,
                y1,
                x2,
                y2,
                width,
                dashed,
                above,
                extend,
            } => {
                cols.push(key);
                cols.extend(
                    [x1, y1, x2, y2, width, dashed, above, extend]
                        .into_iter()
                        .flatten(),
                );
            }
            Copy { key, target } => cols.extend([key, target]),
            Delete { key } => cols.push(key),
            Clear => {}
        }
        if let Some(edit) = table {
            let edit = &self.table_edits[edit];
            cols.extend_from_slice(&edit.coords);
            cols.extend(edit.fields.iter().map(|&(_, col)| col));
        }
        cols.sort_unstable();
        cols.dedup();
        cols.retain(|&field| matches!(self.columns[field], ObjectColumn::Slot { .. }));
        cols
    }
}

impl Compiler<'_> {
    pub(super) fn capture_drawing(
        &mut self,
        index: usize,
        when: Reg,
        span: Span,
    ) -> Result<(), FormulaError> {
        let fields = self.objects.plan.command_fields(index);
        let values = fields
            .iter()
            .map(|&field| self.event_reg(field, span))
            .collect::<Result<Vec<_>, _>>()?;
        // These markers use ordinary register dependencies. Relocation, dead
        // code removal and request projection therefore retain the same layout.
        self.emit(
            IrOp::Repeat(Repeat::Draw {
                command: index as u32,
                when,
                fields: values.len() as u16,
                line: span.line as u32,
                column: span.col as u32,
            }),
            span,
        )?;
        for value in values {
            let text = self.scalars.get(value) == Scalar::Text;
            self.emit(IrOp::Repeat(Repeat::Operand { value, text }), span)?;
        }
        self.objects.fields.push(fields);
        Ok(())
    }

    pub(in crate::formula::parser) fn finish_drawing_region(&mut self, first: usize, span: Span) {
        if self.objects.plan.commands.len() == first {
            return;
        }
        let fields = std::mem::take(&mut self.objects.fields);
        debug_assert_eq!(first + fields.len(), self.objects.plan.commands.len());
        // The outer End receives the packet only on successful completion.
        let end = self.tag((self.ops.len() - 1) as Reg, Scalar::Text);
        let column = self.event_column(end, false, span);
        self.objects.plan.repeats.push(DrawingRegion {
            first,
            column,
            fields,
        });
    }
}
