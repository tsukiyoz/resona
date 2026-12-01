use super::{
    crypto::{Packet, ReceiveKeys, SendKeys},
    *,
};
use std::{collections::VecDeque, net::SocketAddr, time::Duration};
use tokio::{
    net::UdpSocket,
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, sleep_until, timeout},
};
use zeroize::Zeroize;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_millis(200);
const WRITE_TIMEOUT: Duration = Duration::from_secs(8);
const SOCKET_TIMEOUT: Duration = Duration::from_millis(250);
const MAINTENANCE: Duration = Duration::from_secs(5);
const RTT_PROBE_INTERVAL: Duration = Duration::from_secs(10);
const RTT_MAX_AGE: Duration = Duration::from_secs(30);
const MAX_WRITE: usize = 65540;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rtt {
    pub latest: Duration,
    pub smoothed: Duration,
    pub jitter: Option<Duration>,
    pub(crate) at: Instant,
}

impl Rtt {
    pub(crate) fn fresh(self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) < RTT_MAX_AGE
    }

    fn sample(previous: Option<Self>, sent: Instant, at: Instant) -> Self {
        let latest = at.saturating_duration_since(sent);
        let previous = previous.filter(|p| p.fresh(at));
        Self {
            latest,
            smoothed: previous.map_or(latest, |p| (p.smoothed * 7 + latest) / 8),
            jitter: previous.map(|p| {
                let delta = p.latest.abs_diff(latest);
                p.jitter.map_or(delta, |j| (j * 7 + delta) / 8)
            }),
            at,
        }
    }
}

#[derive(Clone)]
struct Life {
    cancel: CancellationToken,
    error: watch::Receiver<Option<Error>>,
}

impl Life {
    fn failure(&self) -> Error {
        self.error.borrow().clone().unwrap_or(Error::Closed)
    }
}

struct Write {
    data: Vec<u8>,
    deadline: Instant,
    reply: oneshot::Sender<Result<()>>,
}

/// Owned transport session. Keep this owner alive while using its handles.
/// Explicit `close` joins the worker; dropping it also requests cancellation.
pub struct Connection {
    pub control_tx: ControlSender,
    pub control_rx: ControlReceiver,
    pub voice_tx: VoiceSender,
    pub voice_rx: VoiceReceiver,
    pub(crate) rtt: watch::Receiver<Option<Rtt>>,
    binding: [u8; 32],
    life: Life,
    task: Option<JoinHandle<()>>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.life.cancel.cancel();
    }
}

impl Connection {
    /// Authenticate a pinned server key. This is transport establishment, not
    /// application login: signed Hello / validated Welcome must still follow.
    pub async fn dial(
        address: SocketAddr,
        public_key: &[u8; 32],
        cancel: &CancellationToken,
    ) -> Result<Self> {
        Self::dial_optional(address, Some(public_key), cancel).await
    }

