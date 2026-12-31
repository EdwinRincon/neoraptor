//! The host setup, `deploy/host/neoraptor-host`, and its services
//! (docs/m1-protocol.md#broker-process).
//!
//! The real program runs with real rules in a private namespace with its own `/etc`, `/run`,
//! and `/usr/local/sbin`. Only systemd and Docker are replaced, by `common/fake_tool.sh`.
//! What they really do is tested in `host.rs`.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use common::{Container, PROBE, Probe, in_namespace, local_probe, ok, run, sh, text, wait_until};

const DEPLOY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/host");
const FAKE: &str = include_str!("common/fake_tool.sh");
const INSTALLED: &str = "/usr/local/sbin/neoraptor-host";
const CONFIRMED: &str = "/etc/neoraptor/input.confirmed.nft";
const DROP_IN: &str = "/etc/systemd/system/docker.service.d/neoraptor.conf";

const OPERATOR_IP: &str = "10.213.80.2";
const LATER_IP: &str = "10.213.80.3";
const SSH: &str = "10.213.80.1:22";

/// A host with Docker running, its network `wan0`, and nothing of ours installed.
struct Host {
    operator: Container,
    later: Container,
    _ssh: Probe,
}

impl Host {
    fn start() -> Self {
        // Also hides the real Docker socket and the real systemd.
        for directory in ["/etc", "/run", "/usr/local/sbin"] {
            sh(&format!("mount -t tmpfs tmpfs {directory}"));
        }
        sh("install -d -m 755 /etc/systemd/system /run/fake/active /run/fake/enabled");
        write("/run/fake/log", "");
        write("/run/fake/containers", "");
        write("/run/fake/active/docker.service", "");
        write("/run/fake/tool", FAKE);
        sh("chmod 755 /run/fake/tool");
        for tool in ["systemctl", "systemd-run", "docker"] {
            sh(&format!("mount --bind /run/fake/tool /usr/bin/{tool}"));
        }

        sh("ip link set lo up");
        sh("ip link add wan0 type bridge");
        sh("ip address add 10.213.80.1/29 dev wan0");
        sh("ip link set wan0 up");
        let operator = Container::start("wan0", "p-operator", OPERATOR_IP, "02:6e:65:6f:01:01");
        let later = Container::start("wan0", "p-later", LATER_IP, "02:6e:65:6f:01:02");
        let ssh = Command::new(PROBE)
            .args(["echo", "22"])
            .stdout(Stdio::null())
            .spawn()
            .map(Probe)
            .expect("the probe starts");
        assert!(local_probe("127.0.0.1:22"), "the SSH stand-in runs");
        Self {
            operator,
            later,
            _ssh: ssh,
        }
    }

    fn installed() -> Self {
        let host = Self::start();
        succeeds(&install(OPERATOR_IP, "wan0"));
        host
    }

    fn open_session(&self) -> Probe {
        self.operator.start_probe(&["hold", SSH], Some("open"))
    }

    /// Whether the input firewall is loaded, seen from a machine that it must block.
    fn is_filtered(&self) -> bool {
        !self.later.reaches(SSH)
    }
}

fn write(path: &str, content: &str) {
    fs::write(path, content).unwrap_or_else(|error| panic!("{path}: {error}"));
}

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn setup(args: &[&str]) -> Output {
    run(INSTALLED, args)
}

fn install(operator: &str, interface: &str) -> Output {
    run(
        &format!("{DEPLOY}/neoraptor-host"),
        &["install", operator, interface],
    )
}

fn succeeds(output: &Output) {
    assert!(output.status.success(), "{}", text(&output.stderr));
}

/// Fails with this reason, not for some other one.
fn refuses(output: &Output, reason: &str) {
    let error = text(&output.stderr);
    assert!(!output.status.success(), "accepted, not refused: {reason}");
    assert!(error.contains(reason), "expected {reason:?}, got {error:?}");
}

fn calls() -> Vec<String> {
    read("/run/fake/log").lines().map(str::to_owned).collect()
}

