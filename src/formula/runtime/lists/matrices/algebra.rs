//! Bounded real linear algebra. With a 1024-cell matrix, at most 32
//! independent columns need a rotation basis. Wide inputs use A-transpose.
//! All mutable work stays local to the evaluation, including on failure.
mod eigen;
use super::{numeric::typed, Ring};
use crate::formula::parser::{lists::MAX_MATRIX_CELLS as CELLS, matrices::numeric::Transform};

const WIDTH: usize = CELLS.isqrt();

#[inline(never)]
pub(super) fn transform(
    dst: &mut Ring,
    src: Ring,
    cells: &mut [f64],
    regs: &[f64],
    op: Transform,
    int: bool,
) -> Option<()> {
    let [h, w] = src.dims();
    if src.len == 0 || (op != Transform::PseudoInverse && h != w) {
        return None;
    }
    let base = src.base;
    let input = &cells[base..base + h * w];
    if !input.iter().all(|x| x.is_finite()) {
        return None;
    }
    let mut result = [0.; CELLS];
    let values_only = op == Transform::Eigenvalues;
    let len = if values_only { w } else { input.len() };
    if len > dst.capacity {
        return None;
    }
    let result = &mut result[..len];
    match op {
        Transform::Inverse => {
            eliminate(input, w, Some(result))?;
        }
        Transform::PseudoInverse => {
            decompose(input, h, w, Some(result))?;
        }
        Transform::Eigenvalues | Transform::Eigenvectors => {
            eigen::solve(input, w, values_only, result)?;
        }
        Transform::Power(exp) => {
            let power = regs[exp as usize];
            if typed(power, true) != power {
                return None;
            }
            pow(input, w, power as i64, result)?;
        }
    }
    let start = dst.base;
    for (out, &x) in cells[start..start + result.len()]
        .iter_mut()
        .zip(result.iter())
    {
        // Roundoff from division can make an integral inverse land just
        // below an integer. Only snap at the scale of the decomposition.
        let v = if int && (x - x.round()).abs() <= f64::EPSILON * h.max(w) as f64 * x.abs().max(1.)
        {
            x.round()
        } else {
            x
        };
        *out = typed(v, int);
    }
    if values_only {
        dst.start = 0;
        dst.len = len;
    } else if op == Transform::PseudoInverse {
        dst.resize_matrix(w, h);
    } else {
        dst.resize_matrix(h, w);
    }
    Some(())
}

pub(super) fn det(input: &[f64], h: usize, w: usize) -> f64 {
    if h == 0 || h != w || !input.iter().all(|x| x.is_finite()) {
        return f64::NAN;
    }
    eliminate(input, h, None).unwrap_or(0.)
}

fn identity(out: &mut [f64], n: usize) {
    out.fill(0.);
    for x in out.iter_mut().step_by(n + 1) {
        *x = 1.;
    }
}

// Partial pivoting. Apply the same elementary operations to I when the
// inverse is requested, otherwise stop at triangular form. A determinant
// underflow must not prevent solving for a representable inverse.
#[inline(never)]
fn eliminate(input: &[f64], n: usize, mut inv: Option<&mut [f64]>) -> Option<f64> {
    let mut a = [0.; CELLS];
    let a = &mut a[..n * n];
    a.copy_from_slice(input);
    if let Some(out) = inv.as_deref_mut() {
        identity(out, n);
    }
    let mut det = 1.;
    for col in 0..n {
        let mut pivot = col;
        for i in col + 1..n {
            if a[i * n + col].abs() > a[pivot * n + col].abs() {
                pivot = i;
            }
        }
        let d = a[pivot * n + col];
        if d == 0. {
            return None;
        }
        if col != pivot {
            for j in col..n {
                a.swap(col * n + j, pivot * n + j);
            }
            if let Some(out) = inv.as_deref_mut() {
                for j in 0..n {
                    out.swap(col * n + j, pivot * n + j);
                }
            }
            det = -det;
        }
        det *= d;
        for i in col + 1..n {
            let k = a[i * n + col] / d;
            for j in col + 1..n {
                a[i * n + j] -= k * a[col * n + j];
            }
            if let Some(out) = inv.as_deref_mut() {
                for j in 0..n {
                    out[i * n + j] -= k * out[col * n + j];
                }
            }
        }
    }
    if let Some(out) = inv {
        for i in (0..n).rev() {
            for j in 0..n {
                let mut b = out[i * n + j];
                for k in i + 1..n {
                    b -= a[i * n + k] * out[k * n + j];
                }
                out[i * n + j] = b / a[i * n + i];
            }
        }
    }
    Some(det)
}