    /// A discovered key is provisional: application PAKE must authenticate it
    /// before sending identity, credentials or audio on this connection.
    pub async fn dial_optional(
        address: SocketAddr,
        public_key: Option<&[u8; 32]>,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = timeout(HANDSHAKE_TIMEOUT, Self::handshake(address, public_key, cancel)) => {
                result.map_err(|_| Error::Timeout)?
            }
        }
    }

    async fn handshake(
        address: SocketAddr,
        public_key: Option<&[u8; 32]>,
        dial_cancel: &CancellationToken,
    ) -> Result<Self> {
        let bind = if address.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let socket = UdpSocket::bind(bind).await?;
        socket.connect(address).await?;
        let mut request = [0; 73];
        request[..4].copy_from_slice(MAGIC);
        let mut handshake = public_key
            .map(|key| Self::initiator(key, &mut request))
            .transpose()?;
        let mut buffer = [0; MAX_PACKET + 1];
        let mut next = Instant::now();
        loop {
            tokio::select! {
                biased;
                _ = dial_cancel.cancelled() => return Err(Error::Cancelled),
                _ = sleep_until(next) => {
                    send_raw(&socket, &request).await?;
                    next = Instant::now() + RETRY;
                }
                received = socket.recv(&mut buffer) => {
                    let n = received?;
                    if n < 5 || &buffer[..4] != MAGIC { continue; }
                    if handshake.is_none() && buffer[4] == 0 && n == 37 {
                        handshake = Some(Self::initiator(&buffer[5..37], &mut request)?);
                        next = Instant::now();
                        continue;
                    }
                    let Some(handshake) = handshake.as_mut() else { continue; };
                    if buffer[4] == 2 && n == 57 {
                        if public_key.is_some_and(|key| key.as_slice() != &buffer[25..57]) {
                            return Err(Error::Authentication);
                        }
                        request[5..25].copy_from_slice(&buffer[5..25]);
                        next = Instant::now();
                        continue;
                    }
                    if buffer[4] != 3 || n != 53 { continue; }
                    let mut payload = [0; 48];
                    if handshake.read_message(&buffer[5..n], &mut payload).map_err(|_| Error::Authentication)? != 0 || !handshake.is_handshake_finished() {
                        return Err(Error::Authentication);
                    }
                    if dial_cancel.is_cancelled() { return Err(Error::Cancelled); }
                    let binding = handshake.get_handshake_hash().try_into().map_err(|_| Error::Crypto)?;
                    // Snow's high-level transport has no application-header AD.
                    // Extract only completed directional keys; all packet nonce,
                    // replay and rekey ownership stays in this one worker.
                    let (mut tx_key, mut rx_key) = handshake.dangerously_get_raw_split();
                    let tx = SendKeys::new(&tx_key, Instant::now());
                    let rx = ReceiveKeys::new(&rx_key);
                    tx_key.zeroize();
                    rx_key.zeroize();
                    return Ok(Self::start(socket, tx, rx, binding));
                }
            }
        }
    }

    fn initiator(key: &[u8], request: &mut [u8; 73]) -> Result<snow::HandshakeState> {
        let mut handshake = snow::Builder::new(SUITE.parse().map_err(|_| Error::Crypto)?)
            .prologue(PROLOGUE)
            .map_err(|_| Error::Crypto)?
            .remote_public_key(key)
            .map_err(|_| Error::Crypto)?
            .build_initiator()
            .map_err(|_| Error::Crypto)?;
        request[4] = 1;
        if handshake
            .write_message(&[], &mut request[25..])
            .map_err(|_| Error::Crypto)?
            != 48
        {
            return Err(Error::Crypto);
        }
        Ok(handshake)
    }

    fn start(socket: UdpSocket, tx: SendKeys, rx: ReceiveKeys, binding: [u8; 32]) -> Self {
        Self::start_at(socket, tx, rx, binding, Instant::now())
    }

    fn start_at(
        socket: UdpSocket,
        tx: SendKeys,
        rx: ReceiveKeys,
        binding: [u8; 32],
        now: Instant,
    ) -> Self {
        let cancel = CancellationToken::new();
        let (error_tx, error) = watch::channel(None);
        let (rtt_tx, rtt) = watch::channel(None);
        let life = Life { cancel, error };
        let (writes, requests) = mpsc::channel(1);
        let (control_out, control_in) = mpsc::channel(32);
        let (voice_out, voice_in) = mpsc::channel(4);
        let (voice_send, voice_requests) = mpsc::channel(4);
        let mut worker = Worker {
            socket,
            tx,
            rx,
            requests,
            voice_requests,
            control_out,
            voice_out,
            pending: None,
            write_sequence: 0,
            expected: 1,
            last_receive: now,
            last_send: now,
            maintenance: now + MAINTENANCE,
            next_ping_id: 0,
            ping_probe: None,
            rtt: rtt_tx,
            latest_rtt: None,
            cancel: life.cancel.clone(),
        };
        let token = life.cancel.clone();
        let task = tokio::spawn(async move {
            let err = worker.run().await;
            error_tx.send_replace(Some(err));
            token.cancel();
        });
        Self {
            control_tx: ControlSender {
                writes,
                life: life.clone(),
            },
            control_rx: ControlReceiver {
                incoming: control_in,
                pending: VecDeque::new(),
                life: life.clone(),
            },
            voice_tx: VoiceSender {
                outgoing: voice_send,
                life: life.clone(),
            },
            voice_rx: VoiceReceiver {
                incoming: voice_in,
                life: life.clone(),
            },
            binding,
            rtt,
            life,
            task: Some(task),
        }
    }

    pub fn channel_binding(&self) -> &[u8; 32] {
        &self.binding
    }

    pub async fn closed(&self) -> Error {
        self.life.cancel.cancelled().await;
        self.life.failure()
    }

    pub async fn close(mut self) {
        self.life.cancel.cancel();
        if let Some(mut task) = self.task.take()
            && timeout(Duration::from_secs(1), &mut task).await.is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}

