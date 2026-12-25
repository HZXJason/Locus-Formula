//! Native Python bindings. Only metadata and small parameter maps cross as JSON.
#![forbid(unsafe_code)]

use locus_formula::{validate_formula, Bar, Engine, EngineError, Program, Row};
use numpy::{ndarray::Array2, IntoPyArray, PyArray2, PyReadonlyArray2};
use pyo3::{exceptions::PyValueError, prelude::*};

type Candle = (i64, f64, f64, f64, f64, f64);
type Point = (i64, Vec<Option<f64>>);

fn candle((time, open, high, low, close, volume): Candle) -> Bar {
    Bar {
        time,
        open,
        high,
        low,
        close,
        volume,
    }
}

fn point(row: Row) -> Point {
    (row.time, row.values)
}

fn invalid(error: impl std::fmt::Display) -> PyErr {
    PyValueError::new_err(error.to_string())
}

pyo3::create_exception!(locus_formula, FormulaError, PyValueError);

/// Keep coordinates and the host time accessible without parsing strings.
fn checked<T>(py: Python<'_>, result: Result<T, EngineError>) -> PyResult<T> {
    let error = match result {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    let err = FormulaError::new_err(error.to_string());
    let (location, index, time) = match &error {
        EngineError::Compile(e) => (Some(e), None, None),
        EngineError::Runtime(e) => (Some(&e.error), Some(e.bar_index), Some(e.time)),
        EngineError::InvalidBar(time) | EngineError::Order(time) => (None, None, Some(*time)),
        _ => (None, None, None),
    };
    let value = err.value(py);
    value.setattr("line", location.map(|e| e.line))?;
    value.setattr("column", location.map(|e| e.column))?;
    value.setattr("bar_index", index)?;
    value.setattr("time", time)?;
    Err(err)
}

#[pyfunction]
fn validate(py: Python<'_>, source: String) -> PyResult<String> {
    py.detach(|| serde_json::to_string(&validate_formula(&source)))
        .map_err(invalid)
}

#[pyfunction]
fn capabilities() -> PyResult<String> {
    serde_json::to_string(&locus_formula::capabilities()).map_err(invalid)
}

#[pyclass(frozen, module = "locus_formula._native")]
struct NativeProgram(Program);

#[pymethods]
impl NativeProgram {
    #[new]
    fn new(py: Python<'_>, source: String, inputs: String) -> PyResult<Self> {
        let params = serde_json::from_str(&inputs).map_err(invalid)?;
        checked(py, py.detach(|| Program::compile(&source, &params))).map(Self)
    }
    fn engine(&self, py: Python<'_>) -> PyResult<NativeEngine> {
        checked(py, py.detach(|| self.0.engine())).map(NativeEngine)
    }
}

#[pyclass(module = "locus_formula._native")]
struct NativeEngine(Engine);

#[pymethods]
impl NativeEngine {
    #[getter]
    fn outputs(&self) -> PyResult<String> {
        serde_json::to_string(self.0.outputs()).map_err(invalid)
    }

    #[getter]
    fn recommended_warmup(&self) -> usize {
        self.0.recommended_warmup()
    }

    #[getter]
    fn health(&self) -> PyResult<String> {
        serde_json::to_string(&self.0.health()).map_err(invalid)
    }

    #[getter]
    fn work_used(&self) -> u64 {
        self.0.work_used()
    }

    fn reset(&mut self, py: Python<'_>) {
        py.detach(|| self.0.reset())
    }

    fn history(
        &mut self,
        py: Python<'_>,
        data: Vec<Candle>,
        last_closed: bool,
    ) -> PyResult<Vec<Point>> {
        checked(
            py,
            py.detach(|| {
                let bars: Vec<_> = data.into_iter().map(candle).collect();
                self.0
                    .history(&bars, last_closed)
                    .map(|rows| rows.into_iter().map(point).collect())
            }),
        )
    }

    fn history_array<'py>(
        &mut self,
        py: Python<'py>,
        data: PyReadonlyArray2<'py, f64>,
        last_closed: bool,
    ) -> PyResult<Bound<'py, PyArray2<f64>>> {
        // Own the snapshot before releasing Python, including strided views.
        let array = data.as_array();
        if array.ncols() != 6 {
            return Err(invalid("Expected an (N, 6) OHLCV array with time first"));
        }
        let mut bars = Vec::with_capacity(array.nrows());
        for (i, r) in array.outer_iter().enumerate() {
            if !r[0].is_finite() || r[0].fract() != 0. {
                return Err(invalid(format!("Row {i} has a non-integer UTC timestamp")));
            }
            bars.push(candle((r[0] as i64, r[1], r[2], r[3], r[4], r[5])));
        }
        drop(data);
        let values = checked(
            py,
            py.detach(|| {
                let rows = self.0.history(&bars, last_closed)?;
                let shape = (rows.len(), self.0.outputs().len());
                Ok(Array2::from_shape_fn(shape, |(i, j)| {
                    rows[i].values[j].unwrap_or(f64::NAN)
                }))
            }),
        )?;
        Ok(values.into_pyarray(py))
    }

    fn push(&mut self, py: Python<'_>, data: Candle, closed: bool) -> PyResult<Option<Point>> {
        let bar = candle(data);
        checked(
            py,
            py.detach(|| {
                if closed {
                    self.0.close(&bar)
                } else {
                    self.0.update(&bar)
                }
            }),
        )
        .map(|row| row.map(point))
    }
}

#[pymodule]
fn _native(py: Python<'_>, module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add("FormulaError", py.get_type::<FormulaError>())?;
    module.add_class::<NativeProgram>()?;
    module.add_class::<NativeEngine>()?;
    module.add_function(wrap_pyfunction!(validate, module)?)?;
    module.add_function(wrap_pyfunction!(capabilities, module)?)?;
    Ok(())
}
