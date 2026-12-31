//! Private, versioned internet policy. The host serializes changes with check results.
use pathweft_node::internet::{
    qualify::Qualification, retry::RelaySelectionPolicy, url_policy::ApprovedRelay,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::Path,
};

pub type Outcome<T> = Result<T, &'static str>;
pub const FAILED: &str = "failed";
pub(super) const DEFAULT_RELAYS: [&str; 3] = [
    "wss://nos.lol/",
    "wss://relay.primal.net/",
    "wss://nostr.mom/",
];

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub version: u64,
    pub revision: u64,
    pub enabled: bool,
    pub enrolled: bool,
    /// The removed "Use mobile data" switch (D-121): nothing reads it. It is
    /// always written as true, because 0.3.22 requires the field.
    pub mobile_data: bool,
    pub custom_only: bool,
    pub relays: Vec<Entry>,
}
#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Default,
    Custom,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub url: String,
    pub source: Source,
    pub check: Check,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry: Option<Retry>,
}
#[derive(Serialize, Deserialize)]
pub struct Retry {
    failures: u32,
    pub after: u64,
    /// An open relay answered NotStored or Unreadable once: it stays open until
    /// a second check agrees, since moving off it prompts every contact.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suspect: bool,
}
#[derive(Serialize, Deserialize, Default)]
pub struct Check {
    pub verdict: Verdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}
