//! The Docker network that only the worker and the fixture share
//! (docs/m1-protocol.md#broker-process).

use crate::docker::{Engine, EngineError};
use bollard::models::{EndpointResource, NetworkInspect};
use neoraptor::config::ImageDigest;
use std::fmt;
use std::net::Ipv4Addr;

// Fixed, because `deploy/host` contains them: the fence allows no others.
pub(crate) const NETWORK: &str = "neoraptor-exec";
pub(crate) const WORKER_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 213, 77, 3);
pub(crate) const WORKER_MAC: &str = "02:6e:65:6f:00:03";
pub(crate) const FIXTURE_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 213, 77, 2);
const FIXTURE_MAC: &str = "02:6e:65:6f:00:02";
const SUBNET: &str = "10.213.77.0/29";
/// Docker may add options of its own, which are not compared.
const OPTIONS: [(&str, &str); 2] = [
    ("com.docker.network.bridge.name", "neo-exec0"),
    ("com.docker.network.bridge.gateway_mode_ipv4", "isolated"),
];

/// Why the network or the fixture is not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkProblem {
    /// It is missing, or one setting differs.
    Settings(String),
    FixtureMissing,
    /// Another container than the fixture is attached.
    OtherContainer,
    /// The configured address, or the one of the attached container, is not the fixture's.
    FixtureAddress,
    /// The fixture does not run the approved image.
    FixtureImage,
    /// It could not be read, which counts as wrong.
    Unreadable(String),
}

impl fmt::Display for NetworkProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Settings(detail) => write!(f, "the execution network is wrong: {detail}"),
            Self::FixtureMissing => f.write_str("the fixture is not on the execution network"),
            Self::OtherContainer => {
                f.write_str("another container than the fixture is on the execution network")
            }
            Self::FixtureAddress => f.write_str("the fixture's address is not the fixed one"),
            Self::FixtureImage => f.write_str("the fixture does not run the approved image"),
            Self::Unreadable(detail) => {
                write!(f, "the execution network cannot be read: {detail}")
            }
        }
    }
}

/// Checks the network, and that only the approved fixture is attached to it.
pub(crate) async fn check(
    engine: &Engine,
    endpoint: Ipv4Addr,
    image: &ImageDigest,
) -> Result<(), NetworkProblem> {
    let unreadable = |error: EngineError| NetworkProblem::Unreadable(error.to_string());
    let network = engine
        .network(NETWORK)
        .await
        .map_err(unreadable)?
        .ok_or_else(|| NetworkProblem::Settings("it does not exist".to_owned()))?;
    let fixture = fixture(&network, endpoint)?;
    let found = engine.inspect(fixture).await.map_err(unreadable)?;
    let found = found.ok_or(NetworkProblem::FixtureMissing)?;
    check_image(found.image.as_deref(), image)
}

/// The ID of the only attached container, if the network is as required.
fn fixture(network: &NetworkInspect, endpoint: Ipv4Addr) -> Result<&str, NetworkProblem> {
    if let Some(setting) = wrong_setting(network) {
        return Err(NetworkProblem::Settings(setting.to_owned()));
    }
    let mut containers = network.containers.iter().flatten();
    let (id, container) = containers.next().ok_or(NetworkProblem::FixtureMissing)?;
    if containers.next().is_some() {
        return Err(NetworkProblem::OtherContainer);
    }
    if endpoint != FIXTURE_ADDRESS || !is_fixture(container) {
        return Err(NetworkProblem::FixtureAddress);
    }
    Ok(id)
}

/// The first setting that is not as required. One that Docker leaves out is wrong.
fn wrong_setting(network: &NetworkInspect) -> Option<&'static str> {
    let subnets = network
        .ipam
        .as_ref()
        .and_then(|ipam| ipam.config.as_deref());
    let has_subnet = matches!(subnets, Some([only]) if only.subnet.as_deref() == Some(SUBNET));
    let option = |name| network.options.as_ref()?.get(name).map(String::as_str);
    [
        ("name", network.name.as_deref() == Some(NETWORK)),
        ("scope", network.scope.as_deref() == Some("local")),
        ("driver", network.driver.as_deref() == Some("bridge")),
        ("IPv6", network.enable_ipv6 == Some(false)),
        ("internal", network.internal == Some(true)),
        ("attachable", network.attachable == Some(false)),
        ("ingress", network.ingress == Some(false)),
        ("config only", network.config_only == Some(false)),
        ("subnet", has_subnet),
        (
            "options",
            OPTIONS
                .iter()
                .all(|(name, value)| option(*name) == Some(*value)),
        ),
    ]
    .into_iter()
    .find_map(|(setting, is_right)| (!is_right).then_some(setting))
}

fn is_fixture(container: &EndpointResource) -> bool {
    let address = container.ipv4_address.as_deref().unwrap_or_default();
    // Docker writes the length of the subnet after the address.
    let address = address.split_once('/').map(|(address, _)| address);
    address == Some(FIXTURE_ADDRESS.to_string().as_str())
        && container.mac_address.as_deref() == Some(FIXTURE_MAC)
}

