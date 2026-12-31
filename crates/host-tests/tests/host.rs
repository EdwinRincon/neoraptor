//! The installed fence together with the real Docker, on the supported host
//! (docs/m1-protocol.md#broker-process).
//!
//! These tests need `neoraptor-host install`, and `CAP_NET_ADMIN` as the only privilege, as
//! the broker will have. Build them with `cargo test -p neoraptor-host-tests --test host
//! --no-run`, then start the printed program:
//!
//! ```sh
//! sudo systemd-run --pty --uid="$USER" -p AmbientCapabilities=CAP_NET_ADMIN \
//!     <program> --ignored --nocapture
//! ```
//!
//! Run them again after `systemctl restart docker`, and with `br_netfilter` loaded.
//!
//! No container gets access to the host: no privileged mode, host namespace, host folder, or
//! Docker socket. Everything that the tests create has a name that starts with
//! `neoraptor-test`.

mod common;

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use common::frames::{ACK, MORE_FRAGMENTS, SYN, TcpFrame, ethernet};
use common::{PROBE, Probe, load, local_probe, ok, packets, run, sh, text};

const FENCE: &str = "/etc/neoraptor/fence.nft";
const SETTINGS: &str = "/etc/neoraptor/settings.nft";
const SEND_FRAME: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/common/send_frame.py");
const ARCHIVE: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/neoraptor-test-image.tar");
const IMAGE: &str = "neoraptor-test:local";

const NETWORK: &str = "neoraptor-exec";
const BRIDGE: &str = "neo-exec0";
const TABLE: &str = "neoraptor_fence";
const FIXTURE_IP: &str = "10.213.77.2";
const FIXTURE_MAC: &str = "02:6e:65:6f:00:02";
const WORKER_IP: &str = "10.213.77.3";
const WORKER_MAC: &str = "02:6e:65:6f:00:03";
const NEIGHBOUR_IP: &str = "10.213.77.4";
const NEIGHBOUR_MAC: &str = "02:6e:65:6f:00:04";

const APPROVED: &str = "10.213.77.2:80";
const OTHER_PORT: &str = "10.213.77.2:81";
const NEIGHBOUR: &str = "10.213.77.4:80";
const HOST_PORT: &str = "18080";

/// Reserved addresses, so a test never sends anything to a real target.
const PRIVATE: &str = "10.255.255.1:80";
const PUBLIC: &str = "192.0.2.1:80";
const METADATA: &str = "169.254.169.254:80";
const IPV6: &str = "[2001:db8::1]:80";
/// Reserved too, but it exists in DNS.
const OUTSIDE_NAME: &str = "example.org";

// --- Environment -------------------------------------------------------------

/// The tests share one Docker network and one fence, so only one runs at a time.
struct Host {
    _alone: MutexGuard<'static, ()>,
}

impl Host {
    fn start() -> Self {
        static ALONE: Mutex<()> = Mutex::new(());
        let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(
            Path::new(FENCE).exists()
                && run("nft", &["list", "table", "bridge", TABLE])
                    .status
                    .success(),
            "this program has no CAP_NET_ADMIN (see the top of host.rs), or the fence is not \
             loaded: run `neoraptor-host install`, or `systemctl reload neoraptor-fence`"
        );
        sh(&format!("nft flush set bridge {TABLE} open"));
        import_image();
        Self { _alone: alone }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = run("nft", &["flush", "set", "bridge", TABLE, "open"]);
        let _ = run("docker", &["image", "rm", "--force", IMAGE]);
    }
}

/// An image with only the probe, Python for forged frames, and their libraries. It is made
/// from files of this host, so nothing is downloaded and no folder is shared.
fn import_image() {
    let python = ok("readlink", &["-f", "/usr/bin/python3"]);
    let python = python.trim();
    let library = format!("/usr/lib/{}", python.rsplit('/').next().expect("a path"));
    let mut files = vec![
        PROBE.to_owned(),
        SEND_FRAME.to_owned(),
        python.to_owned(),
        library,
    ];
    for program in [PROBE, python] {
        files.extend(
            ok("ldd", &[program])
                .split_whitespace()
                .filter(|word| word.starts_with('/'))
                .map(str::to_owned),
        );
    }
    files.sort();
    files.dedup();
    let mut args = vec![
        "--create",
        "--dereference",
        "--absolute-names",
        "--exclude=__pycache__",
        "--exclude=sitecustomize.py",
        "--transform=s|^.*/net-probe$|net-probe|",
        "--transform=s|^.*/send_frame.py$|send_frame.py|",
        "--transform=s|^/||",
        "--file",
        ARCHIVE,
    ];
    args.extend(files.iter().map(String::as_str));
    ok("tar", &args);
    ok("docker", &["import", ARCHIVE, IMAGE]);
}