#[derive(Clone)]
pub struct ControlSender {
    writes: mpsc::Sender<Write>,
    life: Life,
}

struct InFlight(CancellationToken, bool);
impl Drop for InFlight {
    fn drop(&mut self) {
        if self.1 {
            self.0.cancel();
        }
    }
}

impl ControlSender {
    /// Dropping/cancelling a submitted write closes the transport: a partially
    /// committed byte stream cannot be retried as a new command.
    pub async fn write(
        &self,
        data: &[u8],
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if data.len() > MAX_WRITE {
            return Err(Error::TooLarge);
        }
        if data.is_empty() {
            return Ok(());
        }
        let permit = tokio::select! {
            biased;
            _ = self.life.cancel.cancelled() => return Err(self.life.failure()),
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            _ = sleep_until(deadline) => return Err(Error::Timeout),
            p = self.writes.reserve() => p.map_err(|_| self.life.failure())?,
        };
        let (reply, done) = oneshot::channel();
        let mut in_flight = InFlight(self.life.cancel.clone(), true);
        permit.send(Write {
            data: data.to_vec(),
            deadline,
            reply,
        });
        let result = tokio::select! {
            biased;
            _ = self.life.cancel.cancelled() => Err(self.life.failure()),
            _ = cancel.cancelled() => Err(Error::Cancelled),
            _ = sleep_until(deadline) => Err(Error::Timeout),
            result = done => result.unwrap_or_else(|_| Err(self.life.failure())),
        };
        if result.is_ok() {
            in_flight.1 = false;
        }
        result
    }
}

pub struct ControlReceiver {
    incoming: mpsc::Receiver<Vec<u8>>,
    pending: VecDeque<u8>,
    life: Life,
}

impl ControlReceiver {
    /// Cancellation of this future does not consume a partial read.
    pub async fn read(
        &mut self,
        out: &mut [u8],
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.life.cancel.is_cancelled() {
            return Err(self.life.failure());
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        if self.pending.is_empty() {
            let chunk = tokio::select! {
                biased;
                _ = self.life.cancel.cancelled() => return Err(self.life.failure()),
                _ = cancel.cancelled() => return Err(Error::Cancelled),
                _ = sleep_until(deadline) => return Err(Error::Timeout),
                chunk = self.incoming.recv() => chunk.ok_or_else(|| self.life.failure())?,
            };
            self.pending.extend(chunk);
        }
        let n = out.len().min(self.pending.len());
        for byte in &mut out[..n] {
            *byte = self.pending.pop_front().unwrap();
        }
        Ok(n)
    }
}

struct OutgoingVoice {
    data: Vec<u8>,
    at: Instant,
}

#[derive(Clone)]
pub struct VoiceSender {
    outgoing: mpsc::Sender<OutgoingVoice>,
    life: Life,
}

impl VoiceSender {
    /// Nonblocking, bounded handoff. This confirms queue admission, not delivery.
    pub fn try_send(&self, data: &[u8]) -> Result<()> {
        if self.life.cancel.is_cancelled() {
            return Err(self.life.failure());
        }
        if data.len() + 21 > MAX_PACKET {
            return Err(Error::TooLarge);
        }
        let slot = self.outgoing.try_reserve().map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => Error::Busy,
            mpsc::error::TrySendError::Closed(_) => self.life.failure(),
        })?;
        slot.send(OutgoingVoice {
            data: data.to_vec(),
            at: Instant::now(),
        });
        Ok(())
    }
}

pub struct VoiceReceiver {
    incoming: mpsc::Receiver<Vec<u8>>,
    life: Life,
}

impl VoiceReceiver {
    pub async fn recv(&mut self, cancel: &CancellationToken) -> Result<Vec<u8>> {
        tokio::select! {
            biased;
            _ = self.life.cancel.cancelled() => Err(self.life.failure()),
            _ = cancel.cancelled() => Err(Error::Cancelled),
            p = self.incoming.recv() => p.ok_or_else(|| self.life.failure()),
        }
    }
}

