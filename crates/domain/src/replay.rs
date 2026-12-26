//! Derives a run's state from its accepted events, in order
//! (docs/domain-model.md, "Run lifecycle derivation").
//!
//! It holds no I/O and cannot cause any effect. A history that is incomplete or
//! contradicts itself is refused, never repaired.

use crate::domain::{
    ExecutionAttemptId, ExecutionOutcome, ObservationAvailability, Run, RunLifecycle,
    RunTransitionError,
};
use std::fmt;

/// What one event means for the run's state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunFact {
    Created,
    AttemptPrepared(ExecutionAttemptId),
    OutcomeRecorded(ExecutionAttemptId, ExecutionOutcome),
    ObservationRecorded(ExecutionAttemptId, ObservationAvailability),
    CaptureClosed,
    Aborted,
    /// Recorded for the history only.
    NoStateChange,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AttemptState {
    pub id: ExecutionAttemptId,
    /// `None` until an outcome is established, which is not the same as `Unknown`.
    pub outcome: Option<ExecutionOutcome>,
    pub observation: Option<ObservationAvailability>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunState {
    pub run: Run,
    /// M1 allows one attempt per run.
    pub attempt: Option<AttemptState>,
    pub capture_closed: bool,
    /// The sequence of the last event this state includes.
    pub last_sequence: u64,
}

impl RunState {
    /// The state after one more fact. A command checks a fact here before it records
    /// it, so it never writes a history that replay would refuse.
    pub fn after(self, fact: RunFact) -> Result<Self, ReplayError> {
        RunHistory { state: self }
            .apply(self.last_sequence.saturating_add(1), fact)?
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayError {
    /// The run has no events.
    Empty,
    OutOfOrder {
        expected: u64,
        found: u64,
    },
    NotCreatedFirst,
    /// The event is about an attempt that was not prepared.
    UnknownAttempt,
    /// A fact that holds once was recorded again.
    RepeatedFact,
    /// The run was aborted while its attempt had no outcome.
    AbortedWithoutOutcome,
    InvalidTransition(RunTransitionError),
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the run has no events"),
            Self::OutOfOrder { expected, found } => {
                write!(f, "expected event {expected}, found {found}")
            }
            Self::NotCreatedFirst => f.write_str("the first event does not create the run"),
            Self::UnknownAttempt => f.write_str("event for an attempt that was not prepared"),
            Self::RepeatedFact => f.write_str("a fact that holds once was recorded again"),
            Self::AbortedWithoutOutcome => {
                f.write_str("the run was aborted before its attempt had an outcome")
            }
            Self::InvalidTransition(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ReplayError {}

impl From<RunTransitionError> for ReplayError {
    fn from(error: RunTransitionError) -> Self {
        Self::InvalidTransition(error)
    }
}

/// A run's events applied so far. Uses constant memory, however long the history.
#[derive(Clone, Debug)]
pub struct RunHistory {
    state: RunState,
}

impl RunHistory {
    pub const fn new(run: Run) -> Self {
        Self {
            state: RunState {
                run,
                attempt: None,
                capture_closed: false,
                last_sequence: 0,
            },
        }
    }

    /// Applies the next event. A refused event consumes the history, so a partly
    /// applied one can never be finished.
    pub fn apply(mut self, sequence: u64, fact: RunFact) -> Result<Self, ReplayError> {
        let expected = self.state.last_sequence.saturating_add(1);
        if sequence != expected {
            return Err(ReplayError::OutOfOrder {
                expected,
                found: sequence,
            });
        }
        match (sequence, fact) {
            (1, RunFact::Created) => {}
            (1, _) => return Err(ReplayError::NotCreatedFirst),
            (_, fact) => self.apply_later(fact)?,
        }
        self.state.last_sequence = sequence;
        Ok(self)
    }

    pub const fn finish(self) -> Result<RunState, ReplayError> {
        if self.state.last_sequence == 0 {
            return Err(ReplayError::Empty);
        }
        Ok(self.state)
    }

    fn apply_later(&mut self, fact: RunFact) -> Result<(), ReplayError> {
        match fact {
            RunFact::Created => Err(ReplayError::RepeatedFact),
            RunFact::AttemptPrepared(id) => {
                if self.state.attempt.is_some() {
                    return Err(ReplayError::RepeatedFact);
                }
                self.state.run.transition(RunLifecycle::Active)?;
                self.state.attempt = Some(AttemptState {
                    id,
                    outcome: None,
                    observation: None,
                });
                Ok(())
            }
            RunFact::OutcomeRecorded(id, outcome) => {
                record_once(&mut self.attempt(id)?.outcome, outcome)?;
                match outcome {
                    ExecutionOutcome::NotStarted(_) => {}
                    ExecutionOutcome::Completed => {
                        self.state.run.transition(RunLifecycle::Completed)?;
                    }
                    ExecutionOutcome::Interrupted | ExecutionOutcome::Unknown => {
                        self.state
                            .run
                            .transition(RunLifecycle::NeedsReconciliation)?;
                    }
                }
                Ok(())
            }
            RunFact::ObservationRecorded(id, observation) => {
                record_once(&mut self.attempt(id)?.observation, observation)
            }
            RunFact::CaptureClosed => {
                if self.state.capture_closed {
                    return Err(ReplayError::RepeatedFact);
                }
                self.state.capture_closed = true;
                Ok(())
            }
            RunFact::Aborted => {
                if self.state.attempt.is_some_and(|a| a.outcome.is_none()) {
                    return Err(ReplayError::AbortedWithoutOutcome);
                }
                Ok(self.state.run.transition(RunLifecycle::Aborted)?)
            }
            RunFact::NoStateChange => Ok(()),
        }
    }

    fn attempt(&mut self, id: ExecutionAttemptId) -> Result<&mut AttemptState, ReplayError> {
        self.state
            .attempt
            .as_mut()
            .filter(|attempt| attempt.id == id)
            .ok_or(ReplayError::UnknownAttempt)
    }
}

fn record_once<T>(slot: &mut Option<T>, value: T) -> Result<(), ReplayError> {
    if slot.is_some() {
        return Err(ReplayError::RepeatedFact);
    }
    *slot = Some(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{CaptureReasonCode, EngagementId, NotStartedReason, RunId, TenantId};

    const ATTEMPT: ExecutionAttemptId = ExecutionAttemptId::from_bytes([4; 16]);
    const OTHER: ExecutionAttemptId = ExecutionAttemptId::from_bytes([5; 16]);
    const PREPARED: RunFact = RunFact::AttemptPrepared(ATTEMPT);
    const DENIED: ExecutionOutcome = ExecutionOutcome::NotStarted(NotStartedReason::Denied);
    const LATE: ObservationAvailability =
        ObservationAvailability::Incomplete(CaptureReasonCode::RecoveryInterrupted);

    fn outcome(outcome: ExecutionOutcome) -> RunFact {
        RunFact::OutcomeRecorded(ATTEMPT, outcome)
    }

    fn new_history() -> RunHistory {
        RunHistory::new(Run::new(
            RunId::from_bytes([1; 16]),
            TenantId::from_bytes([2; 16]),
            EngagementId::from_bytes([3; 16]),
        ))
    }

    /// Applies `run_created` and then `facts`.
    fn replay(facts: &[RunFact]) -> Result<RunState, ReplayError> {
        let created = new_history().apply(1, RunFact::Created)?;
        (2..)
            .zip(facts)
            .try_fold(created, |history, (sequence, fact)| {
                history.apply(sequence, *fact)
            })?
            .finish()
    }

    #[test]
    fn a_state_accepts_exactly_the_facts_that_replay_accepts() {
        let started = [PREPARED];
        let denied = [PREPARED, outcome(DENIED)];
        for (facts, next) in [
            (&[][..], RunFact::Aborted),
            (&started[..], RunFact::Aborted),
            (&denied[..], RunFact::Aborted),
            (&denied[..], outcome(DENIED)),
        ] {
            let state = replay(facts).expect("valid history");
            let whole: Vec<_> = facts.iter().copied().chain([next]).collect();
            assert_eq!(state.after(next), replay(&whole), "{whole:?}");
        }
    }

    #[test]
    fn each_path_reaches_its_lifecycle() {
        for (facts, expected) in [
            (vec![], RunLifecycle::Created),
            (vec![RunFact::NoStateChange], RunLifecycle::Created),
            (vec![RunFact::Aborted], RunLifecycle::Aborted),
            (vec![PREPARED], RunLifecycle::Active),
            (vec![PREPARED, outcome(DENIED)], RunLifecycle::Active),
            (
                vec![PREPARED, outcome(DENIED), RunFact::Aborted],
                RunLifecycle::Aborted,
            ),
            (
                vec![PREPARED, outcome(ExecutionOutcome::Completed)],
                RunLifecycle::Completed,
            ),
            (
                vec![PREPARED, outcome(ExecutionOutcome::Interrupted)],
                RunLifecycle::NeedsReconciliation,
            ),
            (
                vec![PREPARED, outcome(ExecutionOutcome::Unknown)],
                RunLifecycle::NeedsReconciliation,
            ),
        ] {
            let state = replay(&facts).expect("valid history");
            assert_eq!(state.run.lifecycle(), expected, "{facts:?}");
            assert_eq!(state.last_sequence, facts.len() as u64 + 1);
        }
    }

    #[test]
    fn evidence_after_the_end_is_kept_without_changing_the_end() {
        let state = replay(&[
            PREPARED,
            outcome(ExecutionOutcome::Completed),
            RunFact::ObservationRecorded(ATTEMPT, LATE),
            RunFact::CaptureClosed,
        ])
        .expect("valid history");
        assert_eq!(state.run.lifecycle(), RunLifecycle::Completed);
        assert_eq!(state.attempt.unwrap().observation, Some(LATE));
        assert!(state.capture_closed);
    }

    #[test]
    fn a_gap_or_a_repeated_sequence_is_refused() {
        for found in [1, 3] {
            let history = new_history().apply(1, RunFact::Created).unwrap();
            assert_eq!(
                history.apply(found, RunFact::NoStateChange).unwrap_err(),
                ReplayError::OutOfOrder { expected: 2, found }
            );
        }
    }

    #[test]
    fn a_history_must_start_with_the_run_created() {
        assert_eq!(new_history().finish(), Err(ReplayError::Empty));
        assert_eq!(
            new_history().apply(1, PREPARED).unwrap_err(),
            ReplayError::NotCreatedFirst
        );
    }

    #[test]
    fn a_fact_that_holds_once_cannot_repeat() {
        let observed = RunFact::ObservationRecorded(ATTEMPT, LATE);
        for facts in [
            vec![RunFact::Created],
            vec![PREPARED, PREPARED],
            vec![PREPARED, RunFact::AttemptPrepared(OTHER)],
            vec![PREPARED, outcome(DENIED), outcome(DENIED)],
            vec![PREPARED, observed, observed],
            vec![RunFact::CaptureClosed, RunFact::CaptureClosed],
        ] {
            assert_eq!(replay(&facts), Err(ReplayError::RepeatedFact), "{facts:?}");
        }
    }

    #[test]
    fn a_fact_about_an_unprepared_attempt_is_refused() {
        for facts in [
            vec![outcome(DENIED)],
            vec![PREPARED, RunFact::OutcomeRecorded(OTHER, DENIED)],
            vec![PREPARED, RunFact::ObservationRecorded(OTHER, LATE)],
        ] {
            assert_eq!(
                replay(&facts),
                Err(ReplayError::UnknownAttempt),
                "{facts:?}"
            );
        }
    }

    #[test]
    fn an_abort_needs_the_attempt_to_have_an_outcome() {
        assert_eq!(
            replay(&[PREPARED, RunFact::Aborted]),
            Err(ReplayError::AbortedWithoutOutcome)
        );
    }

    #[test]
    fn an_ended_run_cannot_start_or_abort() {
        for facts in [
            vec![RunFact::Aborted, PREPARED],
            vec![RunFact::Aborted, RunFact::Aborted],
            vec![
                PREPARED,
                outcome(ExecutionOutcome::Completed),
                RunFact::Aborted,
            ],
        ] {
            assert!(
                matches!(replay(&facts), Err(ReplayError::InvalidTransition(_))),
                "{facts:?}"
            );
        }
    }
}
