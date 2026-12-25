//! The operands and the result have disjoint allocation sites. All reads
//! are from the current bank, including wrapped vectors and object fields.
use super::{index, Ring};
use crate::formula::parser::{
    eval_math_unary, is_truthy,
    lists::MAX_MATRIX_CELLS,
    matrices::numeric::{Computation, Metric, Op, Operand, Sort},
    MathUnaryOp,
};

pub(super) fn typed(x: f64, int: bool) -> f64 {
    if int {
        eval_math_unary(MathUnaryOp::Int, x)
    } else if x.is_finite() {
        x
    } else {
        f64::NAN
    }
}

pub(super) fn compute(
    dst: &mut Ring,
    rings: &[Ring],
    cells: &mut [f64],
    regs: &[f64],
    calc: Computation,
) -> Option<()> {
    let lhs = rings[super::super::address(calc.lhs.root, regs)?];
    let [h, w] = lhs.dims();
    let start = lhs.base;
    let out = dst.base;
    let write = |x| typed(x, calc.int);
    let elem = |x: f64, y: f64| {
        write(match calc.op {
            Op::Sum => x + y,
            Op::Diff => x - y,
            Op::Mult | Op::Kron => x * y,
        })
    };
    match calc.rhs {
        Operand::Scalar(r) => {
            if !dst.fits(h, w) {
                return None;
            }
            let scalar = regs[r as usize];
            for i in 0..h * w {
                cells[out + i] = elem(cells[start + i], scalar);
            }
            dst.resize_matrix(h, w);
        }
        Operand::Matrix(r) if calc.op != Op::Mult => {
            let other = rings[super::super::address(r.root, regs)?];
            let [m, n] = other.dims();
            let at = other.base;
            if calc.op == Op::Kron {
                if !dst.fits(h * m, w * n) {
                    return None;
                }
                dst.resize_matrix(h * m, w * n);
                if dst.len == 0 {
                    return Some(());
                }
                for i in 0..h * m {
                    for j in 0..w * n {
                        let a = start + (i / m) * w + j / n;
                        let b = at + (i % m) * n + j % n;
                        cells[out + i * w * n + j] = elem(cells[a], cells[b]);
                    }
                }
            } else {
                if [m, n] != [h, w] || !dst.fits(h, w) {
                    return None;
                }
                for i in 0..h * w {
                    cells[out + i] = elem(cells[start + i], cells[at + i]);
                }
                dst.resize_matrix(h, w);
            }
        }
        Operand::Matrix(r) | Operand::Vector(r) => {
            let rhs = Ring::resolve(rings, super::super::address(r.root, regs)?)?;
            let vector = matches!(calc.rhs, Operand::Vector(_));
            let [m, n] = if vector { [rhs.len, 1] } else { rhs.dims() };
            if w != m || !dst.fits(h, n) {
                return None;
            }
            let at = rhs.base;
            for i in 0..h {
                for j in 0..n {
                    let mut sum = 0.;
                    for k in 0..w {
                        let b = if vector { rhs.slot(k) } else { at + k * n + j };
                        sum += cells[start + i * w + k] * cells[b];
                    }
                    cells[out + i * n + j] = write(sum);
                }
            }
            if vector {
                dst.start = 0;
                dst.len = h;
            } else {
                dst.resize_matrix(h, n);
            }
        }
    }
    Some(())
}

