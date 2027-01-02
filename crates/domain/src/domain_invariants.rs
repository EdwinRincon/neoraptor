use crate::domain::*;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn id<T>(value: u8) -> T
where
    T: From<[u8; 16]>,
{
    let mut bytes = [0; 16];
    bytes[0] = value;
    T::from(bytes)
}

#[derive(Clone, Copy)]
struct TestLimits {
    execution_runtime: Duration,
    connect_timeout: Duration,
    response_header_bytes: u64,
    artifact_capture_bytes: u64,
    run_capture_bytes: u64,
    worker_memory_bytes: u64,
    worker_cpu_cores: u32,
    worker_processes: u32,
    writable_temp_bytes: u64,
}

impl TestLimits {
    const fn baseline() -> Self {
        Self {
            execution_runtime: Duration::from_secs(15),
            connect_timeout: Duration::from_secs(2),
            response_header_bytes: 32 * 1024,
            artifact_capture_bytes: 10_485_760,
            run_capture_bytes: 104_857_600,
            worker_memory_bytes: 256 * 1024 * 1024,
            worker_cpu_cores: 1,
            worker_processes: 32,
            writable_temp_bytes: 16 * 1024 * 1024,
        }
    }

    const fn with_capture(
        execution_runtime: Duration,
        artifact_capture_bytes: u64,
        run_capture_bytes: u64,
    ) -> Self {
        Self {
            execution_runtime,
            artifact_capture_bytes,
            run_capture_bytes,
            ..Self::baseline()
        }
    }

    fn into_input(self) -> ResourceLimitsInput {
        ResourceLimitsInput {
            execution_runtime: self.execution_runtime,
            connect_timeout: self.connect_timeout,
            response_header_bytes: self.response_header_bytes,
            artifact_capture_bytes: self.artifact_capture_bytes,
            run_capture_bytes: self.run_capture_bytes,
            worker_memory_bytes: self.worker_memory_bytes,
            worker_cpu_cores: self.worker_cpu_cores,
            worker_processes: self.worker_processes,
            writable_temp_bytes: self.writable_temp_bytes,
        }
    }

    fn into_resource_limits(self) -> ResourceLimits {
        ResourceLimits::try_new(self.into_input()).expect("test resource limits should be valid")
    }
}

