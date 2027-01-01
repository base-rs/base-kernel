// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.
// Copyright, 2027, by Elijah McPherson.

//! How the interface is to be configured, from the kernel's boot parameters, for each family:
//!
//! - `ip=dhcp` (the default), `ip=off`, or `ip=ADDRESS/LENGTH`, such as `ip=10.77.0.2/24`, with `gateway=ADDRESS` naming a router for a static address. Without the `ipv4` feature, IPv4 is off, and any other `ip=` draws a warning.
//! - `ipv6=slaac` (the default), `ipv6=off`, or `ipv6=ADDRESS/LENGTH`, such as `ipv6=2001:db8::5/64`, with `gateway6=ADDRESS` naming a router for a static address. A static address is used beside the link-local address, which neighbor discovery with routers needs, and routers' advertisements are then ignored, as configured by hand.
//!
//! - `dns=ADDRESS[,ADDRESS...]` names the DNS servers to ask, of either family, before any that DHCP or routers name: for an interface configured by hand, which learns of none.
//! - `offload=off` has the device complete no checksums nor cut any TCP segments, the kernel doing both: for a device whose offloads are suspect. `offload=on` is the default.
//! - `queues=COUNT` limits the device to COUNT queue pairs, at least one, and so the network to as many shards. The default is one for each CPU. It is for a program that gives each of its event loops a shard of its own (`network::exclusive` in `base-kernel-system`), and has fewer of them than CPUs.
//! - `interrupt-intervals=RECEIVE,TRANSMIT` spaces the device's interrupts, of its receive and transmit queues, at least so many microseconds apart, up to `INTERRUPT_INTERVAL_LIMIT` each, where it can: gVNIC's DQO queues, in 2 µs units, by default 20 and 50, as Linux's driver spaces them. `interrupt-intervals=0,0` has them come at once.
//!
//! So one image serves every setup: a cloud that leases IPv4 addresses, a virtual machine monitor that assigns them, or a network of one family alone. Where a parameter is given more than once, the last is used, as Linux uses it, so that a later one overrides. A value that cannot be parsed is a mistake to be fixed, not guessed at: the interface is then left unconfigured. A router that cannot be parsed is left out, with a warning; one beyond the address's network, or, for IPv6, neither link-local nor in the address's prefix, is used, reached on the link, with a warning, since it is often a typing mistake.

use crate::ipv4::{Address, Cidr};
use crate::ipv6::Prefix;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv6Addr};

/// How the interface takes its IPv4 address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ipv4 {
    Dhcp,
    Static {
        address: Cidr,
        gateway: Option<Address>,
    },
    Off,
}

/// How the interface takes its IPv6 addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ipv6 {
    Slaac,
    Static {
        address: Ipv6Addr,
        prefix: Prefix,
        gateway: Option<Ipv6Addr>,
    },
    Off,
}

/// The interface's configuration for both families.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parameters {
    pub ipv4: Ipv4,
    pub ipv6: Ipv6,
    /// DNS servers given by hand.
    pub dns: Vec<IpAddr>,
    /// Whether the device may complete checksums and cut TCP segments, if it can.
    pub offload: bool,
    /// The most queue pairs to set up. `None` means one for each CPU.
    pub queues: Option<usize>,
    /// The least time between the device's interrupts, of its receive and its transmit queues, in microseconds, if given; otherwise its driver's.
    pub interrupt_intervals: Option<(u32, u32)>,
}

/// The longest interval `interrupt-intervals=` gives: as much as gVNIC's field holds, 12 bits of 2 µs.
pub const INTERRUPT_INTERVAL_LIMIT: u32 = 8190;

/// IPv4's configuration unless the parameters say otherwise: by DHCP, or off without IPv4 built in.
#[cfg(feature = "ipv4")]
const DEFAULT_IPV4: Ipv4 = Ipv4::Dhcp;
#[cfg(not(feature = "ipv4"))]
const DEFAULT_IPV4: Ipv4 = Ipv4::Off;