#[derive(Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    #[default]
    Unchecked,
    Open,
    AuthOneKey,
    Refused,
    NotStored,
    Unreadable,
}
impl Entry {
    fn new(url: String, source: Source) -> Self {
        Self {
            url,
            source,
            check: Check::default(),
            retry: None,
        }
    }
    pub fn due(&self, now: u64) -> bool {
        if let Some(r) = &self.retry {
            return now >= r.after;
        }
        self.check.verdict == Verdict::Unchecked
            || (self.check.verdict == Verdict::Open
                && now.saturating_sub(self.check.at.unwrap_or_default()) >= 7 * 86400)
    }
    pub fn record(&mut self, result: Option<Qualification>, now: u64) {
        let suspect = self.retry.as_ref().is_some_and(|r| r.suspect);
        let doubt = matches!(
            result,
            Some(Qualification::NotStored | Qualification::Unreadable(_))
        ) && self.check.verdict == Verdict::Open
            && !suspect;
        if result.is_none() || doubt {
            // A new doubt starts the count again, so its confirming check and
            // the ones after a transient failure come soon.
            let failures = match &self.retry {
                Some(r) if !doubt => r.failures.saturating_add(1),
                _ => 1,
            };
            let delay = match failures {
                1 => 600,
                2 => 3600,
                3 => 21600,
                _ => 86400,
            };
            self.retry = Some(Retry {
                failures,
                after: now.saturating_add(delay),
                suspect: suspect || doubt,
            });
            return;
        }
        let Some(value) = result else { return };
        self.retry = None;
        let (verdict, reason) = match value {
            Qualification::Open => (Verdict::Open, None),
            Qualification::AuthOneKey => (Verdict::AuthOneKey, None),
            Qualification::NotStored => (Verdict::NotStored, None),
            Qualification::Refused(s) => (Verdict::Refused, Some(s)),
            Qualification::Unreadable(s) => (Verdict::Unreadable, Some(s)),
        };
        self.check = Check {
            verdict,
            at: Some(now),
            reason,
        };
    }
}
pub fn approved(url: &str, network: String) -> Outcome<ApprovedRelay> {
    ApprovedRelay::new(url, &[url.to_owned()], network, None).map_err(|_| "bad_relay_url")
}
/// How many relays an invite or descriptor names: peers publish to two of them.
pub const ADVERTISED_RELAYS: usize = 3;
impl Policy {
    pub fn load(root: &Path) -> Outcome<Self> {
        let file = root.join("settings.json");
        let mut p = Self {
            version: 1,
            ..Default::default()
        };
        match fs::read(&file) {
            Ok(bytes) => {
                let value = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default();
                if value["version"].as_u64().is_some_and(|v| v > 1) {
                    return Err("settings_newer");
                }
                match serde_json::from_slice::<Self>(&bytes) {
                    Ok(saved)
                        if saved.version == 1
                            && saved
                                .relays
                                .iter()
                                .all(|r| approved(&r.url, String::new()).is_ok()) =>
                    {
                        p = saved
                    }
                    _ => fs::rename(&file, root.join("settings.json.bad")).map_err(|_| FAILED)?,
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(FAILED),
        }
        p.mobile_data = true;
        p.relays
            .retain(|r| r.source == Source::Custom || DEFAULT_RELAYS.contains(&r.url.as_str()));
        for url in DEFAULT_RELAYS {
            if !p.contains(url) {
                p.relays.push(Entry::new(url.into(), Source::Default))
            }
        }
        Ok(p)
    }
    pub fn save(&mut self, root: &Path) -> Outcome<u64> {
        self.revision = self.revision.checked_add(1).ok_or(FAILED)?;
        self.write(root)?;
        Ok(self.revision)
    }
    /// Write without a new revision: for check bookkeeping that leaves the
    /// eligible set alone, so the service keeps its generation.
    pub fn write(&self, root: &Path) -> Outcome<()> {
        let write = || -> std::io::Result<()> {
            fs::create_dir_all(root)?;
            let tmp = root.join("settings.json.tmp");
            let mut options = OpenOptions::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match fs::remove_file(&tmp) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            let mut f = options.write(true).create_new(true).open(&tmp)?;
            f.write_all(&serde_json::to_vec(self)?)?;
            f.sync_all()?;
            fs::rename(tmp, root.join("settings.json"))?;
            File::open(root)?.sync_all()
        };
        write().map_err(|_| FAILED)
    }
    pub fn require(&self, revision: u64) -> Outcome<()> {
        if revision != self.revision {
            Err("stale")
        } else {
            Ok(())
        }
    }
    /// Whether any relay was ever checked, which happens only while internet
    /// chat is on.
    pub fn was_checked(&self) -> bool {
        self.relays
            .iter()
            .any(|r| r.check.at.is_some() || r.retry.is_some())
    }
    pub fn contains(&self, url: &str) -> bool {
        self.relays.iter().any(|r| r.url == url)
    }
    pub fn add(&mut self, url: String) -> Outcome<()> {
        approved(&url, String::new())?;
        if self.contains(&url) {
            return Err("relay_exists");
        }
        if self
            .relays
            .iter()
            .filter(|r| r.source == Source::Custom)
            .count()
            >= 8
        {
            return Err("too_many_relays");
        }
        self.relays.push(Entry::new(url, Source::Custom));
        Ok(())
    }
    pub fn remove(&mut self, url: &str) -> Outcome<()> {
        let i = self
            .relays
            .iter()
            .position(|r| r.url == url)
            .ok_or("no_relay")?;
        if self.relays[i].source == Source::Default {
            return Err("default_relay");
        }
        self.relays.remove(i);
        Ok(())
    }
    pub fn allowed(&self, r: &Entry) -> bool {
        !self.custom_only || r.source == Source::Custom
    }
    pub fn eligible(&self) -> Vec<String> {
        [Source::Custom, Source::Default]
            .into_iter()
            .flat_map(|source| {
                self.relays.iter().filter(move |r| {
                    r.source == source && self.allowed(r) && r.check.verdict == Verdict::Open
                })
            })
            .map(|r| r.url.clone())
            .collect()
    }
    pub fn active(&self, needed: &std::collections::BTreeSet<String>, now: u64) -> Vec<String> {
        let mut urls = self.eligible();
        // Stable within each tier. Keep three preferred readers and cycle
        // the other two slots only when actual demand exceeds the cap.
        urls.sort_by_key(|url| !needed.contains(url));
        let count = urls.iter().take_while(|url| needed.contains(*url)).count();
        if count > 5 {
            // Wall time keeps short-lived service instances on the same rotation.
            let offset = (now / 180) % (count - 3) as u64;
            urls[3..count].rotate_left(offset as usize);
        }
        urls.truncate(5);
        urls
    }
    pub fn advertised(&self) -> Vec<String> {
        // Select by preference first. Signed invites and descriptors require sorted URLs.
        let mut relays = self.eligible();
        relays.truncate(ADVERTISED_RELAYS);
        relays.sort_unstable();
        relays
    }
    /// Built-in default relays a peer's held relay change may silently
    /// name (D-90): the entry must still be present (a removed or
    /// not-yet-loaded default is re-added unchecked) and usable, which is
    /// the same `Open` verdict `eligible` requires. None while internet
    /// chat is off or custom-only is on.
    pub fn default_allowed(&self) -> Vec<String> {
        if !self.enabled || self.custom_only {
            return vec![];
        }
        self.relays
            .iter()
            .filter(|r| {
                DEFAULT_RELAYS.contains(&r.url.as_str()) && r.check.verdict == Verdict::Open
            })
            .map(|r| r.url.clone())
            .collect()
    }
    pub fn selection(&self) -> RelaySelectionPolicy {
        let urls = |source| {
            self.relays
                .iter()
                .filter(|r| r.source == source && r.check.verdict == Verdict::Open)
                .map(|r| r.url.clone())
                .collect()
        };
        RelaySelectionPolicy {
            custom_only: self.custom_only,
            custom: urls(Source::Custom),
            defaults: urls(Source::Default),
        }
    }
}

#[cfg(test)]
#[test]
fn migration_selection_and_retry() {
    let dir = std::env::temp_dir().join(format!("pw-android-{}", uuid::Uuid::new_v4()));
    let mut p = Policy::load(&dir).unwrap();
    p.relays[0].url = "wss://obsolete.example.org/".into();
    p.add("wss://custom.example.org/".into()).unwrap();
    p.save(&dir).unwrap();
    let mut p = Policy::load(&dir).unwrap();
    assert_eq!(p.relays.len(), 4);
    assert!(p.contains(DEFAULT_RELAYS[0]));
    assert!(!p.contains("wss://obsolete.example.org/"));
    for r in &mut p.relays {
        r.record(Some(Qualification::Open), 100);
    }
    assert_eq!(p.advertised().len(), 3);
    assert_eq!(p.eligible()[0], "wss://custom.example.org/");
    p.custom_only = true;
    assert_eq!(p.eligible().len(), 1);
    let r = &mut p.relays[0];
    for delay in [600, 3600, 21600, 86400, 86400] {
        r.record(None, 100);
        assert!(!r.due(99 + delay));
        assert!(r.due(100 + delay));
    }
    assert!(r.check.verdict == Verdict::Open);
    fs::write(dir.join("settings.json"), "{").unwrap();
    assert!(!Policy::load(&dir).unwrap().enabled);
    assert!(dir.join("settings.json.bad").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[test]
fn load_drops_only_a_removed_default_and_keeps_everything_else() {
    // A saved policy with a default relay no longer built in: that entry alone goes;
    // every other entry keeps its order, check result and retry state, and the switches
    // and revision are untouched.
    let dir = std::env::temp_dir().join(format!("pw-android-{}", uuid::Uuid::new_v4()));
    let root = dir.join("internet");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("settings.json"),
        r#"{"version":1,"revision":7,"enabled":true,"enrolled":true,"mobile_data":true,"custom_only":false,"relays":[
            {"url":"wss://nostr.mom/","source":"default","check":{"verdict":"open","at":111}},
            {"url":"wss://offchain.pub/","source":"default","check":{"verdict":"open","at":222},"retry":{"failures":1,"after":999,"suspect":true}},
            {"url":"wss://custom.example.org/","source":"custom","check":{"verdict":"auth_one_key","at":333}},
            {"url":"wss://nos.lol/","source":"default","check":{"verdict":"refused","reason":"banned","at":444}},
            {"url":"wss://relay.primal.net/","source":"default","check":{"verdict":"unchecked"},"retry":{"failures":2,"after":555}}
        ]}"#,
    )
    .unwrap();
    let p = Policy::load(&root).unwrap();
    let urls: Vec<&str> = p.relays.iter().map(|r| r.url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "wss://nostr.mom/",
            "wss://custom.example.org/",
            "wss://nos.lol/",
            "wss://relay.primal.net/",
        ]
    );
    assert_eq!(
        (p.revision, p.enabled, p.enrolled, p.mobile_data),
        (7, true, true, true)
    );
    assert!(!p.custom_only);
    let mom = &p.relays[0];
    assert!(mom.check.verdict == Verdict::Open && mom.check.at == Some(111) && mom.retry.is_none());
    let custom = &p.relays[1];
    assert!(custom.source == Source::Custom && custom.check.verdict == Verdict::AuthOneKey);
    let nos = &p.relays[2];
    assert!(nos.check.verdict == Verdict::Refused && nos.check.reason.as_deref() == Some("banned"));
    assert_eq!(nos.check.at, Some(444));
    let primal = &p.relays[3];
    assert!(primal.check.verdict == Verdict::Unchecked);
    assert!(
        primal
            .retry
            .as_ref()
            .is_some_and(|r| r.after == 555 && !r.suspect)
    );
    // Only the surviving open default is usable and silently acceptable.
    assert_eq!(p.eligible(), ["wss://nostr.mom/".to_owned()]);
    assert_eq!(p.default_allowed(), ["wss://nostr.mom/".to_owned()]);
    let _ = fs::remove_dir_all(dir);
}