fn time(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

struct Fixture {
    request: ProbeRequest,
    policy: ScopePolicy,
    fixture_config: FixtureConfigRevision,
    execution_config: ExecutionConfigRevision,
    approval: ApprovalBinding,
}

fn fixture() -> Fixture {
    let run_id = id(1);
    let request = ProbeRequest::try_new(id(2), run_id, 1, "local-fixture", "GET", "/").unwrap();
    let fixture_config = FixtureConfigRevision::try_new(id(4), "local-fixture").unwrap();
    let ceilings = TestLimits::baseline().into_resource_limits();
    let execution_config = ExecutionConfigRevision::new(id(5), ceilings);
    let policy = ScopePolicy::try_new(
        id(3),
        run_id,
        fixture_config.id(),
        execution_config.id(),
        time(10),
        time(20),
        ceilings,
    )
    .unwrap();
    let approval = ApprovalBinding {
        id: id(6),
        approving_principal_id: id(9),
        run_id,
        request_id: request.id(),
        policy_revision_id: policy.id(),
        fixture_config_revision_id: fixture_config.id(),
        execution_config_revision_id: execution_config.id(),
        resource_limits: ceilings,
    };

    Fixture {
        request,
        policy,
        fixture_config,
        execution_config,
        approval,
    }
}

#[test]
fn rejects_zero_or_inconsistent_execution_resources() {
    let invalid_limits = [
        (
            "execution runtime",
            TestLimits {
                execution_runtime: Duration::ZERO,
                ..TestLimits::baseline()
            },
            ResourceLimitsError::ZeroExecutionRuntime,
        ),
        (
            "connect timeout",
            TestLimits {
                connect_timeout: Duration::ZERO,
                ..TestLimits::baseline()
            },
            ResourceLimitsError::ZeroConnectTimeout,
        ),
        (
            "connect timeout exceeding runtime",
            TestLimits {
                execution_runtime: Duration::from_secs(1),
                ..TestLimits::baseline()
            },
            ResourceLimitsError::ConnectTimeoutExceedsExecutionRuntime,
        ),
        (
            "artifact capture",
            TestLimits {
                artifact_capture_bytes: 0,
                ..TestLimits::baseline()
            },
            ResourceLimitsError::ZeroArtifactCapture,
        ),
        (
            "oversized artifact capture",
            TestLimits {
                artifact_capture_bytes: MAX_ARTIFACT_CAPTURE_BYTES + 1,
                ..TestLimits::baseline()
            },
            ResourceLimitsError::ArtifactCaptureTooLarge,
        ),
        (
            "run capture",
            TestLimits {
                run_capture_bytes: 0,
                ..TestLimits::baseline()
            },
            ResourceLimitsError::ZeroRunCapture,
        ),
        (
            "worker memory",
            TestLimits {
                worker_memory_bytes: 0,
                ..TestLimits::baseline()
            },
            ResourceLimitsError::ZeroWorkerMemory,
        ),
        (
            "worker CPU",
            TestLimits {
                worker_cpu_cores: 0,
                ..TestLimits::baseline()
            },
            ResourceLimitsError::ZeroWorkerCpu,
        ),
        (
            "worker process count",
            TestLimits {
                worker_processes: 0,
                ..TestLimits::baseline()
            },
            ResourceLimitsError::ZeroWorkerProcesses,
        ),
    ];

    for (field, invalid, expected) in invalid_limits {
        assert_eq!(
            ResourceLimits::try_new(invalid.into_input()),
            Err(expected),
            "invalid {field} should be rejected"
        );
    }
}

#[test]
fn permits_zero_header_and_temp_bytes() {
    let zero_budgets = TestLimits {
        response_header_bytes: 0,
        writable_temp_bytes: 0,
        ..TestLimits::baseline()
    };

    assert!(ResourceLimits::try_new(zero_budgets.into_input()).is_ok());
}

fn authorization_input(fixture: &Fixture) -> AuthorizationInput<'_> {
    AuthorizationInput {
        request: &fixture.request,
        policy: &fixture.policy,
        fixture_config: &fixture.fixture_config,
        execution_config: &fixture.execution_config,
        approval: &fixture.approval,
    }
}

#[test]
fn accepts_fixture_keys_at_one_and_128_utf8_bytes() {
    assert_eq!(FixtureKey::try_new("x").unwrap().as_str(), "x");
    assert_eq!(
        FixtureKey::try_new("x".repeat(128)).unwrap().as_str().len(),
        128
    );
    assert_eq!(FixtureKey::try_new("aZ09._-").unwrap().as_str(), "aZ09._-");
}

#[test]
fn accepts_fixture_keys_through_request_and_configuration_constructors() {
    let accepted_keys = ["x".to_owned(), "x".repeat(128), "aZ09._-".to_owned()];

    for key in &accepted_keys {
        let request = ProbeRequest::try_new(id(1), id(2), 1, key.as_str(), "GET", "/").unwrap();
        let fixture_config = FixtureConfigRevision::try_new(id(3), key.as_str()).unwrap();

        assert_eq!(request.data().fixture_key().as_str(), key);
        assert_eq!(fixture_config.fixture_key().as_str(), key);
    }
}

#[test]
fn rejects_empty_and_overlong_fixture_keys_by_utf8_byte_length() {
    assert_fixture_key_rejected_by_all_constructors("", RequestValidationError::EmptyFixtureKey);
    assert_fixture_key_rejected_by_all_constructors(
        &"x".repeat(129),
        RequestValidationError::FixtureKeyTooLong { actual_bytes: 129 },
    );
    assert_eq!(
        FixtureKey::try_new("é".repeat(65)),
        Err(RequestValidationError::FixtureKeyTooLong { actual_bytes: 130 })
    );
}

