use super::MailboxRelay;
use super::protocol::{Boxed, EXCHANGE_TIMEOUT, Transport};
use super::store::{AccountError, LabelAddedInfo, MAX_INVITE_LABELS, RedeemedInfo, Store};
use anyhow::{Context, Result, bail, ensure};
use pathweft_core::{INVITE_SECRET_BYTES, Identity, PublicKey};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, future::Future, sync::Mutex};
use tokio::time::timeout;
use uuid::Uuid;

pub(crate) const PREFIX: &[u8] = b"PMA1";
const DOMAIN: &str = "pathweft/mailbox/account/v1";
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AccountHello {
    client_key: PublicKey,
    nonce: Uuid,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AccountProtected {
    domain: String,
    client_key: PublicKey,
    challenge: Uuid,
    body: AccountBody,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum AccountBody {
    Challenge {
        session: Uuid,
    },
    Redeem {
        invite_secret: String,
        #[serde(default)]
        initial_labels: Vec<Uuid>,
    },
    AddLabel {
        label: Uuid,
    },
    RemoveLabel {
        label: Uuid,
    },
    ListLabels,
    Redeemed {
        max_labels: u8,
        max_wait_ms: u64,
        labels: Vec<Uuid>,
    },
    LabelAdded {
        label: Uuid,
        count: usize,
        max_labels: u8,
    },
    LabelRemoved {
        label: Uuid,
    },
    Labels {
        labels: Vec<Uuid>,
        max_labels: u8,
        max_wait_ms: u64,
    },
    Error {
        code: String,
    },
}

struct AccountChannel<'a> {
    local: &'a Identity,
    peer: PublicKey,
    client_key: PublicKey,
    challenge: Uuid,
}

impl AccountChannel<'_> {
    fn seal(&self, body: AccountBody) -> Result<Boxed> {
        let plaintext = serde_json::to_vec(&AccountProtected {
            domain: DOMAIN.into(),
            client_key: self.client_key,
            challenge: self.challenge,
            body,
        })?;
        Ok(Boxed(self.local.box_to(self.peer, &plaintext)?))
    }

    fn open(&self, sealed: &Boxed) -> Result<AccountBody> {
        let plaintext = self.local.box_from(self.peer, &sealed.0)?;
        let message: AccountProtected = serde_json::from_slice(&plaintext)?;
        ensure!(
            message.domain == DOMAIN
                && message.client_key == self.client_key
                && message.challenge == self.challenge,
            "mailbox account authentication context mismatch"
        );
        Ok(message.body)
    }
}

struct AccountSession<'a> {
    wire: Transport<'a>,
    channel: AccountChannel<'a>,
}

impl<'a> AccountSession<'a> {
    async fn connect(
        mut wire: Transport<'a>,
        relay: MailboxRelay,
        identity: &'a Identity,
    ) -> std::result::Result<Self, ClientError> {
        ensure_client_identity(relay, identity)?;
        let nonce = Uuid::new_v4();
        let json_bytes = serde_json::to_vec(&AccountHello {
            client_key: identity.public_key(),
            nonce,
        })
        .map_err(|err| ClientError::Other(err.into()))?;
        let mut with_prefix = Vec::with_capacity(PREFIX.len() + json_bytes.len());
        with_prefix.extend_from_slice(PREFIX);
        with_prefix.extend_from_slice(&json_bytes);
        wire.open_bytes(with_prefix.clone(), with_prefix)
            .await
            .map_err(ClientError::Transport)?;

        let mut session = Self {
            wire,
            channel: AccountChannel {
                local: identity,
                peer: relay.public_key,
                client_key: identity.public_key(),
                challenge: nonce,
            },
        };
        let (sealed, _) = session
            .wire
            .receive()
            .await
            .map_err(ClientError::Transport)?;
        let body = session
            .channel
            .open(&sealed)
            .map_err(ClientError::ChallengeFailed)?;
        let AccountBody::Challenge { session: challenge } = body else {
            return Err(ClientError::ChallengeFailed(anyhow::anyhow!(
                "expected mailbox account challenge"
            )));
        };
        if challenge.is_nil() {
            return Err(ClientError::ChallengeFailed(anyhow::anyhow!(
                "invalid mailbox account challenge"
            )));
        }
        session.channel.challenge = challenge;
        Ok(session)
    }

