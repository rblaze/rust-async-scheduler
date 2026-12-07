//! Tick-based monotonic [`Instant`] and signed [`Duration`] types.
//!
//! Standard arithmetic operators (`+`, `-`, `*`, unary `-`) follow Rust's built-in `i64` overflow
//! semantics (panicking when `overflow-checks` are enabled and wrapping otherwise), while `/ 0`
//! and `MIN / -1` always panic. Use the `checked_*` or `saturating_*` methods when explicit
//! overflow handling is needed.

use core::task::{Context, Poll};

/// Monotonic point in time measured in [`Environment`](crate::executor::Environment) ticks.
///
/// # Examples
///
/// ```
/// use async_scheduler::time::{Duration, Instant};
///
/// let start = Instant::new(100);
/// let deadline = start + Duration::new(50);
///
/// assert!(deadline > start);
/// assert_eq!(deadline - start, Duration::new(50));
/// assert_eq!(deadline.ticks(), 150);
/// assert_eq!(Instant::MAX.checked_add(Duration::new(1)), None);
/// assert_eq!(Instant::MAX.saturating_add(Duration::new(1)), Instant::MAX);
/// ```
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(i64);

impl Instant {
    /// Smallest representable [`Instant`].
    pub const MIN: Self = Instant(i64::MIN);
    /// Largest representable [`Instant`].
    pub const MAX: Self = Instant(i64::MAX);

    /// Creates an [`Instant`] from a raw tick count.
    pub const fn new(ticks: i64) -> Self {
        Self(ticks)
    }

    /// Returns the raw tick count for this [`Instant`].
    #[must_use]
    pub const fn ticks(self) -> i64 {
        self.0
    }

    /// Adds a [`Duration`], returning `None` if overflow occurred.
    #[must_use]
    pub const fn checked_add(self, rhs: Duration) -> Option<Self> {
        match self.0.checked_add(rhs.0) {
            Some(ticks) => Some(Self(ticks)),
            None => None,
        }
    }

    /// Subtracts a [`Duration`], returning `None` if overflow occurred.
    #[must_use]
    pub const fn checked_sub(self, rhs: Duration) -> Option<Self> {
        match self.0.checked_sub(rhs.0) {
            Some(ticks) => Some(Self(ticks)),
            None => None,
        }
    }

    /// Returns the [`Duration`] elapsed since `earlier` (which may be negative if `earlier` is
    /// later than `self`), or `None` if overflow occurred.
    #[must_use]
    pub const fn checked_duration_since(self, earlier: Self) -> Option<Duration> {
        match self.0.checked_sub(earlier.0) {
            Some(ticks) => Some(Duration(ticks)),
            None => None,
        }
    }

    /// Saturating `Instant + Duration`. Clamps at [`Instant::MIN`] or [`Instant::MAX`].
    #[must_use]
    pub const fn saturating_add(self, rhs: Duration) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    /// Saturating `Instant - Duration`. Clamps at [`Instant::MIN`] or [`Instant::MAX`].
    #[must_use]
    pub const fn saturating_sub(self, rhs: Duration) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }

    /// Saturating `Instant - Instant`. Clamps at [`Duration::MIN`] or [`Duration::MAX`].
    #[must_use]
    pub const fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration(self.0.saturating_sub(earlier.0))
    }
}

impl core::fmt::Display for Instant {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "tick {}", self.0)
    }
}

/// Signed length of a time interval measured in ticks.
///
/// [`Duration::default()`] is [`Duration::ZERO`].
///
/// # Examples
///
/// ```
/// use async_scheduler::time::Duration;
///
/// let period = Duration::new(10);
/// assert_eq!(period * 3, Duration::new(30));
/// assert_eq!(period - Duration::new(25), Duration::new(-15)); // durations are signed
/// assert_eq!(Duration::new(-15).abs(), Duration::new(15));
/// assert_eq!(Duration::default(), Duration::ZERO);
/// assert_eq!(Duration::MAX.checked_mul(2), None);
/// ```
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Duration(i64);

impl Duration {
    /// Zero-length [`Duration`] (`0` ticks).
    pub const ZERO: Self = Duration(0);
    /// Smallest (most negative) representable [`Duration`].
    pub const MIN: Self = Duration(i64::MIN);
    /// Largest representable [`Duration`].
    pub const MAX: Self = Duration(i64::MAX);

    /// Creates a [`Duration`] from a signed tick count.
    pub const fn new(ticks: i64) -> Self {
        Self(ticks)
    }

    /// Returns the signed tick count for this [`Duration`].
    #[must_use]
    pub const fn ticks(self) -> i64 {
        self.0
    }

    /// Returns the absolute value of this [`Duration`], following `i64::abs` overflow rules.
    #[must_use]
    pub const fn abs(self) -> Self {
        Self(self.0.abs())
    }

