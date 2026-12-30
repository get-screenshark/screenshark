//! HTTP agents for the API and uploads, that connect quickly on networks with broken IPv6.
//!
//! Some networks (phone hotspots, some routers) hand out an IPv6 address that goes nowhere.
//! A host's IPv6 addresses come first from the resolver, and each attempt there waits until
//! the system gives up (over a minute) before IPv4 is tried. So these agents try IPv4 first,
//! and give a connection attempt 10 s at most (the rest of the addresses share it).

use std::time::Duration;

use ureq::config::{Config, ConfigBuilder};
use ureq::http::Uri;
use ureq::typestate::AgentScope;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

const CONNECT: Duration = Duration::from_secs(10);

/// An agent from `config` (its connect timeout set to [`CONNECT`]), trying IPv4 addresses
/// before IPv6 ones.
pub fn agent(config: ConfigBuilder<AgentScope>) -> ureq::Agent {
    let config = config.timeout_connect(Some(CONNECT)).build();
    ureq::Agent::with_parts(config, DefaultConnector::new(), Ipv4First::default())
}

#[derive(Default)]
struct Ipv4First(DefaultResolver);

impl std::fmt::Debug for Ipv4First {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ipv4First")
    }
}

impl Resolver for Ipv4First {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let mut addrs = self.0.resolve(uri, config, timeout)?;
        // Stable: the resolver's order kept within each family.
        addrs.sort_by_key(|a| !a.is_ipv4());
        Ok(addrs)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn localhost_connects() {
        let agent = super::agent(ureq::Agent::config_builder());
        // Nothing listens on port 9: refused (not a hang), on IPv4 first.
        let started = std::time::Instant::now();
        assert!(agent.get("http://localhost:9/").call().is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }
}
