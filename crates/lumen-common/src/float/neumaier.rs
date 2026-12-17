//! Neumaier's compensated summation, the way CPython's `sum` adds floats.

/// A running sum that keeps the rounding error of each addition.
#[derive(Clone, Copy, Debug)]
pub struct Neumaier {
    sum: f64,
    compensation: f64,
}

impl Neumaier {
    pub fn new(start: f64) -> Self {
        Self { sum: start, compensation: 0.0 }
    }

    pub fn push(&mut self, x: f64) {
        let t = self.sum + x;
        self.compensation += if self.sum.abs() >= x.abs() { (self.sum - t) + x } else { (x - t) + self.sum };
        self.sum = t;
    }

    pub fn result(&self) -> f64 {
        let total = self.sum + self.compensation;
        if total.is_finite() { total } else { self.sum }
    }
}

#[cfg(test)]
mod tests {
    use super::Neumaier;

    #[test]
    fn tenth_ten_times_is_one() {
        let mut n = Neumaier::new(0.0);
        for _ in 0..10 {
            n.push(0.1);
        }
        assert_eq!(n.result(), 1.0);
    }
}
