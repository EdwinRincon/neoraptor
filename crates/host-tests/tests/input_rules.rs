//! The input firewall, `deploy/host/input.nft` (docs/m1-protocol.md#broker-process).
//!
//! The test namespace plays the host. Each of its networks is a bridge with one or two
//! simulated machines or containers.
//!
//! Every blocked path is tried again without the table, where it must work. Otherwise a
//! mistake in the test network would look like a working firewall.

mod common;

use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use common::{
    Container, PROBE, Probe, in_namespace, load, local_probe, ok, packets, sh, wait_until,
};

const RULES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/host/input.nft");
const SETTINGS: &str = "include \"/etc/neoraptor/settings.nft\"";

const OPERATOR_IP: &str = "10.213.80.2";
const LATER_IP: &str = "10.213.81.2";

/// The host's SSH port on each network, and another service on the first one.
const SSH: &str = "10.213.80.1:22";
const OTHER_SERVICE: &str = "10.213.80.1:23";
const LATER_SSH: &str = "10.213.81.1:22";
const DOCKER_SSH: &str = "10.213.82.1:22";
const EXEC_SSH: &str = "10.213.77.1:22";
const PUBLISHED: &str = "10.213.80.1:5432";
const LATER_PUBLISHED: &str = "10.213.81.1:5432";

const OPERATOR: &str = "10.213.80.2:80";
const STRANGER: &str = "10.213.80.3:80";
const LATER: &str = "10.213.81.2:80";
const DATABASE: &str = "10.213.82.2:80";
const APP: &str = "10.213.83.2:80";
const WORKER: &str = "10.213.77.3:80";

/// Loads the rule file, with these settings in place of the host's own settings file.
fn load_input(operator: &str, interface: &str) {
    let rules = std::fs::read_to_string(RULES).unwrap_or_else(|error| panic!("{RULES}: {error}"));
    assert_eq!(rules.matches(SETTINGS).count(), 1, "{RULES}: {SETTINGS}");
    let settings =
        format!("define operator_ip = {operator}\ndefine operator_interface = \"{interface}\"");
    assert!(
        load(&rules.replace(SETTINGS, &settings)),
        "nft refused {RULES}"
    );
}

fn load_default() {
    load_input(OPERATOR_IP, "wan0");
}

fn remove_input() {
    sh("nft delete table inet neoraptor_host");
}

fn sysctl(name: &str, value: &str) {
    ok(
        "sh",
        &["-c", &format!("echo {value} > /proc/sys/net/{name}")],
    );
}

/// Counts packets that the firewall lets through at `hook`, because it runs after it.
fn count_accepted(hook: &str, rules: &[&str]) {
    let rules: String = rules
        .iter()
        .map(|rule| format!("{rule} counter name accepted\n"))
        .collect();
    assert!(load(&format!(
        "table inet after {{\n counter accepted {{}}\n chain after {{\n \
         type filter hook {hook} priority 10;\n {rules} }}\n}}"
    )));
}

fn accepted() -> u64 {
    packets(&sh("nft list counter inet after accepted"))
}

struct Host {
    /// On `wan0`, the interface that the settings name.
    operator: Container,
    stranger: Container,
    /// On `wan1`, an interface that the settings do not know.
    later: Container,
    /// On `docker0`, with port 80 published as 5432.
    database: Container,
    /// On `br-test`, another ordinary Docker network.
    app: Container,
    /// On the execution bridge.
    worker: Container,
    _services: Vec<Probe>,
}