    async fn exchange(
        &mut self,
        body: AccountBody,
    ) -> std::result::Result<AccountBody, ClientError> {
        let sealed = self.channel.seal(body).map_err(ClientError::Other)?;
        self.wire
            .send(sealed, pathweft_core::DEFAULT_HOPS)
            .await
            .map_err(ClientError::Transport)?;
        let (reply, _) = self.wire.receive().await.map_err(ClientError::Transport)?;
        self.channel.open(&reply).map_err(ClientError::Other)
    }
}

#[derive(Debug)]
pub(crate) enum ClientError {
    Rejected(String),
    ChallengeFailed(anyhow::Error),
    Transport(anyhow::Error),
    Other(anyhow::Error),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(code) => write!(f, "relay rejected mailbox request: {code}"),
            Self::ChallengeFailed(err) => write!(f, "relay challenge verification failed: {err:#}"),
            Self::Transport(err) | Self::Other(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for ClientError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RedeemOutcome {
    pub info: RedeemedInfo,
    pub recovered: bool,
}

fn ensure_client_identity(
    relay: MailboxRelay,
    identity: &Identity,
) -> std::result::Result<(), ClientError> {
    if identity.public_key() == relay.public_key {
        return Err(ClientError::Other(anyhow::anyhow!(
            "pickup requires a separate mailbox identity"
        )));
    }
    Ok(())
}

fn parse_lower_hex_secret(
    text: &str,
) -> std::result::Result<[u8; INVITE_SECRET_BYTES], AccountError> {
    if text.len() != 32
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(AccountError::InvalidRequest);
    }
    let mut secret = [0_u8; INVITE_SECRET_BYTES];
    hex::decode_to_slice(text, &mut secret).map_err(|_| AccountError::InvalidRequest)?;
    if secret == [0_u8; INVITE_SECRET_BYTES] {
        return Err(AccountError::InvalidRequest);
    }
    Ok(secret)
}

/// Serves one `PMA1` exchange. Returns `Ok(Some(client_key))` only when a brand-new
/// mailbox account was atomically redeemed and confirmed.
/// The relay's answer to one authenticated account request from `client_key`, and the key a
/// successful `Redeem` registered. Shared by `serve` and the fuzz entry point.
fn account_reply(
    store: &Mutex<Store>,
    client_key: PublicKey,
    body: AccountBody,
) -> Result<(AccountBody, Option<PublicKey>)> {
    let mut redeemed_key = None;
    let reply = match body {
        AccountBody::Redeem {
            invite_secret,
            initial_labels,
        } => {
            // No relay-wide failed-redeem lockout (security review SR-4, 22 Nov 2026): a 128-bit
            // secret cannot be guessed, and a shared limit let anyone block every redemption.
            match parse_lower_hex_secret(&invite_secret).and_then(|secret| {
                store
                    .lock()
                    .unwrap()
                    .redeem_invite(client_key, &secret, &initial_labels)
            }) {
                Ok(info) => {
                    redeemed_key = Some(client_key);
                    AccountBody::Redeemed {
                        max_labels: info.max_labels,
                        max_wait_ms: info.max_wait_ms,
                        labels: info.labels,
                    }
                }
                Err(err) => AccountBody::Error {
                    code: err.code().into(),
                },
            }
        }
        AccountBody::AddLabel { label } => {
            match store.lock().unwrap().add_label(client_key, label) {
                Ok(info) => AccountBody::LabelAdded {
                    label: info.label,
                    count: info.count,
                    max_labels: info.max_labels,
                },
                Err(err) => AccountBody::Error {
                    code: err.code().into(),
                },
            }
        }
        AccountBody::RemoveLabel { label } => {
            match store.lock().unwrap().remove_label(client_key, label) {
                Ok(()) => AccountBody::LabelRemoved { label },
                Err(err) => AccountBody::Error {
                    code: err.code().into(),
                },
            }
        }
        AccountBody::ListLabels => match store.lock().unwrap().list_labels(client_key) {
            Ok(info) => AccountBody::Labels {
                labels: info.labels,
                max_labels: info.max_labels,
                max_wait_ms: info.max_wait_ms,
            },
            Err(err) => AccountBody::Error {
                code: err.code().into(),
            },
        },
        _ => bail!("unexpected mailbox account request"),
    };
    Ok((reply, redeemed_key))
}

/// Fuzzing only: one line from an account client that authenticated with its own key. A literal
/// `@INVITE@` stands for the relay's real invite secret, which the fuzzer cannot guess.
#[cfg(fuzzing)]
pub(crate) fn fuzz_line(
    store: &Mutex<Store>,
    client_key: PublicKey,
    invite_hex: &str,
    line: &[u8],
) {
    let _ = serde_json::from_slice::<AccountHello>(line);
    let text = String::from_utf8_lossy(line).replace("@INVITE@", invite_hex);
    if let Ok(body) = serde_json::from_str::<AccountBody>(&text) {
        let _ = account_reply(store, client_key, body);
    }
}

/// Fuzzing only: example account requests, one per line.
#[cfg(fuzzing)]
pub(crate) fn fuzz_seed_lines(label: Uuid) -> Vec<String> {
    [
        AccountBody::Redeem {
            invite_secret: "@INVITE@".into(),
            initial_labels: vec![label],
        },
        AccountBody::AddLabel {
            label: Uuid::from_u128(9),
        },
        AccountBody::ListLabels,
        AccountBody::RemoveLabel { label },
    ]
    .iter()
    .map(|body| serde_json::to_string(body).unwrap())
    .collect()
}

pub(crate) async fn serve(
    wire: Transport<'_>,
    identity: &Identity,
    store: &Mutex<Store>,
    hello_bytes: &[u8],
) -> Result<Option<PublicKey>> {
    let hello: AccountHello = serde_json::from_slice(hello_bytes)?;
    ensure!(
        !hello.nonce.is_nil() && hello.client_key.node_id() != identity.id(),
        "invalid mailbox account hello"
    );
    let mut session = AccountSession {
        wire,
        channel: AccountChannel {
            local: identity,
            peer: hello.client_key,
            client_key: hello.client_key,
            challenge: hello.nonce,
        },
    };
    let challenge = Uuid::new_v4();
    let sealed_challenge = session
        .channel
        .seal(AccountBody::Challenge { session: challenge })?;
    session
        .wire
        .send(sealed_challenge, pathweft_core::DEFAULT_HOPS)
        .await?;
    session.channel.challenge = challenge;
    let (sealed_req, _) = session.wire.receive().await?;
    let body = session.channel.open(&sealed_req)?;

    let (reply, redeemed_key) = account_reply(store, hello.client_key, body)?;

    let sealed_reply = session.channel.seal(reply)?;
    session
        .wire
        .send(sealed_reply, pathweft_core::DEFAULT_HOPS)
        .await?;
    session.wire.close().await;
    Ok(redeemed_key)
}

pub(crate) async fn redeem(
    wire: Transport<'_>,
    relay: MailboxRelay,
    identity: &Identity,
    secret: &[u8; INVITE_SECRET_BYTES],
    initial_labels: &[Uuid],
) -> std::result::Result<RedeemedInfo, ClientError> {
    if initial_labels.len() > MAX_INVITE_LABELS as usize {
        return Err(ClientError::Other(anyhow::anyhow!(
            "initial labels exceed limit of {MAX_INVITE_LABELS}"
        )));
    }
    let mut seen = HashSet::with_capacity(initial_labels.len());
    for &label in initial_labels {
        if label.is_nil() || !seen.insert(label) {
            return Err(ClientError::Other(anyhow::anyhow!(
                "initial labels must be distinct non-nil UUIDs"
            )));
        }
    }
    match timeout(EXCHANGE_TIMEOUT, async {
        let mut session = AccountSession::connect(wire, relay, identity).await?;
        let reply = session
            .exchange(AccountBody::Redeem {
                invite_secret: hex::encode(secret),
                initial_labels: initial_labels.to_vec(),
            })
            .await?;
        session.wire.close().await;
        match reply {
            AccountBody::Redeemed {
                max_labels,
                max_wait_ms,
                labels,
            } => Ok(RedeemedInfo {
                max_labels,
                max_wait_ms,
                labels,
            }),
            AccountBody::Error { code } => Err(ClientError::Rejected(code)),
            _ => Err(ClientError::Other(anyhow::anyhow!(
                "unexpected mailbox redeem reply"
            ))),
        }
    })
    .await
    {
        Ok(res) => res,
        Err(_) => Err(ClientError::Transport(anyhow::anyhow!(
            "mailbox redeem timed out"
        ))),
    }
}

pub(crate) async fn add_label(
    wire: Transport<'_>,
    relay: MailboxRelay,
    identity: &Identity,
    label: Uuid,
) -> std::result::Result<LabelAddedInfo, ClientError> {
    if label.is_nil() {
        return Err(ClientError::Other(anyhow::anyhow!("label must not be nil")));
    }
    match timeout(EXCHANGE_TIMEOUT, async {
        let mut session = AccountSession::connect(wire, relay, identity).await?;
        let reply = session.exchange(AccountBody::AddLabel { label }).await?;
        session.wire.close().await;
        match reply {
            AccountBody::LabelAdded {
                label: returned,
                count,
                max_labels,
            } if returned == label => Ok(LabelAddedInfo {
                label: returned,
                count,
                max_labels,
            }),
            AccountBody::Error { code } => Err(ClientError::Rejected(code)),
            _ => Err(ClientError::Other(anyhow::anyhow!(
                "unexpected mailbox add_label reply"
            ))),
        }
    })
    .await
    {
        Ok(res) => res,
        Err(_) => Err(ClientError::Transport(anyhow::anyhow!(
            "mailbox add_label timed out"
        ))),
    }
}

pub(crate) async fn remove_label(
    wire: Transport<'_>,
    relay: MailboxRelay,
    identity: &Identity,
    label: Uuid,
) -> std::result::Result<(), ClientError> {
    if label.is_nil() {
        return Err(ClientError::Other(anyhow::anyhow!("label must not be nil")));
    }
    match timeout(EXCHANGE_TIMEOUT, async {
        let mut session = AccountSession::connect(wire, relay, identity).await?;
        let reply = session.exchange(AccountBody::RemoveLabel { label }).await?;
        session.wire.close().await;
        match reply {
            AccountBody::LabelRemoved { label: returned } if returned == label => Ok(()),
            AccountBody::Error { code } => Err(ClientError::Rejected(code)),
            _ => Err(ClientError::Other(anyhow::anyhow!(
                "unexpected mailbox remove_label reply"
            ))),
        }
    })
    .await
    {
        Ok(res) => res,
        Err(_) => Err(ClientError::Transport(anyhow::anyhow!(
            "mailbox remove_label timed out"
        ))),
    }
}

pub(crate) async fn list_labels(
    wire: Transport<'_>,
    relay: MailboxRelay,
    identity: &Identity,
) -> std::result::Result<RedeemedInfo, ClientError> {
    match timeout(EXCHANGE_TIMEOUT, async {
        let mut session = AccountSession::connect(wire, relay, identity).await?;
        let reply = session.exchange(AccountBody::ListLabels).await?;
        session.wire.close().await;
        match reply {
            AccountBody::Labels {
                labels,
                max_labels,
                max_wait_ms,
            } => Ok(RedeemedInfo {
                max_labels,
                max_wait_ms,
                labels,
            }),
            AccountBody::Error { code } => Err(ClientError::Rejected(code)),
            _ => Err(ClientError::Other(anyhow::anyhow!(
                "unexpected mailbox list_labels reply"
            ))),
        }
    })
    .await
    {
        Ok(res) => res,
        Err(_) => Err(ClientError::Transport(anyhow::anyhow!(
            "mailbox list_labels timed out"
        ))),
    }
}

/// Redeems an invite card, automatically recovering via `ListLabels` + idempotent
/// `AddLabel` if the `Redeemed` reply was lost or uncertain.
pub(crate) async fn redeem_with_recovery<'a, F, Fut>(
    mut connect: F,
    relay: MailboxRelay,
    identity: &Identity,
    secret: &[u8; INVITE_SECRET_BYTES],
    initial_labels: &[Uuid],
) -> Result<RedeemOutcome>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Transport<'a>>>,
{
    let wire = connect().await?;
    match redeem(wire, relay, identity, secret, initial_labels).await {
        Ok(info) => Ok(RedeemOutcome {
            info,
            recovered: false,
        }),
        Err(ClientError::Transport(err)) => {
            recover_via_list_labels(&mut connect, relay, identity, initial_labels, &err, false)
                .await
        }
        Err(ClientError::Rejected(code)) if code == "invite_invalid" => {
            recover_via_list_labels(
                &mut connect,
                relay,
                identity,
                initial_labels,
                &anyhow::anyhow!("relay rejected mailbox request: invite_invalid"),
                true,
            )
            .await
        }
        Err(other) => Err(anyhow::Error::new(other)),
    }
}