struct PendingWrite {
    request: Write,
    offset: usize,
    length: usize,
    sequence: u32,
    next: Instant,
    limit: Instant,
    retry: Duration,
    rtt_sent: Option<Instant>,
}

struct Worker {
    socket: UdpSocket,
    tx: SendKeys,
    rx: ReceiveKeys,
    requests: mpsc::Receiver<Write>,
    voice_requests: mpsc::Receiver<OutgoingVoice>,
    control_out: mpsc::Sender<Vec<u8>>,
    voice_out: mpsc::Sender<Vec<u8>>,
    pending: Option<PendingWrite>,
    write_sequence: u32,
    expected: u32,
    last_receive: Instant,
    last_send: Instant,
    maintenance: Instant,
    next_ping_id: u64,
    ping_probe: Option<(u64, Instant)>,
    rtt: watch::Sender<Option<Rtt>>,
    latest_rtt: Option<Rtt>,
    cancel: CancellationToken,
}

async fn send_raw(socket: &UdpSocket, bytes: &[u8]) -> Result<()> {
    let n = timeout(SOCKET_TIMEOUT, socket.send(bytes))
        .await
        .map_err(|_| Error::Timeout)??;
    if n != bytes.len() {
        return Err(Error::Io(io::ErrorKind::WriteZero));
    }
    Ok(())
}

impl Worker {
    async fn run(&mut self) -> Error {
        let result = self.run_loop().await;
        if self.cancel.is_cancelled() {
            let _ = self.send(CLOSE, &0_u64.to_be_bytes()).await;
        }
        result.err().unwrap_or(Error::Closed)
    }

    async fn run_loop(&mut self) -> Result<()> {
        let mut buffer = [0; MAX_PACKET + 1];
        loop {
            let mut wake = self.maintenance;
            if let Some(p) = &self.pending {
                wake = wake.min(p.next).min(p.limit);
            }
            if self.cancel.is_cancelled() {
                return Ok(());
            }
            if Instant::now() >= wake {
                self.tick().await?;
                continue;
            }
            tokio::select! {
                _ = self.cancel.cancelled() => return Ok(()),
                _ = sleep_until(wake) => self.tick().await?,
                request = self.requests.recv(), if self.pending.is_none() => {
                    let request = request.ok_or(Error::Closed)?;
                    self.pending = Some(PendingWrite { limit: request.deadline.min(Instant::now() + WRITE_TIMEOUT),
                        request, offset: 0, length: 0, sequence: 0, next: Instant::now(), retry: RETRY, rtt_sent: None });
                    self.start_chunk().await?;
                }
                received = self.socket.recv(&mut buffer) => {
                    let n = received?;
                    if let Some(packet) = self.rx.decode(&buffer[..n], Instant::now()) {
                        self.last_receive = Instant::now();
                        if packet.advanced { self.send(KEY_ACK, &packet.epoch.to_be_bytes()).await?; }
                        self.receive(packet.kind, packet.epoch, packet.advanced, packet.body()).await?;
                    }
                }
                voice = self.voice_requests.recv() => {
                    let p = voice.ok_or(Error::Closed)?;
                    if p.at.elapsed() <= Duration::from_millis(100) { self.send(VOICE, &p.data).await?; }
                }
            }
        }
    }

    async fn send_packet(&mut self, packet: Packet) -> Result<()> {
        send_raw(&self.socket, packet.as_slice()).await?;
        self.last_send = Instant::now();
        Ok(())
    }

    async fn send(&mut self, kind: u8, body: &[u8]) -> Result<()> {
        if let Some(p) = self.tx.refresh(Instant::now())? {
            self.send_packet(p).await?;
        }
        let p = self.tx.encode(kind, body)?;
        self.send_packet(p).await
    }

