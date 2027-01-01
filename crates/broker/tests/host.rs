//! The host's identity, and the checks on the supported host itself.
//!
//! The ignored tests need that host with the fence and input firewall installed, and
//! `CAP_NET_ADMIN` (docs/m1-protocol.md#broker-process).

#[path = "../../db/tests/common/mod.rs"]
mod common;

use common::{SEEDED_HOST, start_env};
use neoraptor_broker::{Blocker, HostIdentityError, StartConfig, read_host_identity, start};
use std::process::Command;
use uuid::Uuid;

#[test]
fn a_host_identity_must_be_a_machine_id() {
    let path = std::env::temp_dir().join(format!("neoraptor-test-{}", Uuid::now_v7()));
    let read = |text: &str| {
        std::fs::write(&path, text).expect("write");
        read_host_identity(&path)
    };
    let valid = "0123456789abcdef0123456789abcdef";
    assert_eq!(read(&format!("{valid}\n")).expect("valid"), valid);
    for invalid in [
        "",
        "\n",
        "0123456789abcdef",
        "0123456789ABCDEF0123456789ABCDEF",
        "uninitialized",
        "00000000000000000000000000000000",
        "0123456789abcdef0123456789abcdef0",
        "0123456789abcdef0123456789abcdef\nmore",
    ] {
        let result = read(invalid);
        assert!(
            matches!(result, Err(HostIdentityError::Invalid)),
            "{invalid:?}"
        );
    }
    std::fs::remove_file(&path).expect("remove");
    let missing = read_host_identity(&path);
    assert!(matches!(missing, Err(HostIdentityError::Unreadable(_))));
}

/// Starts a broker with a deployment and a lock of its own, and returns its blockers.
async fn blockers() -> Vec<Blocker> {
    let env = start_env().await;
    let deployment_id = Uuid::now_v7();
    let lock = std::env::temp_dir().join(format!("neoraptor-test-{deployment_id}"));
    let config = StartConfig {
        deployment_id,
        host_identity: SEEDED_HOST,
        lock_path: &lock,
        docker_socket: "/var/run/docker.sock",
    };
    let started = start(&env.broker, &config).await;
    std::fs::remove_file(&lock).expect("remove the lock file");
    started.expect("start").blockers().to_vec()
}

fn nft(args: &[&str]) -> String {
    let output = Command::new("/usr/sbin/nft")
        .args(args)
        .output()
        .expect("run nft");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).expect("text")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn this_host_has_no_problems() {
    assert_eq!(blockers().await, []);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_leftover_fence_entry_is_closed() {
    let entry = "{ 02:6e:65:6f:00:03 . 10.213.77.3 . 10.213.77.2 . 80 timeout 60s }";
    nft(&["add", "element", "bridge", "neoraptor_fence", "open", entry]);
    blockers().await;
    let listed = nft(&["list", "set", "bridge", "neoraptor_fence", "open"]);
    assert!(!listed.contains("elements"), "{listed}");
}
