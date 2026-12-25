//! Validated values of the deployment's configuration.

use std::fmt;
use std::net::Ipv4Addr;

/// Longest firewall profile name, in bytes.
pub const MAX_FIREWALL_PROFILE_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigError {
    /// M1 has no public targets, so a fixture must have a private address.
    EndpointNotPrivate,
    EndpointPortZero,
    /// Not `sha256:` and 64 lowercase hexadecimal digits.
    InvalidImageDigest,
    /// Not 1 to 64 lowercase letters, digits, and inner hyphens.
    InvalidFirewallProfile,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::EndpointNotPrivate => "fixture endpoint must be a private IPv4 address",
            Self::EndpointPortZero => "fixture endpoint port must not be zero",
            Self::InvalidImageDigest => {
                "image must be pinned as sha256: and 64 lowercase hexadecimal digits"
            }
            Self::InvalidFirewallProfile => {
                "firewall profile must be 1 to 64 lowercase letters, digits, and inner hyphens"
            }
        })
    }
}

impl std::error::Error for ConfigError {}

/// Where a fixture listens: an address in 10.0.0.0/8, 172.16.0.0/12, or
/// 192.168.0.0/16.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FixtureEndpoint {
    address: Ipv4Addr,
    port: u16,
}

impl FixtureEndpoint {
    pub const fn try_new(address: Ipv4Addr, port: u16) -> Result<Self, ConfigError> {
        if !address.is_private() {
            return Err(ConfigError::EndpointNotPrivate);
        }
        if port == 0 {
            return Err(ConfigError::EndpointPortZero);
        }
        Ok(Self { address, port })
    }

    pub const fn address(&self) -> Ipv4Addr {
        self.address
    }

    pub const fn port(&self) -> u16 {
        self.port
    }
}

/// An image pinned by content, never by a tag that can move.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImageDigest(String);

impl ImageDigest {
    pub fn try_new(value: impl Into<String>) -> Result<Self, ConfigError> {
        let value = value.into();
        let valid = value.strip_prefix("sha256:").is_some_and(|hex| {
            hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        });
        if valid {
            Ok(Self(value))
        } else {
            Err(ConfigError::InvalidImageDigest)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The name of a firewall policy that the broker knows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirewallProfile(String);

impl FirewallProfile {
    pub fn try_new(value: impl Into<String>) -> Result<Self, ConfigError> {
        let value = value.into();
        let valid = (1..=MAX_FIREWALL_PROFILE_BYTES).contains(&value.len())
            && value
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
            && !value.starts_with('-')
            && !value.ends_with('-');
        if valid {
            Ok(Self(value))
        } else {
            Err(ConfigError::InvalidFirewallProfile)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_endpoint_is_private_at_every_range_boundary() {
        for (address, private) in [
            ([10, 0, 0, 0], true),
            ([10, 255, 255, 255], true),
            ([11, 0, 0, 0], false),
            ([172, 15, 255, 255], false),
            ([172, 16, 0, 0], true),
            ([172, 31, 255, 255], true),
            ([172, 32, 0, 0], false),
            ([192, 168, 0, 0], true),
            ([192, 169, 0, 0], false),
            ([127, 0, 0, 1], false),
            ([169, 254, 169, 254], false),
            ([8, 8, 8, 8], false),
        ] {
            let result = FixtureEndpoint::try_new(address.into(), 80);
            let expected = if private {
                Ok(())
            } else {
                Err(ConfigError::EndpointNotPrivate)
            };
            assert_eq!(result.map(|_| ()), expected, "{address:?}");
        }
        assert_eq!(
            FixtureEndpoint::try_new([10, 0, 0, 1].into(), 0),
            Err(ConfigError::EndpointPortZero)
        );
    }

    #[test]
    fn an_image_is_pinned_by_a_whole_lowercase_digest() {
        let hex = "0123456789abcdef".repeat(4);
        assert!(ImageDigest::try_new(format!("sha256:{hex}")).is_ok());
        for invalid in [
            String::new(),
            hex.clone(),
            "worker:latest".into(),
            format!("sha512:{hex}"),
            format!("sha256:{}", hex.to_uppercase()),
            format!("sha256:{}", &hex[1..]),
            format!("sha256:{hex}0"),
            format!("sha256:{hex}\n"),
        ] {
            assert_eq!(
                ImageDigest::try_new(invalid.as_str()),
                Err(ConfigError::InvalidImageDigest),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn a_firewall_profile_is_a_short_plain_name() {
        let longest = "a".repeat(MAX_FIREWALL_PROFILE_BYTES);
        for valid in ["a", "default", "fixture-only-2", &longest] {
            assert!(FirewallProfile::try_new(valid).is_ok(), "{valid:?}");
        }
        let too_long = format!("{longest}a");
        for invalid in ["", "-a", "a-", "A", "a b", "a_b", "é", "a\n", &too_long] {
            assert_eq!(
                FirewallProfile::try_new(invalid),
                Err(ConfigError::InvalidFirewallProfile),
                "{invalid:?}"
            );
        }
    }
}
