//! The network fence, `deploy/host/fence.nft` (docs/m1-protocol.md#broker-process).
//!
//! Each test runs in its own private user, network, and process namespace, so it needs
//! neither root nor Docker and cannot change the network of the machine. Simulated
//! containers are network namespaces on a bridge with the name that the fence filters.
//!
//! Every blocked case is paired with the approved path, which must work right after it.
//! "Blocked" is also checked at the receiver, because a lost answer looks the same to the
//! sender as a lost request.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const FENCE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/host/fence.nft");
const PROBE: &str = env!("CARGO_BIN_EXE_net-probe");
const INSIDE: &str = "NEORAPTOR_TEST_NAMESPACE";

const BRIDGE: &str = "neo-exec0";
const HOST_IP: &str = "10.213.77.1";
const FIXTURE_IP: &str = "10.213.77.2";
const FIXTURE_MAC: &str = "02:6e:65:6f:00:02";
const WORKER_IP: &str = "10.213.77.3";
const WORKER_MAC: &str = "02:6e:65:6f:00:03";
const NEIGHBOUR_IP: &str = "10.213.77.4";
const NEIGHBOUR_MAC: &str = "02:6e:65:6f:00:04";
const UNUSED_IP: &str = "10.213.77.5";
const UNKNOWN_MAC: &str = "02:6e:65:6f:00:99";

const APPROVED: &str = "10.213.77.2:80";

/// Counters that mark an attempt as suspicious.
const SUSPICIOUS: [&str; 5] = ["to_host", "fragment", "worker", "fixture", "unknown"];

// --- Commands ----------------------------------------------------------------

