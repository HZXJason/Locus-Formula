//! Orthogonal similarity transformations for a real spectrum. A failed
//! deflation, a complex pair, or an unavailable real basis is signaled by
//! an empty result. The two entry points use identical shifts and ordering.
use super::{identity, CELLS, WIDTH};

struct Schur<'a> {
    n: usize,
    h: &'a mut [f64],
    basis: Option<&'a mut [f64]>,
}

fn right(a: &mut [f64], n: usize, p: usize, c: f64, s: f64) {
    for row in a.chunks_exact_mut(n) {
        let (x, y) = (row[p], row[p + 1]);
        row[p] = c * x + s * y;
        row[p + 1] = c * y - s * x;
    }
}

impl Schur<'_> {
    // H <- G H Gᵀ. If requested, accumulate Q with A = Q H Qᵀ.
    fn rotate(&mut self, p: usize, x: f64, y: f64) {
        if y == 0. {
            return;
        }
        let r = x.hypot(y);
        let (c, s) = (x / r, y / r);
        let n = self.n;
        for j in 0..n {
            let a = p * n + j;
            let (x, y) = (self.h[a], self.h[a + n]);
            self.h[a] = c * x + s * y;
            self.h[a + n] = c * y - s * x;
        }
        right(self.h, n, p, c, s);
        if let Some(basis) = self.basis.as_deref_mut() {
            right(basis, n, p, c, s);
        }
    }

    // Eliminate entries below the first subdiagonal, then chase one
    // bulge per implicit shifted QR step on the trailing unreduced block.
    fn triangularize(&mut self, tol: f64) -> Option<()> {
        let n = self.n;
        for col in 0..n {
            for i in (col + 2..n).rev() {
                self.rotate(i - 1, self.h[(i - 1) * n + col], self.h[i * n + col]);
                self.h[i * n + col] = 0.;
            }
        }
        let mut end = n - 1;
        let mut sweeps = 0;
        while end > 0 {
            let mut first = end;
            while first > 0 {
                let i = first * n + first;
                let threshold = tol * (self.h[i].abs() + self.h[i - n - 1].abs()).max(f64::EPSILON);
                if self.h[i - 1].abs() <= threshold {
                    self.h[i - 1] = 0.;
                    break;
                }
                first -= 1;
            }
            if first == end {
                end -= 1;
                sweeps = 0;
                continue;
            }
            if sweeps == 96 {
                return None;
            }
            sweeps += 1;
            let i = end * n + end;
            let (a, b, c, d) = (self.h[i - n - 1], self.h[i - n], self.h[i - 1], self.h[i]);
            let half = (a - d) * 0.5;
            let delta = half * half + b * c;
            if first + 1 == end && delta < -tol * tol {
                return None;
            }
            let shift = if sweeps % 12 == 0 {
                d + c.abs()
            } else if delta > 0. {
                // The closer real root of the trailing two-by-two block.
                d - b * c / (half + delta.sqrt().copysign(half))
            } else {
                d + half
            };
            let k = first * n + first;
            self.rotate(first, self.h[k] - shift, self.h[k + n]);
            for p in first + 1..end {
                let j = p * n + p - 1;
                self.rotate(p, self.h[j], self.h[j + n]);
                self.h[j + n] = 0.;
            }
        }
        Some(())
    }
}

// A column of Q is an eigenvector for a symmetric input. For a general
// real matrix also solve (H - λ I)y = 0 and return the normalized Q y.
fn eigenvector(h: &[f64], q: &[f64], index: usize, out: &mut [f64], tol: f64) -> Option<()> {
    let n = out.len();
    let lambda = h[index * n + index];
    let mut y = [0.; WIDTH];
    y[index] = 1.;
    for i in (0..index).rev() {
        let d = h[i * n + i] - lambda;
        let rhs: f64 = (i + 1..=index).map(|j| h[i * n + j] * y[j]).sum();
        if d.abs() <= tol {
            if rhs.abs() > tol {
                return None;
            }
        } else {
            y[i] = -rhs / d;
            if y[i].abs() > 1. {
                let scale = y[i].abs();
                for value in &mut y[i..=index] {
                    *value /= scale;
                }
            }
        }
    }
    let mut norm = 0.0_f64;
    let mut pivot = 0;
    for (i, row) in q.chunks_exact(n).enumerate() {
        let x: f64 = row.iter().zip(y.iter()).map(|(a, b)| a * b).sum();
        out[i] = x;
        if x.abs() > out[pivot].abs() {
            pivot = i;
        }
        norm = norm.hypot(x);
    }
    if norm == 0. || !norm.is_finite() {
        return None;
    }
    let divisor = norm.copysign(out[pivot]);
    for x in out {
        *x /= divisor;
    }
    Some(())
}

#[inline(never)]
pub(super) fn solve(input: &[f64], n: usize, values_only: bool, out: &mut [f64]) -> Option<()> {
    let scale = input.iter().fold(0.0_f64, |s, x| s.max(x.abs()));
    if scale == 0. {
        if values_only {
            out.fill(0.);
        } else {
            identity(out, n);
        }
        return Some(());
    }
    let tol = 8. * n as f64 * f64::EPSILON;
    let mut h = [0.; CELLS];
    let mut q = [0.; CELLS];
    let h = &mut h[..n * n];
    let q = &mut q[..n * n];
    for (cell, x) in h.iter_mut().zip(input) {
        *cell = x / scale;
    }
    let basis = if values_only {
        None
    } else {
        identity(q, n);
        Some(&mut *q)
    };
    Schur { n, h, basis }.triangularize(tol)?;
    let mut order = [0; WIDTH];
    let order = &mut order[..n];
    for (i, v) in order.iter_mut().enumerate() {
        *v = i;
    }
    order.sort_unstable_by(|&i, &j| h[i * n + i].total_cmp(&h[j * n + j]).then(i.cmp(&j)));
    let mut column = [0.; WIDTH];
    let column = &mut column[..n];
    for (pos, &i) in order.iter().enumerate() {
        let value = h[i * n + i];
        if !value.is_finite() {
            return None;
        }
        if values_only {
            out[pos] = value * scale;
        } else {
            eigenvector(h, q, i, column, tol)?;
            for (j, row) in input.chunks_exact(n).enumerate() {
                let actual: f64 = row
                    .iter()
                    .zip(column.iter())
                    .map(|(a, b)| (a / scale) * b)
                    .sum();
                if (actual - value * column[j]).abs() > tol * 64. {
                    return None;
                }
                out[j * n + pos] = column[j];
            }
        }
    }
    Some(())
}
