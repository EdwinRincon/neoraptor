//! The restrictions of a worker container
//! (docs/security.md#destination-and-worker-restrictions).

use crate::docker::{ATTEMPT_LABEL, DEPLOYMENT_LABEL, EPOCH_LABEL};
use crate::network::{NETWORK, WORKER_ADDRESS, WORKER_MAC};
use bollard::models::{
    ContainerCreateBody, EndpointIpamConfig, EndpointSettings, HostConfig, HostConfigLogConfig,
    NetworkingConfig, RestartPolicy, RestartPolicyNameEnum,
};
use neoraptor::domain::ResourceLimits;
use neoraptor_db::broker::{BrokerEpoch, PendingAttempt};
use std::collections::HashMap;
use uuid::Uuid;

// Whatever the approved limits say.
const MOST_MEMORY: u64 = 256 * 1024 * 1024;
const MOST_CORES: u32 = 1;
const MOST_PROCESSES: u32 = 32;
const MOST_TEMPORARY_STORAGE: u64 = 16 * 1024 * 1024;

/// Not root, whatever the image says.
const USER: &str = "65532:65532";
const NANO_CPUS: i64 = 1_000_000_000;

/// Everything that Docker is told about the worker. Only identifiers, digests, and numbers
/// come from the database: no command, environment variable, or other free text.
pub(crate) fn configuration(
    deployment: Uuid,
    epoch: &BrokerEpoch,
    attempt: &PendingAttempt,
) -> ContainerCreateBody {
    let labels = [
        (DEPLOYMENT_LABEL, deployment.to_string()),
        (ATTEMPT_LABEL, attempt.attempt_id.to_string()),
        (EPOCH_LABEL, epoch.number().to_string()),
    ];
    let endpoint = EndpointSettings {
        ipam_config: Some(EndpointIpamConfig {
            ipv4_address: Some(WORKER_ADDRESS.to_string()),
            ..EndpointIpamConfig::default()
        }),
        mac_address: Some(WORKER_MAC.to_owned()),
        ..EndpointSettings::default()
    };
    ContainerCreateBody {
        image: Some(attempt.worker_image.as_str().to_owned()),
        user: Some(USER.to_owned()),
        labels: Some(labels.map(|(name, value)| (name.to_owned(), value)).into()),
        host_config: Some(restrictions(&attempt.limits)),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(HashMap::from([(NETWORK.to_owned(), endpoint)])),
        }),
        ..ContainerCreateBody::default()
    }
}

/// Docker's default seccomp profile applies because nothing replaces it here.
fn restrictions(limits: &ResourceLimits) -> HostConfig {
    let memory = limits.worker_memory_bytes().min(MOST_MEMORY).cast_signed();
    let temporary = limits.writable_temp_bytes().min(MOST_TEMPORARY_STORAGE);
    HostConfig {
        network_mode: Some(NETWORK.to_owned()),
        restart_policy: Some(RestartPolicy {
            name: Some(RestartPolicyNameEnum::NO),
            maximum_retry_count: None,
        }),
        auto_remove: Some(false),
        privileged: Some(false),
        cap_drop: Some(vec!["ALL".to_owned()]),
        security_opt: Some(vec!["no-new-privileges".to_owned()]),
        ipc_mode: Some("none".to_owned()),
        readonly_rootfs: Some(true),
        publish_all_ports: Some(false),
        // The worker's text is neither kept nor shown.
        log_config: Some(HostConfigLogConfig {
            typ: Some("none".to_owned()),
            config: None,
        }),
        memory: Some(memory),
        // The same value as the memory means that there is no swap.
        memory_swap: Some(memory),
        nano_cpus: Some(i64::from(limits.worker_cpu_cores().min(MOST_CORES)) * NANO_CPUS),
        pids_limit: Some(i64::from(limits.worker_processes().min(MOST_PROCESSES))),
        // Linux would read a size of zero as unlimited.
        tmpfs: (temporary > 0).then(|| {
            let options = format!("rw,noexec,nosuid,nodev,size={temporary}");
            HashMap::from([("/tmp".to_owned(), options)])
        }),
        ..HostConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neoraptor::domain::ResourceLimitsInput;
    use std::time::Duration;

    const MIB: u64 = 1024 * 1024;

    fn limits(memory: u64, cores: u32, processes: u32, temporary: u64) -> HostConfig {
        let limits = ResourceLimits::try_new(ResourceLimitsInput {
            execution_runtime: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(1),
            response_header_bytes: 1,
            artifact_capture_bytes: 1,
            run_capture_bytes: 1,
            worker_memory_bytes: memory,
            worker_cpu_cores: cores,
            worker_processes: processes,
            writable_temp_bytes: temporary,
        });
        restrictions(&limits.expect("valid limits"))
    }

    #[test]
    fn limits_above_the_maximum_are_lowered() {
        let size = |host: &HostConfig| host.tmpfs.as_ref()?.get("/tmp").cloned();
        for asked in [
            limits(256 * MIB, 1, 32, 16 * MIB),
            limits(u64::MAX, u32::MAX, u32::MAX, u64::MAX),
        ] {
            assert_eq!(asked.memory, Some(256 * 1024 * 1024));
            // Equal to the memory means no swap.
            assert_eq!(asked.memory_swap, asked.memory);
            assert_eq!(asked.nano_cpus, Some(1_000_000_000));
            assert_eq!(asked.pids_limit, Some(32));
            let temporary = size(&asked).expect("temporary storage");
            assert_eq!(temporary, "rw,noexec,nosuid,nodev,size=16777216");
        }
        let smaller = limits(64 * MIB, 1, 8, MIB);
        assert_eq!(smaller.memory, Some(64 * 1024 * 1024));
        assert_eq!(smaller.pids_limit, Some(8));
        assert!(size(&smaller).is_some_and(|options| options.ends_with("size=1048576")));
    }

    #[test]
    fn zero_temporary_storage_mounts_nothing() {
        assert_eq!(limits(64 * MIB, 1, 8, 0).tmpfs, None);
    }
}