fn check_image(found: Option<&str>, approved: &ImageDigest) -> Result<(), NetworkProblem> {
    if found == Some(approved.as_str()) {
        Ok(())
    } else {
        Err(NetworkProblem::FixtureImage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::{Ipam, IpamConfig};
    use std::collections::HashMap;

    fn attached(address: &str, mac: &str) -> EndpointResource {
        EndpointResource {
            ipv4_address: Some(address.to_owned()),
            mac_address: Some(mac.to_owned()),
            ..EndpointResource::default()
        }
    }

    fn supported() -> NetworkInspect {
        let options = OPTIONS.map(|(name, value)| (name.to_owned(), value.to_owned()));
        let container = attached("10.213.77.2/29", FIXTURE_MAC);
        NetworkInspect {
            name: Some(NETWORK.to_owned()),
            scope: Some("local".to_owned()),
            driver: Some("bridge".to_owned()),
            enable_ipv6: Some(false),
            internal: Some(true),
            attachable: Some(false),
            ingress: Some(false),
            config_only: Some(false),
            ipam: Some(Ipam {
                config: Some(vec![subnet(SUBNET)]),
                ..Ipam::default()
            }),
            options: Some(HashMap::from(options)),
            containers: Some(HashMap::from([("fixture".to_owned(), container)])),
            ..NetworkInspect::default()
        }
    }

    fn subnet(subnet: &str) -> IpamConfig {
        IpamConfig {
            subnet: Some(subnet.to_owned()),
            ..IpamConfig::default()
        }
    }

    fn image(digit: char) -> ImageDigest {
        ImageDigest::try_new(format!("sha256:{}", digit.to_string().repeat(64))).expect("a digest")
    }

    fn after(change: impl FnOnce(&mut NetworkInspect)) -> NetworkProblem {
        let mut network = supported();
        change(&mut network);
        fixture(&network, FIXTURE_ADDRESS).expect_err("a problem")
    }

    #[test]
    fn each_wrong_network_setting_is_reported() {
        assert_eq!(fixture(&supported(), FIXTURE_ADDRESS), Ok("fixture"));
        let mut more = supported();
        if let Some(options) = &mut more.options {
            options.insert("added.by.docker".to_owned(), "1".to_owned());
        }
        assert_eq!(fixture(&more, FIXTURE_ADDRESS), Ok("fixture"));

        type Change = fn(&mut NetworkInspect);
        let settings: [Change; 14] = [
            |n| n.name = Some("other".into()),
            |n| n.scope = Some("swarm".into()),
            |n| n.driver = Some("macvlan".into()),
            |n| n.enable_ipv6 = Some(true),
            |n| n.enable_ipv6 = None,
            |n| n.internal = Some(false),
            |n| n.attachable = Some(true),
            |n| n.ingress = Some(true),
            |n| n.config_only = Some(true),
            |n| n.ipam = None,
            |n| n.ipam.as_mut().unwrap().config = Some(vec![subnet("10.213.0.0/16")]),
            |n| n.ipam.as_mut().unwrap().config = Some(vec![subnet(SUBNET), subnet(SUBNET)]),
            |n| drop(n.options.as_mut().unwrap().remove(OPTIONS[0].0)),
            |n| {
                let options = n.options.as_mut().unwrap();
                options.insert(OPTIONS[1].0.to_owned(), "nat".to_owned());
            },
        ];
        for (index, change) in settings.into_iter().enumerate() {
            let found = after(change);
            assert!(
                matches!(found, NetworkProblem::Settings(_)),
                "case {index}: {found:?}"
            );
        }
    }

    #[test]
    fn each_wrong_fixture_is_reported() {
        use NetworkProblem as P;
        let other = || attached("10.213.77.4/29", "02:6e:65:6f:00:04");
        let replaced = |by| after(move |n| n.containers = Some([("x".to_owned(), by)].into()));
        assert_eq!(after(|n| n.containers = None), P::FixtureMissing);
        assert_eq!(
            after(|n| n.containers = Some(HashMap::new())),
            P::FixtureMissing
        );
        assert_eq!(
            after(|n| {
                let containers = n.containers.as_mut().unwrap();
                containers.insert("second".to_owned(), other());
            }),
            P::OtherContainer
        );
        assert_eq!(
            replaced(attached("10.213.77.4/29", FIXTURE_MAC)),
            P::FixtureAddress
        );
        assert_eq!(
            replaced(attached("10.213.77.2/29", "02:6e:65:6f:00:04")),
            P::FixtureAddress
        );
        assert_eq!(
            fixture(&supported(), Ipv4Addr::new(10, 0, 0, 5)),
            Err(P::FixtureAddress)
        );

        let approved = image('a');
        assert_eq!(check_image(Some(approved.as_str()), &approved), Ok(()));
        let others = [Some(image('b').as_str().to_owned()), None];
        for found in others {
            let checked = check_image(found.as_deref(), &approved);
            assert_eq!(checked, Err(P::FixtureImage), "{found:?}");
        }
    }
}
