//! A single-clock formula with scalar SERIES inputs computed by a host.
//! The host must provide one sample per binding at each preview or commit.
//! For histories on different clocks, use multi::MultiSeriesFormula.
use super::{
    multi::{HistoryChart, MAX_INPUTS},
    parser::{compile_bound, IrOp},
    CompiledFormula, FormulaError, FormulaStreamingIndicator,
};
use crate::model::Bar;
use crate::series::{IndicatorPoint, IndicatorSpec, StreamingIndicator};
use std::{collections::HashMap, sync::Arc};

/// Single-clock runtime with named scalar inputs supplied by the host.
pub struct BoundFormula {
    inner: FormulaStreamingIndicator,
    registers: Vec<usize>,
}
impl BoundFormula {
    /// Compile and bind between one and sixteen used, distinct series names.
    /// Provide later values in the order of `names`. Matching ignores ASCII case.
    pub fn new(
        source: &str,
        params: &HashMap<String, f64>,
        names: &[&str],
    ) -> Result<Self, FormulaError> {
        let (program, registers) = Self::prepare(source, params, names)?;
        Self::instantiate(Arc::new(program), registers, None)
    }

    /// Original binding indices still referenced after output projection.
    /// Keep source order even when instructions have been reordered.
    pub fn active_slots(program: &CompiledFormula) -> Vec<usize> {
        let mut slots: Vec<_> = program
            .ops
            .iter()
            .filter_map(|op| match op {
                IrOp::External(slot) if *slot < super::request::SLOT_BASE => Some(*slot as usize),
                _ => None,
            })
            .collect();
        slots.sort_unstable();
        slots.dedup();
        slots
    }

    /// Instantiate an independently stateful copy of a shared bound program.
    /// Values passed to commit/preview must follow active_slots order.
    pub fn from_compiled(program: Arc<CompiledFormula>) -> Result<Self, FormulaError> {
        Self::from_compiled_for_history(program, None)
    }

    /// Bind a projected program to optional historical chart sources.
    /// The caller supplies values in the order returned by [Self::active_slots].
    pub fn from_compiled_for_history(
        program: Arc<CompiledFormula>,
        chart: Option<HistoryChart<'_>>,
    ) -> Result<Self, FormulaError> {
        let slots = Self::active_slots(&program);
        if slots.is_empty() || slots.len() > MAX_INPUTS {
            return Err(FormulaError::new("Invalid binding count", 1, 1));
        }
        let registers = slots
            .iter()
            .map(|&slot| {
                program
                    .ops
                    .iter()
                    .position(|op| *op == IrOp::External(slot as u8))
                    .expect("slot taken from program")
            })
            .collect();
        Self::instantiate(program, registers, chart)
    }

    fn instantiate(
        program: Arc<CompiledFormula>,
        registers: Vec<usize>,
        chart: Option<HistoryChart<'_>>,
    ) -> Result<Self, FormulaError> {
        let spec = IndicatorSpec::Custom {
            formula_id: "bound".into(),
            formula_hash: program.source_hash.clone(),
            params: Vec::new(),
            typed_params: Vec::new(),
            warmup_bars: program.recommended_warmup,
        };
        Ok(Self {
            inner: FormulaStreamingIndicator::with_history_chart(spec, program, chart)?,
            registers,
        })
    }

    /// Inspect a draft with explicit SERIES bindings without creating runtime
    /// state, opening data sources or registering a chart indicator.
    pub fn compile(
        source: &str,
        params: &HashMap<String, f64>,
        names: &[&str],
    ) -> Result<CompiledFormula, FormulaError> {
        Self::prepare(source, params, names).map(|(program, _)| program)
    }

    fn prepare(
        source: &str,
        params: &HashMap<String, f64>,
        names: &[&str],
    ) -> Result<(CompiledFormula, Vec<usize>), FormulaError> {
        if names.is_empty() || names.len() > MAX_INPUTS {
            return Err(FormulaError::new("Invalid binding count", 1, 1));
        }
        for (i, name) in names.iter().enumerate() {
            if name.is_empty()
                || name.len() > 128
                || name.trim() != *name
                || names[..i]
                    .iter()
                    .any(|other| other.eq_ignore_ascii_case(name))
            {
                return Err(FormulaError::new("Invalid or duplicate binding name", 1, 1));
            }
        }
        let program = compile_bound(source, params, true, names)?;
        let mut registers = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            // Do not invoke unused or optimized-out extensions.
            let register = program
                .ops
                .iter()
                .position(|op| *op == IrOp::External(i as u8))
                .ok_or_else(|| FormulaError::new(format!("Unused binding '{name}'"), 1, 1))?;
            registers.push(register);
        }
        Ok((program, registers))
    }
    /// Inspect the immutable instructions, output schema and lookback requirements.
    pub fn program(&self) -> &CompiledFormula {
        self.inner.program()
    }
    /// Check the committed history against the root and requested window depths.
    /// A full window can still contain missing values.
    pub fn has_full_window(&self) -> bool {
        self.inner.has_full_window()
    }
    /// Forget committed history and request state while retaining the binding order.
    pub fn reset(&mut self) {
        self.inner.reset();
    }
    fn bind(&mut self, values: &[f64]) -> Result<(), FormulaError> {
        if self.registers.len() != values.len() {
            return Err(FormulaError::new("Wrong number of series values", 1, 1));
        }
        for (&reg, &value) in self.registers.iter().zip(values) {
            self.inner.set_external(reg, value);
        }
        Ok(())
    }
    /// Evaluate the developing bar with one scalar per binding, without closing it.
    /// The host owns alignment and must supply a complete replacement on each call.
    pub fn preview(&mut self, bar: &Bar, values: &[f64]) -> Result<IndicatorPoint, FormulaError> {
        self.bind(values)?;
        Ok(self.inner.update_live(bar))
    }
    /// Advance the stream by one confirmed bar and its matching scalars.
    /// Call once per bar in chronological order. Inspect the point for runtime errors.
    pub fn commit(&mut self, bar: &Bar, values: &[f64]) -> Result<IndicatorPoint, FormulaError> {
        self.bind(values)?;
        Ok(self.inner.commit_bar(bar))
    }
}