pub(super) fn measure(src: Ring, cells: &[f64], metric: Metric, int: bool) -> f64 {
    let [h, w] = src.dims();
    let base = src.base;
    let values = &cells[base..base + h * w];
    let value = match metric {
        Metric::Min | Metric::Max | Metric::Avg => {
            let nums = values.iter().copied().filter(|x| x.is_finite());
            match metric {
                Metric::Min => nums.reduce(f64::min).unwrap_or(f64::NAN),
                Metric::Max => nums.reduce(f64::max).unwrap_or(f64::NAN),
                _ => {
                    let (sum, n) = nums.fold((0., 0u16), |(s, n), x| (s + x, n + 1));
                    sum / f64::from(n)
                }
            }
        }
        Metric::Median | Metric::Mode => ordered(values, metric),
        Metric::Trace if h == w && h > 0 => values.iter().step_by(w + 1).sum(),
        Metric::Trace => f64::NAN,
        Metric::Det => {
            let det = super::algebra::det(values, h, w);
            if int {
                det.round()
            } else {
                det
            }
        }
        Metric::Rank => super::algebra::rank(values, h, w),
        _ => return f64::from(inspect(values, h, w, metric)),
    };
    typed(value, int)
}

#[inline(never)]
fn ordered(values: &[f64], metric: Metric) -> f64 {
    let mut buf = [0.; MAX_MATRIX_CELLS];
    let mut n = 0;
    for &v in values {
        if v.is_finite() {
            buf[n] = v;
            n += 1;
        }
    }
    if n == 0 {
        return f64::NAN;
    }
    super::super::queries::middle_or_mode(&mut buf[..n], metric == Metric::Median)
}

fn inspect(values: &[f64], h: usize, w: usize, metric: Metric) -> bool {
    if metric == Metric::Square {
        return h == w;
    }
    if values.is_empty() || values.iter().any(|x| !x.is_finite()) {
        return false;
    }
    match metric {
        Metric::Zero => values.iter().all(|&x| x == 0.),
        Metric::Binary => values.iter().all(|&x| x == 0. || x == 1.),
        Metric::Stochastic => values.chunks_exact(w).all(|row| {
            row.iter().all(|&x| (0.0..=1.0).contains(&x))
                && (row.iter().sum::<f64>() - 1.).abs() <= 1e-12
        }),
        _ if h != w => false,
        Metric::Triangular => {
            let mut upper = true;
            let mut lower = true;
            for (i, _) in values.iter().enumerate().filter(|(_, v)| **v != 0.) {
                let (row, col) = (i / w, i % w);
                upper &= row <= col;
                lower &= row >= col;
            }
            upper || lower
        }
        _ => values.iter().enumerate().all(|(i, &x)| {
            let (r, c) = (i / w, i % w);
            match metric {
                Metric::Identity => x == f64::from(r == c),
                Metric::Diagonal => r == c || x == 0.,
                Metric::Antidiagonal => r + c == w - 1 || x == 0.,
                Metric::Symmetric => x == values[c * w + r],
                Metric::Antisymmetric => x == -values[c * w + r],
                _ => unreachable!("matrix predicate"),
            }
        }),
    }
}

// Use the original index to preserve ties without allocating a stable-sort
// buffer. Reorder the full rows, never just the selected key column.
#[inline(never)]
pub(super) fn sort(
    dst: Ring,
    rings: &[Ring],
    cells: &mut [f64],
    regs: &[f64],
    order: Sort,
    text_order: &super::super::Frame<'_>,
) -> Option<()> {
    let [h, w] = dst.dims();
    let column = index(regs[order.column as usize], w)?;
    let desc = is_truthy(regs[order.descending as usize]);
    let base = dst.base;
    let mut rows = [0usize; MAX_MATRIX_CELLS];
    let mut tmp = [0.; MAX_MATRIX_CELLS];
    let rows = &mut rows[..h];
    for (row, key) in tmp.iter_mut().take(h).enumerate() {
        *key = order.key.read(cells[base + row * w + column], rings, cells);
    }
    order.key.permutation(rows, &tmp[..h], desc, text_order);
    let values = &mut cells[base..base + h * w];
    tmp[..values.len()].copy_from_slice(values);
    for (i, &src) in rows.iter().enumerate() {
        let j = src * w;
        values[i * w..i * w + w].copy_from_slice(&tmp[j..j + w]);
    }
    Some(())
}
