//! Saved owner routes for exact group-only peers.
use super::*;
use std::collections::BTreeMap;

const VERSION: u8 = storage::version::SCOPED_ROUTES;
const MAX_GROUPS: usize = crate::groups::MAX_GROUP_FILES;
const MAX_MEMBERS: usize = pathweft_core::group::MAX_MEMBERS;
// Two 64-digit IDs and a socket address (up to 58 characters, including IPv6 scope and port).
// A row adds 11 bytes of JSON delimiters including the comma between rows. The header needs 100.
const FILE_BYTES: usize = 100 + MAX_GROUPS * MAX_MEMBERS * (2 * 64 + 58 + 11);

type Routes = BTreeMap<(NodeId, NodeId), SocketAddr>;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RouteFile {
    version: u8,
    owner: NodeId,
    routes: Vec<(NodeId, NodeId, SocketAddr)>,
}

pub(super) struct ScopedRoutes {
    path: PathBuf,
    owner: NodeId,
    rows: Mutex<Routes>,
}

impl ScopedRoutes {
    pub(super) fn open(control: &Path, owner: NodeId, public_relay: bool) -> Result<Self> {
        let path = storage::state_path(control, ".group-routes.json")?;
        let mut rows = Routes::new();
        let file = match fs::symlink_metadata(&path) {
            // Older nodes have no route file. Match the other group stores and leave that
            // directory alone until there is state to read or save.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            result => {
                result.context("inspect group route file")?;
                storage::read_private_json::<RouteFile>(&path, FILE_BYTES)
                    .context("group route file is unreadable; it is kept for recovery")?
            }
        };
        if let Some(file) = file {
            ensure!(
                file.version == VERSION,
                "unsupported group route file version"
            );
            ensure!(
                file.owner == owner,
                "group route file belongs to another identity"
            );
            for (group, peer, via) in file.routes {
                ensure!(via.port() != 0, "invalid group route port");
                ensure!(
                    rows.insert((group, peer), via).is_none(),
                    "duplicate group route"
                );
            }
            Self::check_bounds(&rows)?;
        }
        if public_relay {
            ensure!(
                rows.is_empty(),
                "{PUBLIC_RELAY_DEDICATED_ONLY}; this node has {}. Clear them, turn public_relay off, or run a separate relay node",
                plural(rows.len(), "group route", "group routes"),
            );
        } else {
            storage::discard_private_temporary(&path, owner, FILE_BYTES)?;
        }
        Ok(Self {
            path,
            owner,
            rows: Mutex::new(rows),
        })
    }

    fn check_bounds(rows: &Routes) -> Result<()> {
        let mut groups = BTreeMap::new();
        for (group, _) in rows.keys() {
            let count = groups.entry(group).or_insert(0);
            *count += 1;
            ensure!(*count <= MAX_MEMBERS, "group route member limit reached");
        }
        ensure!(
            groups.len() <= MAX_GROUPS,
            "group route group limit reached"
        );
        Ok(())
    }

    pub(super) fn get(&self, group: NodeId, peer: NodeId) -> Option<SocketAddr> {
        self.rows.lock().unwrap().get(&(group, peer)).copied()
    }

    pub(super) fn pairs(&self) -> Vec<(NodeId, NodeId)> {
        self.rows.lock().unwrap().keys().copied().collect()
    }

    pub(super) fn set(
        &self,
        group: NodeId,
        peer: NodeId,
        via: SocketAddr,
        authorize: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        ensure!(via.port() != 0, "next-hop port must not be zero");
        let mut rows = self.rows.lock().unwrap();
        authorize()?;
        if rows.get(&(group, peer)) == Some(&via) {
            return Ok(());
        }
        let mut next = rows.clone();
        next.insert((group, peer), via);
        Self::check_bounds(&next)?;
        self.save(&mut rows, next)
    }

    pub(super) fn remove(
        &self,
        remove: impl Fn(NodeId, NodeId) -> bool,
    ) -> Result<Vec<(NodeId, NodeId)>> {
        let mut rows = self.rows.lock().unwrap();
        let removed: Vec<_> = rows
            .keys()
            .copied()
            .filter(|&(group, peer)| remove(group, peer))
            .collect();
        if !removed.is_empty() {
            let mut next = rows.clone();
            for pair in &removed {
                next.remove(pair);
            }
            self.save(&mut rows, next)?;
        }
        Ok(removed)
    }

    fn save(&self, rows: &mut Routes, next: Routes) -> Result<()> {
        let file = RouteFile {
            version: VERSION,
            owner: self.owner,
            routes: next
                .iter()
                .map(|(&(group, peer), &via)| (group, peer, via))
                .collect(),
        };
        let bytes = serde_json::to_vec(&file)?;
        storage::discard_private_temporary(&self.path, self.owner, FILE_BYTES)?;
        let result = storage::write_private_state(&self.path, self.owner, &bytes, FILE_BYTES);
        if let Err(error) = result
            && !storage::private_state_matches(&self.path, &bytes, FILE_BYTES)
        {
            return Err(error).context("save group routes");
        }
        *rows = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddrV6;

    fn id(byte: u8) -> NodeId {
        hex::encode([byte; 32]).parse().unwrap()
    }

    #[test]
    fn saved_group_routes_enforce_both_bounds_on_write_and_read() {
        let directory = super::super::tests::TestDirectory(
            std::env::temp_dir().join(format!("pw-test-{}", Uuid::new_v4())),
        );
        storage::private_directory(&directory.0).unwrap();
        let control = directory.0.join("control.sock");
        let owner = id(200);
        let store = ScopedRoutes::open(&control, owner, false).unwrap();
        let via = SocketAddr::V6(SocketAddrV6::new([0xabcd; 8].into(), u16::MAX, 0, u32::MAX));
        // Exercise the longest address encoding at the full row count.
        let full = (1..=MAX_GROUPS)
            .flat_map(|group| {
                (1..=MAX_MEMBERS).map(move |peer| ((id(group as u8), id(peer as u8)), via))
            })
            .collect::<Routes>();
        let mut almost_full = full.clone();
        let last = (id(MAX_GROUPS as u8), id(MAX_MEMBERS as u8));
        almost_full.remove(&last);
        store
            .save(&mut store.rows.lock().unwrap(), almost_full)
            .unwrap();
        store.set(last.0, last.1, via, || Ok(())).unwrap();
        assert_eq!(store.pairs().len(), MAX_GROUPS * MAX_MEMBERS);
        for (group, peer, error) in [
            (1, MAX_MEMBERS + 1, "group route member limit reached"),
            (MAX_GROUPS + 1, 1, "group route group limit reached"),
        ] {
            let group = id(group as u8);
            let peer = id(peer as u8);
            assert_eq!(
                store
                    .set(group, peer, via, || Ok(()))
                    .unwrap_err()
                    .to_string(),
                error
            );
            let mut file: RouteFile = storage::read_private_json(&store.path, FILE_BYTES)
                .unwrap()
                .unwrap();
            // Keep the invalid fixture under the byte limit so it reaches the row checks.
            file.routes.retain(|(g, p, _)| (*g, *p) != (id(2), id(2)));
            file.routes.push((group, peer, via));
            let bytes = serde_json::to_vec(&file).unwrap();
            storage::write_private_state(&store.path, owner, &bytes, FILE_BYTES).unwrap();
            assert!(
                matches!(ScopedRoutes::open(&control, owner, false), Err(e) if e.to_string() == error)
            );
            store.save(&mut Routes::new(), full.clone()).unwrap();
        }
        let reopened = ScopedRoutes::open(&control, owner, false).unwrap();
        assert_eq!(reopened.pairs(), store.pairs());
        assert_eq!(reopened.get(id(1), id(1)), Some(via));
    }
}
