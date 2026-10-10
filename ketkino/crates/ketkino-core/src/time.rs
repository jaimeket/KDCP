use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// An exact fraction `num/den` (`den > 0`), always in lowest terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

impl Rational {
    pub const ZERO: Rational = Rational { num: 0, den: 1 };

    /// Reduces to lowest terms. A zero denominator gives `0/1` (callers treat it as unknown).
    pub fn new(num: i64, den: i64) -> Self {
        if den == 0 {
            return Self::ZERO;
        }
        let (n, d) = if den < 0 { (-num, -den) } else { (num, den) };
        let g = gcd(n.unsigned_abs(), d as u64).max(1) as i64;
        Rational { num: n / g, den: d / g }
    }

    pub fn is_zero(self) -> bool {
        self.num == 0
    }

    pub fn as_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    pub fn recip(self) -> Self {
        Rational::new(self.den, self.num)
    }
}

impl PartialOrd for Rational {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Rational {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.num as i128 * other.den as i128).cmp(&(other.num as i128 * self.den as i128))
    }
}

/// `value` ticks of `time_base` seconds each. `None` pts means unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Timestamp {
    pub value: i64,
    pub time_base: Rational,
}

impl Timestamp {
    pub fn new(value: i64, time_base: Rational) -> Self {
        Timestamp { value, time_base }
    }

    pub fn seconds(self) -> f64 {
        self.value as f64 * self.time_base.as_f64()
    }

    /// Re-expresses this time in `tb`, rounding to nearest (half away from zero).
    pub fn rescale(self, tb: Rational) -> Timestamp {
        let num = self.value as i128 * self.time_base.num as i128 * tb.den as i128;
        let den = self.time_base.den as i128 * tb.num as i128;
        if den == 0 {
            return Timestamp::new(0, tb);
        }
        let half = den.abs() / 2;
        let q = if (num < 0) == (den < 0) { (num + half * den.signum()) / den } else { (num - half * den.signum()) / den };
        Timestamp::new(q as i64, tb)
    }
}

impl PartialOrd for Timestamp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        let a = self.value as i128 * self.time_base.num as i128 * other.time_base.den as i128;
        let b = other.value as i128 * other.time_base.num as i128 * self.time_base.den as i128;
        Some(a.cmp(&b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rational_reduces_and_orders() {
        assert_eq!(Rational::new(48000, 2000), Rational::new(24, 1));
        assert_eq!(Rational::new(1, -2), Rational::new(-1, 2));
        assert!(Rational::new(24000, 1001) < Rational::new(24, 1));
        assert_eq!(Rational::new(5, 0), Rational::ZERO);
    }

    #[test]
    fn rescale_rounds_to_nearest() {
        let t = Timestamp::new(1001, Rational::new(1, 24000));
        assert_eq!(t.rescale(Rational::new(1, 1000)).value, 42); // 41.7
        assert_eq!(Timestamp::new(-1001, Rational::new(1, 24000)).rescale(Rational::new(1, 1000)).value, -42);
        assert_eq!(Timestamp::new(90000, Rational::new(1, 90000)).rescale(Rational::new(1, 48000)).value, 48000);
    }

    #[test]
    fn timestamps_compare_across_time_bases() {
        let a = Timestamp::new(1, Rational::new(1, 1000));
        let b = Timestamp::new(1, Rational::new(1, 48000));
        assert!(a > b);
    }
}