async fn recover_via_list_labels<'a, F, Fut>(
    connect: &mut F,
    relay: MailboxRelay,
    identity: &Identity,
    initial_labels: &[Uuid],
    original_err: &anyhow::Error,
    relay_refused_invite: bool,
) -> Result<RedeemOutcome>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Transport<'a>>>,
{
    let wire = connect().await.with_context(|| {
        format!("initial redeem failed ({original_err:#}); recovery connect failed")
    })?;
    match list_labels(wire, relay, identity).await {
        Ok(mut info) => {
            for &label in initial_labels {
                if !info.labels.contains(&label) {
                    let add_wire = connect().await?;
                    add_label(add_wire, relay, identity, label).await?;
                    info.labels.push(label);
                }
            }
            info.labels.sort();
            Ok(RedeemOutcome {
                info,
                recovered: true,
            })
        }
        // The relay looked at the invite and refused it, and holds no account for this key.
        Err(ClientError::Rejected(code)) if code == "mailbox_unknown" && relay_refused_invite => {
            bail!("invite could not be redeemed (invalid, expired, revoked, or already used)");
        }
        // The connection failed and the relay holds no account for this key: the redemption did
        // not complete, so the invite was not used by this attempt (review V-1, S-24).
        Err(ClientError::Rejected(code)) if code == "mailbox_unknown" => {
            bail!(
                "mailbox invite redemption did not complete ({original_err:#}); the relay has no \
                 mailbox for this key, so this attempt did not use the invite: try again"
            );
        }
        Err(err) => {
            bail!("redeem recovery failed after {original_err:#}: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mailbox::MailboxConfig;
    use crate::{storage, wire};
    use std::{
        fs,
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    use tokio::net::{TcpListener, TcpStream};

    struct Directory(PathBuf);
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    async fn spawn_relay(
        relay_id: Arc<Identity>,
        store: Arc<Mutex<Store>>,
        handle_count: usize,
    ) -> (MailboxRelay, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let target = MailboxRelay {
            address: Some(addr),
            public_key: relay_id.public_key(),
        };
        let task = tokio::spawn(async move {
            for _ in 0..handle_count {
                let (mut stream, _) = listener.accept().await.unwrap();
                let bytes = wire::read_bytes(&mut stream).await.unwrap();
                let hello = bytes.strip_prefix(PREFIX).unwrap();
                let _ = serve(Transport::Direct(stream), &relay_id, &store, hello).await;
            }
        });
        (target, task)
    }

    fn temp_store(owner_node: pathweft_core::NodeId) -> (Directory, Arc<Mutex<Store>>) {
        let dir = Directory(std::env::temp_dir().join(format!("pw-pma-{}", Uuid::new_v4())));
        storage::private_directory(&dir.0).unwrap();
        let store = Store::open(
            &dir.0.join("relay.sock"),
            owner_node,
            MailboxConfig {
                max_wait_ms: 86_400_000,
                trusted_wall_clock: true,
                idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
            },
        )
        .unwrap();
        (dir, Arc::new(Mutex::new(store)))
    }

    #[tokio::test]
    async fn full_redeem_label_lifecycle_and_uniform_invalid_errors() {
        let relay = Arc::new(Identity::generate().unwrap());
        let client = Identity::generate().unwrap();
        let (_dir, store) = temp_store(relay.id());

        let (_, valid_sec) = store
            .lock()
            .unwrap()
            .create_invite(Some(3), None, false, None, Some("friend".into()))
            .unwrap();
        let (revoked_meta, revoked_sec) = store
            .lock()
            .unwrap()
            .create_invite(None, None, false, None, None)
            .unwrap();
        store
            .lock()
            .unwrap()
            .revoke_invite(&revoked_meta.id)
            .unwrap();

        let (target, server) = spawn_relay(relay, store.clone(), 10).await;
        let conn = || async move {
            Ok::<_, anyhow::Error>(Transport::Direct(
                TcpStream::connect(target.address.unwrap()).await?,
            ))
        };

        // Wrong secret and revoked invite both produce uniform "invite_invalid".
        let wrong_sec = [0x42_u8; 16];
        let err1 = redeem(conn().await.unwrap(), target, &client, &wrong_sec, &[])
            .await
            .unwrap_err();
        let err2 = redeem(conn().await.unwrap(), target, &client, &revoked_sec, &[])
            .await
            .unwrap_err();
        assert!(matches!(&err1, ClientError::Rejected(c) if c == "invite_invalid"));
        assert_eq!(format!("{err1}"), format!("{err2}"));

        // Redeem valid invite with 1 initial label, then add/remove/list idempotently.
        let l1 = Uuid::new_v4();
        let l2 = Uuid::new_v4();
        let out = redeem(conn().await.unwrap(), target, &client, &valid_sec, &[l1])
            .await
            .unwrap();
        assert_eq!(out.labels, vec![l1]);
        assert_eq!(out.max_labels, 3);

        // Second redemption of already-redeemed invite fails with "invite_invalid".
        let other_client = Identity::generate().unwrap();
        let err3 = redeem(
            conn().await.unwrap(),
            target,
            &other_client,
            &valid_sec,
            &[],
        )
        .await
        .unwrap_err();
        assert!(matches!(err3, ClientError::Rejected(ref c) if c == "invite_invalid"));

        let added = add_label(conn().await.unwrap(), target, &client, l2)
            .await
            .unwrap();
        assert_eq!(added.count, 2);
        // Idempotent repeat.
        assert_eq!(
            add_label(conn().await.unwrap(), target, &client, l2)
                .await
                .unwrap()
                .count,
            2
        );
        let listed = list_labels(conn().await.unwrap(), target, &client)
            .await
            .unwrap();
        let mut expected = vec![l1, l2];
        expected.sort();
        assert_eq!(listed.labels, expected);

        remove_label(conn().await.unwrap(), target, &client, l1)
            .await
            .unwrap();
        // Idempotent repeat.
        remove_label(conn().await.unwrap(), target, &client, l1)
            .await
            .unwrap();
        assert_eq!(
            list_labels(conn().await.unwrap(), target, &client)
                .await
                .unwrap()
                .labels,
            vec![l2]
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn fake_relay_challenge_failure_never_receives_invite_secret() {
        let real_relay = Identity::generate().unwrap();
        let fake_relay = Identity::generate().unwrap();
        let client = Identity::generate().unwrap();
        let secret = [0x99_u8; 16];

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = MailboxRelay {
            address: Some(listener.local_addr().unwrap()),
            // Client expects real_relay.public_key()!
            public_key: real_relay.public_key(),
        };
        let frames_after_challenge = Arc::new(AtomicUsize::new(0));
        let seen_after = frames_after_challenge.clone();
        let fake = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let bytes = wire::read_bytes(&mut stream).await.unwrap();
            let hello: AccountHello =
                serde_json::from_slice(bytes.strip_prefix(PREFIX).unwrap()).unwrap();
            let channel = AccountChannel {
                local: &fake_relay,
                peer: hello.client_key,
                client_key: hello.client_key,
                challenge: hello.nonce,
            };
            let challenge_box = channel
                .seal(AccountBody::Challenge {
                    session: Uuid::new_v4(),
                })
                .unwrap();
            wire::write(&mut stream, &challenge_box).await.unwrap();
            // Client must abort here without ever sending the Redeem frame!
            if wire::read_bytes(&mut stream).await.is_ok() {
                seen_after.fetch_add(1, Ordering::Relaxed);
            }
        });

        let wire = Transport::Direct(TcpStream::connect(target.address.unwrap()).await.unwrap());
        let err = redeem(wire, target, &client, &secret, &[])
            .await
            .unwrap_err();
        assert!(matches!(err, ClientError::ChallengeFailed(_)), "{err:?}");
        fake.await.unwrap();
        assert_eq!(frames_after_challenge.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn dropped_redeemed_reply_recovers_via_list_labels() {
        let relay = Arc::new(Identity::generate().unwrap());
        let client = Identity::generate().unwrap();
        let (_dir, store) = temp_store(relay.id());
        let (_, secret) = store
            .lock()
            .unwrap()
            .create_invite(Some(4), None, false, None, None)
            .unwrap();
        let (real_target, real_server) = spawn_relay(relay, store.clone(), 2).await;

        // Proxy forwards hello, challenge, redeem to relay (so relay commits!), then drops the Redeemed reply.
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_target = MailboxRelay {
            address: Some(proxy.local_addr().unwrap()),
            public_key: real_target.public_key,
        };
        let proxy_task = tokio::spawn(async move {
            // Connection 1: drop reply after relay writes Redeemed.
            let (mut c1, _) = proxy.accept().await.unwrap();
            let mut r1 = TcpStream::connect(real_target.address.unwrap())
                .await
                .unwrap();
            wire::write_bytes(&mut r1, &wire::read_bytes(&mut c1).await.unwrap())
                .await
                .unwrap(); // AccountHello
            wire::write_bytes(&mut c1, &wire::read_bytes(&mut r1).await.unwrap())
                .await
                .unwrap(); // Challenge
            wire::write_bytes(&mut r1, &wire::read_bytes(&mut c1).await.unwrap())
                .await
                .unwrap(); // Redeem
            let _redeemed = wire::read_bytes(&mut r1).await.unwrap(); // committed on relay, dropped before client!
            drop(c1);

            // Connection 2: forward ListLabels exchange cleanly.
            let (mut c2, _) = proxy.accept().await.unwrap();
            let mut r2 = TcpStream::connect(real_target.address.unwrap())
                .await
                .unwrap();
            wire::write_bytes(&mut r2, &wire::read_bytes(&mut c2).await.unwrap())
                .await
                .unwrap();
            wire::write_bytes(&mut c2, &wire::read_bytes(&mut r2).await.unwrap())
                .await
                .unwrap();
            wire::write_bytes(&mut r2, &wire::read_bytes(&mut c2).await.unwrap())
                .await
                .unwrap();
            wire::write_bytes(&mut c2, &wire::read_bytes(&mut r2).await.unwrap())
                .await
                .unwrap();
        });

        let label = Uuid::new_v4();
        let outcome = redeem_with_recovery(
            || async move {
                Ok(Transport::Direct(
                    TcpStream::connect(proxy_target.address.unwrap()).await?,
                ))
            },
            proxy_target,
            &client,
            &secret,
            &[label],
        )
        .await
        .unwrap();
        assert!(outcome.recovered);
        assert_eq!(outcome.info.labels, vec![label]);
        proxy_task.await.unwrap();
        real_server.await.unwrap();
    }

    /// Review finding V-1 (S-24): a connection that drops before the `Redeem` reaches the relay
    /// was reported as an invite that "could not be redeemed (invalid, expired, revoked, or
    /// already used)", although the invite is unused and a retry succeeds. That message now needs
    /// the relay's own `invite_invalid`; a lost connection says the attempt did not complete.
    #[tokio::test]
    async fn a_drop_before_the_redeem_arrives_is_not_reported_as_a_dead_invite() {
        let relay = Arc::new(Identity::generate().unwrap());
        let client = Identity::generate().unwrap();
        let (_dir, store) = temp_store(relay.id());
        let (_, secret) = store
            .lock()
            .unwrap()
            .create_invite(Some(4), None, false, None, None)
            .unwrap();
        // The relay answers the recovery's ListLabels, then the retry's Redeem.
        let (real_target, real_server) = spawn_relay(relay, store.clone(), 2).await;
        // The first connection reaches a listener that reads the hello and drops the connection,
        // as a lost link would, before any Redeem is sent.
        let dropper = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dropper_address = dropper.local_addr().unwrap();
        let dropper_task = tokio::spawn(async move {
            let (mut stream, _) = dropper.accept().await.unwrap();
            let _ = wire::read_bytes(&mut stream).await;
        });
        let attempts = AtomicUsize::new(0);
        let real_address = real_target.address.unwrap();
        let error = redeem_with_recovery(
            || {
                let address = if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    dropper_address
                } else {
                    real_address
                };
                async move { Ok(Transport::Direct(TcpStream::connect(address).await?)) }
            },
            real_target,
            &client,
            &secret,
            &[],
        )
        .await
        .unwrap_err()
        .to_string();
        dropper_task.await.unwrap();
        // The invite is still unused, and a retry redeems it.
        assert_eq!(store.lock().unwrap().list_invites().unwrap().len(), 1);
        let retry = Transport::Direct(TcpStream::connect(real_address).await.unwrap());
        assert!(
            redeem(retry, real_target, &client, &secret, &[])
                .await
                .is_ok()
        );
        real_server.await.unwrap();
        assert!(
            !error.contains("invalid, expired, revoked, or already used"),
            "a transient failure was reported as a dead invite: {error}"
        );
        assert!(
            error.contains("did not complete") && error.contains("try again"),
            "{error}"
        );
    }

    /// S-24: an invite the relay itself refused, with no mailbox for this key, is still reported
    /// as dead.
    #[tokio::test]
    async fn an_invite_the_relay_refused_is_still_reported_as_dead() {
        let relay = Arc::new(Identity::generate().unwrap());
        let client = Identity::generate().unwrap();
        let (_dir, store) = temp_store(relay.id());
        // Redeem with a wrong secret, then the recovery's ListLabels.
        let (target, server) = spawn_relay(relay, store, 2).await;
        let address = target.address.unwrap();
        let error = redeem_with_recovery(
            || async move { Ok(Transport::Direct(TcpStream::connect(address).await?)) },
            target,
            &client,
            &[0x42; 16],
            &[],
        )
        .await
        .unwrap_err()
        .to_string();
        server.await.unwrap();
        assert_eq!(
            error,
            "invite could not be redeemed (invalid, expired, revoked, or already used)"
        );
    }

    #[test]
    fn max_redeem_and_labels_frames_stay_well_within_wire_limit() {
        let client = Identity::generate().unwrap();
        let relay = Identity::generate().unwrap();
        let channel = AccountChannel {
            local: &client,
            peer: relay.public_key(),
            client_key: client.public_key(),
            challenge: Uuid::new_v4(),
        };
        let labels: Vec<Uuid> = (0..16).map(|_| Uuid::new_v4()).collect();
        for body in [
            AccountBody::Redeem {
                invite_secret: "aa".repeat(16),
                initial_labels: labels.clone(),
            },
            AccountBody::Labels {
                labels,
                max_labels: 16,
                max_wait_ms: crate::mailbox::MAX_WAIT_MS,
            },
        ] {
            let size = serde_json::to_vec(&channel.seal(body).unwrap())
                .unwrap()
                .len();
            assert!(
                size <= wire::MAX_FRAME_BYTES,
                "PMA1 frame {size} bytes exceeded MAX_FRAME_BYTES"
            );
        }
    }

    /// SR-4 (security review 2026-11-22, fixed by removing the relay-wide failed-redeem lockout):
    /// wrong guesses from any identity neither consume a valid invite nor lock anyone out.
    #[tokio::test]
    async fn sr4_failed_redeem_flood_does_not_lock_out_a_valid_invite() {
        const GUESSES: usize = 20;
        let relay = Arc::new(Identity::generate().unwrap());
        let attacker = Identity::generate().unwrap();
        let legit = Identity::generate().unwrap();
        let (_dir, store) = temp_store(relay.id());
        let (_, valid_secret) = store
            .lock()
            .unwrap()
            .create_invite(None, None, false, None, None)
            .unwrap();
        let (target, server) = spawn_relay(relay, store.clone(), GUESSES + 1).await;

        for i in 0..GUESSES {
            let wrong_secret = [0x80_u8 + i as u8; 16];
            let wire =
                Transport::Direct(TcpStream::connect(target.address.unwrap()).await.unwrap());
            let err = redeem(wire, target, &attacker, &wrong_secret, &[])
                .await
                .unwrap_err();
            assert!(
                matches!(err, ClientError::Rejected(ref c) if c == "invite_invalid"),
                "attacker attempt {i}: {err:?}"
            );
        }
        assert_eq!(store.lock().unwrap().list_invites().unwrap().len(), 1);

        let wire = Transport::Direct(TcpStream::connect(target.address.unwrap()).await.unwrap());
        let result = redeem(wire, target, &legit, &valid_secret, &[]).await;
        assert!(
            result.is_ok(),
            "legitimate client with a valid invite was locked out by another identity's failures: {:?}",
            result.as_ref().err()
        );
        assert!(store.lock().unwrap().list_invites().unwrap().is_empty());
        server.await.unwrap();
    }
}