#[test]
fn rejects_fixture_keys_outside_ascii_syntax() {
    let invalid_keys = [
        (
            " leading",
            RequestValidationError::InvalidFixtureKeyStart { byte: b' ' },
        ),
        (
            "trailing ",
            RequestValidationError::InvalidFixtureKeyCharacter {
                byte_index: 8,
                byte: b' ',
            },
        ),
        (
            "in ternal",
            RequestValidationError::InvalidFixtureKeyCharacter {
                byte_index: 2,
                byte: b' ',
            },
        ),
        (
            "é",
            RequestValidationError::InvalidFixtureKeyStart { byte: 0xC3 },
        ),
        (
            "😀",
            RequestValidationError::InvalidFixtureKeyStart { byte: 0xF0 },
        ),
        (
            "a/b",
            RequestValidationError::InvalidFixtureKeyCharacter {
                byte_index: 1,
                byte: b'/',
            },
        ),
        (
            "a:b",
            RequestValidationError::InvalidFixtureKeyCharacter {
                byte_index: 1,
                byte: b':',
            },
        ),
        (
            ".fixture",
            RequestValidationError::InvalidFixtureKeyStart { byte: b'.' },
        ),
        (
            "_fixture",
            RequestValidationError::InvalidFixtureKeyStart { byte: b'_' },
        ),
        (
            "-fixture",
            RequestValidationError::InvalidFixtureKeyStart { byte: b'-' },
        ),
    ];

    for (key, expected_error) in invalid_keys {
        assert_fixture_key_rejected_by_all_constructors(key, expected_error);
    }
}

fn assert_fixture_key_rejected_by_all_constructors(
    key: &str,
    expected_error: RequestValidationError,
) {
    assert_eq!(FixtureKey::try_new(key), Err(expected_error));
    assert_eq!(
        ProbeRequest::try_new(id(1), id(2), 1, key, "GET", "/"),
        Err(expected_error)
    );
    assert_eq!(
        FixtureConfigRevision::try_new(id(3), key),
        Err(expected_error)
    );
}

#[test]
fn rejects_unsupported_schema_version() {
    assert_eq!(
        ProbeRequest::try_new(id(1), id(2), 2, "fixture", "GET", "/"),
        Err(RequestValidationError::UnsupportedSchemaVersion(2))
    );
}

#[test]
fn rejects_unsupported_request_method() {
    assert_eq!(
        ProbeRequest::try_new(id(1), id(2), 1, "fixture", "POST", "/"),
        Err(RequestValidationError::UnsupportedMethod)
    );
}

#[test]
fn rejects_unsupported_request_path() {
    assert_eq!(
        ProbeRequest::try_new(id(1), id(2), 1, "fixture", "GET", "/other"),
        Err(RequestValidationError::UnsupportedPath)
    );
}

#[test]
fn request_exposes_only_the_normalized_fixed_request_shape() {
    let request = ProbeRequest::try_new(id(1), id(2), 1, "fixture", "GET", "/").unwrap();

    assert_eq!(request.data().schema_version(), 1);
    assert_eq!(request.data().fixture_key().as_str(), "fixture");
    assert_eq!(request.data().method(), "GET");
    assert_eq!(request.data().fixed_path(), "/");
}

#[test]
fn rejects_invalid_policy_interval() {
    assert_eq!(
        ScopePolicy::try_new(
            id(1),
            id(2),
            id(3),
            id(4),
            time(10),
            time(10),
            TestLimits::with_capture(Duration::from_secs(15), 10, 100).into_resource_limits(),
        ),
        Err(PolicyValidationError::InvalidValidityInterval)
    );
}

#[test]
fn policy_validity_uses_a_half_open_interval() {
    let fixture = fixture();

    assert!(!fixture.policy.is_valid_at(time(9)));
    assert!(fixture.policy.is_valid_at(time(10)));
    assert!(fixture.policy.is_valid_at(time(19)));
    assert!(!fixture.policy.is_valid_at(time(20)));
}

#[test]
fn rejects_expired_policy_authorization() {
    let fixture = fixture();
    let decision = AuthorizationDecision::evaluate(authorization_input(&fixture), time(20));

    assert_eq!(
        decision.outcome(),
        AuthorizationOutcome::Denied(AuthorizationDenial::PolicyExpired)
    );
}

#[test]
fn rejects_authorization_before_the_policy_is_valid() {
    let fixture = fixture();
    let decision = AuthorizationDecision::evaluate(authorization_input(&fixture), time(9));

    assert_eq!(
        decision.outcome(),
        AuthorizationOutcome::Denied(AuthorizationDenial::PolicyNotYetValid)
    );
}

