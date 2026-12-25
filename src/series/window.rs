//! Two-stack sliding windows.

/// Associative semigroup/monoid over a contiguous window slice.
pub trait WindowMonoid: Copy {
    fn identity() -> Self;
    fn combine(left: Self, right: Self) -> Self;
}

/// Fixed-capacity sliding window storing up to `max_len` committed elements with O(1) aggregate query.
#[derive(Debug)]
pub struct TwoStackWindow<M: WindowMonoid> {
    max_len: usize,
    /// Older elements popped from the back; stores `(elem, suffix_aggregate_from_here_to_top)`.
    front: Vec<(M, M)>,
    /// Newer elements pushed to the back; stores `(elem, prefix_aggregate_from_bottom_to_here)`.
    back: Vec<(M, M)>,
}

impl<M: WindowMonoid> Clone for TwoStackWindow<M> {
    fn clone(&self) -> Self {
        // A snapshot taken before the first rotation must also have room for
        // both full stacks. Vec::clone only guarantees capacity for len().
        let mut window = Self::new(self.max_len);
        window.front.extend_from_slice(&self.front);
        window.back.extend_from_slice(&self.back);
        window
    }
}

impl<M: WindowMonoid> TwoStackWindow<M> {
    pub fn new(max_len: usize) -> Self {
        // push() appends before eviction. Reserve the transient slot on both
        // stacks to avoid growing them without changing reduction order.
        let capacity = if max_len == 0 { 0 } else { max_len + 1 };
        Self {
            max_len,
            front: Vec::with_capacity(capacity),
            back: Vec::with_capacity(capacity),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.front.len() + self.back.len()
    }

    /// Strictly O(1) worst-case immutable aggregate over all elements currently in the window.
    #[inline]
    pub fn aggregate(&self) -> M {
        match (self.front.last(), self.back.last()) {
            (Some(&(_, f_agg)), Some(&(_, b_agg))) => M::combine(f_agg, b_agg),
            (Some(&(_, f_agg)), None) => f_agg,
            (None, Some(&(_, b_agg))) => b_agg,
            (None, None) => M::identity(),
        }
    }

    /// Amortized O(1) push with automatic eviction when `len() > max_len`.
    #[inline(always)]
    pub fn push(&mut self, value: M) {
        if self.max_len == 0 {
            return;
        }
        let next_agg = match self.back.last() {
            Some(&(_, prev)) => M::combine(prev, value),
            None => value,
        };
        self.back.push((value, next_agg));

        if self.len() > self.max_len {
            self.pop_oldest();
        }
    }

    fn pop_oldest(&mut self) {
        if self.front.is_empty() {
            while let Some((val, _)) = self.back.pop() {
                let next_agg = match self.front.last() {
                    Some(&(_, prev_suffix)) => M::combine(val, prev_suffix),
                    None => val,
                };
                self.front.push((val, next_agg));
            }
        }
        self.front.pop();
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WelfordMonoid {
    pub count: usize,
    pub mean: f64,
    pub m2: f64,
}

impl WelfordMonoid {
    #[inline]
    pub fn single(x: f64) -> Self {
        Self {
            count: 1,
            mean: x,
            m2: 0.0,
        }
    }
}

impl WindowMonoid for WelfordMonoid {
    #[inline]
    fn identity() -> Self {
        Self {
            count: 0,
            mean: 0.0,
            m2: 0.0,
        }
    }

    #[inline]
    fn combine(left: Self, right: Self) -> Self {
        if left.count == 0 {
            return right;
        }
        if right.count == 0 {
            return left;
        }
        let na = left.count as f64;
        let nb = right.count as f64;
        let n = na + nb;
        let delta = right.mean - left.mean;
        let mean = left.mean + delta * (nb / n);
        let m2 = left.m2 + right.m2 + delta * delta * (na * nb / n);
        Self {
            count: left.count + right.count,
            mean,
            m2,
        }
    }
}
