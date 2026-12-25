//! Per-run capture accounting: how many evidence bytes a run may still keep
//! (docs/adr/ADR-010-artifact-lifecycle-and-capture-accounting.md).

use crate::domain::CaptureBudget;
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureAccountingError {
    ZeroCaptureLimit,
    ZeroArtifactCap,
    CountersExceedLimit,
    BudgetExhausted,
    RetainedExceedsReservation,
    ReservationNotHeld,
}

impl fmt::Display for CaptureAccountingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::ZeroCaptureLimit => "run capture limit must be greater than zero",
            Self::ZeroArtifactCap => "artifact capture cap must be greater than zero",
            Self::CountersExceedLimit => "reserved and retained bytes exceed the run capture limit",
            Self::BudgetExhausted => "no run capture budget remains",
            Self::RetainedExceedsReservation => "retained bytes exceed the reservation",
            Self::ReservationNotHeld => "the run does not hold this reservation",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for CaptureAccountingError {}

/// Bytes set aside for one artifact, and that artifact's effective capture limit.
///
/// Not `Clone` or `Copy`, so each value is settled at most once.
#[derive(Debug, Eq, PartialEq)]
pub struct CaptureReservation {
    bytes: u64,
}

impl CaptureReservation {
    /// Rebuilds the reservation held by a stored staging artifact.
    pub const fn from_stored(bytes: u64) -> Result<Self, CaptureAccountingError> {
        if bytes == 0 {
            return Err(CaptureAccountingError::ZeroArtifactCap);
        }
        Ok(Self { bytes })
    }

    pub const fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// One run's capture counters. `reserved + retained` never exceeds `limit`, and an
/// operation that returns an error changes no counter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureAccounting {
    limit: u64,
    reserved: u64,
    retained: u64,
}

impl CaptureAccounting {
    /// Accounting for a new run, with its whole budget available.
    pub const fn try_new(limit: u64) -> Result<Self, CaptureAccountingError> {
        Self::from_stored(limit, 0, 0)
    }

    pub const fn from_stored(
        limit: u64,
        reserved: u64,
        retained: u64,
    ) -> Result<Self, CaptureAccountingError> {
        if limit == 0 {
            return Err(CaptureAccountingError::ZeroCaptureLimit);
        }
        match reserved.checked_add(retained) {
            Some(used) if used <= limit => Ok(Self {
                limit,
                reserved,
                retained,
            }),
            Some(_) | None => Err(CaptureAccountingError::CountersExceedLimit),
        }
    }

    pub const fn remaining(&self) -> u64 {
        // Cannot underflow: every constructor and operation keeps the sum in the limit.
        self.limit - self.reserved - self.retained
    }

    pub const fn budget(&self) -> CaptureBudget {
        if self.remaining() == 0 {
            CaptureBudget::Exhausted
        } else {
            CaptureBudget::Available
        }
    }

    /// Reserves the smaller of `artifact_cap` and the remaining budget.
    pub fn reserve(
        &mut self,
        artifact_cap: u64,
    ) -> Result<CaptureReservation, CaptureAccountingError> {
        if artifact_cap == 0 {
            return Err(CaptureAccountingError::ZeroArtifactCap);
        }
        let bytes = artifact_cap.min(self.remaining());
        if bytes == 0 {
            return Err(CaptureAccountingError::BudgetExhausted);
        }
        *self = Self::from_stored(self.limit, self.reserved + bytes, self.retained)?;
        Ok(CaptureReservation { bytes })
    }