    async fn tick(&mut self) -> Result<()> {
        let now = Instant::now();
        if let Some(p) = &self.pending {
            if now >= p.limit {
                return Err(Error::Timeout);
            }
            if now >= p.next {
                self.send_chunk().await?;
            }
        }
        if now >= self.maintenance {
            self.latest_rtt = self.latest_rtt.filter(|sample| sample.fresh(now));
            self.rtt.send_if_modified(|sample| {
                if *sample != self.latest_rtt {
                    *sample = self.latest_rtt;
                    true
                } else {
                    false
                }
            });
            if now.duration_since(self.last_receive) >= Duration::from_secs(30) {
                return Err(Error::IdleTimeout);
            }
            if let Some(p) = self.tx.refresh(now)? {
                self.send_packet(p).await?;
            }
            let need_keepalive = now.duration_since(self.last_send) >= RTT_PROBE_INTERVAL;
            let need_rtt_probe = self.latest_rtt.is_none_or(|sample| {
                now.saturating_duration_since(sample.at) >= RTT_PROBE_INTERVAL
            }) && self
                .ping_probe
                .is_none_or(|(_, sent)| now.saturating_duration_since(sent) >= RTT_PROBE_INTERVAL);
            if need_keepalive || need_rtt_probe {
                self.next_ping_id = self.next_ping_id.wrapping_add(1);
                let id = self.next_ping_id;
                let sent = Instant::now();
                self.ping_probe = Some((id, sent));
                self.send(PING, &id.to_be_bytes()).await?;
            }
            self.maintenance = now + MAINTENANCE;
        }
        Ok(())
    }

    async fn start_chunk(&mut self) -> Result<()> {
        self.write_sequence = self
            .write_sequence
            .checked_add(1)
            .ok_or(Error::KeyExhausted)?;
        let p = self.pending.as_mut().ok_or(Error::InvalidPacket)?;
        p.sequence = self.write_sequence;
        p.length = (p.request.data.len() - p.offset).min(MAX_CHUNK);
        p.retry = RETRY;
        p.rtt_sent = None;
        p.limit = p.request.deadline.min(Instant::now() + WRITE_TIMEOUT);
        if Instant::now() >= p.limit {
            return Err(Error::Timeout);
        }
        self.send_chunk().await
    }

    async fn send_chunk(&mut self) -> Result<()> {
        let p = self.pending.as_mut().ok_or(Error::InvalidPacket)?;
        let mut bytes = [0; 4 + MAX_CHUNK];
        bytes[..4].copy_from_slice(&p.sequence.to_be_bytes());
        bytes[4..4 + p.length].copy_from_slice(&p.request.data[p.offset..p.offset + p.length]);
        let n = p.length + 4;
        let now = Instant::now();
        // Only a first transmission has an unambiguous ACK round trip.
        p.rtt_sent = (p.retry == RETRY).then_some(now);
        p.next = now + p.retry;
        p.retry = (p.retry * 2).min(Duration::from_secs(1));
        self.send(CONTROL, &bytes[..n]).await
    }

