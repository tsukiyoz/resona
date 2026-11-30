use anyhow::{Result, anyhow};
use async_channel::{Receiver, Sender};
use resona_client::{
    core::{Command, Core, Intent, NotificationView, Options, Reply, ResourceView, View},
    model::{NetworkQuality, VoiceState, Workspace},
    noise::CancellationToken,
    updates,
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

#[derive(Debug)]
pub enum Incoming {
    Response {
        id: u64,
        result: Result<Reply, String>,
    },
    Workspace(Arc<Workspace>),
    ResourceSync(ResourceView),
    Update(updates::Status),
    UpdateFailed(String),
    Notifications(NotificationView),
    Voice(VoiceState),
    MicrophoneTest(VoiceState),
    NetworkQuality(Option<NetworkQuality>),
    Exited(String),
}
struct Request {
    id: u64,
    command: Command,
    intent: Option<u64>,
}
#[derive(Default)]
struct Intents {
    connection: AtomicU64,
    ptt: AtomicU64,
}
impl Intents {
    fn counter(&self, intent: Intent) -> Option<&AtomicU64> {
        match intent {
            Intent::Connection => Some(&self.connection),
            Intent::PushToTalk => Some(&self.ptt),
            Intent::None | Intent::Shutdown => None,
        }
    }
    fn register(&self, intent: Intent) -> Option<u64> {
        if intent == Intent::Shutdown {
            self.connection.fetch_add(1, Ordering::AcqRel);
            self.ptt.fetch_add(1, Ordering::AcqRel);
        }
        self.counter(intent)
            .map(|counter| counter.fetch_add(1, Ordering::AcqRel) + 1)
    }
    fn current(&self, request: &Request) -> bool {
        self.counter(request.command.intent())
            .is_none_or(|counter| request.intent == Some(counter.load(Ordering::Acquire)))
    }
}
struct Runtime {
    requests: Sender<Request>,
    urgent: Sender<Request>,
    cancel: CancellationToken,
    intents: Arc<Intents>,
    submission: Mutex<()>,
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
type Waiters = Arc<Mutex<HashMap<u64, Sender<Result<Reply, String>>>>>;
#[derive(Clone)]
pub struct CoreClient {
    runtime: Arc<Runtime>,
    next_id: Arc<AtomicU64>,
    waiters: Waiters,
    shutting_down: Arc<AtomicBool>,
    finished: Receiver<()>,
}
impl CoreClient {
    pub fn spawn() -> Result<(Self, Receiver<Incoming>)> {
        let (requests, rx) = async_channel::bounded::<Request>(32);
        let (urgent, priority) = async_channel::bounded::<Request>(4);
        let (tx, incoming) = async_channel::bounded(64);
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let waiters: Waiters = Arc::new(Mutex::new(HashMap::new()));
        let replies = waiters.clone();
        let shutting_down = Arc::new(AtomicBool::new(false));
        let closing = shutting_down.clone();
        let intents = Arc::new(Intents::default());
        let latest = intents.clone();
        let (finished_tx, finished) = async_channel::bounded::<()>(1);
        thread::Builder::new().name("resona-client".into()).spawn(move||{
            let runtime=match tokio::runtime::Builder::new_current_thread().enable_all().build(){Ok(runtime)=>runtime,Err(_)=>{let _=tx.try_send(Incoming::Exited("无法启动客户端运行时".into()));return;}};
            runtime.block_on(async move{
                let result=async {
                    let core=Core::start(Options::local()?).await?;
                    let handle=core.handle.clone();let events=tx.clone();let stop=token.clone();let state=handle.view.clone();
                    let publisher=tokio::spawn(publish(state,events,stop));
                    let mut jobs=tokio::task::JoinSet::new();
                    let install = Arc::new(Mutex::new(None));
                    loop {
                        let request=tokio::select! {biased;
                            _=token.cancelled()=>break,
                            request=priority.recv(),if jobs.len()<12=>request.ok(),
                            request=rx.recv(),if jobs.len()<8=>request.ok(),
                            Some(_)=jobs.join_next(),if !jobs.is_empty()=>continue,
                        };
                        let Some(request)=request else{break;};
                        let handle=handle.clone();let output=tx.clone();let waiters=replies.clone();let closing=closing.clone();let stop=token.clone();let latest=latest.clone();let staged=install.clone();
                        jobs.spawn(async move{
                            let result = if latest.current(&request) {
                                handle.request(request.command).await.map(|reply| match reply {
                                    Reply::PreparedUpdate(update) => {
                                        *staged.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(update);
                                        Reply::Done
                                    }
                                    reply => reply,
                                })
                            } else {
                                Err("操作已被后续操作取消".into())
                            };
                            let waiter=waiters.lock().ok().and_then(|mut w|w.remove(&request.id));
                            if let Some(waiter)=waiter{let _=waiter.try_send(result);}
                            else if !closing.load(Ordering::Acquire){tokio::select!{biased;_=stop.cancelled()=>{},_=output.send(Incoming::Response{id:request.id,result})=>{}}}
                        });
                    }
                    token.cancel();jobs.abort_all();while jobs.join_next().await.is_some(){}
                    let _=publisher.await;core.close().await;
                    let update = install.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
                    if let Some(update) = update {
                        let result = tokio::task::spawn_blocking(move || update.apply()).await
                            .map_err(|_| "无法启动更新程序".to_owned()).and_then(|result| result);
                        if let Err(error) = result {
                            finished_tx.close();
                            let _ = tx.send(Incoming::UpdateFailed(error)).await;
                            return Ok(false);
                        }
                    }
                    Ok::<bool,String>(true)
                }.await;
                if let Ok(mut pending)=replies.lock(){pending.clear();}
                finished_tx.close();
                if matches!(result, Ok(false)) {return;}
                let message=result.err().unwrap_or_else(||"客户端已关闭".into());
                let _=tx.send(Incoming::Exited(message)).await;
            });
            // A system authorization dialog may outlive cancellation. Its worker
            // retains its data without holding application exit indefinitely.
            runtime.shutdown_timeout(Duration::from_millis(250));
        })?;
        Ok((
            Self {
                runtime: Arc::new(Runtime {
                    requests,
                    urgent,
                    cancel,
                    intents,
                    submission: Mutex::new(()),
                }),
                next_id: Arc::new(AtomicU64::new(1)),
                waiters,
                shutting_down,
                finished,
            },
            incoming,
        ))
    }
    pub fn request(&self, command: Command) -> Result<u64> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let queue = if command.urgent() {
            &self.runtime.urgent
        } else {
            &self.runtime.requests
        };
        let _submission = self
            .runtime
            .submission
            .lock()
            .map_err(|_| anyhow!("客户端命令队列不可用"))?;
        if queue.is_full() || queue.is_closed() {
            return Err(anyhow!("客户端命令队列不可用，请稍后重试"));
        }
        let request = Request {
            id,
            intent: self.runtime.intents.register(command.intent()),
            command,
        };
        queue
            .try_send(request)
            .map_err(|_| anyhow!("客户端命令队列不可用，请稍后重试"))?;
        Ok(id)
    }
    pub fn finish_shutdown(&self) {
        self.runtime.cancel.cancel();
    }
    pub async fn wait_closed(&self) {
        let _ = self.finished.recv().await;
    }
    pub async fn prepare_shutdown(&self, enabled: bool, volume: u8) -> Result<()> {
        self.shutting_down.store(true, Ordering::Release);
        let (tx, rx) = async_channel::bounded(1);
        {
            let mut waiters = self.waiters.lock().map_err(|_| anyhow!("退出状态不可用"))?;
            let id = self.request(Command::PrepareShutdown {
                notification_enabled: enabled,
                notification_volume: volume,
            })?;
            waiters.insert(id, tx);
        }
        rx.recv()
            .await
            .map_err(|_| anyhow!("客户端在退出确认前关闭"))?
            .map_err(|e| anyhow!(e))?;
        Ok(())
    }
}
fn field_equal(previous: &View, next: &View, field: usize) -> bool {
    match field {
        0 => Arc::ptr_eq(&previous.workspace, &next.workspace),
        1 => {
            previous.resources.status == next.resources.status
                && match (&previous.resources.workspace, &next.resources.workspace) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
        }
        2 => previous.update == next.update,
        3 => previous.notifications == next.notifications,
        4 => previous.voice == next.voice,
        5 => previous.microphone_test == next.microphone_test,
        _ => previous.network_quality == next.network_quality,
    }
}
fn field_event(next: &View, field: usize) -> Incoming {
    match field {
        0 => Incoming::Workspace(next.workspace.clone()),
        1 => Incoming::ResourceSync(next.resources.clone()),
        2 => Incoming::Update(next.update.clone()),
        3 => Incoming::Notifications(next.notifications.clone()),
        4 => Incoming::Voice(next.voice.clone()),
        5 => Incoming::MicrophoneTest(next.microphone_test.clone()),
        _ => Incoming::NetworkQuality(next.network_quality.clone()),
    }
}
fn delivered(previous: &mut View, next: &View, field: usize) {
    match field {
        0 => previous.workspace = next.workspace.clone(),
        1 => previous.resources = next.resources.clone(),
        2 => previous.update = next.update.clone(),
        3 => previous.notifications = next.notifications.clone(),
        4 => previous.voice = next.voice.clone(),
        5 => previous.microphone_test = next.microphone_test.clone(),
        _ => previous.network_quality = next.network_quality.clone(),
    }
}
async fn publish(
    mut view: tokio::sync::watch::Receiver<View>,
    output: Sender<Incoming>,
    cancel: CancellationToken,
) {
    let mut previous = view.borrow().clone();
    let mut initialized = 0u8;
    let mut cursor = 0;
    loop {
        let next = view.borrow_and_update().clone();
        let field = (0..7).map(|offset| (cursor + offset) % 7).find(|&field| {
            initialized & (1 << field) == 0 || !field_equal(&previous, &next, field)
        });
        if let Some(field) = field {
            tokio::select! {biased;
                _=cancel.cancelled()=>return,
                result=output.send(field_event(&next,field))=>{
                    if result.is_err(){return;}
                    delivered(&mut previous,&next,field);
                    initialized |= 1 << field;
                    cursor=(field+1)%7;
                },
                result=view.changed()=>if result.is_err(){return;},
            }
        } else {
            tokio::select! {biased;_=cancel.cancelled()=>return,result=view.changed()=>if result.is_err(){return;}}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_submission_preserves_accepted_disconnect() {
        let (requests, _normal) = async_channel::bounded(1);
        let (urgent, _priority) = async_channel::bounded(4);
        let core = CoreClient {
            runtime: Arc::new(Runtime {
                requests,
                urgent,
                cancel: CancellationToken::new(),
                intents: Arc::new(Intents::default()),
                submission: Mutex::new(()),
            }),
            next_id: Arc::new(AtomicU64::new(1)),
            waiters: Arc::new(Mutex::new(HashMap::new())),
            shutting_down: Arc::new(AtomicBool::new(false)),
            finished: async_channel::bounded::<()>(1).1,
        };
        core.request(Command::GetWorkspace).unwrap();
        core.request(Command::DisconnectServer).unwrap();
        let generation = core.runtime.intents.connection.load(Ordering::Acquire);
        assert!(
            core.request(Command::ConnectSavedServer { id: "late".into() })
                .is_err()
        );
        assert_eq!(
            core.runtime.intents.connection.load(Ordering::Acquire),
            generation
        );
    }
    #[test]
    fn urgent_actions_invalidate_older_queued_intents() {
        let intents = Intents::default();
        for (first, last) in [
            (
                Command::SetPushToTalk { pressed: true },
                Command::SetPushToTalk { pressed: false },
            ),
            (
                Command::ConnectSavedServer {
                    id: "fixture".into(),
                },
                Command::DisconnectServer,
            ),
            (
                Command::RetryConnection {
                    session: "fixture".into(),
                },
                Command::PrepareShutdown {
                    notification_enabled: false,
                    notification_volume: 60,
                },
            ),
        ] {
            assert!(!first.urgent());
            assert!(last.urgent());
            let queued = Request {
                id: 1,
                intent: intents.register(first.intent()),
                command: first,
            };
            assert!(intents.current(&queued));
            intents.register(last.intent());
            assert!(!intents.current(&queued));
        }
    }
    #[test]
    fn shutdown_invalidates_both_queued_intents() {
        let intents = Intents::default();
        for shutdown in [
            Command::PrepareShutdown {
                notification_enabled: false,
                notification_volume: 60,
            },
            Command::Shutdown,
        ] {
            let [connect, press] = [
                Command::ConnectServerWithPassword {
                    id: "fixture".into(),
                    password: Default::default(),
                    remember: false,
                },
                Command::SetPushToTalk { pressed: true },
            ]
            .map(|command| Request {
                id: 1,
                intent: intents.register(command.intent()),
                command,
            });
            assert!(intents.current(&connect) && intents.current(&press));
            assert!(shutdown.urgent());
            intents.register(shutdown.intent());
            assert!(!intents.current(&connect) && !intents.current(&press));
        }
    }
    #[tokio::test]
    async fn presentation_backpressure_delivers_each_field_without_workspace_flooding() {
        let shared = Arc::new(Workspace {
            revision: 1,
            ..Default::default()
        });
        let initial = View {
            workspace: shared.clone(),
            network_quality: None,
            voice: Default::default(),
            microphone_test: Default::default(),
            resources: ResourceView {
                status: resona_client::resources::Status {
                    state: "ready".into(),
                    ..Default::default()
                },
                workspace: Some(shared.clone()),
            },
            update: Default::default(),
            notifications: Default::default(),
        };
        let (state, rx) = tokio::sync::watch::channel(initial);
        let (tx, out) = async_channel::bounded(1);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(publish(rx, tx, cancel.clone()));
        let mut fields = Vec::new();
        for step in 1..=7 {
            let event = tokio::time::timeout(Duration::from_secs(1), out.recv())
                .await
                .unwrap()
                .unwrap();
            fields.push(match event {
                Incoming::Workspace(snapshot) => {
                    assert!(Arc::ptr_eq(&shared, &snapshot));
                    "workspace"
                }
                Incoming::ResourceSync(resource) => {
                    assert_eq!(resource.status.state, "ready");
                    assert!(Arc::ptr_eq(&shared, &resource.workspace.unwrap()));
                    "resources"
                }
                Incoming::Update(_) => "update",
                Incoming::Notifications(_) => "notifications",
                Incoming::Voice(_) => "voice",
                Incoming::MicrophoneTest(_) => "microphone",
                Incoming::NetworkQuality(_) => "network",
                event => panic!("unexpected presentation event: {event:?}"),
            });
            state.send_modify(|view| view.voice.operation = step);
        }
        assert_eq!(
            fields,
            [
                "workspace",
                "resources",
                "update",
                "notifications",
                "voice",
                "microphone",
                "network"
            ]
        );
        cancel.cancel();
        task.await.unwrap();
    }
    #[tokio::test]
    async fn blocked_presentation_queue_remains_cancellable() {
        let (tx, _rx) = async_channel::bounded(1);
        tx.send(Incoming::Voice(Default::default())).await.unwrap();
        let view = View {
            workspace: Arc::new(Default::default()),
            network_quality: None,
            voice: Default::default(),
            microphone_test: Default::default(),
            resources: Default::default(),
            update: Default::default(),
            notifications: Default::default(),
        };
        let (_state, rx) = tokio::sync::watch::channel(view);
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let task = tokio::spawn(publish(rx, tx, token));
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }
}
