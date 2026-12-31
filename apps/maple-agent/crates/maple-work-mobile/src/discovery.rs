use std::{
    collections::HashSet,
    net::SocketAddr,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use maple_sdk::remote::RemoteDevice;
use tokio::time::timeout;

use super::{Issue, Route, Session, remote::PairState};

/// Account-private discovery metadata. Retain neither routing information
/// nor pairing windows. A lease says nothing about current reachability.
#[derive(Clone)]
pub struct Computer {
    pub state: PairState,
    pub name: String,
    pub(super) endpoint: String,
    expires_at: i64,
}

impl Computer {
    pub(super) fn saved(endpoint: String, state: PairState) -> Self {
        Self {
            name: String::new(),
            endpoint,
            state,
            expires_at: 0,
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Extend the suffix until it distinguishes even identically named hosts.
    pub fn suffix<'a>(&'a self, peers: &[Self]) -> &'a str {
        let mut start = self.endpoint.len() - 8;
        while start > 0
            && peers.iter().any(|other| {
                other.endpoint != self.endpoint && other.endpoint[start..] == self.endpoint[start..]
            })
        {
            start -= 4;
        }
        &self.endpoint[start..]
    }

    pub fn remaining(&self) -> Duration {
        let expiry = Duration::from_secs(self.expires_at as u64);
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(Duration::ZERO, |now| expiry.saturating_sub(now))
    }
}

fn candidate(d: &RemoteDevice, now: i64, route: Route) -> bool {
    d.channel == route.channel()
        && d.accepting_connections
        && d.expires_at > now
        && match route {
            Route::DevRelay | Route::Dev => {
                matches!(d.addresses.relays.as_slice(),[relay] if route.allowed_relay(relay))
            }
            Route::Loopback(_) => {
                d.addresses.relays.is_empty()
                    && d.addresses.direct.iter().all(|s| {
                        s.parse::<SocketAddr>()
                            .is_ok_and(|a| a.ip().is_loopback() && a.port() != 0)
                    })
            }
        }
}

fn routed_computers(
    devices: impl AsRef<[RemoteDevice]>,
    now: i64,
    route: Route,
) -> Result<Vec<Computer>, Issue> {
    let devices = devices.as_ref();
    if devices.len() > 64 {
        return Err(Issue::InvalidListing);
    }
    let mut list = Vec::new();
    let mut seen = HashSet::new();
    for d in devices {
        if !candidate(d, now, route) {
            continue;
        }
        if !seen.insert(d.endpoint.clone()) || d.endpoint.len() != 64
            || !d.endpoint.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || d.addresses.direct.len() > 16
            || d.name.len() > 128
            || d.name.trim().is_empty()
            || d.name.chars().any(|ch| ch.is_control() || matches!(ch,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        {
            return Err(Issue::InvalidListing);
        }
        list.push(Computer {
            state: PairState::New,
            name: d.name.trim().to_owned(),
            endpoint: d.endpoint.clone(),
            expires_at: d.expires_at,
        });
    }
    list.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.endpoint.cmp(&b.endpoint))
    });
    Ok(list)
}

pub(super) fn failure(status: Option<u16>, has_session: bool, verified: bool) -> Issue {
    match status {
        _ if !has_session => Issue::Expired,
        Some(401) => Issue::Expired,
        Some(403) if !verified => Issue::VerifyEmail,
        Some(403) => Issue::Plan,
        Some(429) => Issue::RateLimited,
        Some(503) => Issue::EligibilityUnavailable,
        _ => Issue::Unavailable,
    }
}

impl Session {
    pub(super) async fn listed(&mut self) -> Result<(Vec<Computer>, Vec<RemoteDevice>), Issue> {
        if self
            .retry_after
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return Err(Issue::RateLimited);
        }
        let response = timeout(Duration::from_secs(20), self.client.list_remote_devices())
            .await
            .map_err(|_| Issue::Unavailable)?;
        let listing = match response {
            Ok(listing) => listing,
            Err(err) => {
                let issue = failure(
                    err.api_status(),
                    self.client
                        .get_tokens()
                        .is_ok_and(|tokens| tokens.is_some()),
                    self.info.email_verified(),
                );
                if issue == Issue::RateLimited {
                    // The SDK exposes the status but drops the headers. Wait
                    // out the complete Local remote-enrollment rate window.
                    self.retry_after = Some(Instant::now() + Duration::from_secs(60));
                }
                return Err(issue);
            }
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Issue::Unavailable)?
            .as_secs() as i64;
        let route = self.rotation.route();
        let peers = routed_computers(&listing.devices, now, route)?;
        let mut devices = listing.devices;
        devices.retain(|d| candidate(d, now, route));
        Ok((peers, devices))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maple_sdk::remote::RemoteAddresses;