#[test]
fn rejects_approved_limits_above_each_policy_or_execution_ceiling() {
    let fixture = fixture();
    let excessive_limits = [
        (
            "execution runtime",
            TestLimits {
                execution_runtime: Duration::from_secs(16),
                ..TestLimits::baseline()
            },
        ),
        (
            "connect timeout",
            TestLimits {
                connect_timeout: Duration::from_secs(3),
                ..TestLimits::baseline()
            },
        ),
        (
            "response header bytes",
            TestLimits {
                response_header_bytes: 32 * 1024 + 1,
                ..TestLimits::baseline()
            },
        ),
        (
            "artifact capture bytes",
            TestLimits {
                artifact_capture_bytes: 10_485_761,
                ..TestLimits::baseline()
            },
        ),
        (
            "run capture bytes",
            TestLimits {
                run_capture_bytes: 104_857_601,
                ..TestLimits::baseline()
            },
        ),
        (
            "worker memory bytes",
            TestLimits {
                worker_memory_bytes: 256 * 1024 * 1024 + 1,
                ..TestLimits::baseline()
            },
        ),
        (
            "worker CPU cores",
            TestLimits {
                worker_cpu_cores: 2,
                ..TestLimits::baseline()
            },
        ),
        (
            "worker process count",
            TestLimits {
                worker_processes: 33,
                ..TestLimits::baseline()
            },
        ),
        (
            "writable temporary bytes",
            TestLimits {
                writable_temp_bytes: 16 * 1024 * 1024 + 1,
                ..TestLimits::baseline()
            },
        ),
    ];

    for (field, excessive) in excessive_limits {
        let excessive = excessive.into_resource_limits();
        for (policy_limits, execution_limits) in [
            (*fixture.policy.resource_limits(), excessive),
            (excessive, *fixture.execution_config.resource_limits()),
        ] {
            let changed = Fixture {
                policy: policy(id(3), id(1), id(4), id(5), policy_limits),
                execution_config: ExecutionConfigRevision::new(id(5), execution_limits),
                approval: ApprovalBinding {
                    resource_limits: excessive,
                    ..fixture.approval
                },
                request: fixture.request.clone(),
                fixture_config: fixture.fixture_config.clone(),
            };
            assert_eq!(
                refusal(&changed),
                Some(ApprovalBindingError::ResourceLimitsExceeded),
                "over-limit {field} must be rejected"
            );
        }
    }
}

/// A policy valid from 10 to 20 seconds.
fn policy(
    id: ScopePolicyId,
    run_id: RunId,
    fixture_config: FixtureConfigRevisionId,
    execution_config: ExecutionConfigRevisionId,
    limits: ResourceLimits,
) -> ScopePolicy {
    ScopePolicy::try_new(
        id,
        run_id,
        fixture_config,
        execution_config,
        time(10),
        time(20),
        limits,
    )
    .unwrap()
}

fn request(id: ProbeRequestId, run_id: RunId, fixture_key: &str) -> ProbeRequest {
    ProbeRequest::try_new(id, run_id, 1, fixture_key, "GET", "/").unwrap()
}

/// Why the fixture's binding is refused while its policy is valid.
fn refusal(fixture: &Fixture) -> Option<ApprovalBindingError> {
    match AuthorizationDecision::evaluate(authorization_input(fixture), time(15)).outcome() {
        AuthorizationOutcome::Allowed => None,
        AuthorizationOutcome::Denied(AuthorizationDenial::Binding(error)) => Some(error),
        AuthorizationOutcome::Denied(denial) => panic!("unexpected {denial:?}"),
    }
}

#[test]
fn allows_the_exact_approved_combination_at_the_exact_ceilings() {
    let fixture = fixture();
    let decision = AuthorizationDecision::evaluate(authorization_input(&fixture), time(15));

    assert_eq!(decision.outcome(), AuthorizationOutcome::Allowed);
    assert_eq!(decision.request_id(), fixture.request.id());
    assert_eq!(decision.approval_id(), fixture.approval.id);
}