fn open_command(timeout: &str) -> String {
    format!(
        "nft add element bridge {TABLE} open \
         {{ {WORKER_MAC} . {WORKER_IP} . {FIXTURE_IP} . 80 timeout {timeout} }}"
    )
}

fn open(timeout: &str) {
    sh(&open_command(timeout));
}

fn close() {
    sh(&format!("nft flush set bridge {TABLE} open"));
}

fn counter(table: &str, name: &str) -> u64 {
    packets(&sh(&format!("nft list counter bridge {table} {name}")))
}

/// The rules without counter values.
fn rules() -> String {
    sh(&format!("nft --stateless list table bridge {TABLE}"))
}

/// Docker announces the address of a new container three times, a second apart. The fence
/// counts those of any container except the worker and the fixture.
fn wait_for_announcements(table: &str) {
    let counted = || ["to_host", "unknown"].map(|name| counter(table, name));
    let mut before = counted();
    for _ in 0..10 {
        thread::sleep(Duration::from_millis(2500));
        let now = counted();
        if now == before {
            return;
        }
        before = now;
    }
    panic!("the counters keep rising: {before:?}");
}

/// Removes the fence. A helper loads the installed one again when this value is dropped, and
/// also when the test program is killed: the kernel then closes the helper's input.
struct WithoutFence(Child);

