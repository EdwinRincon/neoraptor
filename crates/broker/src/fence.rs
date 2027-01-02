//! The firewall table that separates the worker from everything but the approved port
//! (docs/m1-protocol.md#broker-process).

use crate::command::{NFT, Reading, output_of, output_within};
use crate::network::{FIXTURE_ADDRESS, WORKER_ADDRESS, WORKER_MAC};
use crate::report::brief;
use std::fmt;
use std::time::Duration;

/// The whole table with no open entry.
pub(crate) const CLOSED: &str = include_str!("../../../deploy/host/fence.expected");

/// For one command during an attempt.
pub(crate) const COMMAND_LIMIT: Duration = Duration::from_millis(500);

const FLUSH: [&str; 5] = ["flush", "set", "bridge", "neoraptor_fence", "open"];
/// Without the counter values and the time that remains, which change by themselves.
const LIST_RULES: [&str; 5] = ["--stateless", "list", "table", "bridge", "neoraptor_fence"];
const LIST_COUNTERS: [&str; 4] = ["list", "table", "bridge", "neoraptor_fence"];
/// In [`CLOSED`], the line before the entries.
const BEFORE_ENTRIES: &str = "\t\tflags timeout\n";

/// The counters that are suspicious. The expected ones are not reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FenceCounter {
    ToHost,
    Fragment,
    Worker,
    Fixture,
    Unknown,
}

