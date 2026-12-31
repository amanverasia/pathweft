//! Loopback ports for tests that must know an address before anything listens on it (E-28).
//!
//! Ports come from a fixed range below the ephemeral range (Linux from 32768, macOS from
//! 49152), never from the kernel's ephemeral pool: a handed-out port released at once could
//! otherwise be taken as the source port of another test's outgoing connection before the
//! node binds it. A pseudo-random start (clock, pid, call count) is scanned for a port that
//! binds right now. A per-port file lock held for the process lifetime and a set of ports
//! already handed out keep both this test process and other test processes from choosing a
//! port whose node has not bound it yet.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::net::{SocketAddr, TcpListener};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Below every ephemeral range in use (Linux 32768+, macOS 49152+) and far more ports than
/// the tests hold at once.
const FIRST: u16 = 12000;
const LAST: u16 = 30000;
const RANGE_LEN: u16 = LAST - FIRST + 1;
#[derive(Default)]
struct Given {
    ports: HashSet<u16>,
    calls: u64,
    /// Lock files for every port handed out in this process. The OS releases the locks when
    /// the process exits; holding them until then keeps another test process from choosing
    /// the same released port before this process's node has bound it.
    locks: Vec<File>,
}

fn try_lock_port(port: u16) -> Option<File> {
    let dir = std::env::temp_dir().join("pw-test-port-locks");
    std::fs::create_dir_all(&dir).ok()?;
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join(format!("{port}.lock")))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

static GIVEN: LazyLock<Mutex<Given>> = LazyLock::new(Mutex::default);

/// A loopback address in [`FIRST`]..=[`LAST`] whose port binds right now and was not handed
/// out before in this process or claimed by another test process.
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
        let Some(lock) = try_lock_port(port) else {
            continue;
        };
        if TcpListener::bind(("127.0.0.1", port)).is_err() {
            continue;
        }
        given.ports.insert(port);
        given.locks.push(lock);
        return SocketAddr::from(([127, 0, 0, 1], port));
    }
    panic!("no free loopback port in {FIRST}..={LAST}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_port_is_handed_out_twice_in_one_process() {
        let count = 256;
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
