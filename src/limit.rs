//! Limits how often one address may send events or try a password. Addresses are only kept in memory.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    extract::ConnectInfo,
    http::{Extensions, HeaderMap},
};

/// How many addresses are remembered at most, so many of them cannot fill the memory.
const MAX_ADDRESSES: usize = 10_000;

/// Each address may make some requests at once, and then one more after each interval.
pub struct Limiter {
    burst: u32,
    interval: Duration,
    /// For each address, when all its requests are available again.
    full_at: Mutex<HashMap<IpAddr, Instant>>,
}

impl Limiter {
    pub fn new(burst: u32, interval: Duration) -> Self {
        Self {
            burst,
            interval,
            full_at: Mutex::default(),
        }
    }

    /// Counts a request, or returns how long to wait if there were too many.
    pub fn take(&self, address: IpAddr) -> Result<(), Duration> {
        self.take_at(address, Instant::now())
    }

    /// How long to wait if there were too many requests, without counting one.
    pub fn check(&self, address: IpAddr) -> Result<(), Duration> {
        let full_at = self.full_at.lock().unwrap_or_else(|error| error.into_inner());
        let used = full_at
            .get(&address)
            .map_or(Duration::ZERO, |time| time.saturating_duration_since(Instant::now()));
        match used.checked_sub(self.allowed()) {
            Some(wait) if !wait.is_zero() => Err(wait),
            _ => Ok(()),
        }
    }

    fn allowed(&self) -> Duration {
        self.interval * self.burst.saturating_sub(1)
    }

    fn take_at(&self, address: IpAddr, now: Instant) -> Result<(), Duration> {
        let mut full_at = self.full_at.lock().unwrap_or_else(|error| error.into_inner());
        if full_at.len() >= MAX_ADDRESSES && !full_at.contains_key(&address) {
            full_at.retain(|_, time| *time > now);
            // Forgetting all is rare, and better than refusing new addresses or searching for every request.
            if full_at.len() > MAX_ADDRESSES / 2 {
                full_at.clear();
            }
        }
        let time = full_at.get(&address).map_or(now, |time| (*time).max(now));
        let used = time - now;
        let allowed = self.allowed();
        if used > allowed {
            return Err(used - allowed);
        }
        full_at.insert(address, time + self.interval);
        Ok(())
    }

    /// Takes back a request that should not count.
    pub fn give_back(&self, address: IpAddr) {
        let mut full_at = self.full_at.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(time) = full_at.get_mut(&address) {
            *time = time.checked_sub(self.interval).unwrap_or(*time);
        }
    }
}

/// The address to count a request for.
///
/// A proxy on the same server or in its network adds the address of the client at the end of
/// `X-Forwarded-For`. Others could write anything there, so it is ignored from them.
pub fn client_address(headers: &HeaderMap, extensions: &Extensions) -> IpAddr {
    // Missing only if the router is used without a connection, as in tests.
    let peer = extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(Ipv6Addr::UNSPECIFIED.into(), |info| info.0.ip().to_canonical());
    let is_proxy = match peer {
        IpAddr::V4(address) => address.is_loopback() || address.is_private(),
        IpAddr::V6(address) => address.is_loopback() || address.is_unique_local(),
    };
    let forwarded = || {
        let last = headers.get_all("x-forwarded-for").iter().next_back()?;
        last.to_str().ok()?.rsplit(',').next()?.trim().parse::<IpAddr>().ok()
    };
    let address = if is_proxy { forwarded().unwrap_or(peer) } else { peer };
    match address.to_canonical() {
        // One device or home usually has a whole /64 network.
        IpAddr::V6(address) => Ipv6Addr::from_bits(address.to_bits() & (u128::MAX << 64)).into(),
        address => address,
    }
}

/// The value of the header `Retry-After`: whole seconds, rounded up.
pub fn seconds(wait: Duration) -> String {
    (wait.as_secs() + u64::from(wait.subsec_nanos() > 0)).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(number: u32) -> IpAddr {
        std::net::Ipv4Addr::from_bits(number).into()
    }

    #[test]
    fn requests_become_available_again() {
        let limiter = Limiter::new(2, Duration::from_secs(10));
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        assert_eq!(limiter.take_at(address(1), at(0)), Ok(()));
        assert_eq!(limiter.take_at(address(1), at(0)), Ok(()));
        assert_eq!(limiter.take_at(address(1), at(4)), Err(Duration::from_secs(6)));
        assert_eq!(limiter.take_at(address(2), at(4)), Ok(()), "each address has its own");
        assert_eq!(limiter.take_at(address(1), at(10)), Ok(()));
        assert!(limiter.take_at(address(1), at(10)).is_err());
    }

    #[test]
    fn many_addresses_do_not_fill_the_memory() {
        let limiter = Limiter::new(1, Duration::from_secs(10));
        let now = Instant::now();
        for number in 0..3 * MAX_ADDRESSES as u32 {
            assert_eq!(limiter.take_at(address(number), now), Ok(()));
            assert!(limiter.full_at.lock().unwrap().len() <= MAX_ADDRESSES);
        }
    }

    #[test]
    fn only_a_proxy_can_tell_the_address() {
        let found = |peer: &str, forwarded: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("x-forwarded-for", forwarded.parse().unwrap());
            let mut extensions = Extensions::new();
            extensions.insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 1)));
            client_address(&headers, &extensions).to_string()
        };
        assert_eq!(found("172.18.0.2", "1.2.3.4, 5.6.7.8"), "5.6.7.8");
        assert_eq!(found("::ffff:127.0.0.1", "5.6.7.8"), "5.6.7.8");
        assert_eq!(found("9.9.9.9", "5.6.7.8"), "9.9.9.9");
        assert_eq!(found("127.0.0.1", "unknown"), "127.0.0.1");
        assert_eq!(found("127.0.0.1", "2001:db8:1:2:3:4:5:6"), "2001:db8:1:2::");
    }
}
