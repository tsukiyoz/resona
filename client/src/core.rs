//! In-process product API. Blocking OS calls never run on the UI or transport.
use crate::{
    audio, build_info::BuildInfo, config, credentials, diagnostics, lifecycle, model,
    noise::CancellationToken, resources, session, updates, workspace::Projection,
};
mod command;
mod dispatch;
mod profiles;
mod runtime;
use crate::workspace::Preview;
pub use command::{ChannelSettings, Command, Intent, Moderation, Reply};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex as AsyncMutex, Semaphore, watch},
    task::JoinHandle,
    time::Instant,
};
use zeroize::Zeroizing;

pub type Result<T> = std::result::Result<T, String>;
#[derive(Clone)]
pub struct View {
    pub workspace: Arc<model::Workspace>,
    pub voice: model::VoiceState,
    pub network_quality: Option<model::NetworkQuality>,
    pub microphone_test: model::VoiceState,
    pub resources: ResourceView,
    pub update: updates::Status,
    pub notifications: NotificationView,
}

#[derive(Clone, Debug, Default)]
pub struct ResourceView {
    pub status: resources::Status,
    pub workspace: Option<Arc<model::Workspace>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationView {
    pub session: model::Session,
    pub notifications: Vec<model::Notification>,
}

pub struct Options {
    #[cfg(test)]
    silent_devices: bool,
    pub directory: PathBuf,
    pub processor_library: PathBuf,
    pub info: BuildInfo,
    pub update: updates::Settings,
    pub credentials: Option<Box<dyn credentials::Backend + Send + Sync>>,
}
impl Options {
    pub fn local() -> Result<Self> {
        let info = BuildInfo::default();
        let distribution = std::env::current_exe()
            .ok()
            .map(|p| updates::distribution(&p, &info.version))
            .unwrap_or_default();
        Ok(Self {
            #[cfg(test)]
            silent_devices: false,
            directory: config::directory().map_err(str::to_owned)?,
            processor_library: audio::library_path(),
            credentials: None,
            update: updates::Settings {
                endpoint: env!("RESONA_UPDATE_URL").into(),
                public_key: env!("RESONA_UPDATE_PUBLIC_KEY").into(),
                current: info.version.clone(),
                distribution,
            },
            info,
        })
    }
}
struct Local {
    projection: Projection,
    preferences: audio::Config,
    monitor_restore: Option<audio::Config>,
    ready_generation: Option<u64>,
    quality_published_at: Option<tokio::time::Instant>,
    closing: bool,
}
struct App {
    local: Mutex<Local>,
    credentials: credentials::SharedStore,
    accounts: Option<credentials::Accounts>,
    secure_storage: bool,
    credential_operation: AsyncMutex<()>,
    connection_operation: AsyncMutex<()>,
    connection_revision: AtomicU64,
    voice_operation: AsyncMutex<()>,
    life: lifecycle::Handle,
    audio: audio::Handle,
    sounds: audio::SoundHandle,
    interest: watch::Sender<resources::Interest>,
    updates: AsyncMutex<updates::Manager>,
    options: Options,
    processors: Vec<audio::OptionInfo>,
    recorder: Arc<diagnostics::Recorder>,
    publish: watch::Sender<View>,
    cancel: CancellationToken,
    slots: Arc<Semaphore>,
}
#[derive(Clone)]
pub struct Handle {
    app: Arc<App>,
    pub view: watch::Receiver<View>,
}
impl Handle {
    pub async fn prepare_update(&self) -> Result<updates::PreparedUpdate> {
        if self.app.lock().closing {
            return Err("应用正在退出".into());
        }
        self.app.updates.lock().await.prepare_install().await
    }
    pub async fn request(&self, command: Command) -> Result<Reply> {
        if matches!(command, Command::InstallUpdate) {
            return self.prepare_update().await.map(Reply::PreparedUpdate);
        }
        let _slot = if command.urgent() {
            None
        } else {
            Some(
                self.app
                    .slots
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| "操作繁忙，请稍后重试")?,
            )
        };
        tokio::select! { biased;
            _=self.app.cancel.cancelled()=>Err("客户端已关闭".into()),
            result=self.app.dispatch(command)=>result,
        }
    }
}
pub struct Core {
    pub handle: Handle,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
}
impl Drop for Core {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
impl Core {
    pub async fn start(mut options: Options) -> Result<Self> {
        let directory = options.directory.clone();
        let library = options.processor_library.clone();
        let (profiles, identity, factory) = tokio::task::spawn_blocking(move || {
            let profiles = config::ProfileStore::new(directory.join("servers.json"))
                .load()
                .map_err(str::to_owned)?;
            let identity = config::Identity::load_or_create(&directory.join("native-identity.key"))
                .map_err(str::to_owned)?;
            Ok::<_, String>((profiles, identity, audio::Factory::new(&library)))
        })
        .await
        .map_err(|_| "无法初始化本地配置")??;
        let secure_storage =
            options.credentials.is_some() || credentials::Store::<credentials::Native>::available();
        let credentials: credentials::SharedStore = Arc::new(Mutex::new(credentials::Store::new(
            options
                .credentials
                .take()
                .unwrap_or_else(|| Box::new(credentials::Native)),
        )));
        let accounts = secure_storage.then(|| credentials::Accounts::new(credentials.clone()));
        let mut client =
            lifecycle::Client::start_with_credentials(Arc::new(identity), accounts.clone());
        let packets = client.take_voice_rx();
        let observer = resources::Observer::start(client.handle.state.clone());
        #[cfg(test)]
        let engine = if options.silent_devices {
            audio::Engine::start_silent(factory.clone())?
        } else {
            audio::Engine::start(factory.clone())?
        };
        #[cfg(not(test))]
        let engine = audio::Engine::start(factory.clone())?;
        let sounds = audio::Sounds::start()?;
        let updater = updates::Manager::new(options.update.clone());
        let update_status = updater.status.clone();
        let projection = Projection::new(profiles);
        let (publish, view) = watch::channel(View {
            workspace: Arc::new(projection.workspace.clone()),
            voice: model::VoiceState::default(),
            network_quality: None,
            microphone_test: model::VoiceState::default(),
            resources: ResourceView {
                status: resources::Status {
                    state: "idle".into(),
                    ..Default::default()
                },
                workspace: None,
            },
            update: update_status.borrow().clone(),
            notifications: NotificationView::default(),
        });
        let cancel = CancellationToken::new();
        let app = Arc::new(App {
            secure_storage,
            local: Mutex::new(Local {
                projection,
                preferences: audio::Config {
                    activation_mode: "continuous".into(),
                    vad_threshold_db: -40,
                    ..Default::default()
                },
                monitor_restore: None,
                ready_generation: None,
                quality_published_at: None,
                closing: false,
            }),
            credentials,
            accounts,
            credential_operation: AsyncMutex::new(()),
            connection_operation: AsyncMutex::new(()),
            connection_revision: AtomicU64::new(0),
            voice_operation: AsyncMutex::new(()),
            life: client.handle.clone(),
            audio: engine.handle.clone(),
            sounds: sounds.handle.clone(),
            interest: observer.interest_handle(),
            updates: AsyncMutex::new(updater),
            options,
            processors: factory.options(),
            recorder: Arc::new(diagnostics::Recorder::default()),
            publish,
            cancel: cancel.clone(),
            slots: Arc::new(Semaphore::new(8)),
        });
        let handle = Handle {
            app: app.clone(),
            view,
        };
        let task = tokio::spawn(run(
            app,
            client,
            observer,
            engine,
            sounds,
            packets,
            update_status,
        ));
        Ok(Self {
            handle,
            cancel,
            task: Some(task),
        })
    }
    pub async fn close(mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}
async fn run(
    app: Arc<App>,
    client: lifecycle::Client,
    observer: resources::Observer,
    engine: audio::Engine,
    sounds: audio::Sounds,
    mut packets: tokio::sync::mpsc::Receiver<lifecycle::VoicePacket>,
    mut update: watch::Receiver<updates::Status>,
) {
    let mut life = app.life.state.clone();
    let mut audio = app.audio.state.clone();
    let mut resource = observer.status.clone();
    let mut observed: Option<watch::Receiver<session::Snapshot>> = None;
    let mut rtt = None::<watch::Receiver<Option<crate::noise::Rtt>>>;
    let mut generation = u64::MAX;
    let mut started_generation = None;
    let mut previous_mode = lifecycle::Mode::Offline;
    let mut previous_connection = None::<lifecycle::State>;
    let mut monitor_scope = (0, 0);
    let mut jobs = tokio::task::JoinSet::new();
    app.recorder.record(diagnostics::Kind::Started, &[]);
    loop {
        tokio::select! { biased;
            _=app.cancel.cancelled()=>break,
            result=life.changed()=>{if result.is_err(){break;} let current=life.borrow_and_update().clone();
                if previous_connection.as_ref().is_some_and(|old| current.mode != lifecycle::Mode::Connected || old.generation != current.generation)
                    && let Some(quality)=previous_connection.take().and_then(|old| App::quality(&old, &audio.borrow())) {
                    app.recorder.record_quality(&quality);
                }
                if current.mode==lifecycle::Mode::Connected {previous_connection=Some(current.clone());}
                if current.mode!=previous_mode {
                    let kind=match current.mode {lifecycle::Mode::Connected=>diagnostics::Kind::ConnectionEstablished,lifecycle::Mode::Reconnecting=>diagnostics::Kind::ConnectionLost,lifecycle::Mode::Failed=>diagnostics::Kind::ConnectionFailed,lifecycle::Mode::Offline=>diagnostics::Kind::ConnectionCancelled,_=>diagnostics::Kind::ConnectionRequested};
                    app.recorder.record(kind,&[(diagnostics::Field::Generation,current.generation as i64),(diagnostics::Field::Attempt,current.attempt.into())]);previous_mode=current.mode;
                }
                if generation!=current.generation { generation=current.generation; observed=current.connection.as_ref().map(|c|c.state.clone());
                    monitor_scope=(generation,current.connection.as_ref().map_or(0,|c|c.state.borrow().state.epoch));
                    app.lock().ready_generation=None; }
                if current.mode==lifecycle::Mode::Connected && started_generation!=Some(current.generation){started_generation=Some(current.generation);observed=current.connection.as_ref().map(|c|c.state.clone());
                    let worker=app.clone();let expected=current.generation;jobs.spawn(async move{worker.start_connected(expected).await;}); }
                rtt=current.connection.as_ref().filter(|_|current.mode==lifecycle::Mode::Connected).map(|c|c.rtt.clone());
                app.refresh(true);
            },
            result=async{match &mut observed{Some(rx)=>rx.changed().await,None=>std::future::pending().await}}=>{
                if result.is_err(){observed=None;}
                let scope=app.snapshot();let scope=(scope.0.generation,scope.1.as_ref().map_or(0,|s|s.state.epoch));
                if scope!=monitor_scope && app.lock().monitor_restore.is_some(){let worker=app.clone();jobs.spawn(async move{worker.stop_monitor_after_move(scope.0).await;});}
                monitor_scope=scope;app.refresh(true);
            },
            result=audio.changed()=>{if result.is_err(){break;} app.refresh(false);},
            result=async{match &mut rtt{Some(rx)=>rx.changed().await,None=>std::future::pending().await}}=>{
                if result.is_err(){rtt=None;}
                if app.interest.borrow().active { app.refresh(false); }
            },
            result=resource.changed()=>{if result.is_err(){break;} let status=resource.borrow_and_update().clone();
                app.refresh(true);
                app.publish.send_modify(|v| {
                    if !status.session_id.is_empty()
                        && (v.workspace.session.id != status.session_id || !v.workspace.connected())
                    {
                        return;
                    }
                    let workspace = (status.state == "ready" && app.interest.borrow().active)
                        .then(|| v.workspace.clone());
                    v.resources = ResourceView { status, workspace };
                });
            },
            result=update.changed()=>{if result.is_err(){break;}app.publish.send_modify(|v|v.update=update.borrow_and_update().clone());},
            Some(packet)=packets.recv()=>{app.audio.push(packet);},
            Some(_)=jobs.join_next(),if !jobs.is_empty()=>{},
        }
    }
    {
        let mut local = app.lock();
        local.closing = true;
        local.ready_generation = None;
    }
    app.audio.ptt(false).ok();
    app.audio.route(audio::Route::default(), None).ok();
    app.sounds.stop();
    jobs.abort_all();
    while jobs.join_next().await.is_some() {}
    let _ = tokio::join!(
        observer.close(),
        client.close(),
        engine.close(),
        sounds.close()
    );
    app.updates.lock().await.stop().await;
    if let Some(accounts) = &app.accounts {
        // Never hold application exit hostage to an unanswered OS dialog.
        let _ = tokio::time::timeout(Duration::from_millis(250), accounts.flush()).await;
    }
    app.recorder.record(diagnostics::Kind::CoreStopped, &[]);
}

#[cfg(test)]
mod tests {
    use super::*;
    struct DeleteBackend(Arc<Mutex<Option<&'static str>>>);
    impl credentials::Backend for DeleteBackend {
        fn has(&self, _: &str) -> credentials::Result<bool> {
            Ok(false)
        }
        fn get(&self, _: &str) -> credentials::Result<Vec<u8>> {
            Err(credentials::Error::NotFound)
        }
        fn set(&self, _: &str, _: &[u8]) -> credentials::Result<()> {
            Ok(())
        }
        fn delete(&self, key: &str) -> credentials::Result<()> {
            let kind = if key.starts_with("account-token:") {
                "account"
            } else {
                "password"
            };
            if *self.0.lock().unwrap() == Some(kind) {
                Err(credentials::Error::Denied)
            } else {
                Ok(())
            }
        }
    }
    #[tokio::test]
    async fn bookmark_delete_preserves_profile_on_credential_failure_and_can_retry() {
        for (kind, message) in [
            ("account", "无法清除已保存登录"),
            ("password", "无法清除已保存密码"),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let failure = Arc::new(Mutex::new(Some(kind)));
            let mut options = Options::local().unwrap();
            options.directory = directory.path().into();
            options.silent_devices = true;
            options.processor_library = PathBuf::from("/no-optional-library");
            options.credentials = Some(Box::new(DeleteBackend(failure.clone())));
            let core = Core::start(options).await.unwrap();
            let handle = &core.handle;
            let profile = config::ServerProfile {
                id: "delete-fixture".into(),
                protocol: "resona-noise".into(),
                name: "fixture".into(),
                nickname: "guest".into(),
                address: "127.0.0.1:9988".into(),
                server_public_key: "11".repeat(32),
                ..Default::default()
            };
            handle
                .request(Command::SaveServer {
                    profile: profile.clone(),
                    password: Default::default(),
                })
                .await
                .unwrap();
            let store = config::ProfileStore::new(directory.path().join("servers.json"));
            let error = handle
                .request(Command::DeleteServer {
                    id: profile.id.clone(),
                })
                .await
                .unwrap_err();
            assert!(error.starts_with(message), "{error}");
            assert!(error.contains("未获系统授权"));
            assert_eq!(store.load().unwrap(), vec![profile.clone()]);
            assert_eq!(
                handle.view.borrow().workspace.servers,
                vec![profile.clone()]
            );
            *failure.lock().unwrap() = None;
            let result = handle
                .request(Command::DeleteServer {
                    id: profile.id.clone(),
                })
                .await
                .unwrap();
            assert!(result.into_workspace().unwrap().servers.is_empty());
            assert!(store.load().unwrap().is_empty());
            assert!(handle.view.borrow().workspace.servers.is_empty());
            core.close().await;
        }
    }
    async fn test_core() -> (tempfile::TempDir, Core) {
        let directory = tempfile::tempdir().unwrap();
        let mut options = Options::local().unwrap();
        options.directory = directory.path().into();
        options.silent_devices = true;
        options.processor_library = PathBuf::from("/no-optional-library");
        let core = Core::start(options).await.unwrap();
        (directory, core)
    }
    #[tokio::test]
    async fn workspace_query_reuses_published_snapshot() {
        let (_directory, core) = test_core().await;
        let workspace = core
            .handle
            .request(Command::GetWorkspace)
            .await
            .unwrap()
            .into_workspace()
            .unwrap();
        assert!(Arc::ptr_eq(
            &workspace,
            &core.handle.view.borrow().workspace
        ));
        core.close().await;
    }
    #[tokio::test]
    async fn capabilities_advertise_only_available_audio_processors() {
        let (_directory, core) = test_core().await;
        let Reply::Capabilities(capabilities) =
            core.handle.request(Command::GetCapabilities).await.unwrap()
        else {
            panic!("expected capabilities")
        };
        // Core is only compiled with native audio; optional libraries may be absent.
        assert!(capabilities.voice);
        for (phase, name) in [
            ("preprocess", "aec"),
            ("preprocess", "ans"),
            ("postprocess", "agc"),
        ] {
            let options = capabilities
                .audio_processors
                .iter()
                .filter(|option| option.phase == phase && option.name == name)
                .collect::<Vec<_>>();
            assert_eq!(options.len(), 2);
            assert!(options.iter().any(|option| option.id == "none"));
            assert!(options.iter().any(|option| option.id == "speex"));
            assert!(options.iter().all(|option| !option.description.is_empty()));
        }
        core.close().await;
    }
    #[tokio::test]
    async fn stopped_monitor_reply_is_independent_of_restored_voice() {
        let (_directory, core) = test_core().await;
        let handle = core.handle.clone();
        handle
            .request(Command::ConfigureMicrophoneTest(audio::Config {
                enabled: true,
                muted: false,
                ..Default::default()
            }))
            .await
            .unwrap();
        let started = handle.view.borrow().microphone_test.clone();
        handle.app.lock().monitor_restore = Some(audio::Config {
            enabled: true,
            deafened: true,
            ..Default::default()
        });
        let stopped = handle
            .request(Command::ConfigureMicrophoneTest(audio::Config::default()))
            .await
            .unwrap();
        let stopped = stopped.into_voice().unwrap();
        assert!(!stopped.enabled);
        assert_eq!(handle.view.borrow().microphone_test, stopped);
        assert!(!started.muted);
        assert!(handle.view.borrow().microphone_test.operation > started.operation);
        assert!(handle.app.audio.state.borrow().config.enabled);
        core.close().await;
    }
    #[tokio::test]
    async fn gain_only_updates_cannot_undo_a_queued_mute() {
        let (_directory, core) = test_core().await;
        let app = core.handle.app.clone();
        app.configure(
            audio::Config {
                muted: false,
                ..Default::default()
            },
            false,
            None,
        )
        .await
        .unwrap();
        let guard = app.voice_operation.lock().await;
        let muted = app.clone();
        let mute =
            tokio::spawn(
                async move { muted.configure(audio::Config::default(), false, None).await },
            );
        tokio::task::yield_now().await;
        let handle = core.handle.clone();
        let gain =
            tokio::spawn(async move { handle.request(Command::SetInputGain { gain: 125 }).await });
        tokio::task::yield_now().await;
        drop(guard);
        mute.await.unwrap().unwrap();
        gain.await.unwrap().unwrap();
        let config = app.audio.state.borrow().config.clone();
        assert!(config.muted);
        assert_eq!(config.input_gain, 125);
        core.close().await;
    }
    #[tokio::test]
    async fn failed_monitor_stop_is_retryable_and_shutdown_stops_capture() {
        let (_directory, core) = test_core().await;
        let handle = core.handle.clone();
        let app = handle.app.clone();
        let monitor = audio::Config {
            enabled: true,
            muted: false,
            ..Default::default()
        };
        handle
            .request(Command::ConfigureMicrophoneTest(monitor.clone()))
            .await
            .unwrap();
        assert!(app.audio.state.borrow().active);
        app.lock()
            .monitor_restore
            .as_mut()
            .unwrap()
            .processing
            .preprocess[0] = audio::Spec {
            name: "aec".into(),
            backend: "unavailable".into(),
            ..Default::default()
        };
        assert!(
            handle
                .request(Command::ConfigureMicrophoneTest(audio::Config::default()))
                .await
                .is_err()
        );
        assert!(app.lock().monitor_restore.is_some());
        assert!(app.audio.state.borrow().active);
        app.lock().monitor_restore = Some(audio::Config::default());
        handle
            .request(Command::ConfigureMicrophoneTest(audio::Config::default()))
            .await
            .unwrap();
        assert!(!app.audio.state.borrow().active);
        assert!(app.lock().monitor_restore.is_none());
        handle
            .request(Command::ConfigureMicrophoneTest(monitor))
            .await
            .unwrap();
        let permits = app.slots.clone().acquire_many_owned(8).await.unwrap();
        assert!(handle.request(Command::GetWorkspace).await.is_err());
        handle
            .request(Command::PrepareShutdown {
                notification_enabled: false,
                notification_volume: 0,
            })
            .await
            .unwrap();
        assert!(!app.audio.state.borrow().active);
        assert!(!app.audio.state.borrow().config.enabled);
        assert!(app.lock().monitor_restore.is_none());
        drop(permits);
        assert!(
            handle
                .request(Command::PlayNotification {
                    kind: "connected".into(),
                    volume: 0
                })
                .await
                .is_err()
        );
        core.close().await;
    }
}
