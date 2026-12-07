//! Exact lengths in whole notes.

use serde_json::Value;

/// A length in whole notes, kept exact so positions inside a measure don't drift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Frac {
    pub(super) n: i64,
    pub(super) d: i64,
}

impl Frac {
    pub(super) const ZERO: Frac = Frac { n: 0, d: 1 };

    pub(super) fn new(n: i128, d: i128) -> Option<Frac> {
        let d = if d == 0 { 1 } else { d };
        let g = gcd(n.abs(), d.abs()).max(1) * d.signum();
        Some(Frac {
            n: (n / g).try_into().ok()?,
            d: (d / g).try_into().ok()?,
        })
    }

    pub(super) fn of(pair: &Value) -> Option<Frac> {
        Frac::new(
            i128::from(pair[0].as_i64().unwrap_or(0)),
            i128::from(pair[1].as_i64().unwrap_or(1)),
        )
    }

    pub(super) fn plus(self, o: Frac) -> Option<Frac> {
        self.add_scaled(o, 1)
    }

    pub(super) fn minus(self, o: Frac) -> Option<Frac> {
        self.add_scaled(o, -1)
    }

    fn add_scaled(self, o: Frac, sign: i128) -> Option<Frac> {
        let (left, right) = (i128::from(self.d), i128::from(o.d));
        let common = gcd(left, right);
        // Two products of an i64 numerator and a positive i64 denominator fit in i128.
        let n = i128::from(self.n) * (right / common) + sign * i128::from(o.n) * (left / common);
        Frac::new(n, (left / common) * right)
    }

    pub(super) fn times(self, o: Frac) -> Option<Frac> {
        Frac::new(
            i128::from(self.n) * i128::from(o.n),
            i128::from(self.d) * i128::from(o.d),
        )
    }

    pub(super) fn float(self) -> f64 {
        self.n as f64 / self.d as f64
    }

    pub(super) fn less(self, o: Frac) -> bool {
        i128::from(self.n) * i128::from(o.d) < i128::from(o.n) * i128::from(self.d)
    }
}

fn gcd(a: i128, b: i128) -> i128 {
    if b == 0 { a } else { gcd(b, a % b) }
}