impl Host {
    /// The host's networks, with forwarding on as Docker sets it, and no firewall yet.
    fn start() -> Self {
        sh("ip link set lo up");
        sysctl("ipv4/ip_forward", "1");
        for (bridge, address) in [
            ("wan0", "10.213.80.1"),
            ("wan1", "10.213.81.1"),
            ("docker0", "10.213.82.1"),
            ("br-test", "10.213.83.1"),
            // Docker gives the host no address here. The firewall must hold without that.
            ("neo-exec0", "10.213.77.1"),
        ] {
            sh(&format!("ip link add {bridge} type bridge"));
            sh(&format!("ip address add {address}/29 dev {bridge}"));
            sh(&format!("ip link set {bridge} up"));
        }
        let attach = |bridge, port, ip, last_byte, gateway| {
            let mac = format!("02:6e:65:6f:01:{last_byte}");
            let container = Container::start(bridge, port, ip, &mac);
            container.sh(&format!("ip route add default via {gateway}"));
            container
        };
        let operator = attach("wan0", "p-operator", OPERATOR_IP, "01", "10.213.80.1");
        let stranger = attach("wan0", "p-stranger", "10.213.80.3", "02", "10.213.80.1");
        let later = attach("wan1", "p-later", LATER_IP, "03", "10.213.81.1");
        let database = attach("docker0", "p-database", "10.213.82.2", "04", "10.213.82.1");
        let app = attach("br-test", "p-app", "10.213.83.2", "05", "10.213.83.1");
        let worker = attach("neo-exec0", "p-worker", "10.213.77.3", "06", "10.213.77.1");

        // As Docker publishes a port on every address of the host.
        assert!(load(
            "table ip published {\n chain arriving {\n \
             type nat hook prerouting priority dstnat;\n \
             fib daddr type local tcp dport 5432 dnat to 10.213.82.2:80\n }\n}"
        ));
        let mut services: Vec<Probe> = [&operator, &stranger, &later, &database, &app, &worker]
            .into_iter()
            .map(|container| container.serve(&["80"]))
            .collect();
        services.push(
            Command::new(PROBE)
                .args(["echo", "22", "23"])
                .stdout(Stdio::null())
                .spawn()
                .map(Probe)
                .expect("the probe starts"),
        );
        assert!(local_probe("127.0.0.1:23"), "the host's services run");
        Self {
            operator,
            stranger,
            later,
            database,
            app,
            worker,
            _services: services,
        }
    }

    /// Checks that each path is blocked with the default settings, and works without the
    /// table. SSH from the operator must work beside them.
    fn assert_only_the_firewall_blocks(&self, paths: &[(&Container, &str)]) {
        load_default();
        for (from, address) in paths {
            assert!(!from.reaches(address), "{address} is reached");
        }
        assert!(self.operator.reaches(SSH), "the operator must keep SSH");
        remove_input();
        for (from, address) in paths {
            assert!(from.reaches(address), "{address} never works");
        }
        load_default();
    }
}

#[test]
fn input_accepts_only_ssh_from_the_operator() {
    in_namespace("input_accepts_only_ssh_from_the_operator", || {
        let host = Host::start();
        host.assert_only_the_firewall_blocks(&[
            (&host.operator, OTHER_SERVICE),
            (&host.stranger, SSH),
            (&host.later, LATER_SSH),
            (&host.database, DOCKER_SSH),
            (&host.worker, EXEC_SSH),
        ]);
        assert!(local_probe("127.0.0.1:23"), "loopback");
    });
}

#[test]
fn the_host_can_still_connect_out() {
    in_namespace("the_host_can_still_connect_out", || {
        let _host = Host::start();
        load_default();
        // The database tests reach their containers in this way too.
        for address in [STRANGER, LATER, DATABASE] {
            assert!(local_probe(address), "{address}");
        }
    });
}

#[test]
fn ipv6_input_is_blocked() {
    in_namespace("ipv6_input_is_blocked", || {
        let host = Host::start();
        load_default();
        sysctl("ipv6/conf/wan0/disable_ipv6", "0");
        sh("ip -6 address add fd00::1/64 dev wan0 nodad");
        host.operator.sysctl("ipv6/conf/eth0/disable_ipv6", "0");
        host.operator
            .sh("ip -6 address add fd00::2/64 dev eth0 nodad");
        let link = sh("ip -brief link show wan0");
        let mac = link.split_whitespace().nth(2).expect("wan0 has a MAC");
        // Without this, a blocked address question would hide the connection itself.
        host.operator.sh(&format!(
            "ip -6 neighbour replace fd00::1 lladdr {mac} dev eth0 nud permanent"
        ));
        count_accepted("input", &["ip6 daddr fd00::1 tcp dport 22"]);
        // Nothing listens on IPv6, so only the counter shows whether the packet passed.
        let connect = || {
            let mut probe = host
                .operator
                .start_probe(&["connect", "[fd00::1]:22"], None);
            let _ = probe.0.wait();
        };
        connect();
        assert_eq!(accepted(), 0);
        remove_input();
        connect();
        assert!(accepted() > 0, "the packet never arrives");
    });
}

