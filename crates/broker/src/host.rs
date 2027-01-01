//! Whether this machine is the supported host (docs/m1-protocol.md#broker-process).
//!
//! Reading the machine and judging what was read are separate, so the judgement is tested
//! without a machine.

use crate::report::brief;
use bollard::models::{SystemInfo, SystemInfoCgroupVersionEnum as Cgroup};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::time::timeout;

const FENCE: &str = include_str!("../../../deploy/host/fence.expected");
const INPUT_FIREWALL: &str = include_str!("../../../deploy/host/input.expected");
/// What the operator confirms, with the settings in place of [`INCLUDE`].
const INPUT_RULES: &str = include_str!("../../../deploy/host/input.nft");
const INCLUDE: &str = "include \"/etc/neoraptor/settings.nft\"\n";
/// The settings that the operator confirmed, and that the service loads.
const CONFIRMED: &str = "/etc/neoraptor/input.confirmed.nft";

const NFT: &str = "/usr/sbin/nft";
const SYSTEMCTL: &str = "/usr/bin/systemctl";
const DPKG_QUERY: &str = "/usr/bin/dpkg-query";

const COMMAND_LIMIT: Duration = Duration::from_secs(5);
/// For a file, and for each output of a command.
const LONGEST_TEXT: u64 = 64 * 1024;

/// One thing that the host must have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPart {
    System,
    Architecture,
    Kernel,
    Cgroup,
    Systemd,
    DockerVersion,
    DockerPackage,
    DockerFirewall,
    DockerSeccomp,
    DockerRootful,
    DockerLiveRestore,
    NftablesPackage,
    NftablesService,
    Fence,
    InputFirewall,
    InputFirewallService,
}

/// Why the host is not accepted, with what was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostProblem {
    /// It could not be read, which counts as wrong.
    Unreadable(HostPart, String),
    Unsupported(HostPart, String),
}

impl fmt::Display for HostProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(part, detail) => write!(f, "{part}: cannot be read: {detail}"),
            Self::Unsupported(part, detail) => write!(f, "{part}: not supported: {detail}"),
        }
    }
}

impl fmt::Display for HostPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::System => "operating system",
            Self::Architecture => "architecture",
            Self::Kernel => "kernel",
            Self::Cgroup => "cgroup version",
            Self::Systemd => "systemd",
            Self::DockerVersion => "Docker version",
            Self::DockerPackage => "Docker package",
            Self::DockerFirewall => "Docker firewall backend",
            Self::DockerSeccomp => "Docker seccomp profile",
            Self::DockerRootful => "Docker mode",
            Self::DockerLiveRestore => "Docker live restore",
            Self::NftablesPackage => "nftables package",
            Self::NftablesService => "nftables.service",
            Self::Fence => "fence",
            Self::InputFirewall => "input firewall",
            Self::InputFirewallService => "neoraptor-input.service",
        })
    }
}

#[derive(Debug)]
pub enum HostIdentityError {
    Unreadable(std::io::Error),
    /// Not 32 lowercase hexadecimal digits, or all zeros.
    Invalid,
}

impl fmt::Display for HostIdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(error) => write!(f, "the machine ID cannot be read: {error}"),
            Self::Invalid => f.write_str("the machine ID is not valid"),
        }
    }
}

impl std::error::Error for HostIdentityError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unreadable(error) => Some(error),
            Self::Invalid => None,
        }
    }
}

/// Reads a machine ID file, normally `/etc/machine-id`.
pub fn read_host_identity(path: &Path) -> Result<String, HostIdentityError> {
    let mut text = String::new();
    File::open(path)
        .and_then(|file| file.take(LONGEST_TEXT).read_to_string(&mut text))
        .map_err(HostIdentityError::Unreadable)?;
    let identity = text.strip_suffix('\n').unwrap_or(&text);
    let is_hexadecimal = identity
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    let is_zero = identity.bytes().all(|byte| byte == b'0');
    if identity.len() == 32 && is_hexadecimal && !is_zero {
        Ok(identity.to_owned())
    } else {
        Err(HostIdentityError::Invalid)
    }
}

/// What was read, or why it could not be.
type Reading = Result<String, String>;