fn position(call: &str) -> usize {
    let calls = calls();
    calls
        .iter()
        .position(|line| line.starts_with(call))
        .unwrap_or_else(|| panic!("no {call:?} in {calls:#?}"))
}

fn forget_calls() {
    write("/run/fake/log", "");
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn has_table(name: &str) -> bool {
    sh("nft list tables")
        .lines()
        .any(|line| line.ends_with(name))
}

/// What systemd does when the time runs out.
fn time_runs_out() {
    sh(&read("/run/fake/timer"));
    fs::remove_file("/run/fake/active/neoraptor-input-rollback.timer").expect("the timer ran");
}

/// Every file below the directories that the program writes to.
fn installed_files() -> String {
    ok("find", &["/etc", "/usr/local/sbin", "-mindepth", "1"])
}

#[test]
fn install_refuses_invalid_input() {
    in_namespace("install_refuses_invalid_input", || {
        let _host = Host::start();
        let before = installed_files();
        for address in [
            "",
            "10.213.80",
            "10.213.80.256",
            "10.213.80.02",
            "10.213.80.0/24",
            "fd00::2",
            "host.example",
            "10.213.80.2\n10.213.80.3",
            "10.213.80.2 accept",
        ] {
            refuses(&install(address, "wan0"), "is not an IPv4 address");
        }
        // The kernel knows a second name for an interface, but rules match only the first.
        sh("ip link property add dev wan0 altname other0");
        for interface in ["", "wan9", "wan0\"", "wan0\nlo", "other0"] {
            refuses(&install(OPERATOR_IP, interface), "is not an interface");
        }
        let program = format!("{DEPLOY}/neoraptor-host");
        for args in [&[][..], &["install"], &["install", OPERATOR_IP], &["other"]] {
            refuses(&run(&program, args), "usage");
        }
        assert_eq!(installed_files(), before);
        assert!(!has_table("neoraptor_fence"));
    });
}

#[test]
fn install_refuses_while_a_container_runs() {
    in_namespace("install_refuses_while_a_container_runs", || {
        let _host = Host::start();
        let before = installed_files();
        write("/run/fake/containers", "customer-db\n");
        let refused = install(OPERATOR_IP, "wan0");
        refuses(&refused, "containers are running");
        refuses(&refused, "customer-db");
        assert_eq!(installed_files(), before);
        assert!(!has_table("neoraptor_fence"));
    });
}

/// That service starts and stops by clearing every table, ours included.
#[test]
fn install_refuses_beside_debians_nftables_service() {
    in_namespace("install_refuses_beside_debians_nftables_service", || {
        let _host = Host::start();
        for state in ["enabled", "active"] {
            let unit = format!("/run/fake/{state}/nftables.service");
            write(&unit, "");
            refuses(&install(OPERATOR_IP, "wan0"), "nftables.service");
            fs::remove_file(&unit).expect("the state is private");
        }
        succeeds(&install(OPERATOR_IP, "wan0"));
    });
}

#[test]
fn install_loads_the_fence_before_docker_restarts() {
    in_namespace("install_loads_the_fence_before_docker_restarts", || {
        let host = Host::installed();
        assert!(has_table("neoraptor_fence"));
        assert!(exists("/run/fake/enabled/neoraptor-fence.service"));
        let restart = position("systemctl restart docker.service");
        assert!(position("systemctl restart neoraptor-fence.service") < restart);
        assert!(restart < position("docker network create"));
        for option in [
            "--internal",
            "--ipv6=false",
            "--subnet=10.213.77.0/29",
            "com.docker.network.bridge.name=neo-exec0",
            "com.docker.network.bridge.gateway_mode_ipv4=isolated",
        ] {
            let create = &calls()[position("docker network create")];
            assert!(create.contains(option), "{option} is not in {create}");
        }

        // The input firewall waits for `try-input`.
        assert!(!host.is_filtered());
        assert!(!exists("/run/fake/enabled/neoraptor-input.service"));

        // Nothing that root will run or load can be changed by another user.
        for path in installed_files().lines() {
            let mode = fs::metadata(path).expect("the file exists").permissions();
            assert_eq!(mode.mode() & 0o022, 0, "{path} is writable by others");
        }
    });
}

#[test]
fn a_later_install_does_not_restart_docker() {
    in_namespace("a_later_install_does_not_restart_docker", || {
        let _host = Host::installed();
        sh(
            "nft add element bridge neoraptor_fence open { 02:6e:65:6f:00:03 . 10.213.77.3 . 10.213.77.2 . 80 timeout 60s }",
        );
        forget_calls();
        write("/run/fake/containers", "customer-db\n");
        succeeds(&install(LATER_IP, "wan0"));
        // Loading the rules again empties the set.
        assert!(!sh("nft list set bridge neoraptor_fence open").contains("elements"));
        let calls = calls();
        assert!(
            !calls.iter().any(|call| call.contains("restart docker")
                || call.contains("systemctl restart")
                || call.contains("network create")),
            "{calls:#?}"
        );
        assert!(read("/etc/neoraptor/settings.nft").contains(LATER_IP));
    });
}

#[test]
fn a_broken_rule_file_installs_nothing() {
    in_namespace("a_broken_rule_file_installs_nothing", || {
        let _host = Host::start();
        let before = installed_files();
        for broken in ["fence.nft", "input.nft"] {
            sh("rm -rf /run/copy");
            sh(&format!("cp -r {DEPLOY} /run/copy"));
            let path = format!("/run/copy/{broken}");
            write(&path, &format!("{}\nnonsense\n", read(&path)));
            let output = run(
                "/run/copy/neoraptor-host",
                &["install", OPERATOR_IP, "wan0"],
            );
            refuses(&output, "nonsense");
            assert_eq!(installed_files(), before, "{broken}");
            assert!(!has_table("neoraptor_fence"));
        }
    });
}

/// Half a rule file could load at the next boot, and Docker would start without the fence.
#[test]
fn a_failed_copy_keeps_the_installed_files() {
    in_namespace("a_failed_copy_keeps_the_installed_files", || {
        let _host = Host::installed();
        sh("mount -t tmpfs -o size=64k tmpfs /etc/neoraptor");
        succeeds(&install(OPERATOR_IP, "wan0"));
        let files = installed_files();
        let fence = read("/etc/neoraptor/fence.nft");
        sh(&format!("cp -r {DEPLOY} /run/copy"));
        let padding = "# A comment.\n".repeat(20_000);
        write("/run/copy/fence.nft", &format!("{fence}{padding}"));
        let output = run(
            "/run/copy/neoraptor-host",
            &["install", OPERATOR_IP, "wan0"],
        );
        refuses(&output, "No space left");
        assert_eq!(read("/etc/neoraptor/fence.nft"), fence);
        assert_eq!(installed_files(), files);
    });
}

#[test]
fn docker_does_not_start_when_no_fence_was_loaded() {
    in_namespace("docker_does_not_start_when_no_fence_was_loaded", || {
        let _host = Host::installed();
        // As at boot, with a file that is valid but empty.
        sh("systemctl stop neoraptor-fence.service");
        sh("nft delete table bridge neoraptor_fence");
        write("/etc/neoraptor/fence.nft", "");
        for unit in ["neoraptor-fence.service", "docker.service"] {
            let started = run("systemctl", &["start", unit]);
            assert!(!started.status.success(), "{unit}");
        }
    });
}

#[test]
fn try_input_refuses_without_a_session_from_the_operator() {
    in_namespace(
        "try_input_refuses_without_a_session_from_the_operator",
        || {
            let host = Host::installed();
            let _other = host.later.start_probe(&["hold", SSH], Some("open"));
            refuses(&setup(&["try-input"]), "no SSH connection");
            assert!(!host.is_filtered());
            assert!(!exists("/run/fake/timer"));
        },
    );
}

#[test]
fn an_unconfirmed_input_firewall_is_removed() {
    in_namespace("an_unconfirmed_input_firewall_is_removed", || {
        let host = Host::installed();
        let _session = host.open_session();
        succeeds(&setup(&["try-input"]));
        assert!(host.is_filtered());
        let calls = calls();
        let timer = &calls[position("systemd-run")];
        assert!(timer.contains("--on-active=2min"), "{timer}");
        // The default would allow another minute.
        assert!(timer.contains("AccuracySec=1s"), "{timer}");
        assert!(!calls.iter().any(|call| call == "timer started too late"));
        refuses(&setup(&["try-input"]), "already being tried");

        time_runs_out();
        assert!(!host.is_filtered());
        refuses(&setup(&["confirm-input"]), "nothing to confirm");
        assert!(!exists(CONFIRMED));
        assert!(!exists("/run/fake/enabled/neoraptor-input.service"));
    });
}

#[test]
fn a_hanging_command_does_not_stop_the_rollback() {
    in_namespace("a_hanging_command_does_not_stop_the_rollback", || {
        let host = Host::installed();
        let _session = host.open_session();
        succeeds(&setup(&["try-input"]));
        let lock = "/run/neoraptor/lock";
        let _hanging = Command::new("flock")
            .args([lock, "sleep", "1000"])
            .spawn()
            .map(Probe)
            .expect("flock is installed");
        wait_until("the lock is taken", || {
            !run("flock", &["-n", lock, "true"]).status.success()
        });
        refuses(&setup(&["confirm-input"]), "another neoraptor-host command");
        time_runs_out();
        assert!(!host.is_filtered());
    });
}

#[test]
fn confirm_input_needs_a_new_session() {
    in_namespace("confirm_input_needs_a_new_session", || {
        let host = Host::installed();
        let _first = host.open_session();
        succeeds(&setup(&["try-input"]));
        // An open connection stays allowed, so it does not show that a new one is.
        refuses(&setup(&["confirm-input"]), "new SSH connection");
        assert!(!exists("/run/fake/enabled/neoraptor-input.service"));

        let _second = host.open_session();
        succeeds(&setup(&["confirm-input"]));
        assert!(exists("/run/fake/enabled/neoraptor-input.service"));
        assert!(!exists("/run/fake/active/neoraptor-input-rollback.timer"));
        // A timer that ran out during the confirmation changes nothing.
        succeeds(&setup(&["rollback-input"]));
        assert!(host.is_filtered());
        assert!(exists(CONFIRMED));
    });
}

/// A wrong address in a later `install` must not lock the operator out, also not at boot.
#[test]
fn only_what_was_tried_and_confirmed_is_kept() {
    in_namespace("only_what_was_tried_and_confirmed_is_kept", || {
        let host = Host::installed();
        let _first = host.open_session();
        succeeds(&setup(&["try-input"]));
        succeeds(&install(LATER_IP, "wan0"));
        let _second = host.open_session();
        succeeds(&setup(&["confirm-input"]));
        let confirmed = read(CONFIRMED);
        assert!(confirmed.contains(OPERATOR_IP) && !confirmed.contains(LATER_IP));

        // As at boot.
        sh("nft delete table inet neoraptor_host");
        sh("systemctl start neoraptor-input.service");
        assert!(host.operator.reaches(SSH));
        assert!(host.is_filtered());

        // Another trial returns to the confirmed rules, not to an open host.
        let _later = {
            sh("nft delete table inet neoraptor_host");
            let session = host.later.start_probe(&["hold", SSH], Some("open"));
            sh("systemctl start neoraptor-input.service");
            session
        };
        succeeds(&setup(&["try-input"]));
        assert!(!host.operator.reaches(SSH), "the new rules are tried");
        time_runs_out();
        assert!(host.operator.reaches(SSH));
        assert!(host.is_filtered());
        assert_eq!(read(CONFIRMED), confirmed);
    });
}

#[test]
fn uninstall_restores_the_host() {
    in_namespace("uninstall_restores_the_host", || {
        let host = Host::start();
        let before = installed_files();
        succeeds(&install(OPERATOR_IP, "wan0"));
        let _first = host.open_session();
        succeeds(&setup(&["try-input"]));
        let _second = host.open_session();
        succeeds(&setup(&["confirm-input"]));

        write("/run/fake/containers", "customer-db\n");
        refuses(&setup(&["uninstall"]), "containers are running");
        assert!(host.is_filtered() && has_table("neoraptor_fence"));

        write("/run/fake/containers", "");
        succeeds(&setup(&["uninstall"]));
        assert_eq!(installed_files(), before);
        assert_eq!(sh("nft list tables").trim(), "");
        assert!(exists("/run/fake/active/docker.service"), "Docker runs");
        assert!(!exists("/run/fake/network"));
        assert_eq!(sh("ls /run/fake/enabled"), "");
        assert_eq!(sh("ls /run/fake/active").trim(), "docker.service");
        assert!(!exists("/run/neoraptor"));
    });
}

/// Docker starts such a container again, and it must not run without the fence.
#[test]
fn uninstall_leaves_no_network_for_a_restarting_container() {
    in_namespace(
        "uninstall_leaves_no_network_for_a_restarting_container",
        || {
            let _host = Host::installed();
            write("/run/fake/always", "");
            succeeds(&setup(&["uninstall"]));
            assert!(!exists("/run/fake/attached") && !exists("/run/fake/network"));
        },
    );
}

#[test]
fn a_failed_uninstall_does_not_keep_rules_on_trial() {
    in_namespace("a_failed_uninstall_does_not_keep_rules_on_trial", || {
        let host = Host::installed();
        let _session = host.open_session();
        succeeds(&setup(&["try-input"]));
        write("/run/fake/broken", "");
        assert!(!setup(&["uninstall"]).status.success());
        assert!(!host.is_filtered());

        fs::remove_file("/run/fake/broken").expect("the state is private");
        succeeds(&setup(&["uninstall"]));
    });
}

/// Docker is down when the fence cannot load. That is when `uninstall` is needed most.
#[test]
fn uninstall_works_while_docker_is_down() {
    in_namespace("uninstall_works_while_docker_is_down", || {
        let _host = Host::installed();
        sh("systemctl stop neoraptor-fence.service");
        assert!(!exists("/run/fake/active/docker.service"));
        forget_calls();
        succeeds(&setup(&["uninstall"]));
        assert!(exists("/run/fake/active/docker.service"));
        // The question would start Docker, which then fails without the fence.
        assert!(!calls().iter().any(|call| call.starts_with("docker ps")));
        assert!(!exists(DROP_IN) && !exists("/run/fake/network"));
    });
}

#[test]
fn the_services_are_valid_and_start_before_the_network() {
    in_namespace(
        "the_services_are_valid_and_start_before_the_network",
        || {
            let host = Host::installed();
            // The input service names the confirmed rules, which exist only after this.
            let _first = host.open_session();
            succeeds(&setup(&["try-input"]));
            let _second = host.open_session();
            succeeds(&setup(&["confirm-input"]));
            for unit in ["neoraptor-fence.service", "neoraptor-input.service"] {
                let path = format!("/etc/systemd/system/{unit}");
                let output = run(
                    "systemd-analyze",
                    &["verify", "--man=no", "--recursive-errors=no", &path],
                );
                let problems = text(&output.stderr);
                assert!(
                    output.status.success() && !problems.contains(unit),
                    "{problems}"
                );
                let lines = read(&path);
                assert!(lines.contains("\nBefore=network-pre.target"), "{unit}");
                // Stopping a service must not open the host or the bridge.
                assert!(!lines.contains("ExecStop"), "{unit}");
            }
            let drop_in = read(DROP_IN);
            for line in [
                "Requires=neoraptor-fence.service",
                "After=neoraptor-fence.service",
            ] {
                assert!(drop_in.lines().any(|found| found == line), "{line}");
            }
        },
    );
}