#[test]
fn dhcp_replies_arrive_on_the_configured_interface() {
    in_namespace("dhcp_replies_arrive_on_the_configured_interface", || {
        let host = Host::start();
        load_default();
        count_accepted("input", &["udp dport 68"]);
        // From a client port instead of the server's port.
        host.stranger.send("10.213.80.1:68", "300");
        let reply = |from: &Container, to| assert!(from.probe(&["send", to, "300", "67"]));
        reply(&host.later, "10.213.81.1:68");
        // `send` returns after the packet passed the virtual link.
        assert_eq!(accepted(), 0);
        reply(&host.stranger, "10.213.80.1:68");
        wait_until("the reply arrives", || accepted() == 1);
        remove_input();
        reply(&host.later, "10.213.81.1:68");
        wait_until("the other path works without the table", || accepted() == 2);
    });
}

#[test]
fn a_published_container_port_is_not_reachable_from_outside() {
    in_namespace(
        "a_published_container_port_is_not_reachable_from_outside",
        || {
            let host = Host::start();
            host.assert_only_the_firewall_blocks(&[
                (&host.operator, PUBLISHED),
                (&host.stranger, PUBLISHED),
                (&host.later, LATER_PUBLISHED),
                // Past the published port, straight to the container's own address.
                (&host.stranger, DATABASE),
                (&host.later, DATABASE),
            ]);
            // Docker's proxy connects from the host like this for a client on loopback.
            assert!(local_probe(DATABASE));
        },
    );
}

#[test]
fn ordinary_docker_bridges_can_still_connect_out() {
    in_namespace("ordinary_docker_bridges_can_still_connect_out", || {
        let host = Host::start();
        load_default();
        for container in [&host.database, &host.app] {
            assert!(container.reaches(STRANGER));
        }
    });
}

#[test]
fn the_execution_bridge_is_never_routed() {
    in_namespace("the_execution_bridge_is_never_routed", || {
        let host = Host::start();
        host.assert_only_the_firewall_blocks(&[
            (&host.worker, OPERATOR),
            (&host.worker, LATER),
            (&host.worker, DATABASE),
            (&host.worker, APP),
            (&host.operator, WORKER),
            (&host.later, WORKER),
            (&host.database, WORKER),
            (&host.app, WORKER),
        ]);

        // A missing answer does not show that nothing passed in one direction. So count the
        // packets, also those of a connection that was open before the table was loaded.
        remove_input();
        let connection = host.worker.start_probe(&["hold", DATABASE], Some("open"));
        load_default();
        count_accepted("forward", &["iifname neo-exec0", "oifname neo-exec0"]);
        assert!(!connection.ends_with_an_answer(), "the connection survived");
        for container in [&host.database, &host.app, &host.operator] {
            assert!(!container.reaches(WORKER));
        }
        assert_eq!(accepted(), 0, "a packet passed");
        remove_input();
        assert!(host.app.reaches(WORKER));
        assert!(accepted() > 0, "the counter sees such packets");
    });
}

#[test]
fn rule_files_contain_no_host_settings() {
    in_namespace("rule_files_contain_no_host_settings", || {
        let host = Host::start();
        load_input(LATER_IP, "wan1");
        assert!(host.later.reaches(LATER_SSH));
        assert!(!host.operator.reaches(SSH), "the old operator");
        // The right address on the wrong interface.
        load_input(LATER_IP, "wan0");
        assert!(!host.later.reaches(LATER_SSH));
    });
}

#[test]
fn loading_the_rules_keeps_the_operators_open_connection() {
    in_namespace(
        "loading_the_rules_keeps_the_operators_open_connection",
        || {
            let host = Host::start();
            let mut connection = host.operator.start_probe(&["hold", SSH], Some("open"));
            // The first load, and then a reload.
            for _ in 0..2 {
                load_default();
                // Longer than the probe waits for an answer.
                thread::sleep(Duration::from_secs(1));
                let ended = connection.0.try_wait().expect("the probe can be checked");
                assert!(ended.is_none(), "the connection was cut: {ended:?}");
            }
        },
    );
}

/// The broker compares the loaded table with this listing at startup.
#[test]
fn the_expected_listing_matches_the_rules() {
    in_namespace("the_expected_listing_matches_the_rules", || {
        load_default();
        let expected = include_str!("../../../deploy/host/input.expected")
            .replace("OPERATOR_IP", OPERATOR_IP)
            .replace("OPERATOR_INTERFACE", "wan0");
        let listing = sh("nft --stateless list table inet neoraptor_host");
        assert!(listing == expected, "nft printed:\n{listing}");
    });
}
