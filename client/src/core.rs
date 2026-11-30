//! In-process product API. Blocking OS calls never run on the UI or transport.
use crate::{
    audio, build_info::BuildInfo, config, credentials, diagnostics, lifecycle, model,
    noise::CancellationToken, resources, session, updates, workspace::Projection,
};
mod command;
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
impl App {
    fn lock(&self) -> std::sync::MutexGuard<'_, Local> {
        self.local
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn snapshot(&self) -> (lifecycle::State, Option<session::Snapshot>) {
        let life = self.life.state.borrow().clone();
        let snapshot = life.connection.as_ref().map(|c| c.state.borrow().clone());
        (life, snapshot)
    }
    fn workspace(&self) -> Reply {
        Reply::Workspace(self.publish.borrow().workspace.clone())
    }
    fn quality(life: &lifecycle::State, state: &audio::State) -> Option<model::NetworkQuality> {
        let conn = life
            .connection
            .as_ref()
            .filter(|_| life.mode == lifecycle::Mode::Connected)?;
        Some(model::NetworkQuality {
            session_id: life.session_id.clone(),
            rtt: (*conn.rtt.borrow()).filter(|rtt| rtt.fresh(tokio::time::Instant::now())),
            audio: if life.generation == state.generation {
                state.counters.clone()
            } else {
                Default::default()
            },
        })
    }
    fn refresh(&self, workspace: bool) {
        let mut local = self.lock();
        let (life, snapshot) = self.snapshot();
        let state = self.audio.state.borrow().clone();
        let present = self.interest.borrow().active;
        let critical = local.projection.workspace.session.id != life.session_id
            || local.projection.workspace.session.mode != life.mode.as_str();
        if workspace {
            if present || critical {
                local.projection.apply(&life, snapshot.as_ref());
            } else if let Some(snapshot) = &snapshot {
                local.projection.observe_events(&life, snapshot);
            }
            let mut route = snapshot
                .as_ref()
                .filter(|_| life.mode == lifecycle::Mode::Connected)
                .map(|s| audio::Route::from_snapshot(life.generation, s))
                .unwrap_or_default();
            for (id, peer) in &mut route.peers {
                let _ = id;
                let (volume, muted) = local.projection.playback_values(&peer.instance);
                peer.volume = volume.into();
                peer.muted = muted;
            }
            let sender = if local.ready_generation == Some(life.generation)
                && local.monitor_restore.is_none()
            {
                life.voice.clone()
            } else {
                None
            };
            self.audio.route(route, sender).ok();
        }
        let mut voice = model::VoiceState::from(&state);
        voice.channel_codec = Some(4);
        let monitor = if local.monitor_restore.is_some() {
            voice.clone()
        } else {
            model::VoiceState {
                generation: state.generation,
                operation: state.operation,
                applied_operation: state.applied_operation,
                ..Default::default()
            }
        };
        if local.monitor_restore.is_some() {
            voice.muted = true;
            voice.active = false;
        }
        self.publish.send_modify(|v| {
            if life.mode != lifecycle::Mode::Connected || local.closing {
                v.network_quality = None;
            } else if present {
                let now = tokio::time::Instant::now();
                let rtt = life
                    .connection
                    .as_ref()
                    .and_then(|c| *c.rtt.borrow())
                    .filter(|rtt| rtt.fresh(now));
                if v.network_quality
                    .as_ref()
                    .is_none_or(|q| q.session_id != life.session_id || q.rtt != rtt)
                    || local
                        .quality_published_at
                        .is_none_or(|at| now - at >= Duration::from_secs(1))
                {
                    v.network_quality = Self::quality(&life, &state);
                    local.quality_published_at = Some(now);
                }
            }
            if workspace && (present || critical) {
                local.projection.workspace.revision =
                    local.projection.workspace.revision.wrapping_add(1);
                v.workspace = Arc::new(local.projection.workspace.clone());
            }
            v.voice = voice;
            v.microphone_test = monitor;
            v.notifications = NotificationView {
                session: local.projection.workspace.session.clone(),
                notifications: local.projection.workspace.notifications.clone(),
            };
        });
    }
    async fn start_connected(self: &Arc<Self>, generation: u64) {
        let config = {
            let mut local = self.lock();
            if self.life.state.borrow().generation != generation {
                return;
            }
            local.monitor_restore = None;
            let mut config = local.preferences.clone();
            config.enabled = true;
            config.muted = !config.auto_unmute_on_connect || self.life.state.borrow().recovered;
            config
        };
        if let Err(error) = self
            .configure(config.clone(), false, Some(generation))
            .await
            && !config.muted
            && self.life.state.borrow().generation == generation
        {
            let mut fallback = config;
            fallback.muted = true;
            if self
                .configure(fallback, false, Some(generation))
                .await
                .is_ok()
            {
                self.publish.send_modify(|v| {
                    v.voice.error = format!("麦克风启动失败，已静音收听：{error}")
                });
            }
        }
    }
    async fn configure(
        &self,
        config: audio::Config,
        monitor: bool,
        expected: Option<u64>,
    ) -> Result<model::VoiceState> {
        let _operation = self.voice_operation.lock().await;
        if self.lock().monitor_restore.is_some() {
            return Err("请先停止麦克风试听".into());
        }
        self.configure_locked(config, monitor, expected).await
    }
    async fn configure_locked(
        &self,
        config: audio::Config,
        monitor: bool,
        expected: Option<u64>,
    ) -> Result<model::VoiceState> {
        config.validate()?;
        let (life, _) = self.snapshot();
        if expected.is_some_and(|g| g != life.generation) || self.lock().closing {
            return Err("语音操作已取消".into());
        }
        let connected = life.mode == lifecycle::Mode::Connected;
        let session = life.connection.clone();
        let previous_ready = self.lock().ready_generation.take();
        self.refresh(true);
        let previous = self.audio.state.borrow().config.clone();
        if let Some(session) = &session
            && let Err(error) = session
                .command(
                    session::Command::VoiceState {
                        muted: monitor || config.muted || !config.enabled,
                        deafened: config.deafened,
                    },
                    Instant::now() + Duration::from_secs(3),
                    &self.cancel,
                )
                .await
        {
            if self.life.state.borrow().generation == life.generation {
                if matches!(
                    error,
                    session::Error::Busy
                        | session::Error::Rejected(_)
                        | session::Error::InvalidInput
                ) {
                    self.lock().ready_generation = previous_ready;
                } else {
                    let mut safe = previous.clone();
                    safe.muted = true;
                    let _ = self.audio.configure(safe, false).await;
                }
                self.refresh(true);
                self.publish
                    .send_modify(|v| v.voice.error = error.message().into());
            }
            return Err(error.message().into());
        }
        if self.life.state.borrow().generation != life.generation {
            return Err("连接已改变，语音设置未应用".into());
        }
        let result = self.audio.configure(config.clone(), monitor).await;
        if self.life.state.borrow().generation != life.generation {
            return Err("连接已改变，语音设置未应用".into());
        }
        match result {
            Ok(state) => {
                self.recorder.record(
                    diagnostics::Kind::VoiceApplied,
                    &[
                        (diagnostics::Field::Operation, state.operation as i64),
                        (diagnostics::Field::Generation, state.generation as i64),
                        (diagnostics::Field::Muted, state.config.muted as i64),
                        (diagnostics::Field::Deafened, state.config.deafened as i64),
                    ],
                );
                let mut local = self.lock();
                if !monitor {
                    local.preferences = config;
                }
                local.ready_generation = connected.then_some(life.generation);
                drop(local);
                self.refresh(true);
                Ok(model::VoiceState::from(&state))
            }
            Err(error) => {
                self.recorder.record(
                    diagnostics::Kind::VoiceFailed,
                    &[(diagnostics::Field::Generation, life.generation as i64)],
                );
                if let Some(session) = session
                    && session
                        .command(
                            session::Command::VoiceState {
                                muted: previous.muted || !previous.enabled,
                                deafened: previous.deafened,
                            },
                            Instant::now() + Duration::from_secs(3),
                            &self.cancel,
                        )
                        .await
                        .is_ok()
                {
                    self.lock().ready_generation = connected.then_some(life.generation);
                }
                self.refresh(true);
                Err(error)
            }
        }
    }
    async fn command(&self, id: &str, command: session::Command) -> Result<()> {
        let handle = self.life.session(id).map_err(|e| e.message())?;
        let ordering = matches!(command, session::Command::ReorderChannel { .. });
        handle
            .command(
                command,
                Instant::now() + Duration::from_secs(5),
                &self.cancel,
            )
            .await
            .map_err(|e| {
                if ordering
                    && !matches!(
                        e,
                        session::Error::Rejected(_)
                            | session::Error::InvalidInput
                            | session::Error::Busy
                    )
                {
                    format!("排序结果尚未确认：{}", e.message())
                } else {
                    e.message().into()
                }
            })
    }
    async fn stop_monitor_after_move(&self, generation: u64) {
        let _operation = self.voice_operation.lock().await;
        let restore = self.lock().monitor_restore.clone();
        if let Some(config) = restore
            && self.life.state.borrow().generation == generation
            && self
                .configure_locked(config, false, Some(generation))
                .await
                .is_ok()
        {
            self.lock().monitor_restore = None;
            self.refresh(true);
        }
    }
    async fn stop_voice_and_disconnect(&self) -> Result<()> {
        {
            let mut local = self.lock();
            local.ready_generation = None;
            local.monitor_restore = None;
        }
        self.audio.ptt(false)?;
        self.audio.route(audio::Route::default(), None)?;
        self.sounds.stop();
        let mut life = self.life.state.clone();
        let generation = life.borrow().generation;
        self.life.disconnect().await.map_err(str::to_owned)?;
        tokio::time::timeout(Duration::from_secs(2), async {
            while life.borrow().generation <= generation {
                life.changed().await.map_err(|_| "客户端已关闭")?;
            }
            Ok::<_, &str>(())
        })
        .await
        .map_err(|_| "断开请求未确认")?
        .map_err(str::to_owned)?;
        let _voice = self.voice_operation.lock().await;
        let mut config = self.audio.state.borrow().config.clone();
        config.enabled = false;
        config.muted = true;
        self.audio.configure(config, false).await?;
        self.refresh(true);
        Ok(())
    }
    async fn dispatch(self: &Arc<Self>, command: Command) -> Result<Reply> {
        use Command::*;
        if self.lock().closing && !command.allowed_during_shutdown() {
            return Err("客户端正在退出".into());
        }
        let preview = match &command {
            OpenPreview => Some(Preview::Open),
            LeavePreview => Some(Preview::Leave),
            SendPreviewMessage { text } => Some(Preview::Send(text)),
            SelectChannel { id } if self.lock().projection.workspace.session.mode == "preview" => {
                Some(Preview::Select(id))
            }
            _ => None,
        };
        if let Some(action) = preview {
            if !cfg!(debug_assertions) {
                return Err("本地预览仅用于调试构建".into());
            }
            if !matches!(
                self.life.state.borrow().mode,
                lifecycle::Mode::Offline | lifecycle::Mode::Failed
            ) {
                return Err("请先断开服务器".into());
            }
            self.lock().projection.preview(action)?;
            self.refresh(true);
            return Ok(self.workspace());
        }
        match command {
            GetCapabilities => Ok(Reply::Capabilities(model::Capabilities {
                protocol_version: 1,
                platform: std::env::consts::OS.into(),
                secure_password_storage: self.secure_storage,
                voice: true,
                audio_processors: self
                    .processors
                    .iter()
                    .map(|p| model::ProcessorOption {
                        phase: p.phase.into(),
                        name: p.name.into(),
                        id: p.id.into(),
                        display_name: p.display_name.into(),
                        description: p.description.into(),
                    })
                    .collect(),
            })),
            GetCoreInfo => Ok(Reply::CoreInfo(self.options.info.clone())),
            GetWorkspace => Ok(self.workspace()),
            GetVoiceState => Ok(Reply::Voice(self.publish.borrow().voice.clone())),
            GetMicrophoneTestState => {
                Ok(Reply::Voice(self.publish.borrow().microphone_test.clone()))
            }
            GetAudioDevices => tokio::task::spawn_blocking(audio::Device::list)
                .await
                .map_err(|_| "无法枚举音频设备")?
                .map(|devices| {
                    Reply::Devices(
                        devices
                            .into_iter()
                            .map(|d| model::AudioDevice {
                                id: d.id,
                                name: d.name,
                                kind: d.kind.into(),
                                is_default: d.default,
                            })
                            .collect(),
                    )
                }),
            SetResourceInterest(interest) => {
                if interest.all_members && !interest.all_channels {
                    return Err("成员关注需要频道范围".into());
                }
                self.audio.visible(interest.active);
                self.interest.send_replace(interest);
                if interest.active {
                    self.refresh(true);
                }
                Ok(Reply::Done)
            }
            command @ (SaveServer { .. }
            | DeleteServer { .. }
            | ForgetServerPassword { .. }
            | GetServerCredentialStatus { .. }) => self.profile_command(command).await,
            ConnectSavedServer { id } => self.connect(id, Zeroizing::default(), false, true).await,
            ConnectServerWithPassword {
                id,
                password,
                remember,
            } => self.connect(id, password, remember, false).await,
            DisconnectServer => {
                self.connection_revision.fetch_add(1, Ordering::AcqRel);
                let _lock = self.connection_operation.lock().await;
                self.stop_voice_and_disconnect().await?;
                Ok(self.workspace())
            }
            RetryConnection { session } => {
                self.life.retry(session).await.map_err(str::to_owned)?;
                Ok(self.workspace())
            }
            Account {
                session: id,
                request: command,
            } => {
                let action = command.action.clone();
                if ![
                    "register",
                    "password",
                    "change_password",
                    "update_profile",
                    "logout",
                ]
                .contains(&action.as_str())
                {
                    return Err("未知用户操作".into());
                }
                command.validate().map_err(str::to_owned)?;
                self.command(&id, session::Command::Account(command))
                    .await?;
                if action == "logout" && self.life.session(&id).is_ok() {
                    let _lock = self.connection_operation.lock().await;
                    if self.life.session(&id).is_ok() {
                        self.stop_voice_and_disconnect().await?;
                    }
                }
                self.refresh(true);
                Ok(self.workspace())
            }
            SelectChannel { id } => {
                let id = channel(&id)?;
                let session = {
                    let mut local = self.lock();
                    if !local
                        .projection
                        .workspace
                        .session
                        .switching_channel_id
                        .is_empty()
                    {
                        return Err("频道切换中".into());
                    }
                    local.projection.workspace.session.switching_channel_id = id.to_string();
                    local.projection.workspace.session.id.clone()
                };
                self.refresh(true);
                let result = self.command(&session, session::Command::Move(id)).await;
                self.lock()
                    .projection
                    .workspace
                    .session
                    .switching_channel_id
                    .clear();
                self.refresh(true);
                result?;
                Ok(self.workspace())
            }
            ClaimServerOwner { session, token } => {
                self.command(&session, session::Command::ClaimOwner(token))
                    .await?;
                self.refresh(true);
                Ok(self.workspace())
            }
            PokeUser {
                session: id,
                user,
                instance,
            } => {
                let target = channel(&user)?;
                {
                    let local = self.lock();
                    let workspace = &local.projection.workspace;
                    if !workspace.connected()
                        || workspace.session.id != id
                        || !workspace.session.can_poke
                        || !workspace.users.iter().any(|u| {
                            u.id == target.to_string() && u.instance == instance && !u.is_self
                        })
                    {
                        return Err("该成员已离线或当前连接不支持戳一下".into());
                    }
                }
                self.command(&id, session::Command::Poke { target, instance })
                    .await?;
                Ok(Reply::Done)
            }
            ModerateMember {
                session: id,
                user,
                instance,
                action,
            } => {
                let target = channel(&user)?;
                let (action, destination) = match action {
                    Moderation::Kick => ("kick", 0),
                    Moderation::Move {
                        channel: destination,
                    } => ("move", channel(&destination)?),
                };
                {
                    let local = self.lock();
                    let workspace = &local.projection.workspace;
                    if !workspace.connected()
                        || workspace.session.id != id
                        || !workspace.session.can_moderate_members
                        || !workspace.users.iter().any(|u| {
                            u.id == target.to_string()
                                && u.instance == instance
                                && !u.is_self
                                && u.server_role != "owner"
                                && (u.server_role != "admin" || workspace.session.can_kick_admins)
                        })
                    {
                        return Err("该成员已离线或当前身份无权管理".into());
                    }
                }
                self.command(
                    &id,
                    session::Command::ModerateMember {
                        target,
                        instance,
                        action: action.into(),
                        channel: destination,
                    },
                )
                .await?;
                Ok(Reply::Done)
            }
            CreateChannel { session, settings } => {
                self.command(
                    &session,
                    session::Command::CreateChannel {
                        admin_only: settings.admin_only,
                        name: settings.name,
                        description: settings.description,
                        bitrate: settings.bitrate,
                    },
                )
                .await?;
                Ok(Reply::Done)
            }
            UpdateChannel {
                session,
                id,
                settings,
            } => {
                self.command(
                    &session,
                    session::Command::UpdateChannel {
                        id: channel(&id)?,
                        admin_only: settings.admin_only,
                        name: settings.name,
                        description: settings.description,
                        bitrate: settings.bitrate,
                    },
                )
                .await?;
                Ok(Reply::Done)
            }
            DeleteChannel { session, id } => {
                self.command(&session, session::Command::DeleteChannel(channel(&id)?))
                    .await?;
                Ok(Reply::Done)
            }
            ReorderChannel {
                session,
                id,
                before,
            } => {
                self.command(
                    &session,
                    session::Command::ReorderChannel {
                        id: channel(&id)?,
                        before: before.as_deref().map(channel).transpose()?.unwrap_or(0),
                    },
                )
                .await?;
                Ok(Reply::Done)
            }
            command @ (SendChannelMessage { .. } | RetryMessage { .. }) => {
                let message = {
                    let mut local = self.lock();
                    match command {
                        RetryMessage {
                            id,
                            allow_duplicate,
                        } => local.projection.retry(&id, allow_duplicate)?,
                        SendChannelMessage {
                            session,
                            channel,
                            text,
                        } => local.projection.enqueue(&session, &channel, text)?,
                        _ => unreachable!(),
                    }
                };
                let (life, snapshot) = self.snapshot();
                let scope = (
                    life.generation,
                    snapshot.as_ref().map_or(0, |s| s.state.epoch),
                );
                self.refresh(true);
                let result = match life.connection {
                    Some(handle) => {
                        handle
                            .command(
                                session::Command::Chat {
                                    channel: channel(&message.channel_id)?,
                                    text: message.text.clone(),
                                    id: message.id.clone(),
                                },
                                Instant::now() + Duration::from_secs(5),
                                &self.cancel,
                            )
                            .await
                    }
                    None => Err(session::Error::Cancelled),
                };
                self.lock().projection.delivered(scope, &message.id, result);
                self.refresh(true);
                Ok(self.workspace())
            }
            RetryChannelChat {
                session,
                channel: id,
            } => {
                self.command(&session, session::Command::ChatSync(channel(&id)?))
                    .await?;
                Ok(Reply::Done)
            }
            LoadChannelHistory {
                session,
                channel: id,
                epoch,
                generation,
                before,
            } => {
                self.command(
                    &session,
                    session::Command::ChatHistory {
                        channel: channel(&id)?,
                        epoch,
                        generation,
                        before,
                    },
                )
                .await?;
                self.refresh(true);
                Ok(Reply::Done)
            }
            SetUserPlayback {
                session,
                user,
                instance,
                volume,
                muted,
            } => {
                self.lock().projection.playback(
                    &session,
                    &user,
                    &instance,
                    i32::from(volume.min(794)),
                    muted,
                )?;
                self.refresh(true);
                Ok(self.workspace())
            }
            SetVoicePreferences(mut config) => {
                if self.life.state.borrow().mode == lifecycle::Mode::Connected {
                    return Err("连接期间请使用语音设置".into());
                }
                config.enabled = false;
                config.muted = true;
                self.configure(config, false, None).await.map(Reply::Voice)
            }
            ConfigureVoice(config) => self.configure(config, false, None).await.map(Reply::Voice),
            ConfigureMicrophoneTest(config) => {
                let _operation = self.voice_operation.lock().await;
                let generation = self.life.state.borrow().generation;
                if config.enabled {
                    let previous = self.lock().monitor_restore.clone();
                    if self.lock().monitor_restore.is_none() {
                        self.lock().monitor_restore =
                            Some(self.audio.state.borrow().config.clone());
                    }
                    let result = self.configure_locked(config, true, Some(generation)).await;
                    if result.is_err() && self.life.state.borrow().generation == generation {
                        self.lock().monitor_restore = previous;
                        self.refresh(true);
                    }
                    result.map(Reply::Voice)
                } else {
                    let restore = self.lock().monitor_restore.clone();
                    match restore {
                        Some(config) => {
                            let result =
                                self.configure_locked(config, false, Some(generation)).await;
                            if result.is_ok() {
                                self.lock().monitor_restore = None;
                                self.refresh(true);
                            }
                            result.map(|_| {
                                Reply::Voice(self.publish.borrow().microphone_test.clone())
                            })
                        }
                        None => Ok(Reply::Voice(self.publish.borrow().microphone_test.clone())),
                    }
                }
            }
            SetPushToTalk { pressed } => {
                self.audio.ptt(pressed)?;
                Ok(Reply::Voice(self.publish.borrow().voice.clone()))
            }
            command @ (SetInputGain { .. } | SetOutputGain { .. }) => {
                let _operation = self.voice_operation.lock().await;
                let mut config = self.audio.state.borrow().config.clone();
                let output = matches!(command, SetOutputGain { .. });
                let gain = match command {
                    SetOutputGain { session, volume } => {
                        if self.life.state.borrow().session_id != session {
                            return Err("连接已改变".into());
                        }
                        config.volume = i32::from(volume.min(794));
                        volume.min(794)
                    }
                    SetInputGain { gain } => {
                        config.input_gain = i32::from(gain.min(200));
                        gain.min(200)
                    }
                    _ => unreachable!(),
                };
                let monitor = self.lock().monitor_restore.is_some();
                self.configure_locked(config.clone(), monitor, None).await?;
                if monitor && let Some(restore) = &mut self.lock().monitor_restore {
                    if output {
                        restore.volume = config.volume;
                    } else {
                        restore.input_gain = config.input_gain;
                    }
                }
                Ok(Reply::Gain(gain))
            }
            GetChannelDetails { session, channel } => {
                let local = self.lock();
                let workspace = &local.projection.workspace;
                if workspace.session.id != session || !workspace.connected() {
                    return Err("连接已改变".into());
                }
                workspace
                    .channels
                    .iter()
                    .find(|c| c.id == channel)
                    .cloned()
                    .map(Reply::Channel)
                    .ok_or_else(|| "频道不存在".into())
            }
            GetIconResource => Err("原生服务器不提供图标资源".into()),
            PlayNotification { kind, volume } => {
                if !self.audio.state.borrow().config.deafened {
                    self.sounds.play(&kind, i32::from(volume.min(100)))?;
                }
                Ok(Reply::Done)
            }
            StopNotifications => {
                self.sounds.stop();
                Ok(Reply::Done)
            }
            ExportDiagnostics => {
                let life = self.life.state.borrow().clone();
                if let Some(quality) = Self::quality(&life, &self.audio.state.borrow()) {
                    self.recorder.record_quality(&quality);
                }
                let recorder = self.recorder.clone();
                let version = self.options.info.version.clone();
                tokio::task::spawn_blocking(move || {
                    recorder.export_default(&version).map(Reply::DiagnosticPath)
                })
                .await
                .map_err(|_| "导出诊断失败")?
            }
            GetUpdateStatus => Ok(Reply::UpdateStatus(self.publish.borrow().update.clone())),
            CheckUpdate => {
                self.updates.lock().await.start()?;
                Ok(Reply::Done)
            }
            CancelUpdate => {
                self.updates.lock().await.cancel();
                Ok(Reply::Done)
            }
            GetUpdateRelease => self
                .updates
                .lock()
                .await
                .release_page()
                .map(Reply::ReleasePage),
            DownloadUpdate => {
                self.updates.lock().await.download()?;
                Ok(Reply::Done)
            }
            PrepareShutdown {
                notification_enabled,
                notification_volume,
            } => {
                self.connection_revision.fetch_add(1, Ordering::AcqRel);
                {
                    let mut local = self.lock();
                    local.closing = true;
                    local.ready_generation = None;
                }
                let _lock = self.connection_operation.lock().await;
                self.stop_voice_and_disconnect().await?;
                if notification_enabled {
                    let _ = self
                        .sounds
                        .play_and_wait("disconnected", i32::from(notification_volume.min(100)))
                        .await;
                }
                Ok(Reply::Done)
            }
            Shutdown => {
                self.cancel.cancel();
                Ok(Reply::Done)
            }
            OpenPreview | LeavePreview | SendPreviewMessage { .. } | InstallUpdate => {
                unreachable!()
            }
        }
    }
    async fn profile_command(self: &Arc<Self>, command: Command) -> Result<Reply> {
        let _operation = self.credential_operation.lock().await;
        let current = self.lock().projection.workspace.servers.clone();
        let mut next = current.clone();
        let command = match command {
            Command::GetServerCredentialStatus { id } => {
                let profile = current
                    .iter()
                    .find(|s| s.id == id)
                    .ok_or("服务器书签不存在")?
                    .clone();
                let store = self.credentials.clone();
                return tokio::task::spawn_blocking(move || {
                    let saved = store
                        .lock()
                        .map_err(|_| "密码存储不可用")?
                        .has(&profile.credential_key())
                        .map_err(|_| "无法读取已保存密码状态")?;
                    Ok(Reply::CredentialStatus(model::CredentialStatus {
                        saved,
                        remember: !profile.skip_password_storage,
                    }))
                })
                .await
                .map_err(|_| "密码存储不可用")?;
            }
            command => command,
        };
        let connection = self.connection_operation.lock().await;
        let active_profile = {
            let state = self.life.state.borrow();
            match state.mode {
                lifecycle::Mode::Connecting
                | lifecycle::Mode::Connected
                | lifecycle::Mode::Reconnecting => state.profile.as_ref().map(|p| p.id.clone()),
                lifecycle::Mode::Offline | lifecycle::Mode::Failed => None,
            }
        };
        let mut changed_profile = None;
        let mut delete = None;
        let mut save_password = None;
        match command {
            Command::SaveServer {
                mut profile,
                password,
            } => {
                profile = profile.normalized();
                profile.validate().map_err(str::to_owned)?;
                if profile.id.is_empty() {
                    profile.id = config::random_id().map_err(str::to_owned)?;
                }
                if active_profile.as_deref() == Some(profile.id.as_str()) {
                    return Err("请退出服务器后编辑".into());
                }
                if !password.is_empty() {
                    if password.len() < 8
                        || password.len() > 1024
                        || password.contains(['\0', '\r', '\n'])
                    {
                        return Err("服务器密码须为 8–1024 字节，不能包含换行或空字符".into());
                    }
                    if !self.secure_storage {
                        return Err("系统密码存储不可用，请在连接时输入密码".into());
                    }
                    let key = profile.credential_key();
                    let new_key = !current.iter().any(|old| old.credential_key() == key);
                    save_password = Some((key, password, new_key));
                }
                changed_profile = Some(profile.id.clone());
                if let Some(old) = next.iter_mut().find(|s| s.id == profile.id) {
                    if old.destination() != profile.destination() {
                        delete = Some((old.credential_key(), Some(old.account_credential_key())));
                    }
                    profile.skip_password_storage = old.skip_password_storage;
                    if save_password.is_some() {
                        profile.skip_password_storage = false;
                    }
                    *old = profile;
                } else {
                    if next.len() >= 256 {
                        return Err("服务器书签数量已达上限".into());
                    }
                    if save_password.is_some() {
                        profile.skip_password_storage = false;
                    }
                    next.push(profile);
                }
            }
            Command::DeleteServer { id } => {
                if active_profile.as_deref() == Some(id.as_str()) {
                    return Err("请退出服务器后删除".into());
                }
                let profile = next.iter().find(|s| s.id == id).ok_or("服务器书签不存在")?;
                delete = Some((
                    profile.credential_key(),
                    Some(profile.account_credential_key()),
                ));
                next.retain(|s| s.id != id);
                changed_profile = Some(id);
            }
            Command::ForgetServerPassword { id } => {
                let profile = next
                    .iter_mut()
                    .find(|s| s.id == id)
                    .ok_or("服务器书签不存在")?;
                delete = Some((profile.credential_key(), None));
                profile.skip_password_storage = true;
            }
            _ => unreachable!(),
        }
        let directory = self.options.directory.clone();
        let persisted = next.clone();
        drop(connection);
        let store = self.credentials.clone();
        let path = directory.join("servers.json");
        let replacement = save_password
            .as_ref()
            .map(|(key, password, _)| (key.clone(), password.clone()));
        tokio::task::spawn_blocking(move || {
            config::ProfileStore::new(path)
                .load()
                .map_err(str::to_owned)?;
            // A denied replacement must not erase the original destination's credentials.
            if let Some((key, password)) = replacement {
                store
                    .lock()
                    .map_err(|_| "凭据存储不可用")?
                    .set(&key, &password)
                    .map_err(|error| format!("无法保存服务器密码：{error}"))?;
            }
            Ok::<_, String>(())
        })
        .await
        .map_err(|_| "无法保存服务器")??;
        let result: Result<()> = async {
            if let Some((_, Some(key))) = &delete
                && let Some(accounts) = &self.accounts
            {
                let receipt = accounts
                    .account(key.clone())
                    .save(Zeroizing::new(String::new()))
                    .map_err(|_| "无法清除已保存登录")?;
                credentials::saved(receipt)
                    .await
                    .map_err(|error| format!("无法清除已保存登录：{error}"))?;
            }
            let store = self.credentials.clone();
            tokio::task::spawn_blocking(move || {
                if let Some((password, _)) = delete {
                    store
                        .lock()
                        .map_err(|_| "凭据存储不可用")?
                        .delete(&password)
                        .map_err(|error| format!("无法清除已保存密码：{error}"))?;
                }
                config::ProfileStore::new(directory.join("servers.json"))
                    .save(&persisted)
                    .map_err(str::to_owned)
            })
            .await
            .map_err(|_| "无法保存服务器")?
        }
        .await;
        if let Err(error) = result {
            if let Some((key, _, new_key)) = save_password {
                if new_key {
                    let store = self.credentials.clone();
                    tokio::task::spawn_blocking(move || {
                        store
                            .lock()
                            .map_err(|_| "书签保存失败，且无法清理新密码")?
                            .delete(&key)
                            .map_err(|_| "书签保存失败，且无法清理新密码")
                    })
                    .await
                    .map_err(|_| "书签保存失败，且无法清理新密码")??;
                } else {
                    return Err(format!("密码已更新，但服务器书签保存失败：{error}"));
                }
            }
            return Err(error);
        }
        let _connection = self.connection_operation.lock().await;
        let retire_failed = {
            let state = self.life.state.borrow();
            state.mode == lifecycle::Mode::Failed
                && state
                    .profile
                    .as_ref()
                    .is_some_and(|p| changed_profile.as_deref() == Some(p.id.as_str()))
        };
        if retire_failed {
            // A failed profile is error-page context, not an active connection.
            self.life.disconnect().await.map_err(str::to_owned)?;
        }
        self.lock().projection.workspace.servers = next;
        self.refresh(true);
        Ok(self.workspace())
    }
    async fn connect(
        self: &Arc<Self>,
        id: String,
        password: Zeroizing<String>,
        remember: bool,
        saved: bool,
    ) -> Result<Reply> {
        let already_connecting = {
            let state = self.life.state.borrow();
            state.profile.as_ref().is_some_and(|p| p.id == id)
                && matches!(
                    state.mode,
                    lifecycle::Mode::Connected | lifecycle::Mode::Connecting
                )
        };
        if already_connecting {
            return Ok(self.workspace());
        }
        let revision = self.connection_revision.fetch_add(1, Ordering::AcqRel) + 1;
        let _credentials = self.credential_operation.lock().await;
        let mut profile = self
            .lock()
            .projection
            .workspace
            .servers
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or("服务器书签不存在")?;
        profile.validate().map_err(str::to_owned)?;
        if self.lock().closing {
            return Err("客户端正在退出".into());
        }
        let store = self.credentials.clone();
        let key = profile.credential_key();
        let secure_storage = self.secure_storage;
        let password = tokio::task::spawn_blocking(move || {
            let mut store = store.lock().map_err(|_| "密码存储不可用")?;
            if saved {
                store
                    .get(&key)
                    .map_err(|_| "无法读取已保存密码，请重新输入")
            } else {
                if remember && !secure_storage {
                    return Err("密码存储不可用，请取消记住密码后连接");
                }
                if !remember && secure_storage {
                    store.delete(&key).map_err(|_| "无法清除已保存密码")?;
                }
                Ok(password)
            }
        })
        .await
        .map_err(|_| "密码存储不可用")?
        .map_err(str::to_owned)?;
        if revision != self.connection_revision.load(Ordering::Acquire) || self.lock().closing {
            return Err("连接已取消".into());
        }
        if !saved {
            profile.skip_password_storage = !remember;
            let mut profiles = self.lock().projection.workspace.servers.clone();
            if let Some(p) = profiles.iter_mut().find(|p| p.id == id) {
                *p = profile.clone();
            }
            let directory = self.options.directory.clone();
            let persisted = profiles.clone();
            tokio::task::spawn_blocking(move || {
                config::ProfileStore::new(directory.join("servers.json")).save(&persisted)
            })
            .await
            .map_err(|_| "无法保存密码偏好")?
            .map_err(str::to_owned)?;
            self.lock().projection.workspace.servers = profiles;
        }
        let _connection = self.connection_operation.lock().await;
        if revision != self.connection_revision.load(Ordering::Acquire) || self.lock().closing {
            return Err("连接已取消".into());
        }
        let remember_password = if remember && !saved {
            Some(password.clone())
        } else {
            None
        };
        let mut accepted = self.life.state.clone();
        let previous_generation = accepted.borrow().generation;
        self.life
            .connect(profile.clone(), password)
            .await
            .map_err(str::to_owned)?;
        let accepted_generation = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let state = accepted.borrow_and_update().clone();
                if state.generation > previous_generation
                    && state.profile.as_ref().is_some_and(|p| p.id == id)
                {
                    return Ok(state.generation);
                }
                accepted.changed().await.map_err(|_| "客户端已关闭")?;
            }
        })
        .await
        .map_err(|_| "连接请求未被核心确认")?
        .map_err(str::to_owned)?;
        self.refresh(true);
        if let Some(password) = remember_password {
            let app = self.clone();
            tokio::spawn(async move {
                app.remember(revision, accepted_generation, profile, password)
                    .await;
            });
        }
        Ok(self.workspace())
    }
    async fn remember(
        self: Arc<Self>,
        revision: u64,
        accepted_generation: u64,
        profile: config::ServerProfile,
        password: Zeroizing<String>,
    ) {
        let mut life = self.life.state.clone();
        loop {
            if self.cancel.is_cancelled()
                || revision != self.connection_revision.load(Ordering::Acquire)
            {
                return;
            }
            let state = life.borrow_and_update().clone();
            if state.generation != accepted_generation {
                return;
            }
            if state.generation == accepted_generation
                && state.profile.as_ref().is_some_and(|s| s.id == profile.id)
                && state.mode == lifecycle::Mode::Connected
            {
                break;
            }
            if state.mode == lifecycle::Mode::Failed {
                return;
            }
            tokio::select! {_=self.cancel.cancelled()=>return,r=life.changed()=>if r.is_err(){return;}}
        }
        let _operation = self.credential_operation.lock().await;
        if self.lock().closing
            || revision != self.connection_revision.load(Ordering::Acquire)
            || self.life.state.borrow().generation != accepted_generation
            || self.life.state.borrow().mode != lifecycle::Mode::Connected
        {
            return;
        }
        let store = self.credentials.clone();
        let result = tokio::task::spawn_blocking(move || {
            store
                .lock()
                .map_err(|_| credentials::Error::Unavailable)?
                .set(&profile.credential_key(), &password)
        })
        .await;
        if !matches!(result, Ok(Ok(())))
            && revision == self.connection_revision.load(Ordering::Acquire)
        {
            self.lock().projection.workspace.session.credential_error =
                "已连接，但密码未保存，请检查系统凭据存储".into();
            self.refresh(true);
        }
    }
}
fn channel(value: &str) -> Result<u16> {
    value
        .parse::<u16>()
        .ok()
        .filter(|v| *v != 0)
        .ok_or_else(|| "频道无效".into())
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