    fn computers(devices: impl AsRef<[RemoteDevice]>, now: i64) -> Result<Vec<Computer>, Issue> {
        routed_computers(devices, now, Route::Loopback(3000.try_into().unwrap()))
    }

    fn mac() -> RemoteDevice {
        RemoteDevice {
            name: "Mac".into(),
            endpoint: "ab".repeat(32),
            channel: "unpackaged".into(),
            addresses: RemoteAddresses {
                direct: vec!["127.0.0.1:1234".into()],
                relays: vec![],
            },
            accepting_connections: true,
            window: None,
            expires_at: 101,
        }
    }

    #[test]
    fn only_current_accepting_local_peers_in_our_channel() {
        let mut public = mac();
        public.addresses.direct.push("192.0.2.1:9000".into());
        let mut relay = mac();
        relay
            .addresses
            .relays
            .push("https://example.invalid".into());
        let list = computers(
            vec![
                RemoteDevice {
                    channel: "dev".into(),
                    ..mac()
                },
                RemoteDevice {
                    accepting_connections: false,
                    ..mac()
                },
                RemoteDevice {
                    expires_at: 100,
                    ..mac()
                },
                public,
                relay,
                mac(),
            ],
            100,
        )
        .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Mac");
        assert!(list[0].remaining().is_zero());
    }

    #[test]
    fn packaged_phones_only_show_packaged_dev_macs_on_the_dev_relay() {
        let mut device = mac();
        device.addresses.relays = vec![crate::DEV_RELAY.into()];
        for channel in ["unpackaged", "dev", "prod"] {
            device.channel = channel.into();
            assert_eq!(candidate(&device, 100, Route::Dev), channel == "dev");
            assert_eq!(
                candidate(&device, 100, Route::DevRelay),
                channel == "unpackaged"
            );
        }
        device.channel = "dev".into();
        device.addresses.relays.clear();
        assert!(!candidate(&device, 100, Route::Dev));
        device
            .addresses
            .relays
            .push("https://relay-use1.maple.ai/".into());
        assert!(!candidate(&device, 100, Route::Dev));
    }

    #[test]
    fn same_name_and_same_short_suffix_still_have_distinct_identities() {
        let list = computers(
            vec![
                mac(),
                RemoteDevice {
                    endpoint: "cd".repeat(28) + "abababab",
                    ..mac()
                },
            ],
            100,
        )
        .unwrap();
        assert_eq!(list.len(), 2);
        assert_ne!(list[0].suffix(&list), list[1].suffix(&list));
        assert!(list.iter().all(|item| item.suffix(&list).len() == 12));
    }

    #[test]
    fn reject_unbounded_ambiguous_or_malformed_metadata() {
        for devices in [
            vec![mac(); 65],
            vec![mac(), mac()],
            vec![RemoteDevice {
                endpoint: "ab".repeat(31),
                ..mac()
            }],
            vec![RemoteDevice {
                endpoint: "zz".repeat(32),
                ..mac()
            }],
            vec![RemoteDevice {
                name: "mac\nname".into(),
                ..mac()
            }],
            vec![RemoteDevice {
                name: "name\u{202e}".into(),
                ..mac()
            }],
            vec![RemoteDevice {
                name: "a".repeat(129),
                ..mac()
            }],
            vec![RemoteDevice {
                name: " ".into(),
                ..mac()
            }],
        ] {
            assert!(matches!(
                computers(devices, 100),
                Err(Issue::InvalidListing)
            ));
        }
    }

    #[test]
    fn eligibility_is_distinct_from_session_failure() {
        for (status, session, verified, expected) in [
            (401, true, true, Issue::Expired),
            (403, false, true, Issue::Expired),
            (403, true, false, Issue::VerifyEmail),
            (403, true, true, Issue::Plan),
            (429, true, true, Issue::RateLimited),
            (503, true, true, Issue::EligibilityUnavailable),
            (502, true, true, Issue::Unavailable),
        ] {
            assert_eq!(failure(Some(status), session, verified), expected);
        }
    }
}