impl Default for Parameters {
    /// DHCP and SLAAC; without IPv4 built in, IPv4 off.
    fn default() -> Self {
        Self {
            ipv4: DEFAULT_IPV4,
            ipv6: Ipv6::Slaac,
            dns: Vec::new(),
            offload: true,
            queues: None,
            interrupt_intervals: None,
        }
    }
}

/// An IPv6 address and prefix length, such as `2001:db8::5/64`.
fn parse_ipv6(text: &str) -> Option<(Ipv6Addr, Prefix)> {
    let (address, length) = text.split_once('/')?;
    let address: Ipv6Addr = address.parse().ok()?;
    let length: u8 = length.parse().ok().filter(|&length| length <= 128)?;
    Some((address, Prefix::new(address, length)))
}

impl Parameters {
    /// The configuration that the boot parameters `words`, such as `ip=10.77.0.2/24`, give, with warnings about what was left out. Fails with a message, for a value that cannot be parsed.
    pub fn parse<'a>(
        words: impl IntoIterator<Item = &'a str> + Clone,
    ) -> Result<(Self, Vec<String>), String> {
        let value = |name: &str| {
            words
                .clone()
                .into_iter()
                .filter_map(|word| word.strip_prefix(name)?.strip_prefix('='))
                .last()
        };
        let mut warnings = Vec::new();
        let ipv4 = match value("ip") {
            // Without IPv4 built in, it is off, whatever is asked.
            #[cfg(not(feature = "ipv4"))]
            Some(text) if text != "off" => {
                warnings.push(format!("IPv4 is not built in; ignoring ip={text}"));
                Ipv4::Off
            }
            #[cfg(not(feature = "ipv4"))]
            _ => Ipv4::Off,
            #[cfg(feature = "ipv4")]
            None | Some("dhcp") => Ipv4::Dhcp,
            #[cfg(feature = "ipv4")]
            Some("off") => Ipv4::Off,
            #[cfg(feature = "ipv4")]
            Some(text) => {
                let address = Cidr::parse(text).ok_or_else(|| format!("cannot parse ip={text}"))?;
                let gateway = value("gateway").and_then(|text| {
                    let gateway = Address::parse(text);
                    match gateway {
                        None => warnings.push(format!(
                            "cannot parse gateway={text}; continuing without one"
                        )),
                        Some(gateway) if !address.contains(gateway) => warnings.push(format!(
                            "gateway={text} is beyond {address}; reaching it on the link"
                        )),
                        Some(_) => {}
                    }
                    gateway
                });
                Ipv4::Static { address, gateway }
            }
        };
        let ipv6 = match value("ipv6") {
            None | Some("slaac") => Ipv6::Slaac,
            Some("off") => Ipv6::Off,
            Some(text) => {
                let (address, prefix) =
                    parse_ipv6(text).ok_or_else(|| format!("cannot parse ipv6={text}"))?;
                if address.is_multicast()
                    || address.is_unspecified()
                    || address.is_loopback()
                    || address.to_ipv4_mapped().is_some()
                {
                    return Err(format!("ipv6={text} is no address for an interface"));
                }
                let gateway = value("gateway6").and_then(|text| {
                    let gateway: Option<Ipv6Addr> = text.parse().ok();
                    match gateway {
                        None => warnings
                            .push(format!("cannot parse gateway6={text}; continuing without one")),
                        Some(gateway)
                            if !gateway.is_unicast_link_local() && !prefix.contains(gateway) =>
                        {
                            warnings.push(format!(
                                "gateway6={text} is neither link-local nor in {prefix}; reaching it on the link"
                            ))
                        }
                        Some(_) => {}
                    }
                    gateway
                });
                Ipv6::Static {
                    address,
                    prefix,
                    gateway,
                }
            }
        };
        let mut dns = Vec::new();
        // Empty entries, as of `dns=`, name none.
        for text in value("dns")
            .into_iter()
            .flat_map(|text| text.split(','))
            .filter(|text| !text.is_empty())
        {
            match text.parse() {
                Ok(server) => dns.push(server),
                Err(_) => warnings.push(format!("cannot parse DNS server {text}; leaving it out")),
            }
        }
        let offload = match value("offload") {
            None | Some("on") => true,
            Some("off") => false,
            Some(text) => return Err(format!("cannot parse offload={text}")),
        };
        let queues = match value("queues") {
            None => None,
            Some(text) => Some(
                text.parse()
                    .ok()
                    .filter(|&queues| queues > 0)
                    .ok_or_else(|| format!("cannot parse queues={text}"))?,
            ),
        };
        let interrupt_intervals = match value("interrupt-intervals") {
            None => None,
            Some(text) => {
                let (receive, transmit) = text
                    .split_once(',')
                    .and_then(|(receive, transmit)| {
                        Some((receive.parse().ok()?, transmit.parse().ok()?))
                    })
                    .ok_or_else(|| format!("cannot parse interrupt-intervals={text}"))?;
                if receive > INTERRUPT_INTERVAL_LIMIT || transmit > INTERRUPT_INTERVAL_LIMIT {
                    return Err(format!(
                        "interrupt-intervals={text} is beyond {INTERRUPT_INTERVAL_LIMIT} µs"
                    ));
                }
                Some((receive, transmit))
            }
        };
        Ok((
            Self {
                ipv4,
                ipv6,
                dns,
                offload,
                queues,
                interrupt_intervals,
            },
            warnings,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn parse(words: &[&str]) -> Result<(Parameters, Vec<String>), String> {
        Parameters::parse(words.iter().copied())
    }

    /// `ip=10.77.0.2/24` and `ipv6=2001:db8:1::5/LENGTH`, without routers.
    #[cfg(feature = "ipv4")]
    fn without_routers(length: u8) -> Parameters {
        let address: Ipv6Addr = "2001:db8:1::5".parse().unwrap();
        Parameters {
            ipv4: Ipv4::Static {
                address: Cidr::parse("10.77.0.2/24").unwrap(),
                gateway: None,
            },
            ipv6: Ipv6::Static {
                address,
                prefix: Prefix::new(address, length),
                gateway: None,
            },
            dns: Vec::new(),
            offload: true,
            queues: None,
            interrupt_intervals: None,
        }
    }

    #[cfg(feature = "ipv4")]
    #[test]
    fn defaults_to_dhcp_and_slaac() {
        assert_eq!(parse(&[]), Ok((Parameters::default(), vec![])));
        assert_eq!(
            parse(&["quiet", "ip=dhcp", "ipv6=slaac", "ipx=1"]),
            Ok((Parameters::default(), vec![]))
        );
    }

    #[cfg(feature = "ipv4")]
    #[test]
    fn takes_static_addresses_and_routers() {
        let (parameters, warnings) = parse(&[
            "ip=10.77.0.2/24",
            "gateway=10.77.0.1",
            "ipv6=2001:db8:1::5/64",
            "gateway6=fe80::1",
        ])
        .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(
            parameters.ipv4,
            Ipv4::Static {
                address: Cidr::parse("10.77.0.2/24").unwrap(),
                gateway: Address::parse("10.77.0.1"),
            }
        );
        let address: Ipv6Addr = "2001:db8:1::5".parse().unwrap();
        assert_eq!(
            parameters.ipv6,
            Ipv6::Static {
                address,
                prefix: Prefix::new(address, 64),
                gateway: "fe80::1".parse().ok(),
            }
        );
        // Without routers.
        let (parameters, _) = parse(&["ip=10.77.0.2/24", "ipv6=2001:db8:1::5/128"]).unwrap();
        assert_eq!(parameters, without_routers(128));
        // Routers are for static addresses alone.
        let (parameters, _) = parse(&["gateway=10.77.0.1", "gateway6=fe80::1"]).unwrap();
        assert_eq!(parameters, Parameters::default());
    }

    #[cfg(feature = "ipv4")]
    #[test]
    fn takes_the_last_of_repeated_parameters() {
        let (parameters, _) = parse(&[
            "ip=10.77.0.9/24",
            "ipv6=off",
            "ip=10.77.0.2/24",
            "ipv6=2001:db8:1::5/128",
        ])
        .unwrap();
        assert_eq!(parameters, without_routers(128));
    }

    #[cfg(feature = "ipv4")]
    #[test]
    fn warns_of_routers_beyond_the_address() {
        let (parameters, warnings) = parse(&[
            "ip=10.77.0.2/24",
            "gateway=10.78.0.1",
            "ipv6=2001:db8:1::5/64",
            "gateway6=2001:db8:2::1",
        ])
        .unwrap();
        assert_eq!(
            warnings,
            vec![
                String::from("gateway=10.78.0.1 is beyond 10.77.0.2/24; reaching it on the link"),
                String::from(
                    "gateway6=2001:db8:2::1 is neither link-local nor in 2001:db8:1::/64; reaching it on the link"
                ),
            ]
        );
        assert_eq!(
            parameters.ipv4,
            Ipv4::Static {
                address: Cidr::parse("10.77.0.2/24").unwrap(),
                gateway: Address::parse("10.78.0.1"),
            },
            "used all the same"
        );
        // A link-local router, as clouds give with a /128, is as expected.
        let (_, warnings) = parse(&["ipv6=2001:db8:1::5/128", "gateway6=fe80::1"]).unwrap();
        assert!(warnings.is_empty());
    }

    #[test]
    fn takes_dns_servers() {
        let (parameters, warnings) =
            parse(&["dns=192.0.2.53,2001:db8::53", "dns=2001:db8::54,nonsense"]).unwrap();
        assert_eq!(
            parameters.dns,
            vec!["2001:db8::54".parse::<IpAddr>().unwrap(),],
            "the last, as for every parameter"
        );
        assert_eq!(
            warnings,
            vec![String::from(
                "cannot parse DNS server nonsense; leaving it out"
            )]
        );
        let (parameters, _) = parse(&["dns=192.0.2.53,2001:db8::53"]).unwrap();
        assert_eq!(parameters.dns.len(), 2);
        // Empty: none, without a warning.
        assert_eq!(parse(&["dns=192.0.2.53", "dns="]), parse(&[]));
    }

    #[test]
    fn spaces_interrupts_as_asked() {
        let intervals =
            |text: &str| parse(&[text]).map(|(parameters, _)| parameters.interrupt_intervals);
        assert_eq!(parse(&[]).unwrap().0.interrupt_intervals, None);
        assert_eq!(intervals("interrupt-intervals=20,50"), Ok(Some((20, 50))));
        assert_eq!(intervals("interrupt-intervals=0,8190"), Ok(Some((0, 8190))));
        for text in [
            "interrupt-intervals=20",
            "interrupt-intervals=a,1",
            "interrupt-intervals=1,-1",
            "interrupt-intervals=",
        ] {
            assert_eq!(intervals(text), Err(format!("cannot parse {text}")));
        }
        assert_eq!(
            intervals("interrupt-intervals=8191,0"),
            Err(String::from("interrupt-intervals=8191,0 is beyond 8190 µs"))
        );
        assert_eq!(
            intervals("interrupt-intervals=0,8191"),
            Err(String::from("interrupt-intervals=0,8191 is beyond 8190 µs"))
        );
    }

    #[test]
    fn turns_offloads_off() {
        assert!(parse(&["offload=on"]).unwrap().0.offload);
        assert!(!parse(&["offload=off"]).unwrap().0.offload);
        assert!(parse(&["offload=off", "offload=on"]).unwrap().0.offload);
        assert_eq!(
            parse(&["offload=maybe"]),
            Err("cannot parse offload=maybe".into())
        );
    }

    #[test]
    fn limits_the_queue_pairs() {
        assert_eq!(parse(&[]).unwrap().0.queues, None);
        assert_eq!(parse(&["queues=12"]).unwrap().0.queues, Some(12));
        assert_eq!(parse(&["queues=12", "queues=1"]).unwrap().0.queues, Some(1));
        for text in ["queues=0", "queues=-1", "queues=many", "queues="] {
            assert_eq!(parse(&[text]), Err(format!("cannot parse {text}")));
        }
    }

    #[test]
    fn turns_families_off() {
        let (parameters, _) = parse(&["ip=off", "ipv6=off"]).unwrap();
        assert_eq!(
            parameters,
            Parameters {
                ipv4: Ipv4::Off,
                ipv6: Ipv6::Off,
                dns: Vec::new(),
                offload: true,
                queues: None,
                interrupt_intervals: None,
            }
        );
    }

    #[cfg(feature = "ipv4")]
    #[test]
    fn refuses_what_it_cannot_parse() {
        assert_eq!(
            parse(&["ip=10.77.0.2"]),
            Err("cannot parse ip=10.77.0.2".into())
        );
        assert_eq!(
            parse(&["ipv6=2001:db8::5"]),
            Err("cannot parse ipv6=2001:db8::5".into())
        );
        assert_eq!(
            parse(&["ipv6=2001:db8::5/129"]),
            Err("cannot parse ipv6=2001:db8::5/129".into())
        );
        assert_eq!(
            parse(&["ipv6=2001:zz8::5/64"]),
            Err("cannot parse ipv6=2001:zz8::5/64".into())
        );
        assert_eq!(
            parse(&["ipv6=2001:db8::5/x"]),
            Err("cannot parse ipv6=2001:db8::5/x".into())
        );
        for unusable in ["ff02::1/64", "::/0", "::1/128", "::ffff:10.0.0.5/128"] {
            assert_eq!(
                parse(&[&format!("ipv6={unusable}")]),
                Err(format!("ipv6={unusable} is no address for an interface"))
            );
        }
        // Routers are left out, with a warning.
        let (parameters, warnings) = parse(&[
            "ip=10.77.0.2/24",
            "gateway=x",
            "ipv6=2001:db8::5/64",
            "gateway6=y",
        ])
        .unwrap();
        let address: Ipv6Addr = "2001:db8::5".parse().unwrap();
        let expected = Parameters {
            ipv6: Ipv6::Static {
                address,
                prefix: Prefix::new(address, 64),
                gateway: None,
            },
            ..without_routers(64)
        };
        assert_eq!(parameters, expected);
        assert_eq!(
            warnings,
            vec![
                String::from("cannot parse gateway=x; continuing without one"),
                String::from("cannot parse gateway6=y; continuing without one"),
            ]
        );
    }

    #[cfg(not(feature = "ipv4"))]
    #[test]
    fn leaves_ipv4_off_without_it() {
        assert_eq!(
            parse(&[]),
            Ok((
                Parameters {
                    ipv4: Ipv4::Off,
                    ipv6: Ipv6::Slaac,
                    dns: Vec::new(),
                    offload: true,
                    queues: None,
                    interrupt_intervals: None,
                },
                vec![]
            ))
        );
        assert_eq!(parse(&["ip=off"]).unwrap().1, Vec::<String>::new());
        let (parameters, warnings) = parse(&["ip=10.77.0.2/24", "ipv6=2001:db8:1::5/64"]).unwrap();
        assert_eq!(parameters.ipv4, Ipv4::Off);
        assert!(matches!(parameters.ipv6, Ipv6::Static { .. }));
        assert_eq!(
            warnings,
            vec![String::from(
                "IPv4 is not built in; ignoring ip=10.77.0.2/24"
            )]
        );
    }
}