impl FenceCounter {
    const ALL: [Self; 5] = [
        Self::ToHost,
        Self::Fragment,
        Self::Worker,
        Self::Fixture,
        Self::Unknown,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::ToHost => "to_host",
            Self::Fragment => "fragment",
            Self::Worker => "worker",
            Self::Fixture => "fixture",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for FenceCounter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// How many packets a suspicious counter counted during an attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CounterRise {
    pub counter: FenceCounter,
    pub packets: u64,
}

/// The packets of each suspicious counter, in the order of [`FenceCounter::ALL`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counters([u64; FenceCounter::ALL.len()]);

/// Closes the fence at the broker's start, and returns the rules. An entry that a crashed
/// broker left would keep a connection open until its timeout. No other broker can own it,
/// because this one holds the host lock.
pub(crate) async fn closed() -> Reading {
    output_of(NFT, &FLUSH).await?;
    output_of(NFT, &LIST_RULES).await
}

/// Ends the worker's network access during an attempt. An error means that it may still
/// have some.
pub(crate) async fn close() -> Result<(), String> {
    output_within(NFT, &FLUSH, COMMAND_LIMIT).await?;
    check_closed().await
}

/// An error if the fence is not exactly the expected one, without an entry.
pub(crate) async fn check_closed() -> Result<(), String> {
    difference(&rules().await?, CLOSED).map_or(Ok(()), Err)
}

/// Lets the worker reach `port` of the fixture. The kernel removes the entry after `lasts`,
/// counted from when it adds it. After an error, the entry may still be added later.
pub(crate) async fn open(port: u16, lasts: Duration) -> Result<(), String> {
    let element = format!("{{ {} timeout {}ms }}", entry(port), lasts.as_millis());
    let add = [
        "add",
        "element",
        "bridge",
        "neoraptor_fence",
        "open",
        &element,
    ];
    output_within(NFT, &add, COMMAND_LIMIT).await.map(drop)
}

/// The rules and the entries, for [`open_problem`].
pub(crate) async fn rules() -> Reading {
    output_within(NFT, &LIST_RULES, COMMAND_LIMIT).await
}

pub(crate) async fn counters() -> Result<Counters, String> {
    Counters::parse(&output_within(NFT, &LIST_COUNTERS, COMMAND_LIMIT).await?)
}

fn entry(port: u16) -> String {
    format!("{WORKER_MAC} . {WORKER_ADDRESS} . {FIXTURE_ADDRESS} . {port}")
}

/// What differs from a fence whose only entry is the one for `port`.
pub(crate) fn open_problem(found: &str, port: u16) -> Option<String> {
    let Some(line) = found.lines().find(|line| is_only_entry(line, port)) else {
        let missing = || "missing: the open entry".to_owned();
        return Some(difference(found, CLOSED).unwrap_or_else(missing));
    };
    let open = format!("{BEFORE_ENTRIES}{line}\n");
    difference(found, &CLOSED.replace(BEFORE_ENTRIES, &open))
}

/// Whether `line` lists the entry for `port` and no other, whatever its timeout is.
fn is_only_entry(line: &str, port: u16) -> bool {
    let start = format!("\t\telements = {{ {} timeout ", entry(port));
    line.strip_prefix(&start)
        .and_then(|rest| rest.strip_suffix(" }"))
        .is_some_and(|time| {
            let is_time = |byte| matches!(byte, b'0'..=b'9' | b'd' | b'h' | b'm' | b's');
            !time.is_empty() && time.bytes().all(is_time)
        })
}

/// The first line that differs.
pub(crate) fn difference(found: &str, expected: &str) -> Option<String> {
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

impl Counters {
    /// A counter that is missing or not a number is an error, never zero.
    fn parse(listing: &str) -> Result<Self, String> {
        let mut packets = [0; FenceCounter::ALL.len()];
        for (value, counter) in packets.iter_mut().zip(FenceCounter::ALL) {
            *value = packets_of(listing, counter)
                .ok_or_else(|| format!("the counter {counter} cannot be read"))?;
        }
        Ok(Self(packets))
    }

    /// The counters that rose until `later`. `None` if one fell, because the table was then
    /// replaced in between.
    pub(crate) fn rises(&self, later: &Self) -> Option<Vec<CounterRise>> {
        let mut rises = Vec::new();
        for (index, counter) in FenceCounter::ALL.into_iter().enumerate() {
            let packets = later.0[index].checked_sub(self.0[index])?;
            if packets > 0 {
                rises.push(CounterRise { counter, packets });
            }
        }
        Some(rises)
    }
}

/// `nft` writes the values on the line after the counter's name.
fn packets_of(listing: &str, counter: FenceCounter) -> Option<u64> {
    let name = format!("\tcounter {counter} {{");
    let mut lines = listing.lines().skip_while(|line| *line != name);
    let values = lines.nth(1)?.strip_prefix("\t\tpackets ")?;
    values.split(' ').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT: u16 = 8080;

    fn listing(entries: &str) -> String {
        CLOSED.replace(BEFORE_ENTRIES, &format!("{BEFORE_ENTRIES}{entries}"))
    }

    fn element(port: u16, time: &str) -> String {
        format!(
            "\t\telements = {{ 02:6e:65:6f:00:03 . 10.213.77.3 . 10.213.77.2 . {port} \
             timeout {time} }}\n"
        )
    }

    /// A listing with the counters' values, which rise with their position in the table.
    fn counted(first: u64) -> String {
        let mut packets = first;
        let mut lines = Vec::new();
        for line in CLOSED.lines() {
            lines.push(line.to_owned());
            if line.starts_with("\tcounter ") {
                lines.push(format!("\t\tpackets {packets} bytes {}", packets * 64));
                packets += 1;
            }
        }
        lines.join("\n")
    }

    #[test]
    fn the_expected_entry_is_accepted() {
        for time in ["13s500ms", "14s", "1m2s", "7ms"] {
            let found = listing(&element(PORT, time));
            assert_eq!(open_problem(&found, PORT), None, "{time}");
        }
    }

    #[test]
    fn another_entry_or_rule_is_reported() {
        let ours = element(PORT, "14s");
        let two = ours.replace(" }", &format!(",\n\t\t\t     {} timeout 14s }}", entry(81)));
        let rule = "\t\tmeta ibrname \"neo-exec0\" goto between_containers\n";
        for (case, found) in [
            ("no entry", CLOSED.to_owned()),
            ("second entry", listing(&two)),
            ("second line", listing(&ours.repeat(2))),
            ("other port", listing(&element(PORT + 1, "14s"))),
            (
                "port that starts with ours",
                listing(&element(18080, "14s")),
            ),
            ("no timeout", listing(&ours.replace(" timeout 14s", ""))),
            ("other text in the time", listing(&element(PORT, "14s, x"))),
            ("missing rule", listing(&ours).replace(rule, "")),
            ("no table", String::new()),
        ] {
            assert!(open_problem(&found, PORT).is_some(), "{case}");
        }
    }

    #[test]
    fn only_suspicious_counters_are_reported() {
        let before = Counters::parse(&counted(0)).expect("the counters");
        let after = Counters::parse(&counted(5)).expect("the counters");
        let rises = before.rises(&after).expect("a comparison");
        let counters: Vec<_> = rises.iter().map(|rise| rise.counter).collect();
        assert_eq!(counters, FenceCounter::ALL);
        assert!(rises.iter().all(|rise| rise.packets == 5), "{rises:?}");
        assert_eq!(before.rises(&before), Some(Vec::new()));
        assert_eq!(after.rises(&before), None);
    }

    #[test]
    fn an_unreadable_counter_is_an_error() {
        let complete = counted(1);
        assert!(Counters::parse(&complete).is_ok());
        for (from, to) in [
            ("counter worker", "counter other"),
            ("packets 5", "packets x"),
            ("packets 5", "bytes 5"),
        ] {
            let found = complete.replace(from, to);
            assert_ne!(found, complete, "{from}");
            assert!(Counters::parse(&found).is_err(), "{from} to {to}");
        }
        assert!(Counters::parse(CLOSED).is_err());
    }
}