#[cfg(test)]
#[test]
fn load_keeps_a_custom_relay_and_it_is_never_a_default() {
    // A custom relay stays with its check and is used like any other custom relay. But
    // it is not a default: a contact's signed change naming it is not in `default_allowed`,
    // so the offer path holds it for the owner's consent like any custom relay (D-90),
    // even while it is open and in use here.
    let dir = std::env::temp_dir().join(format!("pw-android-{}", uuid::Uuid::new_v4()));
    let root = dir.join("internet");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("settings.json"),
        r#"{"version":1,"revision":3,"enabled":true,"enrolled":true,"mobile_data":false,"custom_only":false,"relays":[
            {"url":"wss://offchain.pub/","source":"custom","check":{"verdict":"open","at":777}},
            {"url":"wss://nos.lol/","source":"default","check":{"verdict":"open","at":888}}
        ]}"#,
    )
    .unwrap();
    let mut p = Policy::load(&root).unwrap();
    let kept = p
        .relays
        .iter()
        .find(|r| r.url == "wss://offchain.pub/")
        .unwrap();
    assert!(kept.source == Source::Custom);
    assert!(kept.check.verdict == Verdict::Open && kept.check.at == Some(777));
    assert_eq!(
        p.eligible()[0],
        "wss://offchain.pub/",
        "custom relays come first"
    );
    assert_eq!(p.default_allowed(), ["wss://nos.lol/".to_owned()]);
    assert!(
        !p.default_allowed()
            .contains(&"wss://offchain.pub/".to_owned())
    );
    // Not even as a Default entry (which load would drop) would it count.
    p.relays
        .push(Entry::new("wss://offchain.pub/".into(), Source::Default));
    p.relays
        .last_mut()
        .unwrap()
        .record(Some(Qualification::Open), 999);
    assert!(
        !p.default_allowed()
            .contains(&"wss://offchain.pub/".to_owned())
    );
    let _ = fs::remove_dir_all(dir);
}