#[test]
fn refuses_each_value_that_was_not_the_one_approved() {
    use ApprovalBindingError as Error;
    let limits = TestLimits::baseline().into_resource_limits();
    let change = |edit: fn(&mut Fixture, ResourceLimits)| {
        let mut changed = fixture();
        edit(&mut changed, limits);
        refusal(&changed)
    };

    for (case, refused, expected) in [
        (
            "request of another run",
            change(|f, _| f.request = request(id(2), id(8), "local-fixture")),
            Error::RunMismatch,
        ),
        (
            "policy of another run",
            change(|f, limits| f.policy = policy(id(3), id(8), id(4), id(5), limits)),
            Error::RunMismatch,
        ),
        (
            "another request",
            change(|f, _| f.request = request(id(8), id(1), "local-fixture")),
            Error::RequestMismatch,
        ),
        (
            "another policy revision",
            change(|f, limits| f.policy = policy(id(8), id(1), id(4), id(5), limits)),
            Error::PolicyRevisionMismatch,
        ),
        (
            "another fixture configuration",
            change(|f, _| {
                f.fixture_config = FixtureConfigRevision::try_new(id(8), "local-fixture").unwrap();
            }),
            Error::FixtureConfigRevisionMismatch,
        ),
        (
            "policy for another fixture configuration",
            change(|f, limits| f.policy = policy(id(3), id(1), id(8), id(5), limits)),
            Error::FixtureConfigRevisionMismatch,
        ),
        (
            "another execution configuration",
            change(|f, limits| f.execution_config = ExecutionConfigRevision::new(id(8), limits)),
            Error::ExecutionConfigRevisionMismatch,
        ),
        (
            "policy for another execution configuration",
            change(|f, limits| f.policy = policy(id(3), id(1), id(4), id(8), limits)),
            Error::ExecutionConfigRevisionMismatch,
        ),
        (
            "approval of another fixture configuration",
            change(|f, _| f.approval.fixture_config_revision_id = id(8)),
            Error::FixtureConfigRevisionMismatch,
        ),
        (
            "approval of another execution configuration",
            change(|f, _| f.approval.execution_config_revision_id = id(8)),
            Error::ExecutionConfigRevisionMismatch,
        ),
        (
            "request for another fixture",
            change(|f, _| f.request = request(id(2), id(1), "other-fixture")),
            Error::FixtureKeyMismatch,
        ),
        (
            "fixture key in another case",
            change(|f, _| f.request = request(id(2), id(1), "Local-Fixture")),
            Error::FixtureKeyMismatch,
        ),
    ] {
        assert_eq!(refused, Some(expected), "{case}");
    }
}

#[test]
fn new_run_records_tenant_and_engagement() {
    let run = Run::new(id(1), id(2), id(3));

    assert_eq!(run.id(), id::<RunId>(1));
    assert_eq!(run.tenant_id(), id::<TenantId>(2));
    assert_eq!(run.engagement_id(), id::<EngagementId>(3));
    assert_eq!(run.lifecycle(), RunLifecycle::Created);
}

#[test]
fn run_ownership_is_preserved_across_valid_transitions() {
    for terminal in [
        RunLifecycle::Completed,
        RunLifecycle::Aborted,
        RunLifecycle::NeedsReconciliation,
    ] {
        let mut run = Run::new(id(1), id(2), id(3));
        for next in [RunLifecycle::Active, terminal] {
            assert_eq!(run.transition(next), Ok(()));
            assert_eq!(run.tenant_id(), id::<TenantId>(2));
            assert_eq!(run.engagement_id(), id::<EngagementId>(3));
        }
    }
}

#[test]
fn rejected_transition_leaves_ownership_and_lifecycle_unchanged() {
    let mut run = Run::new(id(1), id(2), id(3));

    assert_eq!(
        run.transition(RunLifecycle::Completed),
        Err(RunTransitionError::InvalidTransition {
            from: RunLifecycle::Created,
            to: RunLifecycle::Completed,
        })
    );
    assert_eq!(run.lifecycle(), RunLifecycle::Created);
    assert_eq!(run.tenant_id(), id::<TenantId>(2));
    assert_eq!(run.engagement_id(), id::<EngagementId>(3));
}

#[test]
fn run_lifecycle_accepts_only_documented_transitions() {
    let mut run = Run::new(id(1), id(2), id(3));

    assert_eq!(run.lifecycle(), RunLifecycle::Created);
    assert_eq!(run.transition(RunLifecycle::Active), Ok(()));
    assert_eq!(run.transition(RunLifecycle::Completed), Ok(()));
    assert_eq!(
        run.transition(RunLifecycle::Active),
        Err(RunTransitionError::InvalidTransition {
            from: RunLifecycle::Completed,
            to: RunLifecycle::Active,
        })
    );
}

