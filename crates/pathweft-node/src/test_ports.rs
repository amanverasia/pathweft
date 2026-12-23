//! Loopback ports for tests that must know an address before anything listens on it (E-28).
//!
//! Ports come from a fixed range below the ephemeral range (Linux from 32768, macOS from
//! 49152), never from the kernel's ephemeral pool: a handed-out port released at once could
//! otherwise be taken as the source port of another test's outgoing connection before the
//! node binds it. A pseudo-random start (clock, pid, call count) is scanned for a port that
//! binds right now. This helper never hands out a port it handed out among the last
//! [`REMEMBERED`] reservations in this test process. It cannot stop another process from
//! explicitly binding a released port.

use std::collections::{HashSet, VecDeque};
use std::net::{SocketAddr, TcpListener};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Below every ephemeral range in use (Linux 32768+, macOS 49152+) and far more ports than
/// the tests hold at once.
const FIRST: u16 = 12000;
const LAST: u16 = 30000;
const RANGE_LEN: u16 = LAST - FIRST + 1;
/// Well under the range size and far more than the tests hold at once.
const REMEMBERED: usize = 4096;

#[derive(Default)]
struct Given {
    ports: HashSet<u16>,
    order: VecDeque<u16>,
    calls: u64,
}

static GIVEN: LazyLock<Mutex<Given>> = LazyLock::new(Mutex::default);

/// A loopback address in [`FIRST`]..=[`LAST`] whose port binds right now and was not handed
/// out recently in this process.
pub(crate) fn free_loopback_addr() -> SocketAddr {
    let mut given = GIVEN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let seed = nanos ^ u64::from(std::process::id()) << 32 ^ given.calls;
    given.calls = given.calls.wrapping_add(1);
    let start = (seed % u64::from(RANGE_LEN)) as u16;
    for step in 0..RANGE_LEN {
        let index = (start + step) % RANGE_LEN;
        let port = FIRST + index;
        if given.ports.contains(&port) {
            continue;
        }
        if TcpListener::bind(("127.0.0.1", port)).is_err() {
            continue;
        }
        given.ports.insert(port);
        given.order.push_back(port);
        if given.order.len() > REMEMBERED
            && let Some(oldest) = given.order.pop_front()
        {
            given.ports.remove(&oldest);
        }
        return SocketAddr::from(([127, 0, 0, 1], port));
    }
    panic!("no free loopback port in {FIRST}..={LAST}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_port_is_handed_out_twice_among_recent_reservations() {
        let count = REMEMBERED / 4;
        let ports: HashSet<u16> = (0..count).map(|_| free_loopback_addr().port()).collect();
        assert_eq!(ports.len(), count);
    }

    #[test]
    fn handed_out_ports_stay_below_the_ephemeral_range() {
        for _ in 0..64 {
            let port = free_loopback_addr().port();
            assert!((FIRST..=LAST).contains(&port), "port {port} outside range");
        }
    }
}