    async fn receive(&mut self, kind: u8, epoch: u64, advanced: bool, body: &[u8]) -> Result<()> {
        match kind {
            KEY_UPDATE => {
                if body != epoch.to_be_bytes() {
                    return Err(Error::InvalidPacket);
                }
                if !advanced {
                    self.send(KEY_ACK, &epoch.to_be_bytes()).await?;
                }
            }
            KEY_ACK => {
                let bytes = body.try_into().map_err(|_| Error::InvalidPacket)?;
                self.tx.confirm(u64::from_be_bytes(bytes));
            }
            VOICE => {
                if let Ok(slot) = self.voice_out.try_reserve() {
                    slot.send(body.to_vec());
                }
            }
            CONTROL => {
                if !(5..=4 + MAX_CHUNK).contains(&body.len()) {
                    return Err(Error::InvalidPacket);
                }
                let sequence = u32::from_be_bytes(body[..4].try_into().unwrap());
                if sequence == self.expected {
                    match self.control_out.try_reserve() {
                        Ok(slot) => {
                            slot.send(body[4..].to_vec());
                        }
                        Err(mpsc::error::TrySendError::Full(_)) => return Ok(()),
                        Err(mpsc::error::TrySendError::Closed(_)) => return Err(Error::Closed),
                    }
                    self.expected = self.expected.checked_add(1).ok_or(Error::KeyExhausted)?;
                } else if sequence == 0 || sequence >= self.expected {
                    return Ok(());
                }
                self.send(ACK, &body[..4]).await?;
            }
            ACK if body.len() == 4 => {
                let sequence = u32::from_be_bytes(body.try_into().unwrap());
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|p| sequence == p.sequence)
                {
                    let p = self.pending.as_mut().unwrap();
                    if let Some(sent) = p.rtt_sent.take() {
                        let publish_now = self.rtt.borrow().is_none();
                        self.latest_rtt = Some(Rtt::sample(self.latest_rtt, sent, Instant::now()));
                        // Initial sample immediately; coalesce busy control traffic on maintenance.
                        if publish_now {
                            self.rtt.send_replace(self.latest_rtt);
                        }
                    }
                    p.offset += p.length;
                    if p.offset == p.request.data.len() {
                        let done = self.pending.take().unwrap();
                        let _ = done.request.reply.send(Ok(()));
                    } else {
                        self.start_chunk().await?;
                    }
                }
            }
            PONG if body.len() == 8 => {
                let id = u64::from_be_bytes(body.try_into().unwrap());
                if let Some((expected, sent)) = self.ping_probe
                    && id == expected
                {
                    self.ping_probe = None;
                    let now = Instant::now();
                    if now.saturating_duration_since(sent) < RTT_MAX_AGE {
                        self.latest_rtt = Some(Rtt::sample(self.latest_rtt, sent, now));
                        self.rtt.send_replace(self.latest_rtt);
                    }
                }
            }
            ACK | PONG => {}
            PING if body.is_empty() || body.len() == 8 => self.send(PONG, body).await?,
            PING => {}
            CLOSE if body.len() == 8 => {
                return Err(Error::RemoteClosed(u64::from_be_bytes(
                    body.try_into().unwrap(),
                )));
            }
            CLOSE => {}
            _ => return Err(Error::InvalidPacket),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtt_smooths_fresh_samples_without_carrying_expired_history() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let first = Rtt::sample(None, start, start + ms(40));
        assert_eq!(first.jitter, None);
        let second = Rtt::sample(Some(first), start + ms(50), start + ms(170));
        assert_eq!(
            (second.latest, second.smoothed, second.jitter),
            (ms(120), ms(50), Some(ms(80)))
        );
        let later = second.at + RTT_MAX_AGE;
        assert!(!second.fresh(later));
        let after_gap = Rtt::sample(Some(second), later, later + ms(10));
        assert_eq!((after_gap.smoothed, after_gap.jitter), (ms(10), None));
    }

    #[tokio::test]
    async fn ack_after_retransmission_completes_write_without_an_rtt_sample() {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();
        let mut peer_tx = SendKeys::new(&[9; 32], Instant::now());
        let mut peer_rx = ReceiveKeys::new(&[7; 32]);
        let conn = Connection::start(
            a,
            SendKeys::new(&[7; 32], Instant::now()),
            ReceiveKeys::new(&[9; 32]),
            [0; 32],
        );
        let cancel = CancellationToken::new();
        let limit = Instant::now() + Duration::from_secs(3);
        let write = conn.control_tx.write(b"test", limit, &cancel);
        let acknowledge = async {
            let mut bytes = [0; MAX_PACKET + 1];
            for _ in 0..2 {
                let n = timeout(Duration::from_secs(2), b.recv(&mut bytes))
                    .await
                    .unwrap()
                    .unwrap();
                let packet = peer_rx.decode(&bytes[..n], Instant::now()).unwrap();
                assert_eq!(packet.kind, CONTROL);
                assert_eq!(&packet.body()[..4], &1_u32.to_be_bytes());
            }
            let packet = peer_tx.encode(ACK, &1_u32.to_be_bytes()).unwrap();
            b.send(packet.as_slice()).await.unwrap();
        };
        let (result, ()) = tokio::join!(write, acknowledge);
        result.unwrap();
        assert!(conn.rtt.borrow().is_none());
        conn.close().await;
    }