#[test]
fn a_run_that_never_started_can_be_aborted() {
    let mut run = Run::new(id(1), id(2), id(3));
    assert_eq!(run.transition(RunLifecycle::Aborted), Ok(()));
    assert_eq!(
        run.transition(RunLifecycle::Active),
        Err(RunTransitionError::InvalidTransition {
            from: RunLifecycle::Aborted,
            to: RunLifecycle::Active,
        })
    );
}

#[test]
fn active_run_can_reach_each_documented_terminal_lifecycle() {
    for terminal in [
        RunLifecycle::Completed,
        RunLifecycle::Aborted,
        RunLifecycle::NeedsReconciliation,
    ] {
        let mut run = Run::new(id(1), id(2), id(3));
        run.transition(RunLifecycle::Active).unwrap();
        assert_eq!(run.transition(terminal), Ok(()));
        assert_eq!(run.lifecycle(), terminal);
    }
}

#[test]
fn admission_accepts_when_slot_free_and_budget_available() {
    assert_eq!(
        decide_admission(
            RunEligibility::Eligible,
            ExecutionSlotState::Free,
            CaptureBudget::Available
        ),
        AdmissionOutcome::Accepted
    );
}

#[test]
fn admission_is_busy_when_slot_occupied_and_budget_available() {
    assert_eq!(
        decide_admission(
            RunEligibility::Eligible,
            ExecutionSlotState::Occupied,
            CaptureBudget::Available
        ),
        AdmissionOutcome::Busy
    );
}

#[test]
fn admission_rejects_when_slot_free_and_budget_exhausted() {
    assert_eq!(
        decide_admission(
            RunEligibility::Eligible,
            ExecutionSlotState::Free,
            CaptureBudget::Exhausted
        ),
        AdmissionOutcome::Rejected(AdmissionRejection::CaptureBudgetExhausted)
    );
}

#[test]
fn admission_busy_takes_precedence_over_exhausted_budget() {
    assert_eq!(
        decide_admission(
            RunEligibility::Eligible,
            ExecutionSlotState::Occupied,
            CaptureBudget::Exhausted
        ),
        AdmissionOutcome::Busy
    );
}

#[test]
fn admission_is_busy_when_slot_recovery_disabled() {
    assert_eq!(
        decide_admission(
            RunEligibility::Eligible,
            ExecutionSlotState::RecoveryDisabled,
            CaptureBudget::Available
        ),
        AdmissionOutcome::Busy
    );
}

#[test]
fn an_ineligible_run_is_rejected() {
    assert_eq!(
        decide_admission(
            RunEligibility::NotEligible,
            ExecutionSlotState::Free,
            CaptureBudget::Available
        ),
        AdmissionOutcome::Rejected(AdmissionRejection::RunNotEligible)
    );
}

#[test]
fn ineligibility_takes_precedence_over_an_occupied_slot() {
    assert_eq!(
        decide_admission(
            RunEligibility::NotEligible,
            ExecutionSlotState::Occupied,
            CaptureBudget::Available
        ),
        AdmissionOutcome::Rejected(AdmissionRejection::RunNotEligible)
    );
}

#[test]
fn ineligibility_takes_precedence_over_an_exhausted_budget() {
    assert_eq!(
        decide_admission(
            RunEligibility::NotEligible,
            ExecutionSlotState::Free,
            CaptureBudget::Exhausted
        ),
        AdmissionOutcome::Rejected(AdmissionRejection::RunNotEligible)
    );
}

#[test]
fn limits_are_read_back_as_they_were_given() {
    let limits = TestLimits {
        execution_runtime: Duration::from_secs(11),
        worker_memory_bytes: 12,
        worker_cpu_cores: 13,
        worker_processes: 14,
        writable_temp_bytes: 15,
        ..TestLimits::baseline()
    }
    .into_resource_limits();
    assert_eq!(limits.execution_runtime(), Duration::from_secs(11));
    assert_eq!(limits.worker_memory_bytes(), 12);
    assert_eq!(limits.worker_cpu_cores(), 13);
    assert_eq!(limits.worker_processes(), 14);
    assert_eq!(limits.writable_temp_bytes(), 15);
}