/// What the judgement needs to know about the machine.
struct Facts {
    docker: SystemInfo,
    os_release: Reading,
    kernel: Reading,
    /// Whether systemd runs the machine, and not only a container.
    systemd: bool,
    docker_maintainer: Reading,
    nftables_maintainer: Reading,
    nftables_service: Reading,
    input_service: Reading,
    fence: Reading,
    input_firewall: Reading,
    /// The file [`CONFIRMED`].
    confirmed: Reading,
}

impl Facts {
    async fn read(docker: SystemInfo) -> Self {
        Self {
            docker,
            os_release: read_text("/etc/os-release"),
            kernel: read_text("/proc/sys/kernel/osrelease"),
            systemd: Path::new("/run/systemd/system").is_dir()
                && !Path::new("/run/systemd/container").exists(),
            docker_maintainer: maintainer("docker-ce").await,
            nftables_maintainer: maintainer("nftables").await,
            nftables_service: unit_state("nftables.service").await,
            input_service: unit_state("neoraptor-input.service").await,
            fence: closed_fence().await,
            input_firewall: table("inet", "neoraptor_host").await,
            confirmed: read_text(CONFIRMED),
        }
    }
}

/// An entry that a crashed broker left would keep a connection open until its timeout. No
/// other broker can own it, because this one holds the host lock.
async fn closed_fence() -> Reading {
    output_of(NFT, &["flush", "set", "bridge", "neoraptor_fence", "open"]).await?;
    table("bridge", "neoraptor_fence").await
}

async fn table(family: &str, name: &str) -> Reading {
    output_of(NFT, &["--stateless", "list", "table", family, name]).await
}

async fn maintainer(package: &str) -> Reading {
    // A removed package keeps its maintainer until it is purged.
    let format = "--showformat=${db:Status-Status}\n${Maintainer}\n";
    let args = ["--show", format, package];
    output_of(DPKG_QUERY, &args).await
}

async fn unit_state(unit: &str) -> Reading {
    let args = ["show", "--property=ActiveState,UnitFileState", unit];
    output_of(SYSTEMCTL, &args).await
}

/// Reads a small local file, or one of the kernel's. Neither makes the caller wait.
fn read_text(path: &str) -> Reading {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(LONGEST_TEXT + 1).read_to_end(&mut bytes))
        .map_err(|error| brief(&format!("{path}: {error}")))?;
    complete_text(bytes).map_err(|problem| format!("{path}: {problem}"))
}

/// What a successful command prints. The command never outlives this call, so a late one
/// cannot change the host.
async fn output_of(program: &str, args: &[&str]) -> Reading {
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| brief(&format!("{program}: {error}")))?;
    let output = match timeout(COMMAND_LIMIT, finish(&mut child)).await {
        Ok(output) => output,
        Err(_) => Err("did not end in time".to_owned()),
    };
    if output.is_err() {
        // Does nothing if the command ended. Bounded, because the kernel can delay the end.
        let _ = timeout(COMMAND_LIMIT, child.kill()).await;
    }
    output.map_err(|problem| brief(&format!("{program}: {problem}")))
}

async fn finish(child: &mut Child) -> Reading {
    let output = bounded(child.stdout.take()).await?;
    let errors = bounded(child.stderr.take()).await?;
    let status = child.wait().await.map_err(|error| error.to_string())?;
    if status.success() {
        Ok(output)
    } else {
        Err(format!("{status}: {errors}"))
    }
}

async fn bounded(stream: Option<impl AsyncRead + Unpin>) -> Reading {
    let mut bytes = Vec::new();
    if let Some(stream) = stream {
        stream
            .take(LONGEST_TEXT + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| error.to_string())?;
    }
    complete_text(bytes)
}

fn complete_text(bytes: Vec<u8>) -> Reading {
    if bytes.len() as u64 > LONGEST_TEXT {
        return Err("the text is too long".to_owned());
    }
    String::from_utf8(bytes).map_err(|_| "not valid text".to_owned())
}

/// Closes the fence, then returns everything that is wrong with this host.
pub(crate) async fn check(docker: SystemInfo) -> Vec<HostProblem> {
    problems(&Facts::read(docker).await)
}

