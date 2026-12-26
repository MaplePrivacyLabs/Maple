//! iOS supplies hostname resolution through getaddrinfo. Let the OS apply the
//! current network's DNS policy, including synthesized IPv6 addresses. Work
//! disables public endpoint search, so a TXT request must never hit the wire.
use iroh::dns::{BoxIter, DnsError, Resolver, TxtRecordData};
use n0_error::e;
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs},
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Semaphore, watch};

type Lookup<T> = Pin<Box<dyn Future<Output = Result<BoxIter<T>, DnsError>> + Send>>;
type Answers = watch::Receiver<Option<Vec<IpAddr>>>;

#[derive(Default)]
struct Pending {
    generation: u64,
    queries: HashMap<String, Answers>,
}

#[derive(Clone, Default)]
pub(super) struct SystemDns(Arc<Mutex<Pending>>);

impl std::fmt::Debug for SystemDns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SystemDns")
    }
}

impl SystemDns {
    // A/AAAA share one lookup. Do not wrap a blocking call in an async
    // timeout and release capacity early. libc can outlive the waiter.
    fn begin(&self, host: String) -> Result<(u64, Answers), DnsError> {
        static SLOTS: Semaphore = Semaphore::const_new(4);
        let mut state = self.0.lock().unwrap();
        let generation = state.generation;
        if let Some(pending) = state.queries.get(&host) {
            return Ok((generation, pending.clone()));
        }
        let permit = SLOTS.try_acquire().map_err(|_| e!(DnsError::NoResponse))?;
        let (sender, answers) = watch::channel(None);
        state.queries.insert(host.clone(), answers.clone());
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut ips = Vec::new();
            if let Ok(addresses) = (host.as_str(), 0).to_socket_addrs() {
                for addr in addresses {
                    if !ips.contains(&addr.ip()) {
                        ips.push(addr.ip());
                    }
                }
            }
            let mut state = this.0.lock().unwrap();
            if state.generation == generation {
                state.queries.remove(&host);
                let _ = sender.send(Some(ips));
            }
        });
        Ok((generation, answers))
    }

    async fn addresses(self, host: String) -> Result<Vec<IpAddr>, DnsError> {
        let (generation, mut answers) = self.begin(host)?;
        tokio::time::timeout(Duration::from_secs(4), answers.changed())
            .await
            .map_err(|_| e!(DnsError::Timeout))?
            .map_err(|_| e!(DnsError::NoResponse))?;
        if self.0.lock().unwrap().generation != generation {
            return Err(e!(DnsError::NoResponse));
        }
        answers
            .borrow()
            .clone()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| e!(DnsError::NoResponse))
    }
}

impl Resolver for SystemDns {
    fn lookup_ipv4(&self, host: String) -> Lookup<Ipv4Addr> {
        let query = self.clone().addresses(host);
        Box::pin(async move {
            Ok(Box::new(query.await?.into_iter().filter_map(|ip| match ip {
                IpAddr::V4(v4) => Some(v4),
                _ => None,
            })) as BoxIter<_>)
        })
    }

    fn lookup_ipv6(&self, host: String) -> Lookup<Ipv6Addr> {
        let query = self.clone().addresses(host);
        Box::pin(async move {
            Ok(Box::new(query.await?.into_iter().filter_map(|ip| match ip {
                IpAddr::V6(v6) => Some(v6),
                _ => None,
            })) as BoxIter<_>)
        })
    }

    fn lookup_txt(&self, _: String) -> Lookup<TxtRecordData> {
        Box::pin(async { Err(e!(DnsError::NoResponse)) })
    }

    fn clear_cache(&self) {
        let mut state = self.0.lock().unwrap();
        state.generation = state.generation.wrapping_add(1);
        state.queries.clear();
    }

    fn reset(&self) -> Box<dyn Resolver> {
        self.clear_cache();
        Box::new(Self::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn system_addresses_keep_both_families_and_never_resolve_txt() {
        let dns = SystemDns::default();
        assert_eq!(
            dns.lookup_ipv4("127.0.0.1".into()).await.unwrap().next(),
            Some(Ipv4Addr::LOCALHOST)
        );
        let fresh = dns.reset();
        assert_eq!(
            fresh.lookup_ipv6("::1".into()).await.unwrap().next(),
            Some(Ipv6Addr::LOCALHOST)
        );
        assert!(fresh.lookup_txt("unused.invalid".into()).await.is_err());
    }
}
