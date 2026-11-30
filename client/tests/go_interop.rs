use resona_client::noise::{CancellationToken, Connection, Error};
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::OnceLock,
    time::Duration,
};
use tokio::time::{Instant, timeout};

#[cfg(feature = "audio")]
use resona_client::{
    core::{Command as CoreCommand, Reply},
    session::AccountRequest,
};

#[cfg(feature = "audio")]
#[test]
fn opus_decodes_existing_go_packets_and_go_decodes_rust_packets() {
    use resona_client::audio::{Decoder, Encoder, FRAME, RATE};
    use std::io::Write;
    fn reference(packets: &[Vec<u8>]) -> serde_json::Value {
        let mut child = Command::new(fixture())
            .arg("-codec")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(
            child.stdin.as_mut().unwrap(),
            &serde_json::json!({"packets":packets}),
        )
        .unwrap();
        child.stdin.take().unwrap().flush().unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn compare(data: &serde_json::Value) {
        let packets: Vec<Vec<u8>> = serde_json::from_value(data["packets"].clone()).unwrap();
        let expected: Vec<f32> = serde_json::from_value(data["decoded"].clone()).unwrap();
        let mut decoder = Decoder::new().unwrap();
        let mut pcm = [0.0; FRAME * 6];
        let mut actual = Vec::new();
        for p in packets {
            let n = decoder.decode(Some(&p), &mut pcm).unwrap();
            assert_eq!(n, FRAME);
            actual.extend_from_slice(&pcm[..n]);
        }
        assert_eq!(expected.len(), actual.len());
        let signal = expected.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>();
        let error = expected
            .iter()
            .zip(actual)
            .map(|(a, b)| f64::from(a - b).powi(2))
            .sum::<f64>();
        assert!(signal > 1.0);
        assert!(
            (error / signal).sqrt() < 0.05,
            "cross-codec waveform NRMSE {}",
            (error / signal).sqrt()
        );
    }
    compare(&reference(&[]));
    let mut encoder = Encoder::new(48_000).unwrap();
    let mut out = [0; 1024];
    let mut packets = Vec::new();
    for frame in 0..10 {
        let pcm = std::array::from_fn(|i| {
            (2.0 * std::f32::consts::PI * 440.0 * (i + frame * FRAME) as f32 / RATE as f32).sin()
                * 0.25
        });
        let n = encoder.encode(&pcm, &mut out).unwrap();
        packets.push(out[..n].to_vec());
    }
    compare(&reference(&packets));
}

async fn app_session(
    address: std::net::SocketAddr,
    key: [u8; 32],
    name: &str,
) -> resona_client::session::Session {
    use resona_client::{
        config::{Identity, ServerProfile},
        session::Session,
    };
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::load_or_create(&dir.path().join("identity")).unwrap();
    let profile = ServerProfile {
        protocol: "resona-noise".into(),
        id: "fixture".into(),
        name: "fixture".into(),
        nickname: name.into(),
        address: address.to_string(),
        server_public_key: key.iter().map(|b| format!("{b:02x}")).collect(),
        ..Default::default()
    };
    Session::connect(
        &profile,
        &identity,
        "local-test-only",
        &CancellationToken::new(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn poke_crosses_channels_without_chat_history_or_replay() {
    use resona_client::session::{Command as C, Error as E};
    let (_server, address, key) = start_peer(&["-server"]);
    let a = app_session(address, key, "发起者🙂").await;
    let mut b = app_session(address, key, "接收者").await;
    assert!(a.handle.state.borrow().state.can_poke);
    let send = |handle: resona_client::session::Handle, command| async move {
        handle
            .command(
                command,
                Instant::now() + Duration::from_secs(3),
                &CancellationToken::new(),
            )
            .await
    };
    send(b.handle.clone(), C::Move(2)).await.unwrap();
    wait_state(&mut b.handle, |s| s.channel() == 2).await;
    let member = b
        .handle
        .state
        .borrow()
        .state
        .members
        .iter()
        .find(|m| m.id == b.handle.state.borrow().state.self_)
        .unwrap()
        .clone();
    let command = C::Poke {
        target: member.id.try_into().unwrap(),
        instance: member.instance.clone(),
    };
    send(a.handle.clone(), command.clone()).await.unwrap();
    wait_state(&mut b.handle, |s| s.events.iter().any(|e| e.kind == "poke")).await;
    assert!(
        b.handle
            .state
            .borrow()
            .events
            .iter()
            .any(|e| e.nickname == "发起者🙂")
    );
    assert!(b.handle.state.borrow().messages.is_empty());
    assert_eq!(send(a.handle.clone(), command).await, Err(E::Rejected(3)));
    assert_eq!(
        send(
            a.handle.clone(),
            C::Poke {
                target: member.id.try_into().unwrap(),
                instance: "stale".into()
            }
        )
        .await,
        Err(E::Rejected(13))
    );
    send(b.handle.clone(), C::Move(1)).await.unwrap();
    wait_state(&mut b.handle, |s| s.channel() == 1).await;
    assert_eq!(
        b.handle
            .state
            .borrow()
            .events
            .iter()
            .filter(|e| e.kind == "poke")
            .count(),
        1
    );
    b.close().await;
    let b = app_session(address, key, "new-receiver").await;
    assert!(b.handle.state.borrow().events.is_empty());
    assert!(b.handle.state.borrow().messages.is_empty());
    a.close().await;
    b.close().await;
}

#[tokio::test]
async fn account_owner_channel_crud_and_chat_survive_server_restart() {
    use resona_client::session::{AccountRequest, Command as C, Error as E, Handle};
    async fn command(handle: &Handle, command: C) {
        // Administrative mutations share the server's two-per-second bucket.
        tokio::time::sleep(Duration::from_millis(550)).await;
        handle
            .command(
                command,
                Instant::now() + Duration::from_secs(3),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().to_str().unwrap();
    let (peer, address, key) = start_peer(&["-server", "-data-dir", path]);
    let mut owner = app_session(address, key, "owner-before").await;
    command(
        &owner.handle,
        C::Account(AccountRequest {
            action: "register".into(),
            username: "persist-owner".into(),
            password: "local-persist-password".to_string().to_owned().into(),
            nickname: "中文昵称🙂".into(),
            ..Default::default()
        }),
    )
    .await;
    let uid = owner.handle.state.borrow().state.account_uid.clone();
    command(&owner.handle, C::ClaimOwner(peer.2.clone().unwrap().into())).await;
    command(
        &owner.handle,
        C::Watch {
            channels: true,
            members: true,
        },
    )
    .await;
    command(
        &owner.handle,
        C::CreateChannel {
            admin_only: false,
            name: "persistent-room".into(),
            description: "before".into(),
            bitrate: 32_000,
        },
    )
    .await;
    wait_state(&mut owner.handle, |s| s.state.channels.len() == 3).await;
    let channel = owner
        .handle
        .state
        .borrow()
        .state
        .channels
        .iter()
        .find(|c| c.name == "persistent-room")
        .unwrap()
        .id as u16;
    command(
        &owner.handle,
        C::UpdateChannel {
            admin_only: false,
            id: channel,
            name: "更新频道".into(),
            description: "after".into(),
            bitrate: 48_000,
        },
    )
    .await;
    command(&owner.handle, C::Move(channel)).await;
    command(
        &owner.handle,
        C::Chat {
            channel,
            text: "persisted🙂".into(),
            id: "restart-message-0001".into(),
        },
    )
    .await;
    owner.close().await;
    drop(peer);

    let (_peer, address, key) = start_peer(&["-server", "-data-dir", path]);
    let mut owner = app_session(address, key, "new-device").await;
    assert!(owner.handle.state.borrow().state.account_uid.is_empty());
    assert_eq!(
        owner
            .handle
            .command(
                C::DeleteChannel(channel),
                Instant::now() + Duration::from_secs(3),
                &CancellationToken::new()
            )
            .await,
        Err(E::Rejected(4))
    );
    command(
        &owner.handle,
        C::Account(AccountRequest {
            action: "password".into(),
            username: "persist-owner".into(),
            password: "local-persist-password".to_string().to_owned().into(),
            ..Default::default()
        }),
    )
    .await;
    assert_eq!(owner.handle.state.borrow().state.account_uid, uid);
    assert!(owner.handle.state.borrow().state.can_manage_channels);
    command(
        &owner.handle,
        C::Watch {
            channels: true,
            members: true,
        },
    )
    .await;
    {
        let state = owner.handle.state.borrow();
        let saved = state
            .state
            .channels
            .iter()
            .find(|c| c.id == u32::from(channel))
            .unwrap();
        assert_eq!(
            (
                saved.name.as_str(),
                saved.description.as_str(),
                saved.bitrate
            ),
            ("更新频道", "after", 48_000)
        );
    }
    command(&owner.handle, C::Move(channel)).await;
    wait_state(&mut owner.handle, |s| {
        s.messages.iter().any(|m| m.text == "persisted🙂")
    })
    .await;
    command(&owner.handle, C::Move(1)).await;
    command(&owner.handle, C::DeleteChannel(channel)).await;
    wait_state(&mut owner.handle, |s| s.state.channels.len() == 2).await;
    owner.close().await;
}

#[tokio::test]
async fn four_simultaneous_sources_reach_every_other_member() {
    use resona_client::session::Command as C;
    let (_peer, address, key) = start_peer(&["-server"]);
    let mut sessions = Vec::new();
    for i in 0..4 {
        let session = app_session(address, key, &format!("speaker-{i}")).await;
        session
            .handle
            .command(
                C::VoiceState {
                    muted: false,
                    deafened: false,
                },
                Instant::now() + Duration::from_secs(3),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        sessions.push(session);
    }
    for session in &mut sessions {
        wait_state(&mut session.handle, |s| s.state.members.len() == 4).await;
    }
    for frame in 0..8_u8 {
        for (i, session) in sessions.iter().enumerate() {
            session.voice_tx.send(&[i as u8, frame]).unwrap();
        }
        for (i, session) in sessions.iter_mut().enumerate() {
            let mut senders = std::collections::HashSet::new();
            for _ in 0..3 {
                let packet = timeout(Duration::from_secs(2), session.voice_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(packet.data[1], frame);
                assert_ne!(packet.data[0], i as u8);
                senders.insert(packet.sender);
            }
            assert_eq!(senders.len(), 3);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for session in sessions {
        session.close().await;
    }
}

#[cfg(feature = "audio")]
struct EmptyCredentials(std::sync::Arc<std::sync::atomic::AtomicUsize>);
#[cfg(feature = "audio")]
#[derive(Clone, Default)]
struct MemoryCredentials {
    values: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>>,
    deny_reads: std::sync::Arc<std::sync::atomic::AtomicBool>,
    deny_writes: std::sync::Arc<std::sync::atomic::AtomicBool>,
    block_writes: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    write_entered: std::sync::Arc<tokio::sync::Notify>,
}
#[cfg(feature = "audio")]
impl resona_client::credentials::Backend for MemoryCredentials {
    fn has(&self, key: &str) -> resona_client::credentials::Result<bool> {
        Ok(self.values.lock().unwrap().contains_key(key))
    }
    fn get(&self, key: &str) -> resona_client::credentials::Result<Vec<u8>> {
        if self.deny_reads.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(resona_client::credentials::Error::Denied);
        }
        self.values
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or(resona_client::credentials::Error::NotFound)
    }
    fn set(&self, key: &str, value: &[u8]) -> resona_client::credentials::Result<()> {
        let (lock, wake) = &*self.block_writes;
        let mut blocked = lock.lock().unwrap();
        if *blocked {
            self.write_entered.notify_one();
        }
        while *blocked {
            blocked = wake.wait(blocked).unwrap();
        }
        drop(blocked);
        if self.deny_writes.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(resona_client::credentials::Error::Denied);
        }
        self.values
            .lock()
            .unwrap()
            .insert(key.into(), value.to_vec());
        Ok(())
    }
    fn delete(&self, key: &str) -> resona_client::credentials::Result<()> {
        self.values.lock().unwrap().remove(key);
        Ok(())
    }
}
#[cfg(feature = "audio")]
fn save_server(profile: &resona_client::config::ServerProfile, password: &str) -> CoreCommand {
    CoreCommand::SaveServer {
        profile: profile.clone(),
        password: password.to_owned().into(),
    }
}
#[cfg(feature = "audio")]
async fn persistent_core(
    directory: &Path,
    credentials: MemoryCredentials,
) -> resona_client::core::Core {
    let mut options = resona_client::core::Options::local().unwrap();
    options.directory = directory.into();
    options.credentials = Some(Box::new(credentials));
    let core = resona_client::core::Core::start(options).await.unwrap();
    core.handle
        .request(CoreCommand::SetVoicePreferences(
            resona_client::audio::Config {
                deafened: true,
                ..Default::default()
            },
        ))
        .await
        .unwrap();
    core
}
#[cfg(feature = "audio")]
async fn wait_core_connection(handle: &mut resona_client::core::Handle, mode: &str) {
    timeout(Duration::from_secs(12), async {
        loop {
            let w = handle.view.borrow_and_update().workspace.clone();
            assert!(
                w.session.mode != "failed" || mode == "failed",
                "{}",
                w.session.error
            );
            if w.session.mode == mode {
                return;
            }
            handle.view.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
}
#[cfg(feature = "audio")]
#[tokio::test]
async fn failed_authentication_bookmark_can_be_edited_retried_and_deleted() {
    use resona_client::{config::ServerProfile, credentials::Store};
    let (_peer, address, _) = start_peer(&["-server", "-server-password", "changed-password"]);
    let directory = tempfile::tempdir().unwrap();
    let credentials = MemoryCredentials::default();
    let mut profile = ServerProfile {
        id: "stale-password".into(),
        protocol: "resona-noise".into(),
        name: "fixture".into(),
        nickname: "guest".into(),
        address: address.to_string(),
        ..Default::default()
    };
    let core = persistent_core(directory.path(), credentials.clone()).await;
    let mut handle = core.handle.clone();
    handle
        .request(save_server(&profile, "old-password"))
        .await
        .unwrap();
    handle
        .request(CoreCommand::ConnectSavedServer {
            id: profile.id.to_owned(),
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "failed").await;
    assert!(!handle.view.borrow().workspace.session.error.is_empty());
    profile.name = "edited after rejection".into();
    let path = directory.path().join("servers.json");
    let original = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"{").unwrap();
    assert!(handle.request(save_server(&profile, "")).await.is_err());
    assert_eq!(handle.view.borrow().workspace.session.mode, "failed");
    assert_eq!(handle.view.borrow().workspace.servers[0].name, "fixture");
    std::fs::write(&path, original).unwrap();
    let edited = handle
        .request(save_server(&profile, ""))
        .await
        .unwrap()
        .into_workspace()
        .unwrap();
    assert_eq!(edited.session.mode, "offline");
    assert_eq!(edited.session.server_id, "");
    assert_eq!(edited.session.error, "");
    assert_eq!(
        *Store::new(credentials.clone())
            .get(&profile.credential_key())
            .unwrap(),
        "old-password",
        "editing metadata must not discard the saved password"
    );
    handle
        .request(CoreCommand::ConnectSavedServer {
            id: profile.id.to_owned(),
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "failed").await;
    let edited = handle
        .request(save_server(&profile, "changed-password"))
        .await
        .unwrap()
        .into_workspace()
        .unwrap();
    assert_eq!(edited.session.mode, "offline");
    handle
        .request(CoreCommand::ConnectSavedServer {
            id: profile.id.to_owned(),
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connected").await;
    for command in [
        save_server(&profile, ""),
        CoreCommand::DeleteServer {
            id: profile.id.to_owned(),
        },
    ] {
        let error = handle.request(command).await.unwrap_err();
        assert!(error.starts_with("请退出服务器后"), "{error}");
    }
    handle.request(CoreCommand::DisconnectServer).await.unwrap();
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "old-password".to_owned().into(),
            remember: true,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "failed").await;
    let deleted = handle
        .request(CoreCommand::DeleteServer {
            id: profile.id.to_owned(),
        })
        .await
        .unwrap()
        .into_workspace()
        .unwrap();
    assert!(deleted.servers.is_empty());
    assert_eq!(deleted.session.mode, "offline");
    assert_eq!(deleted.session.server_id, "");
    assert!(
        !Store::new(credentials)
            .has(&profile.credential_key())
            .unwrap()
    );
    assert!(
        resona_client::config::ProfileStore::new(directory.path().join("servers.json"))
            .load()
            .unwrap()
            .is_empty()
    );
    core.close().await;
}

#[cfg(feature = "audio")]
#[tokio::test]
async fn bookmark_password_save_handles_denial_and_partial_storage_failure() {
    use resona_client::{config::ServerProfile, credentials::Store};
    use std::sync::atomic::Ordering;
    let directory = tempfile::tempdir().unwrap();
    let credentials = MemoryCredentials::default();
    struct Release(MemoryCredentials);
    impl Drop for Release {
        fn drop(&mut self) {
            *self.0.block_writes.0.lock().unwrap() = false;
            self.0.block_writes.1.notify_all();
        }
    }
    let core = persistent_core(directory.path(), credentials.clone()).await;
    let handle = core.handle.clone();
    let mut profile = ServerProfile {
        id: "password-save".into(),
        protocol: "resona-noise".into(),
        name: "fixture".into(),
        nickname: "guest".into(),
        address: "127.0.0.1:9988".into(),
        server_public_key: "11".repeat(32),
        skip_password_storage: true,
        ..Default::default()
    };
    let created = handle
        .request(save_server(&profile, "original-password"))
        .await
        .unwrap()
        .into_workspace()
        .unwrap();
    assert_eq!(created.session.mode, "offline");
    assert!(!created.servers[0].skip_password_storage);
    assert!(
        !serde_json::to_string(&*created)
            .unwrap()
            .contains("original-password")
    );
    let path = directory.path().join("servers.json");
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("original-password")
    );
    credentials.deny_reads.store(true, Ordering::SeqCst);
    handle.request(save_server(&profile, "")).await.unwrap();
    credentials.deny_reads.store(false, Ordering::SeqCst);
    assert_eq!(
        *Store::new(credentials.clone())
            .get(&profile.credential_key())
            .unwrap(),
        "original-password"
    );
    Store::new(credentials.clone())
        .set(&profile.account_credential_key(), "original-login-token")
        .unwrap();
    credentials.deny_writes.store(true, Ordering::SeqCst);
    profile.name = "must not be published".into();
    let error = handle
        .request(save_server(&profile, "replacement-password"))
        .await
        .unwrap_err();
    assert!(error.starts_with("无法保存服务器密码"), "{error}");
    assert_eq!(handle.view.borrow().workspace.servers[0].name, "fixture");
    let mut moved = profile.clone();
    moved.address = "127.0.0.1:9999".into();
    let error = handle
        .request(save_server(&moved, "replacement-password"))
        .await
        .unwrap_err();
    assert!(error.starts_with("无法保存服务器密码"), "{error}");
    for (key, expected) in [
        (profile.credential_key(), "original-password"),
        (profile.account_credential_key(), "original-login-token"),
    ] {
        assert_eq!(
            *Store::new(credentials.clone()).get(&key).unwrap(),
            expected
        );
    }
    assert!(
        !Store::new(credentials.clone())
            .has(&moved.credential_key())
            .unwrap()
    );
    credentials.deny_writes.store(false, Ordering::SeqCst);

    for new_key in [false, true] {
        let original = std::fs::read(&path).unwrap();
        let mut changed = profile.clone();
        if new_key {
            changed.id = "new-profile".into();
        }
        *credentials.block_writes.0.lock().unwrap() = true;
        let release = Release(credentials.clone());
        let writer = handle.clone();
        let command = save_server(&changed, "replacement-password");
        let save = tokio::spawn(async move { writer.request(command).await });
        timeout(Duration::from_secs(2), credentials.write_entered.notified())
            .await
            .unwrap();
        std::fs::write(&path, b"{").unwrap();
        drop(release);
        let error = save.await.unwrap().unwrap_err();
        if new_key {
            assert!(
                !Store::new(credentials.clone())
                    .has(&changed.credential_key())
                    .unwrap()
            );
        } else {
            assert!(
                error.starts_with("密码已更新，但服务器书签保存失败"),
                "{error}"
            );
            assert_eq!(
                *Store::new(credentials.clone())
                    .get(&changed.credential_key())
                    .unwrap(),
                "replacement-password"
            );
        }
        assert!(!error.contains("replacement-password"));
        assert_eq!(handle.view.borrow().workspace.servers.len(), 1);
        assert_eq!(handle.view.borrow().workspace.servers[0].name, "fixture");
        std::fs::write(&path, original).unwrap();
    }
    core.close().await;
}

#[cfg(feature = "audio")]
#[tokio::test]
async fn bookmark_mutations_preserve_other_sessions_and_protect_pending_workers() {
    use resona_client::config::ServerProfile;
    let (peer, address, _) = start_peer(&["-server"]);
    let directory = tempfile::tempdir().unwrap();
    let core = persistent_core(directory.path(), MemoryCredentials::default()).await;
    let mut handle = core.handle.clone();
    let profile = ServerProfile {
        id: "active".into(),
        protocol: "resona-noise".into(),
        name: "fixture".into(),
        nickname: "guest".into(),
        address: address.to_string(),
        ..Default::default()
    };
    handle.request(save_server(&profile, "")).await.unwrap();
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: false,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connected").await;
    let session_id = handle.view.borrow().workspace.session.id.clone();
    let mut other = profile.clone();
    other.id = "other".into();
    handle.request(save_server(&other, "")).await.unwrap();
    handle
        .request(CoreCommand::DeleteServer {
            id: other.id.to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(handle.view.borrow().workspace.session.id, session_id);
    assert!(handle.view.borrow().workspace.connected());

    drop(peer);
    wait_core_connection(&mut handle, "reconnecting").await;
    for command in [
        save_server(&profile, ""),
        CoreCommand::DeleteServer {
            id: profile.id.to_owned(),
        },
    ] {
        let error = handle.request(command).await.unwrap_err();
        assert!(error.starts_with("请退出服务器后"), "{error}");
    }
    handle.request(CoreCommand::DisconnectServer).await.unwrap();

    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut pending = profile;
    pending.address = socket.local_addr().unwrap().to_string();
    handle.request(save_server(&pending, "")).await.unwrap();
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: pending.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: false,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connecting").await;
    for command in [
        save_server(&pending, ""),
        CoreCommand::DeleteServer {
            id: pending.id.to_owned(),
        },
    ] {
        let error = handle.request(command).await.unwrap_err();
        assert!(error.starts_with("请退出服务器后"), "{error}");
    }
    handle.request(CoreCommand::DisconnectServer).await.unwrap();
    handle
        .request(CoreCommand::DeleteServer {
            id: pending.id.to_owned(),
        })
        .await
        .unwrap();
    assert!(handle.view.borrow().workspace.session.server_id.is_empty());
    assert_eq!(handle.view.borrow().workspace.session.mode, "offline");
    core.close().await;
}

#[cfg(feature = "audio")]
#[tokio::test]
async fn account_login_survives_fresh_cores_rotates_and_logout_forgets() {
    use resona_client::{config::ServerProfile, credentials::Store};
    let (_peer, address, key) = start_peer(&["-server"]);
    let directory = tempfile::tempdir().unwrap();
    let credentials = MemoryCredentials::default();
    let core = persistent_core(directory.path(), credentials.clone()).await;
    let mut handle = core.handle.clone();
    let profile = ServerProfile {
        protocol: "resona-noise".into(),
        id: "persistent".into(),
        name: "fixture".into(),
        nickname: "guest".into(),
        address: address.to_string(),
        server_public_key: key.iter().map(|b| format!("{b:02x}")).collect(),
        ..Default::default()
    };
    handle.request(save_server(&profile, "")).await.unwrap();
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: true,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connected").await;
    let id = handle.view.borrow().workspace.session.id.clone();
    handle
        .request(CoreCommand::Account {
            session: id.clone(),
            request: AccountRequest {
                action: "register".into(),
                username: "persistent_account".into(),
                nickname: "持续登录玩家".into(),
                password: "account-test-password".to_owned().into(),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    let uid = handle.view.borrow().workspace.session.account_uid.clone();
    assert!(!uid.is_empty());
    let first = Store::new(credentials.clone())
        .get(&profile.account_credential_key())
        .unwrap();
    assert!(first.starts_with("ra1_"));
    // There is no command to export a recovery credential or use one for manual login.
    assert!(
        handle
            .request(CoreCommand::Account {
                session: id,
                request: AccountRequest {
                    action: "token".into(),
                    token: first.as_str().to_owned().into(),
                    ..Default::default()
                }
            })
            .await
            .is_err()
    );
    core.close().await;
    let core = persistent_core(directory.path(), credentials.clone()).await;
    let mut handle = core.handle.clone();
    handle
        .request(CoreCommand::ConnectSavedServer {
            id: profile.id.to_owned(),
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connected").await;
    assert_eq!(handle.view.borrow().workspace.session.account_uid, uid);
    assert_eq!(
        handle.view.borrow().workspace.session.nickname,
        "持续登录玩家"
    );
    let second = Store::new(credentials.clone())
        .get(&profile.account_credential_key())
        .unwrap();
    assert_ne!(*first, *second);
    // A saved server password is independent of remembered account identity.
    handle.request(CoreCommand::DisconnectServer).await.unwrap();
    wait_core_connection(&mut handle, "offline").await;
    handle
        .request(CoreCommand::ForgetServerPassword {
            id: profile.id.to_owned(),
        })
        .await
        .unwrap();
    assert!(
        Store::new(credentials.clone())
            .has(&profile.account_credential_key())
            .unwrap()
    );
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: false,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connected").await;
    assert_eq!(handle.view.borrow().workspace.session.account_uid, uid);
    tokio::time::sleep(Duration::from_millis(550)).await;
    let id = handle.view.borrow().workspace.session.id.clone();
    handle
        .request(CoreCommand::Account {
            session: id,
            request: AccountRequest {
                action: "change_password".into(),
                password: "account-test-password".to_owned().into(),
                new_password: "changed-test-password".to_owned().into(),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    let third = Store::new(credentials.clone())
        .get(&profile.account_credential_key())
        .unwrap();
    assert_ne!(*second, *third);
    core.close().await;
    let core = persistent_core(directory.path(), credentials.clone()).await;
    let mut handle = core.handle.clone();
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: false,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connected").await;
    assert_eq!(handle.view.borrow().workspace.session.account_uid, uid);
    tokio::time::sleep(Duration::from_millis(550)).await;
    let id = handle.view.borrow().workspace.session.id.clone();
    handle
        .request(CoreCommand::Account {
            session: id,
            request: AccountRequest {
                action: "logout".into(),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "offline").await;
    assert!(
        !Store::new(credentials.clone())
            .has(&profile.account_credential_key())
            .unwrap()
    );
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: false,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connected").await;
    assert!(
        handle
            .view
            .borrow()
            .workspace
            .session
            .account_uid
            .is_empty()
    );
    // A revoked saved token fails visibly; the deliberate next connection is guest.
    handle.request(CoreCommand::DisconnectServer).await.unwrap();
    wait_core_connection(&mut handle, "offline").await;
    Store::new(credentials.clone())
        .set(&profile.account_credential_key(), &first)
        .unwrap();
    core.close().await;
    let core = persistent_core(directory.path(), credentials.clone()).await;
    let mut handle = core.handle.clone();
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: false,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "failed").await;
    // Retry reads through the credential queue after the rejected token's deletion.
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: false,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connected").await;
    assert!(
        !Store::new(credentials.clone())
            .has(&profile.account_credential_key())
            .unwrap()
    );
    assert!(
        handle
            .view
            .borrow()
            .workspace
            .session
            .account_uid
            .is_empty()
    );
    for name in ["servers.json", "preferences.json"] {
        if let Ok(contents) = std::fs::read_to_string(directory.path().join(name)) {
            assert!(!contents.contains(first.as_str()));
            assert!(!contents.contains("account-test-password"));
        }
    }
    core.close().await;
}
#[cfg(feature = "audio")]
#[tokio::test]
async fn account_storage_denial_is_visible_and_preserves_confirmed_login() {
    use resona_client::config::ServerProfile;
    use std::sync::atomic::Ordering;
    let (_peer, address, key) = start_peer(&["-server"]);
    let directory = tempfile::tempdir().unwrap();
    let credentials = MemoryCredentials::default();
    let core = persistent_core(directory.path(), credentials.clone()).await;
    let mut handle = core.handle.clone();
    let profile = ServerProfile {
        protocol: "resona-noise".into(),
        id: "denied".into(),
        name: "fixture".into(),
        nickname: "guest".into(),
        address: address.to_string(),
        server_public_key: key.iter().map(|b| format!("{b:02x}")).collect(),
        ..Default::default()
    };
    handle.request(save_server(&profile, "")).await.unwrap();
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: false,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connected").await;
    credentials.deny_writes.store(true, Ordering::SeqCst);
    let id = handle.view.borrow().workspace.session.id.clone();
    handle
        .request(CoreCommand::Account {
            session: id,
            request: AccountRequest {
                action: "register".into(),
                username: "storage_denied".into(),
                password: "account-test-password".to_owned().into(),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    timeout(Duration::from_secs(2), async {
        loop {
            let workspace = handle.view.borrow_and_update().workspace.clone();
            if !workspace.session.credential_error.is_empty() {
                assert!(!workspace.session.account_uid.is_empty());
                assert!(workspace.connected());
                break;
            }
            handle.view.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    core.close().await;
    credentials.deny_reads.store(true, Ordering::SeqCst);
    let core = persistent_core(directory.path(), credentials.clone()).await;
    let mut handle = core.handle.clone();
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: false,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "failed").await;
    assert!(
        handle
            .view
            .borrow()
            .workspace
            .session
            .error
            .contains("系统凭据")
    );
    assert!(handle.view.borrow().workspace.channels.is_empty());
    timeout(Duration::from_secs(1), core.close()).await.unwrap();
}
#[cfg(feature = "audio")]
#[tokio::test]
async fn pending_account_storage_keeps_control_and_shutdown_responsive() {
    use resona_client::{config::ServerProfile, credentials::Store};
    let (_peer, address, key) = start_peer(&["-server"]);
    let directory = tempfile::tempdir().unwrap();
    let credentials = MemoryCredentials::default();
    // Always release the simulated OS prompt, including when an assertion fails.
    struct Release(MemoryCredentials);
    impl Drop for Release {
        fn drop(&mut self) {
            *self.0.block_writes.0.lock().unwrap() = false;
            self.0.block_writes.1.notify_all();
        }
    }
    let release = Release(credentials.clone());
    let core = persistent_core(directory.path(), credentials.clone()).await;
    let mut handle = core.handle.clone();
    let profile = ServerProfile {
        protocol: "resona-noise".into(),
        id: "blocked".into(),
        name: "fixture".into(),
        nickname: "guest".into(),
        address: address.to_string(),
        server_public_key: key.iter().map(|b| format!("{b:02x}")).collect(),
        ..Default::default()
    };
    handle.request(save_server(&profile, "")).await.unwrap();
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: false,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connected").await;
    *credentials.block_writes.0.lock().unwrap() = true;
    let id = handle.view.borrow().workspace.session.id.clone();
    let account = handle.clone();
    let login = tokio::spawn(async move {
        account
            .request(CoreCommand::Account {
                session: id,
                request: AccountRequest {
                    action: "register".into(),
                    username: "blocked_storage".into(),
                    password: "account-test-password".to_owned().into(),
                    ..Default::default()
                },
            })
            .await
    });
    timeout(Duration::from_secs(2), credentials.write_entered.notified())
        .await
        .unwrap();
    timeout(Duration::from_secs(2), async {
        loop {
            let w = handle.view.borrow_and_update().workspace.clone();
            if !w.session.account_uid.is_empty() && w.session.chat_state == "ready" {
                break;
            }
            handle.view.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let w = handle.view.borrow().workspace.clone();
    timeout(
        Duration::from_secs(1),
        handle.request(CoreCommand::SendChannelMessage {
            session: w.session.id.clone(),
            channel: w.session.channel_id.clone(),
            text: "control remains available".into(),
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!login.is_finished());
    timeout(
        Duration::from_secs(1),
        handle.request(CoreCommand::DisconnectServer),
    )
    .await
    .unwrap()
    .unwrap();
    wait_core_connection(&mut handle, "offline").await;
    // Deletion must follow the queued save, never be undone by it.
    let delete = handle.clone();
    let deletion = tokio::spawn(async move {
        delete
            .request(CoreCommand::DeleteServer {
                id: "blocked".to_owned(),
            })
            .await
    });
    tokio::task::yield_now().await;
    assert!(!deletion.is_finished());
    drop(release);
    timeout(Duration::from_secs(2), deletion)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let _ = login.await.unwrap();
    assert!(
        !Store::new(credentials.clone())
            .has(&profile.account_credential_key())
            .unwrap()
    );
    core.close().await;

    // A separately stalled write may not keep application shutdown open.
    let core = persistent_core(directory.path(), credentials.clone()).await;
    let mut handle = core.handle.clone();
    handle.request(save_server(&profile, "")).await.unwrap();
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: profile.id.to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: false,
        })
        .await
        .unwrap();
    wait_core_connection(&mut handle, "connected").await;
    *credentials.block_writes.0.lock().unwrap() = true;
    let release = Release(credentials.clone());
    let id = handle.view.borrow().workspace.session.id.clone();
    let account = handle.clone();
    let login = tokio::spawn(async move {
        account
            .request(CoreCommand::Account {
                session: id,
                request: AccountRequest {
                    action: "password".into(),
                    username: "blocked_storage".into(),
                    password: "account-test-password".to_owned().into(),
                    ..Default::default()
                },
            })
            .await
    });
    timeout(Duration::from_secs(2), credentials.write_entered.notified())
        .await
        .unwrap();
    let status = handle.clone();
    let status = tokio::spawn(async move {
        status
            .request(CoreCommand::GetServerCredentialStatus {
                id: "blocked".to_owned(),
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    timeout(
        Duration::from_secs(1),
        handle.request(CoreCommand::PrepareShutdown {
            notification_enabled: false,
            notification_volume: 0,
        }),
    )
    .await
    .expect("credential status blocked graceful disconnect")
    .unwrap();
    timeout(Duration::from_secs(1), core.close())
        .await
        .expect("OS prompt blocked shutdown");
    drop(release);
    let _ = login.await.unwrap();
    let _ = status.await.unwrap();
}
#[cfg(feature = "audio")]
impl resona_client::credentials::Backend for EmptyCredentials {
    fn has(&self, _: &str) -> resona_client::credentials::Result<bool> {
        Ok(false)
    }
    fn get(&self, _: &str) -> resona_client::credentials::Result<Vec<u8>> {
        Err(resona_client::credentials::Error::NotFound)
    }
    fn set(&self, _: &str, _: &[u8]) -> resona_client::credentials::Result<()> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    fn delete(&self, _: &str) -> resona_client::credentials::Result<()> {
        Ok(())
    }
}
#[cfg(feature = "audio")]
#[tokio::test]
async fn product_core_connects_synchronizes_chats_and_exits_without_devices() {
    use resona_client::{
        audio::{Config, Params, Spec},
        core::{Core, Options},
    };
    let (_peer, address, key) = start_peer(&["-server"]);
    let directory = tempfile::tempdir().unwrap();
    let mut options = Options::local().unwrap();
    options.directory = directory.path().into();
    let saved = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    options.credentials = Some(Box::new(EmptyCredentials(saved.clone())));
    let core = Core::start(options).await.unwrap();
    let mut handle = core.handle.clone();
    let mut config = Config {
        deafened: true,
        activation_mode: "continuous".into(),
        vad_threshold_db: -40,
        volume: 175,
        input_gain: 130,
        input_device_id: "local-input".into(),
        output_device_id: "local-output".into(),
        ..Default::default()
    };
    config.processing.preprocess[1] = Spec {
        name: "ans".into(),
        backend: "speex".into(),
        params: Params {
            level: 3,
            ..Default::default()
        },
    };
    handle
        .request(CoreCommand::SetVoicePreferences(config.clone()))
        .await
        .unwrap();
    let profile = resona_client::config::ServerProfile {
        protocol: "resona-noise".into(),
        id: "product".into(),
        name: "test".into(),
        nickname: "product".into(),
        address: address.to_string(),
        server_public_key: key.iter().map(|b| format!("{b:02x}")).collect(),
        ..Default::default()
    };
    handle.request(save_server(&profile, "")).await.unwrap();
    handle
        .request(CoreCommand::ConnectServerWithPassword {
            id: "product".to_owned(),
            password: "local-test-only".to_owned().into(),
            remember: true,
        })
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            let view = handle.view.borrow_and_update().clone();
            if view.workspace.connected()
                && view.workspace.session.chat_state == "ready"
                && view.voice.active
            {
                break;
            }
            handle.view.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    timeout(Duration::from_secs(2), async {
        while saved.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(saved.load(std::sync::atomic::Ordering::SeqCst), 1);
    let workspace = handle.view.borrow().workspace.clone();
    let session = workspace.session.id.clone();
    let channel = workspace.session.channel_id.clone();
    assert_eq!(workspace.session.server_role, "guest");
    let before = Config::from(&handle.view.borrow().voice);
    handle
        .request(CoreCommand::Account {
            session: session.clone(),
            request: AccountRequest {
                action: "register".into(),
                username: "product_account".into(),
                nickname: "中文玩家🙂".into(),
                password: "local-account-password".to_owned().into(),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    timeout(Duration::from_secs(2), async {
        loop {
            let view = handle.view.borrow_and_update().clone();
            if !view.workspace.session.account_uid.is_empty()
                && view.workspace.session.chat_state == "ready"
            {
                assert_eq!(view.workspace.session.server_role, "member");
                assert_eq!(
                    Config::from(&view.voice),
                    before,
                    "registration replaced voice settings"
                );
                break;
            }
            handle.view.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let details = handle
        .request(CoreCommand::GetChannelDetails {
            session: session.clone(),
            channel: channel.clone(),
        })
        .await
        .unwrap();
    let Reply::Channel(details) = details else {
        panic!("expected channel details")
    };
    assert_eq!(details.id, channel);
    let sent = handle
        .request(CoreCommand::SendChannelMessage {
            session: session.clone(),
            channel: channel.clone(),
            text: "product integration".into(),
        })
        .await
        .unwrap()
        .into_workspace()
        .unwrap();
    assert_eq!(sent.messages[0].status, "sent");
    assert!(
        handle
            .request(CoreCommand::SetUserPlayback {
                session,
                user: workspace.session.self_id.clone(),
                instance: workspace
                    .users
                    .iter()
                    .find(|u| u.is_self)
                    .unwrap()
                    .instance
                    .clone(),
                volume: 200,
                muted: false
            })
            .await
            .is_err()
    );
    handle.request(CoreCommand::DisconnectServer).await.unwrap();
    timeout(Duration::from_secs(2), async {
        loop {
            if handle.view.borrow().workspace.session.mode == "offline" {
                break;
            }
            handle.view.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(handle.view.borrow().workspace.messages.is_empty());
    assert!(handle.view.borrow().workspace.channels.is_empty());
    timeout(Duration::from_secs(4), core.close()).await.unwrap();
    assert!(!directory.path().join("diagnostics").exists());
}

async fn wait_state(
    handle: &mut resona_client::session::Handle,
    ready: impl Fn(&resona_client::session::Snapshot) -> bool,
) {
    timeout(Duration::from_secs(3), async {
        loop {
            if ready(&handle.state.borrow()) {
                return;
            }
            handle.state.changed().await.unwrap();
        }
    })
    .await
    .expect("application state did not converge");
}

#[tokio::test]
async fn accounts_keep_device_proofs_separate_and_revoke_replaced_recovery() {
    use resona_client::session::{
        AccountRequest, Command as AppCommand, Error as AppError, Handle,
    };
    use zeroize::Zeroizing;
    async fn account(h: &Handle, request: AccountRequest) -> Result<(), AppError> {
        for _ in 0..8 {
            let result = h
                .command(
                    AppCommand::Account(request.clone()),
                    Instant::now() + Duration::from_secs(4),
                    &CancellationToken::new(),
                )
                .await;
            if !matches!(result, Err(AppError::Rejected(3 | 12))) {
                return result;
            }
            tokio::time::sleep(Duration::from_millis(550)).await;
        }
        Err(AppError::Busy)
    }
    let (_peer, address, key) = start_peer(&["-server"]);
    let mut first = app_session(address, key, "Alice").await;
    let device = first.handle.state.borrow().state.identity_uid.clone();
    assert_eq!(first.handle.state.borrow().state.server_role, "guest");
    assert!(!first.handle.state.borrow().state.can_claim_owner);
    account(
        &first.handle,
        AccountRequest {
            action: "register".into(),
            username: "alice".into(),
            password: Zeroizing::new("local-account-password".into()),
            nickname: "中文玩家".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    wait_state(&mut first.handle, |s| !s.state.account_uid.is_empty()).await;
    let uid = first.handle.state.borrow().state.account_uid.clone();
    assert_ne!(uid, device);
    assert_eq!(first.handle.state.borrow().state.identity_uid, device);
    assert_eq!(
        first
            .handle
            .state
            .borrow()
            .state
            .members
            .iter()
            .find(|m| m.id == first.handle.state.borrow().state.self_)
            .unwrap()
            .nickname,
        "中文玩家"
    );
    let old = first.handle.account_token();
    assert!(!old.is_empty());
    account(
        &first.handle,
        AccountRequest {
            action: "update_profile".into(),
            nickname: "改名玩家🙂".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut second = app_session(address, key, "Guest nickname").await;
    assert!(matches!(
        account(
            &second.handle,
            AccountRequest {
                action: "password".into(),
                username: "alice".into(),
                password: Zeroizing::new("wrong password".into()),
                ..Default::default()
            }
        )
        .await,
        Err(AppError::Rejected(10))
    ));
    assert!(first.handle.state.borrow().closed.is_none());
    account(
        &second.handle,
        AccountRequest {
            action: "token".into(),
            token: old.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    wait_state(&mut first.handle, |s| s.closed.is_some()).await;
    assert!(matches!(
        first.handle.state.borrow().closed,
        Some(AppError::Transport(Error::RemoteClosed(6)))
    ));
    wait_state(&mut second.handle, |s| s.state.account_uid == uid).await;
    let state = second.handle.state.borrow().state.clone();
    assert_eq!(
        state
            .members
            .iter()
            .find(|m| m.id == state.self_)
            .unwrap()
            .nickname,
        "改名玩家🙂"
    );
    let third = app_session(address, key, "Another guest").await;
    assert!(matches!(
        account(
            &third.handle,
            AccountRequest {
                action: "token".into(),
                token: old,
                ..Default::default()
            }
        )
        .await,
        Err(AppError::Rejected(10))
    ));
    let before = second.handle.account_token();
    account(
        &second.handle,
        AccountRequest {
            action: "change_password".into(),
            password: Zeroizing::new("local-account-password".into()),
            new_password: Zeroizing::new("a different long password".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_ne!(*before, *second.handle.account_token());
    account(
        &second.handle,
        AccountRequest {
            action: "logout".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(second.handle.account_token().is_empty());
    assert!(second.handle.state.borrow().state.account_uid.is_empty());
    third.close().await;
    second.close().await;
    first.close().await;
}

#[tokio::test]
async fn channel_order_is_authoritative_and_does_not_change_default_or_voice_route() {
    use resona_client::session::{Command as AppCommand, Error as AppError};
    let (peer, address, key) = start_peer(&["-server"]);
    let mut owner = app_session(address, key, "owner").await;
    let mut member = app_session(address, key, "member").await;
    let cancel = CancellationToken::new();
    for session in [&owner, &member] {
        session
            .handle
            .command(
                AppCommand::Watch {
                    channels: true,
                    members: true,
                },
                Instant::now() + Duration::from_secs(3),
                &cancel,
            )
            .await
            .unwrap();
    }
    owner
        .handle
        .command(
            AppCommand::Account(resona_client::session::AccountRequest {
                action: "register".into(),
                username: "owner".into(),
                password: zeroize::Zeroizing::new("local-owner-password".into()),
                ..Default::default()
            }),
            Instant::now() + Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    owner
        .handle
        .command(
            AppCommand::ClaimOwner(peer.2.clone().unwrap().into()),
            Instant::now() + Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    wait_state(&mut owner.handle, |s| s.state.can_reorder_channels).await;
    assert!(!member.handle.state.borrow().state.can_reorder_channels);
    assert!(matches!(
        member
            .handle
            .command(
                AppCommand::ReorderChannel { id: 1, before: 0 },
                Instant::now() + Duration::from_secs(3),
                &cancel
            )
            .await,
        Err(AppError::Rejected(4))
    ));
    let before = owner.handle.state.borrow().clone();
    owner
        .handle
        .command(
            AppCommand::ReorderChannel { id: 1, before: 0 },
            Instant::now() + Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    wait_state(&mut member.handle, |s| {
        s.state.channels.first().is_some_and(|c| c.id == 2)
    })
    .await;
    wait_state(&mut owner.handle, |s| {
        s.state.channels.first().is_some_and(|c| c.id == 2)
    })
    .await;
    let ordered = owner.handle.state.borrow().clone();
    assert_eq!(
        ordered
            .state
            .channels
            .iter()
            .map(|c| c.id)
            .collect::<Vec<_>>(),
        [2, 1]
    );
    assert_eq!(ordered.state.default_channel, 1);
    assert_eq!(ordered.channel(), before.channel());
    assert_eq!(ordered.state.epoch, before.state.epoch);
    assert_eq!(ordered.bitrate(), before.bitrate());
    let newcomer = app_session(address, key, "newcomer").await;
    assert_eq!(newcomer.handle.state.borrow().channel(), 1);
    assert_eq!(newcomer.handle.state.borrow().state.default_channel, 1);
    assert!(matches!(
        owner
            .handle
            .command(
                AppCommand::ReorderChannel { id: 2, before: 99 },
                Instant::now() + Duration::from_secs(3),
                &cancel
            )
            .await,
        Err(AppError::Rejected(2))
    ));
    assert_eq!(owner.handle.state.borrow().state.channels[0].id, 2);
    owner.close().await;
    member.close().await;
    newcomer.close().await;
}

#[tokio::test]
async fn channel_history_pages_merge_with_live_and_cancel_on_reentry() {
    use resona_client::session::{Command as AppCommand, Error as AppError};
    let (_peer, address, key) = start_peer(&["-server"]);
    let a = app_session(address, key, "history-author").await;
    let cancel = CancellationToken::new();
    for i in 1..=35 {
        a.handle
            .command(
                AppCommand::Chat {
                    channel: 1,
                    text: format!("message-{i}"),
                    id: format!("history-{i:08}"),
                },
                Instant::now() + Duration::from_secs(3),
                &cancel,
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut b = app_session(address, key, "history-reader").await;
    wait_state(&mut b.handle, |s| {
        s.chat_status.status == 1 && s.chat_status.epoch != 0
    })
    .await;
    let status = b.handle.state.borrow().chat_status;
    assert!(status.has_more);
    assert_eq!(b.handle.state.borrow().messages.len(), 20);
    assert_eq!(
        b.handle.state.borrow().messages.front().unwrap().text,
        "message-16"
    );
    let older = AppCommand::ChatHistory {
        channel: 1,
        epoch: status.epoch,
        generation: status.generation,
        before: status.before,
    };
    let live = AppCommand::Chat {
        channel: 1,
        text: "live-36".into(),
        id: "history-00000036".into(),
    };
    let (page, send) = tokio::join!(
        b.handle.command(
            older.clone(),
            Instant::now() + Duration::from_secs(3),
            &cancel
        ),
        a.handle
            .command(live, Instant::now() + Duration::from_secs(3), &cancel)
    );
    page.unwrap();
    send.unwrap();
    wait_state(&mut b.handle, |s| s.messages.len() == 36).await;
    {
        let snapshot = b.handle.state.borrow();
        assert!(!snapshot.chat_status.has_more);
        assert!(
            snapshot
                .messages
                .iter()
                .zip(snapshot.messages.iter().skip(1))
                .all(|(a, b)| a.sequence < b.sequence)
        );
        assert_eq!(snapshot.messages.front().unwrap().text, "message-1");
        assert_eq!(snapshot.messages.back().unwrap().text, "live-36");
        assert!(!snapshot.messages.back().unwrap().history);
    }
    for channel in [2, 1] {
        b.handle
            .command(
                AppCommand::Move(channel),
                Instant::now() + Duration::from_secs(3),
                &cancel,
            )
            .await
            .unwrap();
        wait_state(&mut b.handle, |s| {
            s.channel() == u32::from(channel)
                && s.chat_status.status == 1
                && s.chat_status.epoch == s.state.epoch
        })
        .await;
    }
    assert_eq!(b.handle.state.borrow().messages.len(), 20);
    assert_eq!(
        b.handle
            .command(older, Instant::now() + Duration::from_secs(3), &cancel)
            .await,
        Err(AppError::Cancelled)
    );
    assert_eq!(b.handle.state.borrow().messages.len(), 20);
    a.close().await;
    b.close().await;
}

#[tokio::test]
async fn application_session_watches_moves_chats_and_routes_voice() {
    use resona_client::session::Command as AppCommand;
    let (_peer, address, key) = start_peer(&["-server"]);
    let mut a = app_session(address, key, "中文玩家🙂").await;
    let mut b = app_session(address, key, "beta").await;
    let cancel = CancellationToken::new();
    wait_state(&mut a.handle, |s| {
        s.state.members.len() == 2 && s.chat_status.status == 1 && s.chat_status.epoch != 0
    })
    .await;
    a.handle
        .command(
            AppCommand::Watch {
                channels: true,
                members: true,
            },
            Instant::now() + Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(a.handle.state.borrow().state.channels.len(), 2);
    b.handle
        .command(
            AppCommand::VoiceState {
                muted: false,
                deafened: false,
            },
            Instant::now() + Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    b.voice_tx.send(b"opaque-opus").unwrap();
    let voice = timeout(Duration::from_secs(2), a.voice_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(voice.data, b"opaque-opus");
    assert!(!voice.instance.is_empty());
    // Register in-place while unmuted: the identity epoch changes, not the
    // user's transmit/listen intent. Both directions must remain usable.
    let guest_epoch = b.handle.state.borrow().state.epoch;
    b.handle
        .command(
            AppCommand::Account(resona_client::session::AccountRequest {
                action: "register".into(),
                username: "voice_account".into(),
                nickname: "登录玩家".into(),
                password: zeroize::Zeroizing::new("local-account-password".into()),
                ..Default::default()
            }),
            Instant::now() + Duration::from_secs(4),
            &cancel,
        )
        .await
        .unwrap();
    wait_state(&mut b.handle, |s| !s.state.account_uid.is_empty()).await;
    let member = b.handle.state.borrow().state.clone();
    assert_ne!(member.epoch, guest_epoch);
    let me = member
        .members
        .iter()
        .find(|m| m.id == member.self_)
        .unwrap();
    assert!(!me.muted);
    assert!(!me.deafened);
    wait_state(&mut a.handle, |s| {
        s.state
            .members
            .iter()
            .any(|m| m.id == member.self_ && m.epoch == member.epoch)
    })
    .await;
    assert!(b.voice_tx.send_scoped(guest_epoch, b"stale-guest").is_err());
    b.voice_tx.send(b"registered-voice").unwrap();
    assert_eq!(
        timeout(Duration::from_secs(2), a.voice_rx.recv())
            .await
            .unwrap()
            .unwrap()
            .data,
        b"registered-voice"
    );
    a.handle
        .command(
            AppCommand::VoiceState {
                muted: false,
                deafened: false,
            },
            Instant::now() + Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    a.voice_tx.send(b"to-registered-listener").unwrap();
    assert_eq!(
        timeout(Duration::from_secs(2), b.voice_rx.recv())
            .await
            .unwrap()
            .unwrap()
            .data,
        b"to-registered-listener"
    );
    a.handle
        .command(
            AppCommand::Chat {
                channel: 1,
                text: "中文消息🙂 👍🏽 👩‍💻 🇨🇳 e\u{301}".into(),
                id: "session-chat-1".into(),
            },
            Instant::now() + Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    wait_state(&mut a.handle, |s| {
        s.messages.iter().any(|m| m.client_id == "session-chat-1")
    })
    .await;
    wait_state(&mut b.handle, |s| {
        s.messages.iter().any(|m| m.client_id == "session-chat-1")
    })
    .await;
    let message = b
        .handle
        .state
        .borrow()
        .messages
        .iter()
        .find(|m| m.client_id == "session-chat-1")
        .unwrap()
        .clone();
    assert_eq!(message.nickname, "中文玩家🙂");
    assert_eq!(message.text, "中文消息🙂 👍🏽 👩‍💻 🇨🇳 e\u{301}");
    // A late subscriber receives the same UTF-8 through persisted channel history.
    let mut late_reader = app_session(address, key, "旁观者").await;
    wait_state(&mut late_reader.handle, |s| {
        s.messages.iter().any(|m| m.client_id == "session-chat-1")
    })
    .await;
    assert_eq!(
        late_reader
            .handle
            .state
            .borrow()
            .messages
            .iter()
            .find(|m| m.client_id == "session-chat-1")
            .unwrap()
            .text,
        message.text
    );
    late_reader.close().await;
    a.handle
        .command(
            AppCommand::Move(2),
            Instant::now() + Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    wait_state(&mut a.handle, |s| s.channel() == 2).await;
    assert!(a.handle.state.borrow().messages.is_empty());
    while a.voice_rx.try_recv().is_ok() {}
    b.voice_tx.send(b"other-channel").unwrap();
    assert!(
        timeout(Duration::from_millis(150), a.voice_rx.recv())
            .await
            .is_err()
    );
    let old_epoch = b.handle.state.borrow().state.epoch;
    b.handle
        .command(
            AppCommand::Move(2),
            Instant::now() + Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    wait_state(&mut b.handle, |s| s.channel() == 2).await;
    assert!(
        b.voice_tx
            .send_scoped(old_epoch, b"old-channel-frame")
            .is_err()
    );
    assert!(
        timeout(Duration::from_millis(100), a.voice_rx.recv())
            .await
            .is_err()
    );
    let new_epoch = b.handle.state.borrow().state.epoch;
    b.voice_tx
        .send_scoped(new_epoch, b"new-channel-frame")
        .unwrap();
    assert_eq!(
        timeout(Duration::from_secs(1), a.voice_rx.recv())
            .await
            .unwrap()
            .unwrap()
            .data,
        b"new-channel-frame"
    );
    for moving in [&mut a, &mut b] {
        moving
            .handle
            .command(
                AppCommand::Move(1),
                Instant::now() + Duration::from_secs(3),
                &cancel,
            )
            .await
            .unwrap();
        wait_state(&mut moving.handle, |s| s.channel() == 1).await;
    }
    a.voice_tx.send(b"returned-a").unwrap();
    b.voice_tx.send(b"returned-b").unwrap();
    assert_eq!(
        timeout(Duration::from_secs(2), a.voice_rx.recv())
            .await
            .unwrap()
            .unwrap()
            .data,
        b"returned-b"
    );
    assert_eq!(
        timeout(Duration::from_secs(2), b.voice_rx.recv())
            .await
            .unwrap()
            .unwrap()
            .data,
        b"returned-a"
    );
    let late = a.handle.clone();
    a.close().await;
    assert!(
        late.command(
            AppCommand::Watch {
                channels: true,
                members: true
            },
            Instant::now() + Duration::from_secs(1),
            &cancel
        )
        .await
        .is_err()
    );
    b.close().await;
}

#[tokio::test]
async fn application_session_owner_drop_stops_cloned_handles() {
    use resona_client::session::Command as AppCommand;
    let (_peer, address, key) = start_peer(&["-server"]);
    let session = app_session(address, key, "drop-owner").await;
    let mut handle = session.handle.clone();
    drop(session);
    wait_state(&mut handle, |s| s.closed.is_some()).await;
    assert!(
        handle
            .command(
                AppCommand::Move(2),
                Instant::now() + Duration::from_secs(1),
                &CancellationToken::new()
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn lost_command_acks_do_not_pause_incoming_voice() {
    use resona_client::session::Command as AppCommand;
    let (peer, address, key) = start_peer(&["-server", "-slow-command-acks"]);
    let mut listener = app_session(address, key, "listener").await;
    let source = app_session(peer.1.unwrap(), key, "speaker").await;
    source
        .handle
        .command(
            AppCommand::VoiceState {
                muted: false,
                deafened: false,
            },
            Instant::now() + Duration::from_secs(3),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    wait_state(&mut listener.handle, |s| s.state.members.len() == 2).await;
    let handle = listener.handle.clone();
    let command = tokio::spawn(async move {
        handle
            .command(
                AppCommand::Watch {
                    channels: true,
                    members: true,
                },
                Instant::now() + Duration::from_secs(3),
                &CancellationToken::new(),
            )
            .await
    });
    let voice = source.voice_tx.clone();
    let sending = tokio::spawn(async move {
        for _ in 0..40 {
            voice.send(b"test-opus").unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let mut received = 0;
    while let Ok(Some(_)) = timeout(Duration::from_millis(150), listener.voice_rx.recv()).await {
        received += 1;
        if received == 40 {
            break;
        }
    }
    sending.await.unwrap();
    command.await.unwrap().unwrap();
    assert!(
        received >= 32,
        "control ACK retransmit starved voice: received {received}/40"
    );
    listener.close().await;
    source.close().await;
}

#[cfg(feature = "audio")]
#[tokio::test]
async fn simultaneous_opus_speakers_continue_during_jetstream_chat() {
    use resona_client::{
        audio::{Decoder, Encoder, FRAME},
        session::Command as AppCommand,
    };
    let (_peer, address, key) = start_peer(&["-server"]);
    let mut listener = app_session(address, key, "listener").await;
    let left = app_session(address, key, "left").await;
    let right = app_session(address, key, "right").await;
    let cancel = CancellationToken::new();
    for source in [&left, &right] {
        source
            .handle
            .command(
                AppCommand::VoiceState {
                    muted: false,
                    deafened: false,
                },
                Instant::now() + Duration::from_secs(3),
                &cancel,
            )
            .await
            .unwrap();
    }
    wait_state(&mut listener.handle, |s| {
        s.state.members.len() == 3 && s.chat_status.status == 1
    })
    .await;
    let mut encoder = Encoder::new(48_000).unwrap();
    let pcm = std::array::from_fn(|i| (i as f32 * 0.08).sin() * 0.05);
    let mut bytes = [0; 1024];
    let n = encoder.encode(&pcm, &mut bytes).unwrap();
    let mut senders = Vec::new();
    for source in [&left, &right] {
        let voice = source.voice_tx.clone();
        let data = bytes[..n].to_vec();
        senders.push(tokio::spawn(async move {
            for _ in 0..100 {
                voice.send(&data).unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }));
    }
    let handle = listener.handle.clone();
    let chat = tokio::spawn(async move {
        for i in 0..3 {
            handle
                .command(
                    AppCommand::Chat {
                        channel: 1,
                        text: "voice regression test".into(),
                        id: format!("voice-chat-{i}"),
                    },
                    Instant::now() + Duration::from_secs(3),
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
    });
    let mut received = std::collections::HashMap::new();
    let mut decoders = std::collections::HashMap::new();
    let mut out = [0.0; FRAME * 6];
    let _ = timeout(Duration::from_secs(6), async {
        while let Some(packet) = listener.voice_rx.recv().await {
            let decoder = decoders
                .entry(packet.sender)
                .or_insert_with(|| Decoder::new().unwrap());
            assert_eq!(decoder.decode(Some(&packet.data), &mut out).unwrap(), FRAME);
            *received.entry(packet.sender).or_insert(0) += 1;
            if received.len() == 2 && received.values().all(|n| *n == 100) {
                break;
            }
        }
    })
    .await;
    for sender in senders {
        sender.await.unwrap();
    }
    chat.await.unwrap();
    wait_state(&mut listener.handle, |s| s.messages.len() == 3).await;
    assert_eq!(received.len(), 2);
    assert!(
        received.values().all(|n| *n >= 95),
        "voice delivery: {received:?}"
    );
    listener.close().await;
    left.close().await;
    right.close().await;
}

async fn wait_lifecycle(
    handle: &mut resona_client::lifecycle::Handle,
    mode: resona_client::lifecycle::Mode,
) {
    timeout(Duration::from_secs(4), async {
        loop {
            if handle.state.borrow().mode == mode {
                return;
            }
            handle.state.changed().await.unwrap();
        }
    })
    .await
    .expect("lifecycle state did not converge");
}

#[tokio::test]
async fn resource_observer_changes_scope_and_clears_on_disconnect() {
    use resona_client::{
        config::{Identity, ServerProfile},
        lifecycle::{Client, Mode},
        resources::{Interest, Observer},
    };
    let (_peer, address, key) = start_peer(&["-server"]);
    let dir = tempfile::tempdir().unwrap();
    let client = Client::start(std::sync::Arc::new(
        Identity::load_or_create(&dir.path().join("identity")).unwrap(),
    ));
    let mut life = client.handle.clone();
    let observer = Observer::start(life.state.clone());
    let mut status = observer.status.clone();
    let profile = ServerProfile {
        protocol: "resona-noise".into(),
        id: "resources".into(),
        name: "fixture".into(),
        nickname: "resources".into(),
        address: address.to_string(),
        server_public_key: key.iter().map(|b| format!("{b:02x}")).collect(),
        ..Default::default()
    };
    life.connect(profile, zeroize::Zeroizing::new("local-test-only".into()))
        .await
        .unwrap();
    wait_lifecycle(&mut life, Mode::Connected).await;
    for generation in 1..=3 {
        observer
            .set(Interest {
                active: generation != 2,
                generation,
                ..Default::default()
            })
            .unwrap();
        timeout(Duration::from_secs(4), async {
            loop {
                let s = status.borrow().clone();
                if s.generation == generation && s.state == "ready" {
                    break;
                }
                status.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert_eq!(status.borrow().session_id, life.state.borrow().session_id);
    }
    life.disconnect().await.unwrap();
    timeout(Duration::from_secs(2), async {
        loop {
            if status.borrow().state == "idle" {
                break;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(status.borrow().session_id.is_empty());
    observer.close().await;
    client.close().await;
}

#[tokio::test]
async fn recovery_reuses_rotated_token_after_channel_restore_interruption() {
    use resona_client::{
        config::{Identity, ServerProfile},
        lifecycle::{Client, Mode},
        session::{AccountRequest, Command as AppCommand},
    };
    let (_peer, address, key) = start_peer(&["-account-recovery"]);
    let dir = tempfile::tempdir().unwrap();
    let client = Client::start(std::sync::Arc::new(
        Identity::load_or_create(&dir.path().join("identity")).unwrap(),
    ));
    let mut handle = client.handle.clone();
    handle
        .connect(
            ServerProfile {
                protocol: "resona-noise".into(),
                id: "recovery".into(),
                name: "fault fixture".into(),
                nickname: "alice".into(),
                address: address.to_string(),
                server_public_key: key.iter().map(|b| format!("{b:02x}")).collect(),
                ..Default::default()
            },
            zeroize::Zeroizing::new(String::new()),
        )
        .await
        .unwrap();
    wait_lifecycle(&mut handle, Mode::Connected).await;
    let first = handle.state.borrow().session_id.clone();
    let session = handle.session(&first).unwrap();
    session
        .command(
            AppCommand::Account(AccountRequest {
                action: "register".into(),
                username: "alice".into(),
                password: zeroize::Zeroizing::new("fixture-only-password".into()),
                ..Default::default()
            }),
            Instant::now() + Duration::from_secs(3),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(&*session.account_token(), "fixture-token-1");
    assert_eq!(session.state.borrow().channel(), 2);
    let _ = session
        .command(
            AppCommand::VoiceState {
                muted: true,
                deafened: false,
            },
            Instant::now() + Duration::from_secs(3),
            &CancellationToken::new(),
        )
        .await;
    timeout(Duration::from_secs(12), async {
        loop {
            let view = handle.state.borrow_and_update().clone();
            assert_ne!(view.mode, Mode::Failed, "{}", view.error);
            if view.mode == Mode::Connected && view.session_id != first {
                let session = view.connection.unwrap();
                assert_eq!(session.state.borrow().channel(), 2);
                assert_eq!(session.state.borrow().state.account_name, "alice");
                assert_eq!(&*session.account_token(), "fixture-token-3");
                break;
            }
            handle.state.changed().await.unwrap();
        }
    })
    .await
    .expect("account recovery did not survive the interrupted restore");
    client.close().await;
}

#[tokio::test]
async fn lifecycle_preserves_identity_rejects_stale_session_and_stops_recovery() {
    use resona_client::{
        config::{Identity, ServerProfile},
        lifecycle::{Client, Mode},
    };
    let (peer, address, key) = start_peer(&["-server"]);
    let dir = tempfile::tempdir().unwrap();
    let identity =
        std::sync::Arc::new(Identity::load_or_create(&dir.path().join("identity")).unwrap());
    let uid = identity.uid();
    let client = Client::start(identity);
    let mut handle = client.handle.clone();
    let profile = ServerProfile {
        protocol: "resona-noise".into(),
        id: "bookmark".into(),
        name: "fixture".into(),
        nickname: "recover".into(),
        address: address.to_string(),
        server_public_key: key.iter().map(|b| format!("{b:02x}")).collect(),
        ..Default::default()
    };
    handle
        .connect(
            profile.clone(),
            zeroize::Zeroizing::new("local-test-only".into()),
        )
        .await
        .unwrap();
    wait_lifecycle(&mut handle, Mode::Connected).await;
    let first = handle.state.borrow().session_id.clone();
    assert_eq!(
        handle
            .session(&first)
            .unwrap()
            .state
            .borrow()
            .state
            .identity_uid,
        uid
    );
    handle.disconnect().await.unwrap();
    wait_lifecycle(&mut handle, Mode::Offline).await;
    handle
        .connect(
            profile.clone(),
            zeroize::Zeroizing::new("incorrect-test-only".into()),
        )
        .await
        .unwrap();
    wait_lifecycle(&mut handle, Mode::Failed).await;
    assert_eq!(
        handle.state.borrow().attempt,
        1,
        "authentication failure must not retry"
    );
    handle
        .connect(profile, zeroize::Zeroizing::new("local-test-only".into()))
        .await
        .unwrap();
    wait_lifecycle(&mut handle, Mode::Connected).await;
    let second = handle.state.borrow().session_id.clone();
    assert_ne!(first, second);
    assert!(handle.session(&first).is_err());
    assert_eq!(
        handle
            .session(&second)
            .unwrap()
            .state
            .borrow()
            .state
            .identity_uid,
        uid
    );
    drop(peer);
    wait_lifecycle(&mut handle, Mode::Reconnecting).await;
    handle.disconnect().await.unwrap();
    wait_lifecycle(&mut handle, Mode::Offline).await;
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(handle.state.borrow().mode, Mode::Offline);
    client.close().await;
}

#[tokio::test]
async fn lifecycle_disconnect_cancels_pending_handshake() {
    use resona_client::{
        config::{Identity, ServerProfile},
        lifecycle::{Client, Mode},
    };
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let identity =
        std::sync::Arc::new(Identity::load_or_create(&dir.path().join("identity")).unwrap());
    let client = Client::start(identity);
    let mut handle = client.handle.clone();
    handle
        .connect(
            ServerProfile {
                protocol: "resona-noise".into(),
                id: "dead".into(),
                name: "offline".into(),
                nickname: "test".into(),
                address: socket.local_addr().unwrap().to_string(),
                server_public_key: "07".repeat(32),
                ..Default::default()
            },
            zeroize::Zeroizing::new(String::new()),
        )
        .await
        .unwrap();
    wait_lifecycle(&mut handle, Mode::Connecting).await;
    let start = Instant::now();
    handle.disconnect().await.unwrap();
    wait_lifecycle(&mut handle, Mode::Offline).await;
    timeout(Duration::from_secs(1), client.close())
        .await
        .unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn restricted_channel_temporary_pull_identity_change_and_kick() {
    use resona_client::session::{AccountRequest, Command as C, Error as E, Handle};
    async fn send(h: &Handle, command: C) -> Result<(), E> {
        tokio::time::sleep(Duration::from_millis(550)).await;
        h.command(
            command,
            Instant::now() + Duration::from_secs(3),
            &CancellationToken::new(),
        )
        .await
    }
    let (peer, address, key) = start_peer(&["-server"]);
    let mut owner = app_session(address, key, "owner").await;
    send(
        &owner.handle,
        C::Account(AccountRequest {
            action: "register".into(),
            username: "access-owner".into(),
            password: "owner-test-password".to_string().into(),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    send(&owner.handle, C::ClaimOwner(peer.2.clone().unwrap().into()))
        .await
        .unwrap();
    send(
        &owner.handle,
        C::Watch {
            channels: true,
            members: true,
        },
    )
    .await
    .unwrap();
    send(
        &owner.handle,
        C::UpdateChannel {
            id: 2,
            name: "Administrators".into(),
            description: String::new(),
            bitrate: 32000,
            admin_only: true,
        },
    )
    .await
    .unwrap();
    wait_state(&mut owner.handle, |s| {
        s.state.can_moderate_members && s.state.channels.iter().any(|c| c.id == 2 && c.admin_only)
    })
    .await;
    let mut guest = app_session(address, key, "guest").await;
    assert_eq!(send(&guest.handle, C::Move(2)).await, Err(E::Rejected(4)));
    let member = guest
        .handle
        .state
        .borrow()
        .state
        .members
        .iter()
        .find(|m| m.id == guest.handle.state.borrow().state.self_)
        .unwrap()
        .clone();
    let pull = || C::ModerateMember {
        target: member.id as u16,
        instance: member.instance.clone(),
        action: "move".into(),
        channel: 2,
    };
    assert_eq!(send(&owner.handle, pull()).await, Err(E::Rejected(4)));
    send(&owner.handle, C::Move(2)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(550)).await;
    send(&owner.handle, pull()).await.unwrap();
    wait_state(&mut guest.handle, |s| {
        s.channel() == 2 && s.chat_status.channel == 2
    })
    .await;
    send(&owner.handle, C::Move(1)).await.unwrap();
    send(
        &guest.handle,
        C::VoiceState {
            muted: true,
            deafened: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        guest.handle.state.borrow().channel(),
        2,
        "inviter leaving must not eject temporary guest"
    );
    send(&guest.handle, C::Move(1)).await.unwrap();
    assert_eq!(send(&guest.handle, C::Move(2)).await, Err(E::Rejected(4)));
    send(&owner.handle, C::Move(2)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(550)).await;
    send(&owner.handle, pull()).await.unwrap();
    wait_state(&mut guest.handle, |s| s.channel() == 2).await;
    send(
        &guest.handle,
        C::Account(AccountRequest {
            action: "register".into(),
            username: "pulled-member".into(),
            password: "member-test-password".to_string().into(),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    wait_state(&mut guest.handle, |s| {
        s.channel() == 1 && !s.state.account_uid.is_empty()
    })
    .await;
    let uid = guest.handle.state.borrow().state.account_uid.clone();
    let recovery = guest.handle.account_token();
    assert_eq!(send(&guest.handle, C::Move(2)).await, Err(E::Rejected(4)));
    tokio::time::sleep(Duration::from_millis(550)).await;
    send(
        &owner.handle,
        C::ModerateMember {
            target: member.id as u16,
            instance: member.instance,
            action: "kick".into(),
            channel: 0,
        },
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(3), async {
        while guest.handle.state.borrow().closed.is_none() {
            guest.handle.state.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    guest.close().await;
    let mut reconnected = app_session(address, key, "reconnected").await;
    send(
        &reconnected.handle,
        C::Account(AccountRequest {
            action: "token".into(),
            token: recovery,
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    wait_state(&mut reconnected.handle, |s| s.state.account_uid == uid).await;
    assert_eq!(reconnected.handle.state.borrow().channel(), 1);
    assert_eq!(
        send(&reconnected.handle, C::Move(2)).await,
        Err(E::Rejected(4))
    );
    reconnected.close().await;
    owner.close().await;
}

struct Peer(Child, Option<std::net::SocketAddr>, Option<String>);
impl Drop for Peer {
    fn drop(&mut self) {
        self.0.stdin.take();
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < until {
            if self.0.try_wait().unwrap().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn fixture() -> &'static Path {
    static BINARY: OnceLock<PathBuf> = OnceLock::new();
    BINARY.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let dir = root.join("client/target/interop");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("go-peer{}", std::env::consts::EXE_SUFFIX));
        let status = Command::new("go")
            .args(["build", "-o"])
            .arg(&path)
            .arg("./client/tests/peer")
            .env("CGO_ENABLED", "0")
            .current_dir(root)
            .status()
            .expect("Go toolchain required for interoperability tests");
        assert!(status.success(), "Go fixture build failed");
        path
    })
}

fn peer(loss: bool) -> (Peer, std::net::SocketAddr, [u8; 32]) {
    start_peer(if loss { &["-loss"] } else { &[] })
}

fn start_peer(args: &[&str]) -> (Peer, std::net::SocketAddr, [u8; 32]) {
    let mut command = Command::new(fixture());
    command.args(args);
    let child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut peer = Peer(child, None, None);
    let stdout = peer.0.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let _ = tx.send(line);
    });
    let line = rx
        .recv_timeout(Duration::from_secs(8))
        .expect("Go peer startup timed out");
    reader.join().unwrap();
    let info: serde_json::Value = serde_json::from_str(&line).unwrap();
    let address = info["address"].as_str().unwrap().parse().unwrap();
    peer.1 = info["backend"].as_str().map(|s| s.parse().unwrap());
    peer.2 = info["claim"].as_str().map(str::to_owned);
    let key = info["public_key"].as_str().unwrap();
    let mut public = [0; 32];
    for (i, byte) in public.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&key[2 * i..2 * i + 2], 16).unwrap();
    }
    (peer, address, public)
}

async fn read_exact(connection: &mut Connection, out: &mut [u8]) {
    let cancel = CancellationToken::new();
    let mut at = 0;
    while at < out.len() {
        at += connection
            .control_rx
            .read(
                &mut out[at..],
                Instant::now() + Duration::from_secs(4),
                &cancel,
            )
            .await
            .unwrap();
    }
}

async fn exchange(loss: bool) {
    let (_peer, address, key) = peer(loss);
    let dial = CancellationToken::new();
    let mut connection = Connection::dial(address, &key, &dial).await.unwrap();
    dial.cancel(); // The established session must outlive its setup token.
    let mut binding = [0; 32];
    read_exact(&mut connection, &mut binding).await;
    assert_eq!(&binding, connection.channel_binding());
    let payload = (0..4097).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    let sender = connection.control_tx.clone();
    let sent = payload.clone();
    let task = tokio::spawn(async move {
        sender
            .write(
                &sent,
                Instant::now() + Duration::from_secs(5),
                &CancellationToken::new(),
            )
            .await
    });
    let mut received = vec![0; payload.len()];
    read_exact(&mut connection, &mut received).await;
    task.await.unwrap().unwrap();
    assert_eq!(received, payload, "retries must not duplicate stream bytes");
    connection
        .voice_tx
        .try_send(b"opaque opus test payload")
        .unwrap();
    let voice = timeout(
        Duration::from_secs(2),
        connection.voice_rx.recv(&CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(voice, b"opaque opus test payload");
    let waiting = connection.control_tx.clone();
    let closed = tokio::spawn(async move {
        // This read-only handle must stop accepting commands after owner close.
        tokio::time::sleep(Duration::from_millis(50)).await;
        waiting
            .write(
                b"late",
                Instant::now() + Duration::from_secs(1),
                &CancellationToken::new(),
            )
            .await
    });
    connection.close().await;
    assert!(closed.await.unwrap().is_err());
}

#[tokio::test]
async fn go_noise_bidirectional_stream_voice_and_close() {
    exchange(false).await;
}

#[tokio::test]
async fn go_noise_lost_handshake_and_ack_retries() {
    exchange(true).await;
}

#[tokio::test]
async fn incorrect_server_key_never_establishes_a_session() {
    let (_peer, address, _) = peer(false);
    let result = timeout(
        Duration::from_secs(6),
        Connection::dial(address, &[23; 32], &CancellationToken::new()),
    )
    .await
    .unwrap();
    assert!(matches!(
        result.err(),
        Some(Error::Timeout | Error::Authentication)
    ));
}

#[tokio::test]
async fn password_only_connection_and_public_server_trust_policy() {
    use resona_client::{
        config::{Identity, ServerProfile},
        session::{Error as SessionError, Session},
    };
    let (_peer, address, _) = start_peer(&["-server"]);
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::load_or_create(&dir.path().join("identity")).unwrap();
    let mut profile = ServerProfile {
        protocol: "resona-noise".into(),
        id: "password-only".into(),
        name: "test".into(),
        nickname: "guest".into(),
        address: address.to_string(),
        ..Default::default()
    };
    let cancel = CancellationToken::new();
    assert!(matches!(
        Session::connect(&profile, &identity, "", &cancel).await,
        Err(SessionError::ServerTrustRequired)
    ));
    assert!(matches!(
        Session::connect(&profile, &identity, "wrong", &cancel).await,
        Err(SessionError::AuthenticationRejected)
    ));
    let session = Session::connect(&profile, &identity, "local-test-only", &cancel)
        .await
        .unwrap();
    assert!(
        profile.server_public_key.is_empty(),
        "discovered keys must not change the bookmark or credential destination"
    );
    session.close().await;

    let (_public, address, key) = start_peer(&["-server", "-server-password", ""]);
    profile.address = address.to_string();
    assert!(matches!(
        Session::connect(&profile, &identity, "secret", &cancel).await,
        Err(SessionError::AuthenticationRejected)
    ));
    profile.server_public_key = key.iter().map(|b| format!("{b:02x}")).collect();
    let session = Session::connect(&profile, &identity, "", &cancel)
        .await
        .unwrap();
    session.close().await;
}

#[tokio::test]
async fn cancelling_password_authentication_does_not_send_identity() {
    use resona_client::server_auth;
    // The raw fixture sends its channel binding then echoes bytes; it is not
    // an application server and cannot complete PAKE or receive a Hello.
    let (_peer, address, key) = peer(false);
    let cancel = CancellationToken::new();
    let mut conn = Connection::dial(address, &key, &cancel).await.unwrap();
    let mut binding = [0; 32];
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut offset = 0;
    while offset < binding.len() {
        offset += conn
            .control_rx
            .read(&mut binding[offset..], deadline, &cancel)
            .await
            .unwrap();
    }
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        trigger.cancel();
    });
    let error = server_auth::authenticate(&mut conn, "secret", true, deadline, &cancel)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        resona_client::session::Error::Transport(Error::Cancelled)
    );
    conn.close().await;
}

#[tokio::test]
async fn pake_rejects_another_noise_channel_and_cancels_while_waiting_for_ke2() {
    for fault in ["binding", "pause"] {
        let (_peer, address, _) = start_peer(&["-auth-fault", fault]);
        let cancel = CancellationToken::new();
        let mut conn = Connection::dial_optional(address, None, &cancel)
            .await
            .unwrap();
        if fault == "pause" {
            let trigger = cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                trigger.cancel();
            });
        }
        let error = resona_client::server_auth::authenticate(
            &mut conn,
            "local-test-only",
            false,
            Instant::now() + Duration::from_secs(2),
            &cancel,
        )
        .await
        .unwrap_err();
        assert_eq!(
            error,
            if fault == "pause" {
                resona_client::session::Error::Transport(Error::Cancelled)
            } else {
                resona_client::session::Error::AuthenticationRejected
            }
        );
        conn.close().await;
    }
}

#[tokio::test]
async fn cancel_pending_handshake_and_pending_read() {
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        trigger.cancel();
    });
    let result = timeout(
        Duration::from_secs(1),
        Connection::dial(address, &[1; 32], &cancel),
    )
    .await
    .unwrap();
    assert_eq!(result.err(), Some(Error::Cancelled));
    let (_peer, address, key) = peer(false);
    let mut connection = Connection::dial(address, &key, &CancellationToken::new())
        .await
        .unwrap();
    read_exact(&mut connection, &mut [0; 32]).await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(
        connection
            .control_rx
            .read(
                &mut [0; 1],
                Instant::now() + Duration::from_secs(1),
                &cancel
            )
            .await,
        Err(Error::Cancelled)
    );
    connection.voice_tx.try_send(b"still connected").unwrap();
    assert_eq!(
        timeout(
            Duration::from_secs(1),
            connection.voice_rx.recv(&CancellationToken::new())
        )
        .await
        .unwrap()
        .unwrap(),
        b"still connected"
    );
    connection.close().await;
}

#[tokio::test]
async fn timed_out_partial_write_closes_the_session() {
    let (_peer, address, key) = start_peer(&["-blackhole-acks"]);
    let mut connection = Connection::dial(address, &key, &CancellationToken::new())
        .await
        .unwrap();
    read_exact(&mut connection, &mut [0; 32]).await;
    let error = connection
        .control_tx
        .write(
            b"cannot safely retry",
            Instant::now() + Duration::from_millis(80),
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(error, Err(Error::Timeout)));
    timeout(Duration::from_secs(1), connection.closed())
        .await
        .unwrap();
    assert!(connection.voice_tx.try_send(b"must stop").is_err());
    connection.close().await;
}

#[tokio::test]
async fn full_control_receive_queue_resumes_without_loss() {
    let (_peer, address, key) = peer(false);
    let mut connection = Connection::dial(address, &key, &CancellationToken::new())
        .await
        .unwrap();
    read_exact(&mut connection, &mut [0; 32]).await;
    let payload = (0..50000).map(|n| (n % 239) as u8).collect::<Vec<_>>();
    let sender = connection.control_tx.clone();
    let sent = payload.clone();
    let task = tokio::spawn(async move {
        sender
            .write(
                &sent,
                Instant::now() + Duration::from_secs(6),
                &CancellationToken::new(),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    let mut received = vec![0; payload.len()];
    read_exact(&mut connection, &mut received).await;
    task.await.unwrap().unwrap();
    assert_eq!(received, payload);
    connection.close().await;
}

#[tokio::test]
async fn partial_application_frame_survives_read_timeout() {
    use resona_client::wire::{self, pb};
    let (_peer, address, key) = peer(false);
    let mut connection = Connection::dial(address, &key, &CancellationToken::new())
        .await
        .unwrap();
    read_exact(&mut connection, &mut [0; 32]).await;
    let cancel = CancellationToken::new();
    let frame = wire::pack(
        pb::Kind::Chat,
        8,
        &pb::Command {
            text: "partial".into(),
            ..Default::default()
        },
    )
    .unwrap();
    connection
        .control_tx
        .write(
            &frame[..2],
            Instant::now() + Duration::from_secs(1),
            &cancel,
        )
        .await
        .unwrap();
    let mut reader = wire::FrameReader::default();
    assert_eq!(
        reader
            .read(
                &mut connection.control_rx,
                Instant::now() + Duration::from_millis(30),
                &cancel
            )
            .await
            .err(),
        Some(Error::Timeout)
    );
    connection
        .control_tx
        .write(
            &frame[2..],
            Instant::now() + Duration::from_secs(1),
            &cancel,
        )
        .await
        .unwrap();
    let decoded = reader
        .read(
            &mut connection.control_rx,
            Instant::now() + Duration::from_secs(1),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(decoded.request, 8);
    connection.close().await;
}

#[tokio::test]
async fn buffered_read_honors_cancel_and_deadline_without_consuming_bytes() {
    let (_peer, address, key) = peer(false);
    let mut connection = Connection::dial(address, &key, &CancellationToken::new())
        .await
        .unwrap();
    read_exact(&mut connection, &mut [0; 32]).await;
    let cancel = CancellationToken::new();
    connection
        .control_tx
        .write(
            b"buffered",
            Instant::now() + Duration::from_secs(1),
            &cancel,
        )
        .await
        .unwrap();
    let mut first = [0; 1];
    assert_eq!(
        connection
            .control_rx
            .read(&mut first, Instant::now() + Duration::from_secs(1), &cancel)
            .await
            .unwrap(),
        1
    );
    assert_eq!(&first, b"b");
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        connection
            .control_rx
            .read(
                &mut first,
                Instant::now() + Duration::from_secs(1),
                &cancelled
            )
            .await,
        Err(Error::Cancelled)
    );
    assert_eq!(
        connection
            .control_rx
            .read(&mut first, Instant::now(), &cancel)
            .await,
        Err(Error::Timeout)
    );
    let mut rest = [0; 7];
    read_exact(&mut connection, &mut rest).await;
    assert_eq!(&rest, b"uffered");
    connection.close().await;
}

#[tokio::test]
async fn dropping_submitted_write_closes_all_handles() {
    let (_peer, address, key) = start_peer(&["-blackhole-acks"]);
    let mut connection = Connection::dial(address, &key, &CancellationToken::new())
        .await
        .unwrap();
    read_exact(&mut connection, &mut [0; 32]).await;
    let sender = connection.control_tx.clone();
    let task = tokio::spawn(async move {
        sender
            .write(
                b"submitted",
                Instant::now() + Duration::from_secs(3),
                &CancellationToken::new(),
            )
            .await
    });
    let mut echo = [0; 9];
    read_exact(&mut connection, &mut echo).await; // Peer retained the write; ACK is deliberately lost.
    assert_eq!(&echo, b"submitted");
    task.abort();
    let _ = task.await;
    timeout(Duration::from_secs(1), connection.closed())
        .await
        .unwrap();
    assert!(connection.voice_tx.try_send(b"late").is_err());
    connection.close().await;
}

#[tokio::test]
async fn owner_drop_cancels_a_pending_write() {
    let (_peer, address, key) = start_peer(&["-blackhole-acks"]);
    let mut connection = Connection::dial(address, &key, &CancellationToken::new())
        .await
        .unwrap();
    read_exact(&mut connection, &mut [0; 32]).await;
    let sender = connection.control_tx.clone();
    let task = tokio::spawn(async move {
        sender
            .write(
                b"pending",
                Instant::now() + Duration::from_secs(3),
                &CancellationToken::new(),
            )
            .await
    });
    read_exact(&mut connection, &mut [0; 7]).await;
    let voice = connection.voice_tx.clone();
    drop(connection);
    assert!(
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(voice.try_send(b"late").is_err());
}

#[tokio::test]
async fn go_server_authentication_and_jetstream_chat() {
    use prost::Message;
    use resona_client::wire::{self, pb};
    let (_peer, address, key) = start_peer(&["-server"]);
    let cancel = CancellationToken::new();
    let mut connection = Connection::dial(address, &key, &cancel).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    resona_client::server_auth::authenticate(
        &mut connection,
        "local-test-only",
        true,
        deadline,
        &cancel,
    )
    .await
    .unwrap();
    let hello = wire::sign_hello(
        &[11; 32],
        connection.channel_binding(),
        "Rust tester".into(),
    )
    .unwrap();
    let expected_uid = wire::identity_uid(hello.public_key.as_slice().try_into().unwrap());
    wire::send(
        &connection.control_tx,
        pb::Kind::Hello,
        0,
        &hello,
        deadline,
        &cancel,
    )
    .await
    .unwrap();
    let mut reader = wire::FrameReader::default();
    let welcome = reader
        .read(&mut connection.control_rx, deadline, &cancel)
        .await
        .unwrap();
    assert_eq!(welcome.kind, pb::Kind::Welcome as i32);
    assert_eq!(welcome.request, 0);
    let state = pb::State::decode(welcome.body.as_slice()).unwrap();
    assert!(wire::valid_state(&state, &expected_uid));
    let command = pb::Command {
        channel: 1,
        text: "Rust to Go bounded chat".into(),
        message_id: "rust-interop-0001".into(),
        ..Default::default()
    };
    wire::send(
        &connection.control_tx,
        pb::Kind::Chat,
        1,
        &command,
        deadline,
        &cancel,
    )
    .await
    .unwrap();
    let (mut reply, mut echo) = (false, false);
    while !reply || !echo {
        let frame = reader
            .read(&mut connection.control_rx, deadline, &cancel)
            .await
            .unwrap();
        if frame.kind == pb::Kind::Reply as i32 && frame.request == 1 {
            assert_eq!(pb::Reply::decode(frame.body.as_slice()).unwrap().code, 0);
            reply = true;
        }
        if frame.kind == pb::Kind::Message as i32 {
            let message = pb::Message::decode(frame.body.as_slice()).unwrap();
            assert_eq!(message.text, command.text);
            assert_eq!(message.client_id, command.message_id);
            assert_eq!(message.author_uid, expected_uid);
            assert!(message.sequence > 0 && message.timestamp > 0 && message.self_);
            echo = true;
        }
    }
    connection.close().await;
}

#[tokio::test]
async fn go_server_rejects_wrong_password_and_replayed_identity_proof() {
    use resona_client::wire::{self, pb};
    let (_peer, address, key) = start_peer(&["-server"]);
    for wrong_password in [true, false] {
        let cancel = CancellationToken::new();
        let mut connection = Connection::dial(address, &key, &cancel).await.unwrap();
        let binding = if wrong_password {
            *connection.channel_binding()
        } else {
            [0; 32]
        };
        let password = if wrong_password {
            "incorrect"
        } else {
            "local-test-only"
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        let authenticated = resona_client::server_auth::authenticate(
            &mut connection,
            password,
            true,
            deadline,
            &cancel,
        )
        .await;
        if wrong_password {
            assert!(matches!(
                authenticated,
                Err(resona_client::session::Error::AuthenticationRejected)
            ));
            connection.close().await;
            continue;
        }
        authenticated.unwrap();
        let hello = wire::sign_hello(&[13; 32], &binding, "Rust rejected".into()).unwrap();
        let sent = wire::send(
            &connection.control_tx,
            pb::Kind::Hello,
            0,
            &hello,
            deadline,
            &cancel,
        )
        .await;
        let error = match sent {
            Err(error) => error,
            Ok(()) => wire::FrameReader::default()
                .read(&mut connection.control_rx, deadline, &cancel)
                .await
                .expect_err("rejected login must not receive Welcome"),
        };
        assert_eq!(error, Error::RemoteClosed(2));
        connection.close().await;
    }
}