    /// Releases the whole reservation and counts `retained` bytes as kept. Pass zero
    /// when no bytes were kept.
    ///
    /// A reservation does not name its run, so the caller must load it and the
    /// accounting for the same run.
    pub fn settle(
        &mut self,
        reservation: CaptureReservation,
        retained: u64,
    ) -> Result<(), CaptureAccountingError> {
        let reserved = self
            .reserved
            .checked_sub(reservation.bytes)
            .ok_or(CaptureAccountingError::ReservationNotHeld)?;
        if retained > reservation.bytes {
            return Err(CaptureAccountingError::RetainedExceedsReservation);
        }
        *self = Self::from_stored(self.limit, reserved, self.retained + retained)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(limit: u64, reserved: u64, retained: u64) -> CaptureAccounting {
        CaptureAccounting::from_stored(limit, reserved, retained).unwrap()
    }

    #[test]
    fn new_accounting_has_the_full_budget() {
        let accounting = CaptureAccounting::try_new(100).unwrap();

        assert_eq!(accounting.remaining(), 100);
        assert_eq!(accounting.budget(), CaptureBudget::Available);
    }

    #[test]
    fn zero_capture_limit_is_rejected() {
        let expected = Err(CaptureAccountingError::ZeroCaptureLimit);

        assert_eq!(CaptureAccounting::try_new(0), expected);
        assert_eq!(CaptureAccounting::from_stored(0, 0, 0), expected);
    }

    #[test]
    fn zero_artifact_cap_is_rejected() {
        let mut accounting = CaptureAccounting::try_new(100).unwrap();
        let expected = Err(CaptureAccountingError::ZeroArtifactCap);

        assert_eq!(accounting.reserve(0), expected);
        assert_eq!(CaptureReservation::from_stored(0), expected);
        assert_eq!(accounting, stored(100, 0, 0));
    }

    #[test]
    fn stored_counters_above_the_limit_are_rejected() {
        let expected = Err(CaptureAccountingError::CountersExceedLimit);

        assert_eq!(CaptureAccounting::from_stored(100, 60, 41), expected);
        assert_eq!(
            CaptureAccounting::from_stored(u64::MAX, u64::MAX, 1),
            expected
        );
    }

    #[test]
    fn reservation_uses_the_artifact_cap_when_it_is_smaller() {
        let mut accounting = CaptureAccounting::try_new(100).unwrap();

        assert_eq!(accounting.reserve(30).unwrap().bytes(), 30);
        assert_eq!(accounting, stored(100, 30, 0));
    }

    #[test]
    fn reservation_uses_the_remaining_budget_when_it_is_smaller() {
        let mut accounting = stored(100, 20, 60);

        assert_eq!(accounting.reserve(30).unwrap().bytes(), 20);
        assert_eq!(accounting, stored(100, 40, 60));
    }

    #[test]
    fn reservation_without_budget_is_rejected() {
        let mut accounting = stored(100, 40, 60);

        assert_eq!(
            accounting.reserve(1),
            Err(CaptureAccountingError::BudgetExhausted)
        );
        assert_eq!(accounting, stored(100, 40, 60));
    }

    #[test]
    fn settling_keeps_only_the_retained_bytes() {
        let mut accounting = stored(100, 10, 20);
        let reservation = accounting.reserve(50).unwrap();

        accounting.settle(reservation, 15).unwrap();

        assert_eq!(accounting, stored(100, 10, 35));
        assert_eq!(accounting.remaining(), 55);
    }

    #[test]
    fn settling_with_nothing_retained_restores_the_budget() {
        let mut accounting = CaptureAccounting::try_new(100).unwrap();
        let reservation = accounting.reserve(50).unwrap();

        accounting.settle(reservation, 0).unwrap();

        assert_eq!(accounting, stored(100, 0, 0));
    }

    #[test]
    fn retaining_the_whole_reservation_is_accepted() {
        let mut accounting = CaptureAccounting::try_new(100).unwrap();
        let reservation = accounting.reserve(100).unwrap();

        accounting.settle(reservation, 100).unwrap();

        assert_eq!(accounting, stored(100, 0, 100));
    }

    #[test]
    fn retaining_more_than_the_reservation_is_rejected() {
        let mut accounting = CaptureAccounting::try_new(100).unwrap();
        let reservation = accounting.reserve(50).unwrap();

        assert_eq!(
            accounting.settle(reservation, 51),
            Err(CaptureAccountingError::RetainedExceedsReservation)
        );
        assert_eq!(accounting, stored(100, 50, 0));
    }

    #[test]
    fn settling_a_reservation_not_held_is_rejected() {
        let mut accounting = stored(100, 30, 0);
        let reservation = CaptureReservation::from_stored(31).unwrap();

        assert_eq!(
            accounting.settle(reservation, 0),
            Err(CaptureAccountingError::ReservationNotHeld)
        );
        assert_eq!(accounting, stored(100, 30, 0));
    }

    #[test]
    fn budget_is_exhausted_only_at_the_limit() {
        assert_eq!(stored(100, 40, 59).budget(), CaptureBudget::Available);
        assert_eq!(stored(100, 40, 60).budget(), CaptureBudget::Exhausted);
    }
}