/// Everything that differs from the supported host, in the order of [`HostPart`].
fn problems(facts: &Facts) -> Vec<HostProblem> {
    use HostPart as P;
    let docker = &facts.docker;
    let firewall = docker.firewall_backend.as_ref();
    let options = reported(docker.security_options.as_ref().map(|all| all.join("\n")));
    [
        judge(P::System, &facts.os_release, |text| {
            has_line(text, "ID=debian") && has_line(text, "VERSION_ID=\"13\"")
        }),
        judge(
            P::Architecture,
            &reported(docker.architecture.as_ref()),
            |text| text == "x86_64" && std::env::consts::ARCH == "x86_64",
        ),
        kernel_problem(&facts.kernel, docker.kernel_version.as_deref()),
        judge(
            P::Cgroup,
            &reported(docker.cgroup_version.as_ref()),
            |text| text == Cgroup::_2.to_string(),
        ),
        (!facts.systemd).then(|| {
            HostProblem::Unsupported(P::Systemd, "it does not run this machine".to_owned())
        }),
        judge(
            P::DockerVersion,
            &reported(docker.server_version.as_ref()),
            |text| text.starts_with("29."),
        ),
        judge(P::DockerPackage, &facts.docker_maintainer, |text| {
            has_line(text, "installed") && text.contains("docker.com")
        }),
        judge(
            P::DockerFirewall,
            &reported(firewall.and_then(|firewall| firewall.driver.as_ref())),
            |text| text == "iptables",
        ),
        judge(P::DockerSeccomp, &options, |text| {
            has_line(text, "name=seccomp,profile=builtin")
        }),
        judge(P::DockerRootful, &options, |text| {
            !has_line(text, "name=rootless")
        }),
        judge(
            P::DockerLiveRestore,
            &reported(docker.live_restore_enabled),
            |text| text == "false",
        ),
        judge(P::NftablesPackage, &facts.nftables_maintainer, |text| {
            has_line(text, "installed") && text.contains("debian.org")
        }),
        // It would replace every rule on the host, also Docker's.
        judge(P::NftablesService, &facts.nftables_service, |text| {
            has_line(text, "ActiveState=inactive")
                && (has_line(text, "UnitFileState=disabled")
                    || has_line(text, "UnitFileState=masked"))
        }),
        table_problem(P::Fence, &facts.fence, FENCE),
        input_firewall_problem(facts),
        judge(P::InputFirewallService, &facts.input_service, |text| {
            has_line(text, "UnitFileState=enabled")
        }),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn judge(
    part: HostPart,
    reading: &Reading,
    is_supported: impl FnOnce(&str) -> bool,
) -> Option<HostProblem> {
    match reading {
        Err(detail) => Some(HostProblem::Unreadable(part, detail.clone())),
        Ok(text) if is_supported(text) => None,
        Ok(text) => Some(HostProblem::Unsupported(part, brief(text))),
    }
}

/// A value that Docker may leave out.
fn reported(value: Option<impl ToString>) -> Reading {
    value
        .map(|value| value.to_string())
        .ok_or_else(|| "Docker does not report it".to_owned())
}

fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|found| found == line)
}

/// Another kernel means that this Docker runs on another machine.
fn kernel_problem(ours: &Reading, dockers: Option<&str>) -> Option<HostProblem> {
    let dockers = match reported(dockers) {
        Ok(version) => version,
        Err(detail) => return Some(HostProblem::Unreadable(HostPart::Kernel, detail)),
    };
    judge(HostPart::Kernel, ours, |text| text.trim_end() == dockers)
}

fn table_problem(part: HostPart, reading: &Reading, expected: &str) -> Option<HostProblem> {
    match reading {
        Err(detail) => Some(HostProblem::Unreadable(part, detail.clone())),
        Ok(found) => {
            difference(found, expected).map(|detail| HostProblem::Unsupported(part, detail))
        }
    }
}

/// The first line that differs.
fn difference(found: &str, expected: &str) -> Option<String> {
    let mut expected = expected.trim_end().lines();
    for line in found.trim_end().lines() {
        if expected.next() != Some(line) {
            return Some(format!("unexpected: {}", brief(line)));
        }
    }
    expected
        .next()
        .map(|line| format!("missing: {}", brief(line)))
}