impl WithoutFence {
    fn start() -> Self {
        let script = format!(
            "trap '' INT HUP TERM; echo ready; cat >/dev/null; exec /usr/sbin/nft -f {FENCE}"
        );
        let mut helper = Command::new("sh")
            .args(["-c", &script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("sh is installed");
        let mut line = String::new();
        BufReader::new(helper.stdout.take().expect("stdout is piped"))
            .read_line(&mut line)
            .expect("the helper prints text");
        assert_eq!(line.trim(), "ready");
        let guard = Self(helper);
        sh(&format!("nft delete table bridge {TABLE}"));
        guard
    }
}

impl Drop for WithoutFence {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if !self.0.wait().is_ok_and(|status| status.success()) {
            eprintln!("THE FENCE IS NOT LOADED: run `sudo systemctl reload neoraptor-fence`");
        }
    }
}

// --- Networks and containers -------------------------------------------------

struct Network(&'static str);

impl Network {
    fn create(name: &'static str, options: &[&str]) -> Self {
        let _ = run("docker", &["network", "rm", name]);
        let mut args = vec!["network", "create"];
        args.extend(options);
        args.push(name);
        ok("docker", &args);
        Self(name)
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        let _ = run("docker", &["network", "rm", self.0]);
    }
}

/// How a container is attached: network, address, and MAC address.
#[derive(Clone, Copy)]
struct Place(&'static str, &'static str, &'static str);

const FIXTURE: Place = Place(NETWORK, FIXTURE_IP, FIXTURE_MAC);
const WORKER: Place = Place(NETWORK, WORKER_IP, WORKER_MAC);
const BESIDE: Place = Place(NETWORK, NEIGHBOUR_IP, NEIGHBOUR_MAC);

fn docker_run(name: &str, place: Place, capabilities: &[&str], command: &[&str]) -> Command {
    let Place(network, ip, mac) = place;
    // Left over from an interrupted run.
    let _ = run("docker", &["rm", "--force", name]);
    let mut docker = Command::new("docker");
    docker
        .args(["run", "--rm", "--name", name, "--read-only"])
        .args(["--cap-drop=ALL", "--security-opt=no-new-privileges"])
        .args([
            "--network",
            &format!("name={network},ip={ip},mac-address={mac}"),
        ])
        .args(capabilities.iter().map(|name| format!("--cap-add={name}")))
        .arg(IMAGE)
        .args(command);
    docker
}

/// A container that runs until the end of the test.
struct Running {
    name: String,
    client: Child,
}

impl Running {
    /// Waits for the first line that the command prints.
    fn start(name: &str, place: Place, command: &[&str], first_line: &str) -> Self {
        let name = format!("neoraptor-test-{name}");
        let mut client = docker_run(&name, place, &[], command)
            .stdout(Stdio::piped())
            .spawn()
            .expect("docker is installed");
        let stdout = client.stdout.take().expect("stdout is piped");
        let running = Self { name, client };
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .expect("the container prints text");
        assert_eq!(line.trim(), first_line, "{}", running.name);
        running
    }

    fn serve(name: &str, place: Place) -> Self {
        Self::start(name, place, &["/net-probe", "echo", "80", "81"], "ready")
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = run("docker", &["rm", "--force", &self.name]);
        let _ = self.client.wait();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Result {
    /// Something answered, also with a refusal.
    Reached,
    NoAnswer,
    /// The container has no route or no address for it.
    NoRoute,
}

fn result(output: &Output) -> Result {
    let error = text(&output.stderr);
    match output.status.code() {
        Some(0) => Result::Reached,
        Some(3) => Result::NoAnswer,
        Some(1) if error.contains("refused") => Result::Reached,
        Some(1)
            if error.contains("Network is unreachable")
                || error.contains("Cannot assign requested address") =>
        {
            Result::NoRoute
        }
        _ => panic!("the container failed: {} {error}", output.status),
    }
}

fn probe(place: Place, command: &[&str]) -> Result {
    let command: Vec<&str> = std::iter::once("/net-probe")
        .chain(command.iter().copied())
        .collect();
    let output = docker_run("neoraptor-test-worker", place, &[], &command)
        .output()
        .expect("docker is installed");
    result(&output)
}

/// Connects as the worker.
fn connect(address: &str) -> Result {
    probe(WORKER, &["connect", address])
}

/// The approved path must work beside every blocked one.
fn assert_approved_path_works() {
    open("60s");
    assert_eq!(connect(APPROVED), Result::Reached);
}

// --- The host itself ---------------------------------------------------------

/// An echo service of the host, on every address.
fn serve_on_host() -> Probe {
    let server = Command::new(PROBE)
        .args(["echo", HOST_PORT])
        .stdout(Stdio::null())
        .spawn()
        .map(Probe)
        .expect("the probe starts");
    assert!(local_probe(&host_address()));
    server
}

/// The host's own address on the configured interface.
fn host_address() -> String {
    let settings = std::fs::read_to_string(SETTINGS).expect("the setup is installed");
    let interface = settings.split('"').nth(1).expect("an interface is set");
    let address = sh(&format!("ip -4 -brief address show dev {interface}"));
    let address = address
        .split_whitespace()
        .nth(2)
        .and_then(|address| address.split('/').next())
        .expect("the interface has an address");
    format!("{address}:{HOST_PORT}")
}

fn info(format: &str) -> String {
    ok("docker", &["info", "--format", format])
        .trim()
        .to_owned()
}

fn property(unit: &str, name: &str) -> String {
    let value = ok("systemctl", &["show", unit, "--value", "--property", name]);
    value.trim().to_owned()
}

// --- Tests -------------------------------------------------------------------

#[test]
#[ignore = "needs the installed host setup and Docker"]
fn the_host_matches_the_supported_table() {
    let _host = Host::start();
    let system = std::fs::read_to_string("/etc/os-release").expect("the system has a name");
    assert!(system.contains("\nID=debian\n") && system.contains("VERSION_ID=\"13\""));
    let docker = ok("docker", &["version", "--format", "{{.Server.Version}}"]);
    assert!(docker.starts_with("29."), "{docker}");
    let package = ok(
        "dpkg-query",
        &["--show", "--showformat=${Maintainer}", "docker-ce"],
    );
    assert!(package.contains("docker.com"), "{package}");
    assert_eq!(info("{{.Architecture}}"), "x86_64");
    assert_eq!(info("{{.CgroupVersion}}"), "2");
    assert_eq!(info("{{.FirewallBackend.Driver}}"), "iptables");
    assert_eq!(info("{{.LiveRestoreEnabled}}"), "false");
    let security = info("{{json .SecurityOptions}}");
    assert!(
        security.contains("name=seccomp,profile=builtin"),
        "{security}"
    );
    assert!(!security.contains("rootless"), "{security}");

    for state in ["is-enabled", "is-active"] {
        let debian = run("systemctl", &[state, "nftables.service"]);
        assert!(!debian.status.success(), "nftables.service {state}");
    }
    assert_eq!(property("neoraptor-fence.service", "ActiveState"), "active");
    let needs = property("docker.service", "Requires");
    assert!(needs.contains("neoraptor-fence.service"), "{needs}");

    println!("Record in docs/plan/STATUS.md:");
    println!("Docker {}, {}", docker.trim(), sh("nft --version").trim());
    println!("{}", sh("uname -srm").trim());
}

#[test]
#[ignore = "needs the installed host setup and Docker"]
fn the_network_has_the_required_settings() {
    let _host = Host::start();
    let inspect = |format: &str| {
        let output = ok(
            "docker",
            &["network", "inspect", "--format", format, NETWORK],
        );
        output.trim().to_owned()
    };
    // As JSON, because a missing address is otherwise printed as "invalid Prefix".
    let members = || {
        inspect(
            "{{range .Containers}}{{.Name}} {{.MacAddress}} {{.IPv4Address}} {{json .IPv6Address}};{{end}}",
        )
    };
    assert_eq!(
        inspect("{{.Driver}} {{.Internal}} {{.EnableIPv6}}"),
        "bridge true false"
    );
    let option = |name: &str| inspect(&format!("{{{{index .Options \"{name}\"}}}}"));
    assert_eq!(option("com.docker.network.bridge.name"), BRIDGE);
    assert_eq!(
        option("com.docker.network.bridge.gateway_mode_ipv4"),
        "isolated"
    );
    assert_eq!(
        inspect("{{range .IPAM.Config}}{{.Subnet}};{{end}}"),
        "10.213.77.0/29;"
    );
    assert_eq!(members(), "");

    let _fixture = Running::serve("fixture", FIXTURE);
    assert_eq!(
        members(),
        format!("neoraptor-test-fixture {FIXTURE_MAC} {FIXTURE_IP}/29 \"\";")
    );
    // While a container uses the network, which is when the host would have them.
    assert_eq!(sh(&format!("ip -4 address show dev {BRIDGE}")), "");
    assert_eq!(sh(&format!("ip -4 route show dev {BRIDGE}")), "");
}

#[test]
#[ignore = "needs the installed host setup and Docker"]
fn fence_and_docker_coexist() {
    let _host = Host::start();
    println!(
        "br_netfilter loaded: {}",
        Path::new("/proc/sys/net/bridge").exists()
    );
    let _fixture = Running::serve("fixture", FIXTURE);
    let _neighbour = Running::serve("neighbour", BESIDE);
    let before = rules();
    for _ in 0..2 {
        assert_approved_path_works();
        for blocked in [NEIGHBOUR, OTHER_PORT] {
            let counted = counter(TABLE, "worker");
            assert_eq!(connect(blocked), Result::NoAnswer, "{blocked}");
            assert!(
                counter(TABLE, "worker") > counted,
                "the fence blocked {blocked}"
            );
        }
        assert_approved_path_works();
        close();

        // Docker changes its own rules here. Ours must stay, and work in the second round.
        let network = Network::create("neoraptor-test-other", &[]);
        let place = Place("neoraptor-test-pinned", "10.213.79.2", NEIGHBOUR_MAC);
        let pinned = Network::create(place.0, &["--subnet=10.213.79.0/29"]);
        drop(Running::serve("other", place));
        drop((network, pinned));
        assert_eq!(rules(), before);
    }
}

#[test]
#[ignore = "needs the installed host setup and Docker"]
fn docker_isolation_holds_without_the_fence() {
    let _host = Host::start();
    let _server = serve_on_host();
    let place = Place("neoraptor-test-pinned", "10.213.79.2", NEIGHBOUR_MAC);
    let _network = Network::create(place.0, &["--subnet=10.213.79.0/29"]);
    let _other = Running::serve("other", place);
    assert!(local_probe("10.213.79.2:80"), "the other bridge works");
    let _fixture = Running::serve("fixture", FIXTURE);
    let _neighbour = Running::serve("neighbour", BESIDE);

    let _open = WithoutFence::start();
    // What only the fence closes. It also shows that the fence is really gone.
    for reached in [APPROVED, OTHER_PORT, NEIGHBOUR] {
        assert_eq!(connect(reached), Result::Reached, "{reached}");
    }
    // Not only unanswered: there is no route, so nothing leaves the container.
    let host = host_address();
    for blocked in [&host, "10.213.79.2:80", PRIVATE, PUBLIC, METADATA, IPV6] {
        assert_eq!(connect(blocked), Result::NoRoute, "{blocked}");
    }
    let resolve = |name| probe(WORKER, &["resolve", name]);
    assert_eq!(resolve("neoraptor-test-fixture"), Result::Reached);
    let outside = run(PROBE, &["resolve", OUTSIDE_NAME]);
    assert_eq!(
        result(&outside),
        Result::Reached,
        "this host resolves names"
    );
    assert_eq!(resolve(OUTSIDE_NAME), Result::NoAnswer);
}

/// The same rules on an ordinary Docker network, which has a gateway and a way out. The
/// network of the installation stays as it is.
///
/// Outside names are not tested here: Docker's own process answers them, so on an ordinary
/// network no frame passes the bridge. Only the first layer blocks those.
#[test]
#[ignore = "needs the installed host setup and Docker"]
fn the_fence_holds_without_docker_isolation() {
    const COPY: &str = "neoraptor_test";
    struct RemoveCopy;
    impl Drop for RemoveCopy {
        fn drop(&mut self) {
            let _ = run("nft", &["destroy", "table", "bridge", COPY]);
        }
    }

    let _host = Host::start();
    let _server = serve_on_host();
    let place = |ip, mac| Place("neoraptor-test-open", ip, mac);
    let worker = place("10.213.78.3", WORKER_MAC);
    let _network = Network::create(
        worker.0,
        &[
            "--subnet=10.213.78.0/29",
            "--opt=com.docker.network.bridge.name=br-neotest0",
        ],
    );
    let copy = std::fs::read_to_string(FENCE)
        .expect("the setup is installed")
        .replace(TABLE, COPY)
        .replace(BRIDGE, "br-neotest0")
        .replace("10.213.77.", "10.213.78.");
    let remove = RemoveCopy;
    assert!(load(&copy));
    let _fixture = Running::serve("fixture", place("10.213.78.2", FIXTURE_MAC));
    let _neighbour = Running::serve("neighbour", place("10.213.78.4", NEIGHBOUR_MAC));
    sh(&format!(
        "nft add element bridge {COPY} open \
         {{ {WORKER_MAC} . 10.213.78.3 . 10.213.78.2 . 80 timeout 120s }}"
    ));

    let connect = |address: &str| probe(worker, &["connect", address]);
    assert_eq!(connect("10.213.78.2:80"), Result::Reached);
    for blocked in ["10.213.78.2:81", "10.213.78.4:80"] {
        let counted = counter(COPY, "worker");
        assert_eq!(connect(blocked), Result::NoAnswer, "{blocked}");
        assert!(counter(COPY, "worker") > counted, "{blocked}");
    }
    wait_for_announcements(COPY);
    let (host, gateway) = (host_address(), format!("10.213.78.1:{HOST_PORT}"));
    for blocked in [&host, &gateway, PRIVATE, PUBLIC, METADATA] {
        let counted = counter(COPY, "to_host");
        assert_eq!(connect(blocked), Result::NoAnswer, "{blocked}");
        assert!(counter(COPY, "to_host") > counted, "{blocked}");
    }
    assert_ne!(connect(IPV6), Result::Reached);
    assert_eq!(connect("10.213.78.2:80"), Result::Reached);

    // Control: without the copy, the same network lets the worker through.
    drop(remove);
    for reached in ["10.213.78.2:81", "10.213.78.4:80"] {
        assert_eq!(connect(reached), Result::Reached, "{reached}");
    }
}

#[test]
#[ignore = "needs the installed host setup and Docker"]
fn a_forging_container_is_blocked() {
    let _host = Host::start();
    let _fixture = Running::serve("fixture", FIXTURE);
    let _neighbour = Running::serve("neighbour", BESIDE);
    let forge = |frame: &[u8]| {
        let hex: String = frame.iter().map(|byte| format!("{byte:02x}")).collect();
        let command = [
            "/usr/bin/python3",
            "-I",
            "-S",
            "/send_frame.py",
            "eth0",
            &hex,
        ];
        // Python is stored under its full name.
        let python = ok("readlink", &["-f", "/usr/bin/python3"]);
        let command: Vec<&str> = std::iter::once(python.trim())
            .chain(command[1..].iter().copied())
            .collect();
        let capabilities = ["NET_RAW", "NET_ADMIN"];
        let output = docker_run("neoraptor-test-worker", WORKER, &capabilities, &command)
            .output()
            .expect("docker is installed");
        assert!(output.status.success(), "{}", text(&output.stderr));
    };
    let suspicious =
        || ["to_host", "fragment", "worker", "fixture", "unknown"].map(|name| counter(TABLE, name));
    open("120s");

    let approved = TcpFrame {
        from: (WORKER_MAC, WORKER_IP, 40000),
        to: (FIXTURE_MAC, FIXTURE_IP, 80),
        flags: ACK,
        fragment: 0,
    };
    wait_for_announcements(TABLE);
    // Control: the correct frame passes, so each one below is blocked for its difference.
    let before = suspicious();
    forge(&approved.bytes());
    assert_eq!(suspicious(), before);

    let with_vlan = {
        let bytes = approved.bytes();
        let tagged = [&[0, 5], &bytes[12..]].concat();
        ethernet(FIXTURE_MAC, WORKER_MAC, 0x8100, &tagged)
    };
    let false_mac = TcpFrame {
        from: ("02:6e:65:6f:00:99", WORKER_IP, 40000),
        ..approved
    };
    let false_address = TcpFrame {
        from: (WORKER_MAC, NEIGHBOUR_IP, 40000),
        ..approved
    };
    let as_the_fixture = TcpFrame {
        from: (FIXTURE_MAC, FIXTURE_IP, 40000),
        to: (NEIGHBOUR_MAC, NEIGHBOUR_IP, 80),
        flags: SYN,
        ..approved
    };
    let fragment = TcpFrame {
        fragment: MORE_FRAGMENTS,
        ..approved
    };
    for (what, frame, name) in [
        ("a VLAN tag", with_vlan, "worker"),
        ("a false MAC", false_mac.bytes(), "unknown"),
        ("a false address", false_address.bytes(), "worker"),
        ("the fixture's identity", as_the_fixture.bytes(), "fixture"),
        ("a fragment", fragment.bytes(), "fragment"),
    ] {
        let counted = counter(TABLE, name);
        forge(&frame);
        if name == "fragment" && Path::new("/proc/sys/net/bridge").exists() {
            // The kernel keeps a lone fragment, to put the packet together, before the fence.
            println!("a fragment: not checked, because br_netfilter is loaded");
            continue;
        }
        assert!(counter(TABLE, name) > counted, "{what}");
    }
    assert_approved_path_works();
}

/// The kernel ends the connection, so nothing depends on the process that opened it.
#[test]
#[ignore = "needs the installed host setup and Docker"]
fn entry_expires_with_its_creator_killed() {
    const LIFETIME: Duration = Duration::from_secs(6);
    let _host = Host::start();
    let _fixture = Running::serve("fixture", FIXTURE);
    let started = Instant::now();
    let script = format!("{} && echo added && exec sleep 1000", open_command("6s"));
    let mut creator = Command::new("sh")
        .args(["-c", &script])
        .stdout(Stdio::piped())
        .spawn()
        .map(Probe)
        .expect("sh is installed");
    let mut line = String::new();
    BufReader::new(creator.0.stdout.take().expect("stdout is piped"))
        .read_line(&mut line)
        .expect("the creator prints text");
    assert_eq!(line.trim(), "added");

    let mut worker = Running::start("worker", WORKER, &["/net-probe", "hold", APPROVED], "open");
    drop(creator);
    let status = worker.client.wait().expect("docker ends");
    let elapsed = started.elapsed();
    assert_eq!(
        status.code(),
        Some(3),
        "the connection ends without an answer"
    );
    // The probe itself would stop only after 20 seconds. Docker needs time to clean up.
    assert!(elapsed > LIFETIME - Duration::from_secs(1), "{elapsed:?}");
    assert!(elapsed < LIFETIME + Duration::from_secs(4), "{elapsed:?}");
    assert_eq!(connect(APPROVED), Result::NoAnswer);
}

/// Says something about a restart only in a run after `systemctl restart docker`.
#[test]
#[ignore = "needs the installed host setup and Docker"]
fn after_docker_restarts_the_fence_decides() {
    let _host = Host::start();
    let since = |unit| {
        property(unit, "ActiveEnterTimestampMonotonic")
            .parse::<u64>()
            .expect("systemd gives a time")
    };
    assert!(
        since("docker.service") > since("neoraptor-fence.service"),
        "Docker started after the fence"
    );
    println!(
        "Docker runs since {}",
        property("docker.service", "ActiveEnterTimestamp")
    );
    let _fixture = Running::serve("fixture", FIXTURE);
    assert_eq!(connect(APPROVED), Result::NoAnswer);
    assert_approved_path_works();
    close();
    assert_eq!(connect(APPROVED), Result::NoAnswer);
}