fn multiply(a: &[f64], b: &[f64], n: usize, out: &mut [f64]) {
    for i in 0..n {
        for j in 0..n {
            out[i * n + j] = (0..n).map(|k| a[i * n + k] * b[k * n + j]).sum();
        }
    }
}

#[inline(never)]
fn pow(input: &[f64], n: usize, exp: i64, result: &mut [f64]) -> Option<()> {
    identity(result, n);
    if exp == 0 {
        return Some(());
    }
    let mut base = [0.; CELLS];
    let mut work = [0.; CELLS];
    let base = &mut base[..n * n];
    let work = &mut work[..n * n];
    if exp < 0 {
        eliminate(input, n, Some(base))?;
    } else {
        base.copy_from_slice(input);
    }
    let mut left = exp.unsigned_abs();
    while left > 0 {
        if left & 1 == 1 {
            multiply(result, base, n, work);
            result.copy_from_slice(work);
        }
        left >>= 1;
        if left > 0 {
            multiply(base, base, n, work);
            base.copy_from_slice(work);
        }
    }
    Some(())
}

pub(super) fn rank(input: &[f64], h: usize, w: usize) -> f64 {
    if !input.iter().all(|x| x.is_finite()) {
        return f64::NAN;
    }
    decompose(input, h, w, None).map_or(f64::NAN, |r| r as f64)
}

fn rotate(data: &mut [f64], n: usize, p: usize, q: usize, c: f64, s: f64) {
    for row in data.chunks_exact_mut(n) {
        let (x, y) = (row[p], row[q]);
        row[p] = c * x - s * y;
        row[q] = s * x + c * y;
    }
}

// One-sided Jacobi SVD. Orthogonalize the columns of the scaled input
// directly, avoiding the squared condition number of a normal equation.
// A+ = V diag(1 / ||B_j||²) Bᵀ / scale where B = (A / scale) V.
#[inline(never)]
fn decompose(input: &[f64], h: usize, w: usize, output: Option<&mut [f64]>) -> Option<usize> {
    let scale = input.iter().fold(0.0_f64, |s, x| s.max(x.abs()));
    if scale == 0. {
        return Some(0);
    }
    let (m, n) = (h.max(w), h.min(w));
    let mut b = [0.; CELLS];
    let b = &mut b[..m * n];
    for i in 0..m {
        for j in 0..n {
            b[i * n + j] = input[if h >= w { i * n + j } else { j * m + i }] / scale;
        }
    }
    let mut basis = [0.; WIDTH * WIDTH];
    let basis = &mut basis[..n * n];
    if output.is_some() {
        identity(basis, n);
    }
    let tolerance = m as f64 * f64::EPSILON;
    let mut converged = false;
    for _ in 0..64 {
        let mut changed = false;
        for p in 0..n {
            for q in p + 1..n {
                let (mut a, mut d, mut dot) = (0., 0., 0.);
                for row in b.chunks_exact(n) {
                    let (x, y) = (row[p], row[q]);
                    a += x * x;
                    d += y * y;
                    dot += x * y;
                }
                if a.min(d) <= tolerance * tolerance || dot.abs() <= tolerance * (a * d).sqrt() {
                    continue;
                }
                let tau = (d - a) / (2. * dot);
                let t = tau.signum() / (tau.abs() + tau.hypot(1.));
                let c = 1. / t.hypot(1.);
                let s = t * c;
                rotate(b, n, p, q, c, s);
                if output.is_some() {
                    rotate(basis, n, p, q, c, s);
                }
                changed = true;
            }
        }
        if !changed {
            converged = true;
            break;
        }
    }
    if !converged {
        return None;
    }
    let mut norms = [0.; WIDTH];
    let norms = &mut norms[..n];
    for row in b.chunks_exact(n) {
        for (sum, &x) in norms.iter_mut().zip(row) {
            *sum += x * x;
        }
    }
    let cutoff = norms.iter().copied().fold(0., f64::max) * tolerance * tolerance;
    let rank = norms.iter().filter(|&&x| x > cutoff).count();
    if let Some(out) = output {
        for i in 0..n {
            for j in 0..m {
                let mut x = 0.;
                for k in 0..n {
                    if norms[k] > cutoff {
                        x += basis[i * n + k] * b[j * n + k] / norms[k];
                    }
                }
                out[if h >= w { i * m + j } else { j * n + i }] = x / scale;
            }
        }
    }
    Some(rank)
}