#[cfg(test)]
#[test]
fn a_saved_mobile_data_false_no_longer_counts() {
    // A present-format file with mobile_data false loads, counts as allowed, and is
    // written back with the field true (D-121).
    let dir = std::env::temp_dir().join(format!("pw-android-{}", uuid::Uuid::new_v4()));
    let root = dir.join("internet");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("settings.json"),
        r#"{"version":1,"revision":2,"enabled":true,"enrolled":true,"mobile_data":false,"custom_only":false,"relays":[{"url":"wss://nos.lol/","source":"default","check":{"verdict":"open","at":1766900000}},{"url":"wss://relay.primal.net/","source":"default","check":{"verdict":"unchecked"}},{"url":"wss://nostr.mom/","source":"default","check":{"verdict":"unchecked"}}]}"#,
    )
    .unwrap();
    let mut p = Policy::load(&root).unwrap();
    assert!(p.enabled && p.enrolled && p.mobile_data);
    assert_eq!(p.revision, 2);
    assert!(!root.join("settings.json.bad").exists());
    p.save(&root).unwrap();
    let saved = fs::read_to_string(root.join("settings.json")).unwrap();
    assert!(saved.contains(r#""mobile_data":true"#), "{saved}");
    // A phone that never had a file writes the field as true too.
    let fresh = dir.join("fresh");
    Policy::load(&fresh).unwrap().save(&fresh).unwrap();
    let saved = fs::read_to_string(fresh.join("settings.json")).unwrap();
    assert!(saved.contains(r#""mobile_data":true"#), "{saved}");
    let _ = fs::remove_dir_all(dir);
}

#[cfg(test)]
#[test]
fn an_unknown_settings_file_is_set_aside_and_the_defaults_load() {
    let dir = std::env::temp_dir().join(format!("pw-android-{}", uuid::Uuid::new_v4()));
    let root = dir.join("internet");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("settings.json"),
        r#"{"version":0,"revision":9,"enabled":true,"enrolled":true,"mobile_data":false,"custom_only":false,"relays":[]}"#,
    )
    .unwrap();
    let p = Policy::load(&root).unwrap();
    assert!(!p.enabled, "unknown settings do not keep enabled");
    assert_eq!(p.revision, 0);
    assert!(root.join("settings.json.bad").exists());
    // A future version is refused and left untouched.
    let future = r#"{"version":2,"revision":9}"#;
    fs::write(root.join("settings.json"), future).unwrap();
    assert!(matches!(Policy::load(&root), Err("settings_newer")));
    assert_eq!(
        fs::read_to_string(root.join("settings.json")).unwrap(),
        future
    );
    let _ = fs::remove_dir_all(dir);
}

#[cfg(test)]
#[test]
fn default_allowed_follows_the_policy() {
    let dir = std::env::temp_dir().join(format!("pw-android-{}", uuid::Uuid::new_v4()));
    let mut p = Policy::load(&dir).unwrap();
    assert!(
        p.default_allowed().is_empty(),
        "unchecked defaults are not usable"
    );
    p.enabled = true;
    p.relays[0].record(Some(Qualification::Open), 100);
    assert_eq!(p.default_allowed(), vec![DEFAULT_RELAYS[0]]);
    // A usable custom relay is never a default.
    p.add("wss://custom.example.org/".into()).unwrap();
    let custom = p.relays.last_mut().unwrap();
    custom.record(Some(Qualification::Open), 100);
    assert_eq!(p.default_allowed(), vec![DEFAULT_RELAYS[0]]);
    // A default that stops being open stops being allowed.
    p.relays[0].record(Some(Qualification::Refused("no".into())), 200);
    assert!(p.default_allowed().is_empty());
    p.relays[0].record(Some(Qualification::Open), 300);
    p.custom_only = true;
    assert!(
        p.default_allowed().is_empty(),
        "custom-only asks for defaults"
    );
    p.custom_only = false;
    p.enabled = false;
    assert!(p.default_allowed().is_empty(), "off allows nothing");
    let _ = fs::remove_dir_all(dir);
}

#[cfg(test)]
#[test]
fn new_doubt_gets_a_prompt_check_after_transient_failures() {
    let mut e = Entry::new("wss://a.example.org/".into(), Source::Default);
    e.record(Some(Qualification::Open), 0);
    for t in 1..=4 {
        e.record(None, t);
    }
    e.record(Some(Qualification::NotStored), 5);
    assert!(!e.due(604) && e.due(605));
    e.record(None, 605);
    assert!(!e.due(605 + 3599) && e.due(605 + 3600));
}

#[cfg(test)]
#[test]
fn an_open_relay_leaves_service_only_after_two_bad_checks() {
    // Leaving the eligible set moves contacts and asks their owners (Phase 4.1),
    // so one lagging answer must not do it.
    let mut e = Entry::new("wss://a.example.org/".into(), Source::Default);
    e.record(Some(Qualification::Open), 0);
    e.record(Some(Qualification::NotStored), 10);
    assert!(e.check.verdict == Verdict::Open);
    assert!(!e.due(609) && e.due(610), "checked again soon");
    // A temporary failure in between keeps the doubt; a second bad answer decides.
    e.record(None, 610);
    assert!(e.check.verdict == Verdict::Open);
    e.record(Some(Qualification::Unreadable("garbled".into())), 5000);
    assert!(e.check.verdict == Verdict::Unreadable);
    assert!(e.retry.is_none());
    // An open answer clears the doubt, so the next bad one is doubted again.
    let mut f = Entry::new("wss://b.example.org/".into(), Source::Default);
    f.record(Some(Qualification::Open), 0);
    f.record(Some(Qualification::NotStored), 1);
    f.record(Some(Qualification::Open), 700);
    f.record(Some(Qualification::NotStored), 800);
    assert!(f.check.verdict == Verdict::Open);
    // A refusal is a decision of the relay and counts at once.
    f.record(Some(Qualification::Refused("blocked: no".into())), 900);
    assert!(f.check.verdict == Verdict::Refused);
    // A relay that was never open needs no second look.
    let mut g = Entry::new("wss://c.example.org/".into(), Source::Default);
    g.record(Some(Qualification::NotStored), 0);
    assert!(g.check.verdict == Verdict::NotStored);
}

#[cfg(test)]
#[test]
fn active_relays_rotate_only_qualified_demand() {
    let mut p = Policy {
        custom_only: true,
        ..Default::default()
    };
    let urls: Vec<_> = (0..8)
        .map(|i| format!("wss://relay-{i}.example.org/"))
        .collect();
    for url in &urls {
        p.add(url.clone()).unwrap();
    }
    p.relays
        .push(Entry::new(DEFAULT_RELAYS[0].into(), Source::Default));
    for relay in &mut p.relays {
        if relay.url != urls[6] {
            relay.record(Some(Qualification::Open), 100);
        }
    }
    let mut needed = std::collections::BTreeSet::from([
        urls[7].clone(),
        urls[6].clone(),
        DEFAULT_RELAYS[0].into(),
    ]);
    let active = p.active(&needed, 10);
    assert_eq!(active[0], urls[7]);
    assert_eq!(active[1..], urls[..4]);
    needed.extend(urls.iter().cloned());
    assert_eq!(p.active(&needed, 0), p.active(&needed, 179));
    assert_ne!(p.active(&needed, 179), p.active(&needed, 180));
    assert_eq!(p.selection().select(&urls), p.eligible());
    let mut seen = std::collections::BTreeSet::new();
    for round in 0..4 {
        let active = p.active(&needed, round * 180);
        assert_eq!(active.len(), 5);
        assert_eq!(active[..3], urls[..3]);
        seen.extend(active);
    }
    assert_eq!(seen, p.eligible().into_iter().collect());
    assert_eq!(p.advertised(), urls[..3]);
}