    /// Checked absolute value, returning `None` if `self == Duration::MIN`.
    #[must_use]
    pub const fn checked_abs(self) -> Option<Self> {
        match self.0.checked_abs() {
            Some(ticks) => Some(Self(ticks)),
            None => None,
        }
    }

    /// Checked negation, returning `None` if `self == Duration::MIN`.
    #[must_use]
    pub const fn checked_neg(self) -> Option<Self> {
        match self.0.checked_neg() {
            Some(ticks) => Some(Self(ticks)),
            None => None,
        }
    }

    /// Checked `Duration + Duration`, returning `None` if overflow occurred.
    #[must_use]
    pub const fn checked_add(self, rhs: Self) -> Option<Self> {
        match self.0.checked_add(rhs.0) {
            Some(ticks) => Some(Self(ticks)),
            None => None,
        }
    }

    /// Checked `Duration - Duration`, returning `None` if overflow occurred.
    #[must_use]
    pub const fn checked_sub(self, rhs: Self) -> Option<Self> {
        match self.0.checked_sub(rhs.0) {
            Some(ticks) => Some(Self(ticks)),
            None => None,
        }
    }

    /// Checked `Duration * i64`, returning `None` if overflow occurred.
    #[must_use]
    pub const fn checked_mul(self, rhs: i64) -> Option<Self> {
        match self.0.checked_mul(rhs) {
            Some(ticks) => Some(Self(ticks)),
            None => None,
        }
    }

    /// Checked `Duration / i64`, returning `None` if `rhs == 0` or `Duration::MIN / -1` overflows.
    #[must_use]
    pub const fn checked_div(self, rhs: i64) -> Option<Self> {
        match self.0.checked_div(rhs) {
            Some(ticks) => Some(Self(ticks)),
            None => None,
        }
    }

    /// Saturating absolute value. Clamps [`Duration::MIN`] to [`Duration::MAX`].
    #[must_use]
    pub const fn saturating_abs(self) -> Self {
        Self(self.0.saturating_abs())
    }

    /// Saturating negation. Clamps [`Duration::MIN`] to [`Duration::MAX`].
    #[must_use]
    pub const fn saturating_neg(self) -> Self {
        Self(self.0.saturating_neg())
    }

    /// Saturating `Duration + Duration`. Clamps at [`Duration::MIN`] or [`Duration::MAX`].
    #[must_use]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    /// Saturating `Duration - Duration`. Clamps at [`Duration::MIN`] or [`Duration::MAX`].
    #[must_use]
    pub const fn saturating_sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }

    /// Saturating `Duration * i64`. Clamps at [`Duration::MIN`] or [`Duration::MAX`].
    #[must_use]
    pub const fn saturating_mul(self, rhs: i64) -> Self {
        Self(self.0.saturating_mul(rhs))
    }
}

impl core::fmt::Display for Duration {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.0 == 1 {
            write!(f, "1 tick")
        } else {
            write!(f, "{} ticks", self.0)
        }
    }
}

impl core::ops::Add<Duration> for Instant {
    type Output = Self;

    fn add(self, rhs: Duration) -> Self::Output {
        Self(self.0 + rhs.0)
    }
}

impl core::ops::AddAssign<Duration> for Instant {
    fn add_assign(&mut self, rhs: Duration) {
        *self = *self + rhs;
    }
}

impl core::ops::Sub<Duration> for Instant {
    type Output = Self;

    fn sub(self, rhs: Duration) -> Self::Output {
        Self(self.0 - rhs.0)
    }
}

impl core::ops::SubAssign<Duration> for Instant {
    fn sub_assign(&mut self, rhs: Duration) {
        *self = *self - rhs;
    }
}

impl core::ops::Sub for Instant {
    type Output = Duration;

    fn sub(self, rhs: Self) -> Self::Output {
        Duration(self.0 - rhs.0)
    }
}

impl core::ops::Add for Duration {
    type Output = Self;

    fn add(self, rhs: Self) -> Self::Output {
        Self(self.0 + rhs.0)
    }
}

impl core::ops::AddAssign for Duration {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

impl core::ops::Sub for Duration {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self::Output {
        Self(self.0 - rhs.0)
    }
}

impl core::ops::SubAssign for Duration {
    fn sub_assign(&mut self, rhs: Self) {
        *self = *self - rhs;
    }
}

impl core::ops::Mul<i64> for Duration {
    type Output = Self;

    fn mul(self, rhs: i64) -> Self::Output {
        Self(self.0 * rhs)
    }
}

impl core::ops::Mul<Duration> for i64 {
    type Output = Duration;

    fn mul(self, rhs: Duration) -> Self::Output {
        Duration(self * rhs.0)
    }
}

impl core::ops::MulAssign<i64> for Duration {
    fn mul_assign(&mut self, rhs: i64) {
        *self = *self * rhs;
    }
}

impl core::ops::Div<i64> for Duration {
    type Output = Self;

