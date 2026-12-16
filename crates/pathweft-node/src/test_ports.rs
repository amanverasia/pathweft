//! Loopback ports for tests that must know an address before anything listens on it (E-28).
//!
//! Binding `127.0.0.1:0` and releasing the port at once lets the next reservation be handed the
//! same port, so two test nodes could be given one address and the second could not bind it. This
//! helper never hands out a port it handed out among the last [`REMEMBERED`] reservations in this
//! test process. It cannot stop another process from taking a released port.

use std::collections::{HashSet, VecDeque};
use std::net::{SocketAddr, TcpListener};
use std::sync::{LazyLock, Mutex};

/// Well under the smallest ephemeral range in use (macOS: 16,384 ports) and far more than the
/// tests hold at once.
const REMEMBERED: usize = 4096;

#[derive(Default)]
struct Given {
    ports: HashSet<u16>,
    order: VecDeque<u16>,
}

static GIVEN: LazyLock<Mutex<Given>> = LazyLock::new(Mutex::default);

/// A loopback address whose port was free a moment ago and was not handed out recently.
pub(crate) fn free_loopback_addr() -> SocketAddr {
    let mut given = GIVEN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Rejected listeners stay open until a new port comes back, so the kernel cannot return the
    // same rejected port again and again.
    let mut rejected = Vec::new();
    loop {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        if given.ports.insert(addr.port()) {
            given.order.push_back(addr.port());
            if given.order.len() > REMEMBERED
                && let Some(oldest) = given.order.pop_front()
            {
                given.ports.remove(&oldest);
            }
            return addr;
        }
        rejected.push(listener);
    }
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
}