fn input_firewall_problem(facts: &Facts) -> Option<HostProblem> {
    let part = HostPart::InputFirewall;
    let confirmed = match &facts.confirmed {
        Ok(text) => text,
        Err(detail) => return Some(HostProblem::Unreadable(part, detail.clone())),
    };
    let Some((address, interface)) = operator(confirmed) else {
        let detail = format!("{CONFIRMED}: the operator's address or interface is not valid");
        return Some(HostProblem::Unreadable(part, detail));
    };
    // Otherwise the loaded rules are only on trial, and these ones come back.
    let settings =
        format!("define operator_ip = {address}\ndefine operator_interface = \"{interface}\"\n");
    if let Some(detail) = difference(confirmed, &INPUT_RULES.replace(INCLUDE, &settings)) {
        let detail = format!("{CONFIRMED}: {detail}");
        return Some(HostProblem::Unsupported(part, detail));
    }
    let expected = INPUT_FIREWALL
        .replace("OPERATOR_IP", &address.to_string())
        .replace("OPERATOR_INTERFACE", interface);
    table_problem(part, &facts.input_firewall, &expected)
}

/// The address and the interface that may open SSH connections.
fn operator(confirmed: &str) -> Option<(Ipv4Addr, &str)> {
    let address = only_value(confirmed, "define operator_ip = ")?;
    let interface = only_value(confirmed, "define operator_interface = ")?
        .strip_prefix('"')?
        .strip_suffix('"')?;
    // 15 is the longest name that the kernel gives.
    let is_name = (1..=15).contains(&interface.len())
        && interface
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte));
    is_name.then_some((address.parse().ok()?, interface))
}

