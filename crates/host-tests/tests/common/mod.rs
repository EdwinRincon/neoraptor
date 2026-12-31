//! Private namespaces and simulated containers, for the tests of the rule files.
//!
//! Each test runs in its own private user, network, and process namespace, so it needs
//! neither root nor Docker and cannot change the network of the machine. Simulated
//! containers are network namespaces on a bridge.

// Every test program compiles this file and uses only a part of it.
#![allow(dead_code)]

pub mod frames;

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const PROBE: &str = env!("CARGO_BIN_EXE_net-probe");
const INSIDE: &str = "NEORAPTOR_TEST_NAMESPACE";
const SEND_FRAME: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/common/send_frame.py");

// --- Commands ----------------------------------------------------------------

pub fn run(program: &str, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .output()
        .unwrap_or_else(|error| panic!("cannot run {program}: {error}"))
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn ok(program: &str, args: &[&str]) -> String {
    let output = run(program, args);
    assert!(
        output.status.success(),
        "{program} {args:?} failed: {}",
        text(&output.stderr)
    );
    text(&output.stdout)
}

/// Runs an `ip` or `nft` command line that contains no quoted words.
pub fn sh(command: &str) -> String {
    let words: Vec<&str> = command.split_whitespace().collect();
    ok(words[0], &words[1..])
}

/// Loads rules in one transaction and returns whether `nft` accepted them.
pub fn load(rules: &str) -> bool {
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

// --- Namespace ---------------------------------------------------------------

/// Runs `body` in a private namespace, by starting this test again inside one.
pub fn in_namespace(test: &str, body: fn()) {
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
        "this machine does not allow unprivileged namespaces, so the rules are NOT tested: {}",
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
pub fn is_private_namespace() -> bool {
    let users = std::fs::read_to_string("/proc/self/uid_map").expect("/proc is mounted");
    std::process::id() == 1 && users.split_whitespace().nth(2) == Some("1")
}

/// A network namespace attached to a bridge, as Docker attaches a container.
pub struct Container {
    process: Child,
}

impl Drop for Container {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Container {
    pub fn start(bridge: &str, port: &str, ip: &str, mac: &str) -> Self {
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

    pub fn command(&self, program: &str) -> Command {
        let mut command = Command::new("nsenter");
        command
            .arg(format!("--net=/proc/{}/ns/net", self.process.id()))
            .arg(program)
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");
        command
    }

    pub fn sh(&self, command: &str) -> String {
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

    pub fn sysctl(&self, name: &str, value: &str) {
        let output = self
            .command("sh")
            .args(["-c", &format!("echo {value} > /proc/sys/net/{name}")])
            .output()
            .expect("nsenter is installed");
        assert!(output.status.success(), "{name}: {}", text(&output.stderr));
    }

    /// Starts a probe and waits for its first line, if it prints one.
    pub fn start_probe(&self, args: &[&str], first_line: Option<&str>) -> Probe {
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

    pub fn probe(&self, args: &[&str]) -> bool {
        exit_means_answered(self.start_probe(args, None).0.wait().expect("probe ends"))
    }

    /// `false` only if nothing answered. A refusal fails the test, because it shows that
    /// a frame passed.
    pub fn reaches(&self, address: &str) -> bool {
        self.probe(&["connect", address])
    }

    pub fn send(&self, address: &str, size: &str) {
        assert!(self.probe(&["send", address, size]));
    }

    pub fn serve(&self, ports: &[&str]) -> Probe {
        let args: Vec<&str> = std::iter::once("echo")
            .chain(ports.iter().copied())
            .collect();
        self.start_probe(&args, Some("ready"))
    }

    /// Frames that reached this container.
    pub fn seen(&self) -> u64 {
        packets(&self.sh("nft list counter netdev watch seen"))
    }

    /// TCP connections that can still send a frame.
    pub fn active_connections(&self) -> usize {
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
    pub fn knows(&self, ip: &str, mac: &str) {
        self.sh(&format!(
            "ip neighbour replace {ip} lladdr {mac} dev eth0 nud permanent"
        ));
    }

    /// Sets the MAC address and announces every own address, as Docker does when a
    /// container starts.
    pub fn announce(&self, mac: &str) {
        self.sysctl("ipv4/conf/all/arp_notify", "1");
        self.sh(&format!("ip link set eth0 address {mac}"));
        self.sysctl("ipv4/conf/all/arp_notify", "0");
    }

    /// Sends a frame that the kernel itself would never build.
    pub fn send_frame(&self, frame: &[u8]) {
        let hex: String = frame.iter().map(|byte| format!("{byte:02x}")).collect();
        self.sh(&format!("python3 {SEND_FRAME} eth0 {hex}"));
    }
}

pub struct Probe(pub Child);

impl Probe {
    pub fn ends_with_an_answer(mut self) -> bool {
        exit_means_answered(self.0.wait().expect("the probe ends"))
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn exit_means_answered(status: std::process::ExitStatus) -> bool {
    match status.code() {
        Some(0) => true,
        Some(3) => false,
        _ => panic!("the probe failed: {status}"),
    }
}

pub fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "waited too long: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Reads the state from `NAME STATE MAC ...`.
pub fn is_up(brief_link: &str) -> bool {
    brief_link.split_whitespace().nth(1) == Some("UP")
}

/// Reads the number from `packets N bytes M`.
pub fn packets(listing: &str) -> u64 {
    listing
        .split_whitespace()
        .skip_while(|word| *word != "packets")
        .nth(1)
        .and_then(|number| number.parse().ok())
        .unwrap_or_else(|| panic!("no counter in {listing:?}"))
}

/// Connects from the host, retrying only while a local service starts.
pub fn local_probe(address: &str) -> bool {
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