    #[tokio::test]
    async fn simultaneous_rekey_keeps_control_and_voice_alive() {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();
        let aged = Instant::now() - Duration::from_secs(12 * 60 * 60);
        let mut left = Connection::start(
            a,
            SendKeys::new(&[7; 32], aged),
            ReceiveKeys::new(&[9; 32]),
            [0; 32],
        );
        let mut right = Connection::start(
            b,
            SendKeys::new(&[9; 32], aged),
            ReceiveKeys::new(&[7; 32]),
            [0; 32],
        );
        left.voice_tx.try_send(b"left").unwrap();
        right.voice_tx.try_send(b"right").unwrap();
        let cancel = CancellationToken::new();
        assert_eq!(
            timeout(Duration::from_secs(1), right.voice_rx.recv(&cancel))
                .await
                .unwrap()
                .unwrap(),
            b"left"
        );
        assert_eq!(
            timeout(Duration::from_secs(1), left.voice_rx.recv(&cancel))
                .await
                .unwrap()
                .unwrap(),
            b"right"
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        left.control_tx
            .write(b"still authenticated", deadline, &cancel)
            .await
            .unwrap();
        assert!(left.rtt.borrow().is_some());
        let mut data = [0; 19];
        assert_eq!(
            right
                .control_rx
                .read(&mut data, deadline, &cancel)
                .await
                .unwrap(),
            data.len()
        );
        assert_eq!(&data, b"still authenticated");
        right
            .control_tx
            .write(b"confirmed", deadline, &cancel)
            .await
            .unwrap();
        let mut back = [0; 9];
        assert_eq!(
            left.control_rx
                .read(&mut back, deadline, &cancel)
                .await
                .unwrap(),
            back.len()
        );
        assert_eq!(&back, b"confirmed");
        left.close().await;
        right.close().await;
    }

    #[tokio::test]
    async fn ping_echoes_token_and_pong_samples_rtt_only_for_matching_probe() {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();
        let mut peer_tx = SendKeys::new(&[3; 32], Instant::now());
        let mut peer_rx = ReceiveKeys::new(&[4; 32]);
        let conn = Connection::start(
            a,
            SendKeys::new(&[4; 32], Instant::now()),
            ReceiveKeys::new(&[3; 32]),
            [0; 32],
        );

        // Peer sends an 8-byte PING; client must echo the identical 8-byte token in PONG.
        let token = 42_u64.to_be_bytes();
        let pkt = peer_tx.encode(PING, &token).unwrap();
        b.send(pkt.as_slice()).await.unwrap();
        let mut buf = [0; MAX_PACKET];
        let n = timeout(Duration::from_secs(1), b.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let decoded = peer_rx.decode(&buf[..n], Instant::now()).unwrap();
        assert_eq!(decoded.kind, PONG);
        assert_eq!(decoded.body(), &token);

        // Unsolicited / mismatched 8-byte PONG must not fabricate an RTT sample.
        let bogus = peer_tx.encode(PONG, &99_u64.to_be_bytes()).unwrap();
        b.send(bogus.as_slice()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(conn.rtt.borrow().is_none());

        conn.close().await;
    }

    #[tokio::test]
    async fn active_ping_probe_publishes_rtt_without_control_traffic() {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();
        let now = Instant::now();
        let mut peer_tx = SendKeys::new(&[11; 32], now);
        let mut peer_rx = ReceiveKeys::new(&[12; 32]);
        let mut conn = Connection::start_at(
            a,
            SendKeys::new(&[12; 32], now),
            ReceiveKeys::new(&[11; 32]),
            [0; 32],
            now - RTT_PROBE_INTERVAL,
        );

        // Maintenance immediately emits an 8-byte PING probe with zero control writes.
        let mut buf = [0; MAX_PACKET];
        let n = timeout(Duration::from_secs(1), b.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let probe = peer_rx.decode(&buf[..n], Instant::now()).unwrap();
        assert_eq!(probe.kind, PING);
        assert_eq!(probe.body().len(), 8);
        let probe_token: [u8; 8] = probe.body().try_into().unwrap();
        let wrong_token = (!u64::from_be_bytes(probe_token)).to_be_bytes();

        // A mismatched PONG while a probe is in flight neither publishes RTT nor consumes the probe.
        let mismatched = peer_tx.encode(PONG, &wrong_token).unwrap();
        b.send(mismatched.as_slice()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(conn.rtt.borrow().is_none());

        // Matching PONG completes the probe and publishes a fresh RTT sample.
        let matching = peer_tx.encode(PONG, &probe_token).unwrap();
        b.send(matching.as_slice()).await.unwrap();
        timeout(Duration::from_secs(1), conn.rtt.changed())
            .await
            .unwrap()
            .unwrap();
        let sample = (*conn.rtt.borrow()).expect("matching PONG should publish RTT");
        assert!(sample.latest < Duration::from_secs(1));
        assert_eq!(sample.smoothed, sample.latest);
        assert_eq!(sample.jitter, None);

        conn.close().await;
    }
}
