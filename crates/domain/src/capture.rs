//! Per-run capture accounting: how many evidence bytes a run may still keep
//! (docs/adr/ADR-010-artifact-lifecycle-and-capture-accounting.md).

use crate::domain::CaptureBudget;
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureAccountingError {
    ZeroCaptureLimit,
    ZeroApprovedLimit,
    CountersExceedLimit,
    RetainedExceedsReservation,
    ReservationNotHeld,
}

impl fmt::Display for CaptureAccountingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::ZeroCaptureLimit => "run capture limit must be greater than zero",
            Self::ZeroApprovedLimit => "approved capture limits must be greater than zero",
            Self::CountersExceedLimit => "reserved and retained bytes exceed the run capture limit",
            Self::RetainedExceedsReservation => "retained bytes exceed the reservation",
            Self::ReservationNotHeld => "the run does not hold this reservation",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for CaptureAccountingError {}

/// The capture limits an operator approved for an attempt. They may be lower than
/// the run's own limit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ApprovedCapture {
    pub artifact_bytes: u64,
    pub run_bytes: u64,
}

/// Bytes set aside for one artifact, and that artifact's effective capture limit.
/// Zero when the run had no budget left.
///
/// Not `Clone` or `Copy`, so each value is settled at most once.
#[derive(Debug, Eq, PartialEq)]
pub struct CaptureReservation {
    bytes: u64,
}

impl CaptureReservation {
    /// Rebuilds the reservation held by a stored staging artifact.
    pub const fn from_stored(bytes: u64) -> Self {
        Self { bytes }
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

    pub const fn reserved(&self) -> u64 {
        self.reserved
    }

    pub const fn retained(&self) -> u64 {
        self.retained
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

    /// Reserves the most that both approved limits and the remaining budget allow.
    pub fn reserve(
        &mut self,
        approved: ApprovedCapture,
    ) -> Result<CaptureReservation, CaptureAccountingError> {
        if approved.artifact_bytes == 0 || approved.run_bytes == 0 {
            return Err(CaptureAccountingError::ZeroApprovedLimit);
        }
        let left_of_approval = approved
            .run_bytes
            .saturating_sub(self.reserved + self.retained);
        let bytes = approved
            .artifact_bytes
            .min(left_of_approval)
            .min(self.remaining());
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

    fn approved(artifact_bytes: u64, run_bytes: u64) -> ApprovedCapture {
        ApprovedCapture {
            artifact_bytes,
            run_bytes,
        }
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
    fn a_zero_approved_limit_is_rejected() {
        let mut accounting = CaptureAccounting::try_new(100).unwrap();

        for limits in [approved(0, 100), approved(100, 0)] {
            assert_eq!(
                accounting.reserve(limits),
                Err(CaptureAccountingError::ZeroApprovedLimit)
            );
        }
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
    fn reservation_uses_the_approved_artifact_limit_when_it_is_smaller() {
        let mut accounting = CaptureAccounting::try_new(100).unwrap();

        assert_eq!(accounting.reserve(approved(30, 100)).unwrap().bytes(), 30);
        assert_eq!(accounting, stored(100, 30, 0));
    }

    #[test]
    fn reservation_uses_the_approved_run_limit_when_it_is_smaller() {
        let mut accounting = stored(100, 10, 20);

        assert_eq!(accounting.reserve(approved(50, 45)).unwrap().bytes(), 15);
        assert_eq!(accounting, stored(100, 25, 20));
    }

    #[test]
    fn reservation_uses_the_remaining_budget_when_it_is_smaller() {
        let mut accounting = stored(100, 20, 60);

        assert_eq!(accounting.reserve(approved(30, 100)).unwrap().bytes(), 20);
        assert_eq!(accounting, stored(100, 40, 60));
    }

    #[test]
    fn reservation_without_budget_holds_no_bytes() {
        let mut full = stored(100, 40, 60);
        assert_eq!(full.reserve(approved(1, 100)).unwrap().bytes(), 0);
        assert_eq!(full, stored(100, 40, 60));

        let mut over_the_approval = stored(100, 0, 60);
        assert_eq!(
            over_the_approval.reserve(approved(1, 50)).unwrap().bytes(),
            0
        );
        assert_eq!(over_the_approval, stored(100, 0, 60));
    }

    #[test]
    fn settling_keeps_only_the_retained_bytes() {
        let mut accounting = stored(100, 10, 20);
        let reservation = accounting.reserve(approved(50, 100)).unwrap();

        accounting.settle(reservation, 15).unwrap();

        assert_eq!(accounting, stored(100, 10, 35));
        assert_eq!(accounting.remaining(), 55);
    }

    #[test]
    fn settling_with_nothing_retained_restores_the_budget() {
        let mut accounting = CaptureAccounting::try_new(100).unwrap();
        let reservation = accounting.reserve(approved(50, 100)).unwrap();

        accounting.settle(reservation, 0).unwrap();

        assert_eq!(accounting, stored(100, 0, 0));
    }

    #[test]
    fn retaining_the_whole_reservation_is_accepted() {
        let mut accounting = CaptureAccounting::try_new(100).unwrap();
        let reservation = accounting.reserve(approved(100, 100)).unwrap();

        accounting.settle(reservation, 100).unwrap();

        assert_eq!(accounting, stored(100, 0, 100));
    }

    #[test]
    fn retaining_more_than_the_reservation_is_rejected() {
        let mut accounting = CaptureAccounting::try_new(100).unwrap();
        let reservation = accounting.reserve(approved(50, 100)).unwrap();

        assert_eq!(
            accounting.settle(reservation, 51),
            Err(CaptureAccountingError::RetainedExceedsReservation)
        );
        assert_eq!(accounting, stored(100, 50, 0));
    }

    #[test]
    fn settling_a_reservation_not_held_is_rejected() {
        let mut accounting = stored(100, 30, 0);
        let reservation = CaptureReservation::from_stored(31);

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