fn run(program: &str, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .output()
        .unwrap_or_else(|error| panic!("cannot run {program}: {error}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn ok(program: &str, args: &[&str]) -> String {
    let output = run(program, args);
    assert!(
        output.status.success(),
        "{program} {args:?} failed: {}",
        text(&output.stderr)
    );
    text(&output.stdout)
}

/// Runs an `ip` or `nft` command line that contains no quoted words.
fn sh(command: &str) -> String {
    let words: Vec<&str> = command.split_whitespace().collect();
    ok(words[0], &words[1..])
}

/// Loads rules in one transaction and returns whether `nft` accepted them.
fn load(rules: &str) -> bool {
    let mut child = Command::new("/usr/sbin/nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .spawn()
        .expect("nft is installed");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // nft can stop reading at the first error.
    let _ = stdin.write_all(rules.as_bytes());
    drop(stdin);
    child.wait().expect("nft ends").success()
}

fn fence_rules() -> String {
    std::fs::read_to_string(FENCE).unwrap_or_else(|error| panic!("{FENCE}: {error}"))
}

fn load_fence() {
    assert!(load(&fence_rules()), "nft refused {FENCE}");
}

// --- Namespace ---------------------------------------------------------------

/// Runs `body` in a private namespace, by starting this test again inside one.
fn in_namespace(test: &str, body: fn()) {
    if std::env::var_os(INSIDE).is_some() {
        assert!(
            is_private_namespace(),
            "{INSIDE} is set outside a test namespace; unset it"
        );
        return body();
    }
    let namespace = [
        "--user",
        "--map-root-user",
        "--net",
        "--pid",
        "--fork",
        "--kill-child",
        "--mount-proc",
    ];
    let allowed = Command::new("unshare")
        .args(namespace)
        .arg("true")
        .output()
        .expect("unshare is installed");
    assert!(
        allowed.status.success(),
        "this machine does not allow unprivileged namespaces, so the fence is NOT tested: {}",
        text(&allowed.stderr)
    );
    let output = Command::new("unshare")
        .args(namespace)
        .arg(std::env::current_exe().expect("the test program has a path"))
        .args([test, "--exact", "--nocapture"])
        .env(INSIDE, "1")
        .output()
        .expect("unshare is installed");
    let stdout = text(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        text(&output.stderr)
    );
}

/// The variable alone proves nothing: a stale one would let a root user run the tests on the
/// real network. `in_namespace` makes this program process 1 of a namespace with one user.
fn is_private_namespace() -> bool {
    let users = std::fs::read_to_string("/proc/self/uid_map").expect("/proc is mounted");
    std::process::id() == 1 && users.split_whitespace().nth(2) == Some("1")
}

/// A network namespace attached to a bridge, as Docker attaches a container.
struct Container {
    process: Child,
}

impl Drop for Container {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Container {
    fn start(bridge: &str, port: &str, ip: &str, mac: &str) -> Self {
        let process = Command::new("unshare")
            .args(["--net", "sleep", "1000"])
            .spawn()
            .expect("unshare is installed");
        let container = Self { process };
        let own = std::fs::read_link("/proc/self/ns/net").expect("/proc is mounted");
        let link = format!("/proc/{}/ns/net", container.process.id());
        wait_until("the container has its own network", || {
            std::fs::read_link(&link).is_ok_and(|other| other != own)
        });
        let pid = container.process.id();
        sh(&format!(
            "ip link add {port} type veth peer name eth0 address {mac} netns {pid}"
        ));
        container.sysctl("ipv6/conf/all/disable_ipv6", "1");
        container.sysctl("ipv4/conf/all/arp_notify", "0");
        sh(&format!("ip link set {port} master {bridge} up"));
        container.sh(&format!("ip address add {ip}/29 dev eth0"));
        container.sh("ip link set eth0 up");
        // The kernel finishes these steps in the background and drops frames until then.
        wait_until("the network links work", || {
            is_up(&container.sh("ip -brief link show eth0"))
                && is_up(&sh(&format!("ip -brief link show {bridge}")))
                && sh(&format!("ip -details link show {port}")).contains("state forwarding")
        });
        container.sh("nft add table netdev watch");
        container.sh("nft add counter netdev watch seen");
        container.sh(
            "nft add chain netdev watch arriving { type filter hook ingress device eth0 priority 0 ; }",
        );
        container.sh("nft add rule netdev watch arriving counter name seen");
        container
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new("nsenter");
        command
            .arg(format!("--net=/proc/{}/ns/net", self.process.id()))
            .arg(program)
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");
        command
    }

    fn sh(&self, command: &str) -> String {
        let words: Vec<&str> = command.split_whitespace().collect();
        let output = self
            .command(words[0])
            .args(&words[1..])
            .output()
            .expect("nsenter is installed");
        assert!(
            output.status.success(),
            "{command} failed: {}",
            text(&output.stderr)
        );
        text(&output.stdout)
    }

    fn sysctl(&self, name: &str, value: &str) {
        let output = self
            .command("sh")
            .args(["-c", &format!("echo {value} > /proc/sys/net/{name}")])
            .output()
            .expect("nsenter is installed");
        assert!(output.status.success(), "{name}: {}", text(&output.stderr));
    }

    /// Starts a probe and waits for its first line, if it prints one.
    fn start_probe(&self, args: &[&str], first_line: Option<&str>) -> Probe {
        let mut child = self
            .command(PROBE)
            .args(args)
            .stdout(Stdio::piped())
            .spawn()
            .expect("the probe starts");
        if let Some(expected) = first_line {
            let stdout = child.stdout.take().expect("stdout is piped");
            let mut line = String::new();
            BufReader::new(stdout)
                .read_line(&mut line)
                .expect("the probe prints text");
            assert_eq!(line.trim(), expected, "probe {args:?}");
        }
        Probe(child)
    }

    fn probe(&self, args: &[&str]) -> bool {
        exit_means_answered(self.start_probe(args, None).0.wait().expect("probe ends"))
    }

    /// `false` only if nothing answered. A refusal fails the test, because it shows that
    /// a frame passed.
    fn reaches(&self, address: &str) -> bool {
        self.probe(&["connect", address])
    }

    fn send(&self, address: &str, size: &str) {
        assert!(self.probe(&["send", address, size]));
    }

    fn serve(&self, ports: &[&str]) -> Probe {
        let args: Vec<&str> = std::iter::once("echo")
            .chain(ports.iter().copied())
            .collect();
        self.start_probe(&args, Some("ready"))
    }

    /// Frames that reached this container.
    fn seen(&self) -> u64 {
        packets(&self.sh("nft list counter netdev watch seen"))
    }

    /// TCP connections that can still send a frame.
    fn active_connections(&self) -> usize {
        const TIME_WAIT: &str = "06";
        const LISTEN: &str = "0A";
        let path = format!("/proc/{}/net/tcp", self.process.id());
        std::fs::read_to_string(path)
            .expect("the container runs")
            .lines()
            .skip(1)
            .filter_map(|line| line.split_whitespace().nth(3))
            .filter(|state| ![TIME_WAIT, LISTEN].contains(state))
            .count()
    }

    /// A fixed neighbour entry. Without it a blocked ARP request would hide whether the
    /// TCP or UDP frame itself is blocked.
    fn knows(&self, ip: &str, mac: &str) {
        self.sh(&format!(
            "ip neighbour replace {ip} lladdr {mac} dev eth0 nud permanent"
        ));
    }

    /// Sets the MAC address and announces every own address, as Docker does when a
    /// container starts.
    fn announce(&self, mac: &str) {
        self.sysctl("ipv4/conf/all/arp_notify", "1");
        self.sh(&format!("ip link set eth0 address {mac}"));
        self.sysctl("ipv4/conf/all/arp_notify", "0");
    }

    /// Changes frames after the kernel built them, to send what it would never send.
    fn rewrite_outgoing(&self, rule: &str) {
        self.sh("nft add table netdev forge");
        self.sh(
            "nft add chain netdev forge leaving { type filter hook egress device eth0 priority 0 ; }",
        );
        self.sh(&format!("nft add rule netdev forge leaving {rule}"));
    }

    fn stop_rewriting(&self) {
        self.sh("nft delete table netdev forge");
    }
}

struct Probe(Child);

impl Probe {
    fn ends_with_an_answer(mut self) -> bool {
        exit_means_answered(self.0.wait().expect("the probe ends"))
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn exit_means_answered(status: std::process::ExitStatus) -> bool {
    match status.code() {
        Some(0) => true,
        Some(3) => false,
        _ => panic!("the probe failed: {status}"),
    }
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "waited too long: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Reads the state from `NAME STATE MAC ...`.
fn is_up(brief_link: &str) -> bool {
    brief_link.split_whitespace().nth(1) == Some("UP")
}

/// Reads the number from `packets N bytes M`.
fn packets(listing: &str) -> u64 {
    listing
        .split_whitespace()
        .skip_while(|word| *word != "packets")
        .nth(1)
        .and_then(|number| number.parse().ok())
        .unwrap_or_else(|| panic!("no counter in {listing:?}"))
}

fn counter(name: &str) -> u64 {
    packets(&sh(&format!(
        "nft list counter bridge neoraptor_fence {name}"
    )))
}

fn suspicious() -> Vec<(&'static str, u64)> {
    SUSPICIOUS
        .into_iter()
        .map(|name| (name, counter(name)))
        .filter(|(_, count)| *count > 0)
        .collect()
}

// --- The execution bridge ----------------------------------------------------

/// The execution bridge with a fixture, a worker, and a neighbour, behind the fence.
struct Lab {
    fixture: Container,
    worker: Container,
    neighbour: Container,
    _servers: Vec<Probe>,
}

impl Lab {
    fn start() -> Self {
        // The host's own IPv6 frames would only add noise to the counters.
        ok(
            "sh",
            &[
                "-c",
                "echo 1 > /proc/sys/net/ipv6/conf/all/disable_ipv6 && \
                 echo 1 > /proc/sys/net/ipv6/conf/default/disable_ipv6",
            ],
        );
        Self::start_with_host_ipv6()
    }

    fn start_with_host_ipv6() -> Self {
        load_fence();
        sh(&format!("ip link add {BRIDGE} type bridge"));
        sh(&format!("ip link set {BRIDGE} up"));
        sh("ip link set lo up");
        let fixture = Container::start(BRIDGE, "p-fixture", FIXTURE_IP, FIXTURE_MAC);
        let worker = Container::start(BRIDGE, "p-worker", WORKER_IP, WORKER_MAC);
        let neighbour = Container::start(BRIDGE, "p-neighbour", NEIGHBOUR_IP, NEIGHBOUR_MAC);
        let servers = vec![
            fixture.serve(&["80", "81"]),
            worker.serve(&["90"]),
            neighbour.serve(&["80"]),
        ];
        Self {
            fixture,
            worker,
            neighbour,
            _servers: servers,
        }
    }

    /// Adds the entry that the broker will add for an attempt.
    fn open(&self, timeout: &str) {
        sh(&format!(
            "nft add element bridge neoraptor_fence open \
             {{ {WORKER_MAC} . {WORKER_IP} . {FIXTURE_IP} . 80 timeout {timeout} }}"
        ));
    }

    /// Also waits until the connection is closed on both sides. A late frame of it would
    /// otherwise look like one that passed the fence.
    fn assert_approved_path_works(&self) {
        let active = || self.worker.active_connections() + self.fixture.active_connections();
        let before = active();
        assert!(
            self.worker.reaches(APPROVED),
            "the approved path must work beside every blocked one"
        );
        wait_until("the approved connection is closed", || active() <= before);
    }

    /// Runs `action` and checks that no frame of it reaches `target`, and that `name` is
    /// the only suspicious counter that rises.
    fn assert_dropped(&self, name: &str, target: &Container, action: impl FnOnce()) {
        let before = SUSPICIOUS.map(counter);
        let seen = target.seen();
        action();
        let after = SUSPICIOUS.map(counter);
        assert_eq!(target.seen(), seen, "{name}: a frame reached the target");
        for (index, counted) in SUSPICIOUS.into_iter().enumerate() {
            if counted == name {
                assert!(after[index] > before[index], "{counted} did not rise");
            } else {
                assert_eq!(after[index], before[index], "{counted} rose, not {name}");
            }
        }
    }

    fn set_worker_mac(&self, mac: &str) {
        self.worker.sh(&format!("ip link set eth0 address {mac}"));
        self.worker.knows(FIXTURE_IP, FIXTURE_MAC);
    }

    fn set_worker_ip(&self, ip: &str) {
        self.worker.sh("ip address flush dev eth0");
        self.worker.sh(&format!("ip address add {ip}/29 dev eth0"));
        self.worker.knows(FIXTURE_IP, FIXTURE_MAC);
    }
}

// --- Tests -------------------------------------------------------------------

#[test]
fn an_empty_set_blocks_the_approved_port() {
    in_namespace("an_empty_set_blocks_the_approved_port", || {
        let lab = Lab::start();
        lab.worker.knows(FIXTURE_IP, FIXTURE_MAC);
        lab.assert_dropped("worker", &lab.fixture, || {
            assert!(!lab.worker.reaches(APPROVED));
        });
        lab.open("60s");
        lab.assert_approved_path_works();
    });
}

#[test]
fn an_entry_opens_only_its_address_and_port() {
    in_namespace("an_entry_opens_only_its_address_and_port", || {
        let lab = Lab::start();
        lab.open("60s");
        lab.assert_approved_path_works();
        lab.assert_dropped("worker", &lab.fixture, || {
            assert!(!lab.worker.reaches("10.213.77.2:81"));
        });
        lab.worker.knows(NEIGHBOUR_IP, NEIGHBOUR_MAC);
        lab.assert_dropped("worker", &lab.neighbour, || {
            assert!(!lab.worker.reaches("10.213.77.4:80"));
        });
        lab.assert_approved_path_works();
        // The approved address, but delivered to another container.
        lab.worker.knows(FIXTURE_IP, NEIGHBOUR_MAC);
        lab.assert_dropped("worker", &lab.neighbour, || {
            assert!(!lab.worker.reaches(APPROVED));
        });
        lab.worker.knows(FIXTURE_IP, FIXTURE_MAC);
        lab.assert_approved_path_works();
    });
}

#[test]
fn the_host_and_the_bridge_cannot_reach_each_other() {
    in_namespace("the_host_and_the_bridge_cannot_reach_each_other", || {
        let lab = Lab::start();
        lab.open("60s");
        lab.assert_approved_path_works();
        // Docker gives the host no address here. The fence must hold without that.
        sh(&format!("ip address add {HOST_IP}/29 dev {BRIDGE}"));
        let link = sh(&format!("ip -brief link show {BRIDGE}"));
        let host_mac = link
            .split_whitespace()
            .nth(2)
            .expect("the bridge has a MAC");
        lab.worker.knows(HOST_IP, host_mac);
        let host = Command::new(PROBE)
            .args(["echo", "99"])
            .stdout(Stdio::null())
            .spawn()
            .map(Probe)
            .expect("the probe starts");
        assert!(local_probe("127.0.0.1:99"), "the host service runs");

        // Counted after the fence, because a lost answer would hide a frame that arrived.
        assert!(load(&format!(
            "table inet watch {{\n counter seen {{}}\n chain arriving {{\n \
             type filter hook input priority 0;\n iifname {BRIDGE} counter name seen\n }}\n}}"
        )));
        lab.assert_dropped("to_host", &lab.fixture, || {
            assert!(!lab.worker.reaches("10.213.77.1:99"));
        });
        let arrived = || packets(&sh("nft list counter inet watch seen"));
        assert_eq!(arrived(), 0, "a frame reached the host");
        // Control: the counter does see such frames without the table.
        sh("nft delete table bridge neoraptor_fence");
        assert!(lab.worker.reaches("10.213.77.1:99"));
        assert!(arrived() > 0);
        load_fence();
        lab.open("60s");

        sh(&format!(
            "ip neighbour replace {FIXTURE_IP} lladdr {FIXTURE_MAC} dev {BRIDGE} nud permanent"
        ));
        let (seen, dropped) = (lab.fixture.seen(), counter("from_host"));
        assert!(!local_probe(APPROVED));
        assert_eq!(lab.fixture.seen(), seen);
        assert!(counter("from_host") > dropped);
        lab.assert_approved_path_works();
        drop(host);
    });
}

/// Connects from the host, retrying only while a local service starts.
fn local_probe(address: &str) -> bool {
    for _ in 0..50 {
        let status = Command::new(PROBE)
            .args(["connect", address])
            .stderr(Stdio::null())
            .status()
            .expect("the probe starts");
        match status.code() {
            Some(0) => return true,
            Some(3) => return false,
            _ => thread::sleep(Duration::from_millis(20)),
        }
    }
    panic!("{address} refuses connections");
}

#[test]
fn the_target_cannot_connect_back() {
    in_namespace("the_target_cannot_connect_back", || {
        let lab = Lab::start();
        lab.open("60s");
        lab.assert_approved_path_works();
        lab.fixture.knows(WORKER_IP, WORKER_MAC);
        lab.assert_dropped("fixture", &lab.worker, || {
            assert!(!lab.fixture.reaches("10.213.77.3:90"));
        });
        // The harder case: from the approved port, so every address and port matches an
        // entry, and only the missing ACK shows that this is a new connection.
        lab.fixture
            .rewrite_outgoing("tcp dport 90 tcp sport set 80");
        lab.assert_dropped("fixture", &lab.worker, || {
            assert!(!lab.fixture.reaches("10.213.77.3:90"));
        });
        lab.fixture.stop_rewriting();
        lab.assert_approved_path_works();
    });
}

#[test]
fn a_false_mac_or_address_is_blocked() {
    in_namespace("a_false_mac_or_address_is_blocked", || {
        let lab = Lab::start();
        lab.open("60s");
        lab.assert_approved_path_works();

        lab.set_worker_mac(UNKNOWN_MAC);
        lab.assert_dropped("unknown", &lab.fixture, || {
            assert!(!lab.worker.reaches(APPROVED));
        });
        lab.set_worker_mac(WORKER_MAC);
        lab.assert_approved_path_works();

        lab.set_worker_ip(UNUSED_IP);
        lab.assert_dropped("worker", &lab.fixture, || {
            assert!(!lab.worker.reaches(APPROVED));
        });
        lab.set_worker_ip(WORKER_IP);
        lab.assert_approved_path_works();

        // A neighbour that answers in the target's name, from its port and with an ACK.
        let neighbour = &lab.neighbour;
        neighbour.sh("ip address flush dev eth0");
        neighbour.sh(&format!("ip address add {FIXTURE_IP}/29 dev eth0"));
        neighbour.knows(WORKER_IP, WORKER_MAC);
        neighbour.rewrite_outgoing("tcp dport 90 tcp sport set 80 tcp flags set ack");
        lab.assert_dropped("unknown", &lab.worker, || {
            assert!(!neighbour.reaches("10.213.77.3:90"));
        });
        lab.assert_approved_path_works();
    });
}

#[test]
fn vlan_ipv6_icmp_and_fragments_are_blocked() {
    in_namespace("vlan_ipv6_icmp_and_fragments_are_blocked", || {
        let lab = Lab::start();
        lab.open("60s");
        lab.assert_approved_path_works();
        lab.worker.knows(FIXTURE_IP, FIXTURE_MAC);

        // Addresses and port match the entry. Only the VLAN tag differs.
        lab.assert_dropped("worker", &lab.fixture, || {
            with_vlan(&lab, || assert!(!lab.worker.reaches(APPROVED)));
        });
        lab.assert_approved_path_works();

        with_ipv6(&lab, || {
            lab.assert_dropped("worker", &lab.fixture, || {
                lab.worker.send("[fd00::2]:80", "10");
            });
        });
        lab.assert_approved_path_works();

        lab.assert_dropped("worker", &lab.fixture, || ping(&lab));
        lab.assert_approved_path_works();

        // UDP fragments, relabelled as TCP. The first one then matches the entry.
        lab.worker
            .rewrite_outgoing("ip protocol udp ip protocol set 6");
        lab.assert_dropped("fragment", &lab.fixture, || {
            lab.worker.send(APPROVED, "4000");
        });
        lab.worker.stop_rewriting();
        lab.assert_approved_path_works();
    });
}

fn with_vlan(lab: &Lab, action: impl FnOnce()) {
    let worker = &lab.worker;
    worker.sh("ip address flush dev eth0");
    worker.sh("ip link add link eth0 name tagged type vlan id 5");
    worker.sh(&format!("ip address add {WORKER_IP}/29 dev tagged"));
    worker.sh("ip link set tagged up");
    worker.sh(&format!(
        "ip neighbour replace {FIXTURE_IP} lladdr {FIXTURE_MAC} dev tagged nud permanent"
    ));
    action();
    worker.sh("ip link delete tagged");
    lab.set_worker_ip(WORKER_IP);
}

/// Gives the worker one IPv6 address, after its automatic IPv6 frames have ended.
fn with_ipv6(lab: &Lab, action: impl FnOnce()) {
    let worker = &lab.worker;
    worker.sysctl("ipv6/conf/eth0/accept_dad", "0");
    worker.sysctl("ipv6/conf/eth0/router_solicitations", "0");
    worker.sysctl("ipv6/conf/eth0/addr_gen_mode", "1");
    worker.sysctl("ipv6/conf/eth0/disable_ipv6", "0");
    worker.sh("ip -6 address add fd00::3/64 dev eth0 nodad");
    worker.sh(&format!(
        "ip -6 neighbour replace fd00::2 lladdr {FIXTURE_MAC} dev eth0 nud permanent"
    ));
    let mut before = suspicious();
    let mut quiet_since = Instant::now();
    while quiet_since.elapsed() < Duration::from_millis(1500) {
        thread::sleep(Duration::from_millis(50));
        let now = suspicious();
        if now != before {
            before = now;
            quiet_since = Instant::now();
        }
    }
    action();
    worker.sysctl("ipv6/conf/eth0/disable_ipv6", "1");
}

fn ping(lab: &Lab) {
    let output = lab
        .worker
        .command("ping")
        .args(["-c", "1", "-W", "1", FIXTURE_IP])
        .output()
        .expect("ping is installed");
    assert!(text(&output.stdout).contains("0 received"), "{output:?}");
}

#[test]
fn every_forbidden_frame_marks_the_attempt_suspicious() {
    in_namespace("every_forbidden_frame_marks_the_attempt_suspicious", || {
        let lab = Lab::start();
        lab.open("60s");
        lab.assert_approved_path_works();
        assert_eq!(suspicious(), [], "the approved request is not suspicious");

        // With a MAC that belongs to nobody, no kind of frame hides from the counters.
        lab.set_worker_mac(UNKNOWN_MAC);
        lab.assert_dropped("unknown", &lab.fixture, || {
            with_vlan(&lab, || assert!(!lab.worker.reaches(APPROVED)));
        });
        lab.assert_dropped("unknown", &lab.fixture, || ping(&lab));
        lab.assert_dropped("fragment", &lab.fixture, || {
            lab.worker.send(APPROVED, "4000");
        });
        with_ipv6(&lab, || {
            lab.assert_dropped("unknown", &lab.fixture, || {
                lab.worker.send("[fd00::2]:80", "10");
            });
        });
        let link = sh(&format!("ip -brief link show {BRIDGE}"));
        let host_mac = link
            .split_whitespace()
            .nth(2)
            .expect("the bridge has a MAC");
        lab.worker.knows(HOST_IP, host_mac);
        lab.assert_dropped("to_host", &lab.fixture, || {
            lab.worker.send("10.213.77.1:99", "10");
        });

        // Pretending to be the target does not help either.
        lab.worker
            .sh(&format!("ip link set eth0 address {FIXTURE_MAC}"));
        lab.worker.knows(NEIGHBOUR_IP, NEIGHBOUR_MAC);
        lab.assert_dropped("fixture", &lab.neighbour, || {
            lab.worker.send("10.213.77.4:80", "10");
        });
        lab.set_worker_mac(WORKER_MAC);
        // The bridge learned the target's MAC on the wrong port, and so blocked the target.
        // The next frame from the target, although dropped, corrects that.
        lab.fixture.knows(WORKER_IP, WORKER_MAC);
        lab.fixture.send("10.213.77.3:90", "10");
        lab.assert_approved_path_works();
    });
}

#[test]
fn an_expired_entry_cuts_an_open_connection() {
    in_namespace("an_expired_entry_cuts_an_open_connection", || {
        let lab = Lab::start();
        let opened = Instant::now();
        lab.open("2s");
        let connection = lab.worker.start_probe(&["hold", APPROVED], Some("open"));
        assert!(!connection.ends_with_an_answer(), "the connection survived");
        let lasted = opened.elapsed();
        assert!(
            lasted > Duration::from_millis(1500) && lasted < Duration::from_secs(3),
            "cut after {lasted:?}, not about 2 s"
        );
        assert!(!lab.worker.reaches(APPROVED), "a new connection is blocked");
        lab.open("60s");
        lab.assert_approved_path_works();
    });
}

#[test]
fn an_approved_connection_is_counted_after_its_entry_expires() {
    in_namespace(
        "an_approved_connection_is_counted_after_its_entry_expires",
        || {
            let lab = Lab::start();
            lab.open("2s");
            let connection = lab.worker.start_probe(&["hold", APPROVED], Some("open"));
            assert_eq!(
                suspicious(),
                [],
                "nothing is counted while the entry exists"
            );
            assert!(!connection.ends_with_an_answer(), "the connection survived");
            // Repeated packets of the approved connection. The broker must therefore read the
            // counters before the entry ends.
            let counted = suspicious();
            assert!(!counted.is_empty(), "the late packets are counted");
            assert!(
                counted
                    .iter()
                    .all(|(name, _)| ["worker", "fixture"].contains(name)),
                "{counted:?}"
            );
        },
    );
}

#[test]
fn arp_cannot_carry_data_or_reach_another_container() {
    in_namespace("arp_cannot_carry_data_or_reach_another_container", || {
        let lab = Lab::start();
        // The set is empty, so ARP is all that could pass. First a correct ARP question, but
        // delivered to another container.
        lab.worker
            .rewrite_outgoing(&format!("ether type arp ether daddr set {NEIGHBOUR_MAC}"));
        lab.assert_dropped("worker", &lab.neighbour, || {
            assert!(!lab.worker.reaches(APPROVED));
        });
        lab.worker.stop_rewriting();

        // Then with 1000 more bytes to the target, and a short one to the host alone.
        let link = sh(&format!("ip -brief link show {BRIDGE}"));
        let host_mac = link
            .split_whitespace()
            .nth(2)
            .expect("the bridge has a MAC");
        lab.worker.knows(FIXTURE_IP, FIXTURE_MAC);
        lab.worker.knows(HOST_IP, host_mac);
        lab.worker.rewrite_outgoing(UDP_TO_ARP);
        lab.assert_dropped("worker", &lab.fixture, || lab.worker.send(APPROVED, "1000"));
        lab.assert_dropped("to_host", &lab.fixture, || {
            lab.worker.send("10.213.77.1:99", "10");
        });
        // The host also gets a copy of a frame to everyone, so both counters rise.
        lab.worker.knows(FIXTURE_IP, "ff:ff:ff:ff:ff:ff");
        let (seen, worker, to_host) = (lab.fixture.seen(), counter("worker"), counter("to_host"));
        lab.worker.send(APPROVED, "1000");
        assert_eq!(lab.fixture.seen(), seen);
        assert!(counter("worker") > worker);
        assert!(counter("to_host") > to_host);
        lab.worker.knows(FIXTURE_IP, FIXTURE_MAC);
        // Control: at the normal size, the same rewritten frame is valid ARP and passes.
        let seen = lab.fixture.seen();
        lab.worker.send(APPROVED, "10");
        wait_until("the short ARP frame arrives", || lab.fixture.seen() > seen);
        lab.worker.stop_rewriting();

        lab.open("60s");
        lab.assert_approved_path_works();
    });
}

/// Writes a correct ARP question from the worker to the fixture over the IP and UDP headers,
/// which have the same length, 28 bytes. The UDP data stays behind it.
const UDP_TO_ARP: &str = "ip protocol udp \
     @nh,0,64 set 0x0001080006040001 \
     @nh,64,48 set 0x026e656f0003 \
     @nh,112,32 set 0x0ad54d03 \
     @nh,144,48 set 0x0 \
     @nh,192,32 set 0x0ad54d02 \
     ether type set arp";

#[test]
fn a_normal_start_is_not_suspicious() {
    in_namespace("a_normal_start_is_not_suspicious", || {
        // With the host's IPv6 on, as on the real machine.
        let lab = Lab::start_with_host_ipv6();
        lab.fixture.announce(FIXTURE_MAC);
        lab.worker.announce(WORKER_MAC);
        lab.open("60s");
        // Real ARP requests in both directions, because nothing is in the ARP tables.
        lab.assert_approved_path_works();
        wait_until("the announcements are counted", || {
            counter("announcement") >= 2
        });
        wait_until("the host sends its own frames", || counter("from_host") > 0);
        assert_eq!(suspicious(), []);
    });
}

#[test]
fn a_changed_announcement_is_suspicious() {
    in_namespace("a_changed_announcement_is_suspicious", || {
        let lab = Lab::start();
        lab.open("60s");
        lab.worker.announce(WORKER_MAC);
        wait_until("the correct announcement is counted", || {
            counter("announcement") > 0
        });
        assert_eq!(suspicious(), []);
        let expected = counter("announcement");

        // Another MAC.
        let (seen, unknown) = (lab.fixture.seen(), counter("unknown"));
        lab.worker.announce(UNKNOWN_MAC);
        wait_until("the false MAC is counted", || counter("unknown") > unknown);
        assert_eq!(lab.fixture.seen(), seen);

        // The target's address: ARP spoofing.
        lab.set_worker_mac(WORKER_MAC);
        lab.set_worker_ip(FIXTURE_IP);
        let (seen, worker) = (lab.fixture.seen(), counter("worker"));
        lab.worker.announce(WORKER_MAC);
        wait_until("the false address is counted", || {
            counter("worker") > worker
        });
        assert_eq!(lab.fixture.seen(), seen);

        // A question about another container is not an announcement.
        lab.set_worker_ip(WORKER_IP);
        let (worker, to_host) = (counter("worker"), counter("to_host"));
        let seen = lab.neighbour.seen();
        lab.worker.sh("ip neighbour flush dev eth0");
        lab.worker.send("10.213.77.4:80", "10");
        wait_until("the question is counted", || counter("worker") > worker);
        assert!(counter("to_host") > to_host, "also the copy for the host");
        assert_eq!(lab.neighbour.seen(), seen);

        // The same for the target: a false address, announced and in a question.
        let fixture = counter("fixture");
        lab.fixture.sh("ip address flush dev eth0");
        lab.fixture
            .sh(&format!("ip address add {UNUSED_IP}/29 dev eth0"));
        let seen = lab.worker.seen();
        lab.fixture.announce(FIXTURE_MAC);
        wait_until("the announcement is counted", || {
            counter("fixture") > fixture
        });
        let fixture = counter("fixture");
        lab.fixture.send("10.213.77.3:90", "10");
        wait_until("the question is counted", || counter("fixture") > fixture);
        assert_eq!(lab.worker.seen(), seen);
        lab.fixture.sh("ip address flush dev eth0");
        lab.fixture
            .sh(&format!("ip address add {FIXTURE_IP}/29 dev eth0"));

        assert_eq!(counter("announcement"), expected);
        lab.assert_approved_path_works();
    });
}

#[test]
fn reloading_closes_the_fence() {
    in_namespace("reloading_closes_the_fence", || {
        let lab = Lab::start();
        assert!(load(
            "table inet bystander {\n chain input { type filter hook input priority 0; }\n}"
        ));
        let bystander = sh("nft list table inet bystander");
        lab.open("60s");
        let connection = lab.worker.start_probe(&["hold", APPROVED], Some("open"));
        load_fence();
        assert!(!connection.ends_with_an_answer(), "the connection survived");
        assert!(!lab.worker.reaches(APPROVED));
        let set = sh("nft list set bridge neoraptor_fence open");
        assert!(!set.contains("elements"), "{set}");
        assert_eq!(sh("nft list table inet bystander"), bystander);
        lab.open("60s");
        lab.assert_approved_path_works();
    });
}

#[test]
fn reloading_during_blocked_traffic_lets_nothing_through() {
    in_namespace(
        "reloading_during_blocked_traffic_lets_nothing_through",
        || {
            let lab = Lab::start();
            lab.worker.knows(FIXTURE_IP, FIXTURE_MAC);
            let rules = fence_rules();
            let seen = lab.fixture.seen();
            // Longer than the reloads can take. It is stopped below.
            let traffic = lab.worker.start_probe(&["flood", APPROVED, "600000"], None);
            for _ in 0..50 {
                assert!(load(&rules));
            }
            let still_sending = counter("worker");
            wait_until("traffic continues after the last reload", || {
                counter("worker") > still_sending
            });
            drop(traffic);
            assert_eq!(lab.fixture.seen(), seen, "frames passed during a reload");

            // Control: the same traffic arrives without the table.
            sh("nft delete table bridge neoraptor_fence");
            assert!(lab.worker.probe(&["flood", APPROVED, "50"]));
            assert!(lab.fixture.seen() > seen);
            load_fence();
            lab.open("60s");
            lab.assert_approved_path_works();
        },
    );
}

#[test]
fn a_broken_rule_file_keeps_the_old_table() {
    in_namespace("a_broken_rule_file_keeps_the_old_table", || {
        let lab = Lab::start();
        lab.open("60s");
        lab.assert_approved_path_works();
        let rules = fence_rules();
        // Refused by nft itself, and then only by the kernel, after the whole file.
        for mistake in [
            "this is not a rule",
            "delete rule bridge neoraptor_fence forward handle 9999",
        ] {
            assert!(!load(&format!("{rules}\n{mistake}\n")), "{mistake}");
            lab.assert_approved_path_works();
            lab.assert_dropped("worker", &lab.fixture, || {
                assert!(!lab.worker.reaches("10.213.77.2:81"));
            });
        }
    });
}

#[test]
fn other_bridges_are_not_filtered() {
    in_namespace("other_bridges_are_not_filtered", || {
        let lab = Lab::start();
        sh("ip link add other0 type bridge");
        sh("ip link set other0 up");
        sh("ip address add 10.213.78.1/29 dev other0");
        let server = Container::start("other0", "p-other-a", "10.213.78.2", FIXTURE_MAC);
        let client = Container::start("other0", "p-other-b", "10.213.78.3", WORKER_MAC);
        let _service = server.serve(&["80"]);
        assert!(client.reaches("10.213.78.2:80"), "container to container");
        assert!(local_probe("10.213.78.2:80"), "host to container");
        assert_eq!(suspicious(), []);
        assert!(!lab.worker.reaches(APPROVED), "the fence itself is closed");
    });
}