/// What follows `start`, if exactly one line starts with it.
fn only_value<'a>(text: &'a str, start: &str) -> Option<&'a str> {
    let mut values = text.lines().filter_map(|line| line.strip_prefix(start));
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::FirewallInfo;
    use std::time::Instant;

    const OPERATOR: &str =
        "define operator_ip = 192.0.2.7\ndefine operator_interface = \"ens33\"\n";

    fn supported() -> Facts {
        Facts {
            docker: SystemInfo {
                architecture: Some("x86_64".to_owned()),
                kernel_version: Some("6.12.1-amd64".to_owned()),
                cgroup_version: Some(Cgroup::_2),
                server_version: Some("29.1.0".to_owned()),
                firewall_backend: firewall("iptables"),
                security_options: options(&["name=apparmor", "name=seccomp,profile=builtin"]),
                live_restore_enabled: Some(false),
                ..SystemInfo::default()
            },
            os_release: Ok("NAME=\"Debian\"\nVERSION_ID=\"13\"\nID=debian\n".to_owned()),
            kernel: Ok("6.12.1-amd64\n".to_owned()),
            systemd: true,
            docker_maintainer: Ok("installed\nDocker <support@docker.com>\n".to_owned()),
            nftables_maintainer: Ok("installed\nTeam <team@lists.alioth.debian.org>\n".to_owned()),
            nftables_service: Ok("ActiveState=inactive\nUnitFileState=disabled\n".to_owned()),
            input_service: Ok("UnitFileState=enabled\nActiveState=active\n".to_owned()),
            fence: Ok(FENCE.to_owned()),
            input_firewall: Ok(INPUT_FIREWALL
                .replace("OPERATOR_IP", "192.0.2.7")
                .replace("OPERATOR_INTERFACE", "ens33")),
            confirmed: Ok(INPUT_RULES.replace(INCLUDE, OPERATOR)),
        }
    }

    fn firewall(driver: &str) -> Option<FirewallInfo> {
        Some(FirewallInfo {
            driver: Some(driver.to_owned()),
            ..FirewallInfo::default()
        })
    }

    fn options(options: &[&str]) -> Option<Vec<String>> {
        Some(options.iter().map(|option| (*option).to_owned()).collect())
    }

    /// The problems of the supported host after one change: the part, and whether it could
    /// be read.
    fn after(change: impl FnOnce(&mut Facts)) -> Vec<(HostPart, bool)> {
        let mut facts = supported();
        change(&mut facts);
        problems(&facts)
            .into_iter()
            .map(|problem| match problem {
                HostProblem::Unreadable(part, _) => (part, false),
                HostProblem::Unsupported(part, _) => (part, true),
            })
            .collect()
    }

    #[test]
    fn a_supported_host_has_no_problems() {
        assert_eq!(problems(&supported()), []);
        let masked = after(|facts| {
            facts.nftables_service = Ok("ActiveState=inactive\nUnitFileState=masked\n".into());
        });
        assert_eq!(masked, []);
    }

    #[test]
    fn each_unsupported_value_is_reported() {
        use HostPart as P;
        type Change = fn(&mut Facts);
        let cases: [(HostPart, Change); 26] = [
            (P::System, |f| {
                f.os_release = Ok("ID=ubuntu\nVERSION_ID=\"13\"\n".into())
            }),
            (P::System, |f| {
                f.os_release = Ok("ID=debian\nVERSION_ID=\"12\"\n".into())
            }),
            (P::Architecture, |f| {
                f.docker.architecture = Some("aarch64".into())
            }),
            (P::Kernel, |f| {
                f.docker.kernel_version = Some("6.6.0-microsoft".into())
            }),
            (P::Cgroup, |f| f.docker.cgroup_version = Some(Cgroup::_1)),
            (P::Systemd, |f| f.systemd = false),
            (P::DockerVersion, |f| {
                f.docker.server_version = Some("28.5.1".into())
            }),
            (P::DockerVersion, |f| {
                f.docker.server_version = Some("290.1.0".into())
            }),
            (P::DockerPackage, |f| {
                f.docker_maintainer = Ok("installed\nA <a@debian.org>\n".into())
            }),
            // Removed, but not purged.
            (P::DockerPackage, |f| {
                f.docker_maintainer = Ok("config-files\nDocker <support@docker.com>\n".into())
            }),
            (P::NftablesPackage, |f| {
                f.nftables_maintainer = Ok("config-files\nA <a@debian.org>\n".into())
            }),
            (P::DockerFirewall, |f| {
                f.docker.firewall_backend = firewall("nftables")
            }),
            (P::DockerSeccomp, |f| {
                f.docker.security_options = options(&["name=seccomp,profile=unconfined"]);
            }),
            (P::DockerSeccomp, |f| {
                f.docker.security_options = options(&[])
            }),
            (P::DockerRootful, |f| {
                f.docker.security_options =
                    options(&["name=seccomp,profile=builtin", "name=rootless"]);
            }),
            (P::DockerLiveRestore, |f| {
                f.docker.live_restore_enabled = Some(true)
            }),
            (P::NftablesPackage, |f| {
                f.nftables_maintainer = Ok("installed\nA <a@example.org>\n".into())
            }),
            (P::NftablesService, |f| {
                f.nftables_service = Ok("ActiveState=active\nUnitFileState=disabled\n".into());
            }),
            (P::NftablesService, |f| {
                f.nftables_service = Ok("ActiveState=inactive\nUnitFileState=enabled\n".into());
            }),
            (P::InputFirewallService, |f| {
                f.input_service = Ok("ActiveState=active\nUnitFileState=disabled\n".into());
            }),
            (P::Fence, |f| f.fence = Ok(String::new())),
            (P::Fence, |f| {
                f.fence = Ok(format!("{FENCE}table bridge other {{\n}}\n"))
            }),
            (P::Fence, |f| {
                f.fence = Ok(FENCE.replace("policy accept", "policy drop"))
            }),
            (P::InputFirewall, |f| {
                f.input_firewall = Ok(INPUT_FIREWALL.to_owned())
            }),
            (P::InputFirewall, |f| f.input_firewall = Ok(String::new())),
            // The loaded rules are only on trial: other ones were confirmed.
            (P::InputFirewall, |f| {
                let confirmed = INPUT_RULES.replace(INCLUDE, OPERATOR);
                f.confirmed = Ok(confirmed.replace("policy drop", "policy accept"));
            }),
        ];
        for (index, (part, change)) in cases.into_iter().enumerate() {
            assert_eq!(after(change), [(part, true)], "case {index}");
        }
    }

    #[test]
    fn every_problem_is_reported() {
        let found = after(|facts| {
            facts.systemd = false;
            facts.docker.live_restore_enabled = Some(true);
        });
        assert_eq!(
            found,
            [
                (HostPart::Systemd, true),
                (HostPart::DockerLiveRestore, true)
            ]
        );
    }

    #[test]
    fn an_unreadable_value_is_a_problem() {
        use HostPart as P;
        let failed = || Err("failed".to_owned());
        let found = after(|facts| {
            facts.docker = SystemInfo::default();
            facts.os_release = failed();
            facts.docker_maintainer = failed();
            facts.nftables_maintainer = failed();
            facts.nftables_service = failed();
            facts.input_service = failed();
            facts.fence = failed();
            facts.input_firewall = failed();
        });
        let expected = [
            P::System,
            P::Architecture,
            P::Kernel,
            P::Cgroup,
            P::DockerVersion,
            P::DockerPackage,
            P::DockerFirewall,
            P::DockerSeccomp,
            P::DockerRootful,
            P::DockerLiveRestore,
            P::NftablesPackage,
            P::NftablesService,
            P::Fence,
            P::InputFirewall,
            P::InputFirewallService,
        ];
        assert_eq!(found, expected.map(|part| (part, false)));
        assert_eq!(after(|f| f.kernel = failed()), [(P::Kernel, false)]);
        assert_eq!(
            after(|f| f.confirmed = failed()),
            [(P::InputFirewall, false)]
        );
    }

    #[test]
    fn a_changed_fence_rule_is_reported() {
        let mut facts = supported();
        let rule = "10.213.77.3 arp daddr ip 10.213.77.2 accept";
        facts.fence = Ok(FENCE.replace(rule, "changed"));
        let found = problems(&facts);
        let [HostProblem::Unsupported(HostPart::Fence, detail)] = found.as_slice() else {
            panic!("{found:?}");
        };
        assert!(detail.contains("changed"), "{detail}");
    }

    #[test]
    fn an_open_entry_is_reported() {
        let open = "flags timeout\n\t\telements = { 02:6e:65:6f:00:03 . 10.213.77.3 . \
                    10.213.77.2 . 80 timeout 60s }";
        let found = after(|facts| facts.fence = Ok(FENCE.replace("flags timeout", open)));
        assert_eq!(found, [(HostPart::Fence, true)]);
    }

    #[test]
    fn another_operator_address_is_reported() {
        for (from, to) in [("192.0.2.7", "192.0.2.8"), ("ens33", "ens34")] {
            let found = after(|facts| {
                facts.input_firewall = facts
                    .input_firewall
                    .clone()
                    .map(|text| text.replace(from, to));
            });
            assert_eq!(found, [(HostPart::InputFirewall, true)], "{to}");
        }
    }

    #[test]
    fn settings_with_an_invalid_address_or_interface_are_refused() {
        for (from, to) in [
            ("192.0.2.7", "0.0.0.0/0"),
            ("192.0.2.7", "{ 192.0.2.7, 192.0.2.8 }"),
            ("ens33", ""),
            ("ens33", "ens*"),
            ("ens33", "a-name-too-long-"),
            ("ens33", "x\" accept #"),
            ("define operator_ip", "define other"),
            ("define operator_interface", "define other"),
        ] {
            let found = after(|facts| facts.confirmed = Ok(OPERATOR.replace(from, to)));
            assert_eq!(found, [(HostPart::InputFirewall, false)], "{to}");
        }
        // Which of the two is loaded is not known here.
        let found = after(|facts| facts.confirmed = Ok(OPERATOR.repeat(2)));
        assert_eq!(found, [(HostPart::InputFirewall, false)]);
    }

    #[tokio::test]
    async fn a_command_that_does_not_end_is_stopped() {
        let started = Instant::now();
        let reading = output_of("/usr/bin/sleep", &["60"]).await;
        assert!(reading.is_err_and(|detail| detail.contains("in time")));
        assert!(started.elapsed() < COMMAND_LIMIT * 2);
    }

    #[tokio::test]
    async fn a_command_with_too_much_output_is_refused() {
        let reading = output_of("/usr/bin/yes", &[]).await;
        assert!(reading.is_err_and(|detail| detail.contains("too long")));
    }

    #[tokio::test]
    async fn a_failed_command_gives_its_own_message() {
        let reading = output_of("/usr/bin/cat", &["/neoraptor-does-not-exist"]).await;
        assert!(reading.is_err_and(|detail| detail.contains("neoraptor-does-not-exist")));
    }
}