    fn div(self, rhs: i64) -> Self::Output {
        Self(self.0 / rhs)
    }
}

impl core::ops::DivAssign<i64> for Duration {
    fn div_assign(&mut self, rhs: i64) {
        *self = *self / rhs;
    }
}

impl core::ops::Neg for Duration {
    type Output = Self;

    fn neg(self) -> Self::Output {
        Self(-self.0)
    }
}

impl core::iter::Sum for Duration {
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, |acc, d| acc + d)
    }
}

impl<'a> core::iter::Sum<&'a Self> for Duration {
    fn sum<I: Iterator<Item = &'a Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, |acc, &d| acc + d)
    }
}

/// Future returned by [`crate::now`].
///
/// See [`crate::now`] for an example.
#[derive(Clone, PartialEq, Eq)]
#[must_use = "futures do nothing unless polled"]
pub struct Now {
    _priv: (),
}

impl core::fmt::Debug for Now {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Now").finish()
    }
}

impl Now {
    pub(crate) const fn new() -> Self {
        Self { _priv: () }
    }
}

impl Future for Now {
    type Output = Instant;

    fn poll(self: core::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Poll::Ready(
            crate::waker::from_waker(cx.waker())
                .executor()
                .current_time(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic_operators() {
        assert_eq!(Instant::new(10) + Duration::new(5), Instant::new(15));
        assert_eq!(Instant::new(10) - Duration::new(4), Instant::new(6));
        assert_eq!(Instant::new(10) - Instant::new(5), Duration::new(5));
        assert_eq!(Instant::new(5) - Instant::new(10), Duration::new(-5));

        assert_eq!(Duration::new(10) + Duration::new(5), Duration::new(15));
        assert_eq!(Duration::new(10) - Duration::new(5), Duration::new(5));
        assert_eq!(Duration::new(5) - Duration::new(10), Duration::new(-5));
        assert_eq!(Duration::new(10) * 2, Duration::new(20));
        assert_eq!(2 * Duration::new(10), Duration::new(20));
        assert_eq!(Duration::new(10) / 2, Duration::new(5));

        let parts = [Duration::new(3), Duration::new(4), Duration::new(-2)];
        assert_eq!(parts.into_iter().sum::<Duration>(), Duration::new(5));
        assert_eq!(parts.iter().sum::<Duration>(), Duration::new(5));
        assert_eq!(format!("{:?}", crate::now()), "Now");
    }

    #[test]
    fn checked_and_saturating_instant_ops() {
        assert_eq!(Instant::MAX.checked_add(Duration::new(1)), None);
        assert_eq!(Instant::MIN.checked_sub(Duration::new(1)), None);
        assert_eq!(Instant::MAX.checked_duration_since(Instant::new(-1)), None);

        assert_eq!(Instant::MAX.saturating_add(Duration::new(1)), Instant::MAX);
        assert_eq!(Instant::MIN.saturating_sub(Duration::new(1)), Instant::MIN);
        assert_eq!(
            Instant::MAX.saturating_duration_since(Instant::new(-1)),
            Duration::MAX
        );
    }

    #[test]
    fn checked_and_saturating_duration_ops() {
        assert_eq!(Duration::MAX.checked_add(Duration::new(1)), None);
        assert_eq!(Duration::MIN.checked_sub(Duration::new(1)), None);
        assert_eq!(Duration::MAX.checked_mul(2), None);
        assert_eq!(Duration::new(10).checked_div(0), None);
        assert_eq!(Duration::MIN.checked_div(-1), None);

        assert_eq!(
            Duration::MAX.saturating_add(Duration::new(1)),
            Duration::MAX
        );
        assert_eq!(
            Duration::MIN.saturating_sub(Duration::new(1)),
            Duration::MIN
        );
        assert_eq!(Duration::MAX.saturating_mul(2), Duration::MAX);
        assert_eq!(Duration::new(-7).abs(), Duration::new(7));
        assert_eq!(Duration::MIN.checked_abs(), None);
        assert_eq!(Duration::MIN.checked_neg(), None);
        assert_eq!(Duration::MIN.saturating_abs(), Duration::MAX);
        assert_eq!(Duration::MIN.saturating_neg(), Duration::MAX);
    }

    #[test]
    fn assign_and_neg_ops() {
        let mut instant = Instant::new(10);
        instant += Duration::new(5);
        assert_eq!(instant, Instant::new(15));
        instant -= Duration::new(3);
        assert_eq!(instant, Instant::new(12));

        let mut d = Duration::new(6);
        d += Duration::new(4);
        assert_eq!(d, Duration::new(10));
        d -= Duration::new(2);
        assert_eq!(d, Duration::new(8));
        d *= 3;
        assert_eq!(d, Duration::new(24));
        d /= 4;
        assert_eq!(d, Duration::new(6));
        assert_eq!(-d, Duration::new(-6));
    }
}
