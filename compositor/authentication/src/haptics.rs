//! Optional hapticd client. No hardware access or D-Bus waits on the UI thread.
use std::{
    io,
    time::{Duration, Instant},
};
use tracing::{debug, info};
use zbus::proxy::CacheProperties;
use zbus::{Connection, Proxy, proxy::Builder as ProxyBuilder};

const SERVICE: &str = "org.hapticd";
const PATH: &str = "/org/hapticd/Haptics";
const INTERFACE: &str = "org.hapticd.Haptics1";
const MAX_AGE: Duration = Duration::from_millis(200);
const TAP_GAP: Duration = Duration::from_millis(18);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Prewarm,
    Tap,
    FingerprintRejected,
}

pub struct Request {
    pub kind: Kind,
    created: Instant,
}

pub struct HapticsClient {
    sender: Option<async_channel::Sender<Request>>,
    worker: Option<denial_platform::services::Task<()>>,
}

impl HapticsClient {
    pub fn new() -> io::Result<Self> {
        let (sender, receiver) = async_channel::bounded(4);
        let worker = denial_platform::services::spawn(run(receiver))?;
        let client = Self {
            sender: Some(sender),
            worker: Some(worker),
        };
        client.submit(Kind::Prewarm);
        Ok(client)
    }

    pub fn handle_packet(&self, packet: &[u8]) -> Result<(), &'static str> {
        self.submit(decode(packet)?);
        Ok(())
    }

    pub fn fingerprint_rejected(&self) {
        self.submit(Kind::FingerprintRejected);
    }

    fn submit(&self, kind: Kind) {
        if let Some(sender) = &self.sender {
            // Dropping feedback under overload is preferable to delayed taps.
            let _ = sender.try_send(Request {
                kind,
                created: Instant::now(),
            });
        }
    }

    #[cfg(test)]
    pub fn recording() -> (Self, async_channel::Receiver<Request>) {
        let (sender, receiver) = async_channel::bounded(4);
        (
            Self {
                sender: Some(sender),
                worker: None,
            },
            receiver,
        )
    }
}

impl Drop for HapticsClient {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            async_io::block_on(worker.cancel());
        }
    }
}

fn decode(packet: &[u8]) -> Result<Kind, &'static str> {
    match packet {
        [0] => Ok(Kind::Prewarm),
        [1] => Ok(Kind::Tap),
        _ => Err("haptics expects one byte: prewarm=0 or tap=1"),
    }
}

fn pattern(kind: Kind) -> &'static [(u32, f64)] {
    match kind {
        Kind::Prewarm => &[],
        Kind::Tap => &[(15, 0.3)],
        Kind::FingerprintRejected => &[(35, 0.7), (60, 0.0), (35, 0.7)],
    }
}

async fn run(receiver: async_channel::Receiver<Request>) {
    let mut connection: Option<Connection> = None;
    let mut proxy: Option<Proxy<'static>> = None;
    let mut retry_after = Instant::now();
    let mut last_tap = None;
    let mut rejection_until = None;
    while let Ok(request) = receiver.recv().await {
        let now = Instant::now();
        if now < retry_after
            || (request.kind != Kind::Prewarm && now.duration_since(request.created) > MAX_AGE)
        {
            continue;
        }
        if request.kind == Kind::Tap
            && (last_tap.is_some_and(|last| now.duration_since(last) < TAP_GAP)
                || rejection_until.is_some_and(|until| now < until))
        {
            continue;
        }
        let result = async {
            if connection.as_ref().is_none_or(Connection::is_closed) {
                proxy = None;
                connection = Some(denial_platform::bus::system().await?);
            }
            let active_proxy = match proxy.as_ref() {
                Some(active) => active,
                None => {
                    let created =
                        ProxyBuilder::<Proxy<'static>>::new(connection.as_ref().unwrap())
                            .destination(SERVICE)?
                            .path(PATH)?
                            .interface(INTERFACE)?
                            .cache_properties(CacheProperties::No)
                            .build()
                            .await?;
                    proxy.insert(created)
                }
            };
            if request.kind == Kind::Prewarm {
                // A harmless property read also activates the optional daemon.
                let _: u32 = active_proxy.get_property("MaxDurationMs").await?;
            } else if request.created.elapsed() <= MAX_AGE {
                let id: u64 = active_proxy
                    .call("PlayPattern", &("", pattern(request.kind)))
                    .await?;
                if request.kind == Kind::FingerprintRejected {
                    rejection_until = Some(Instant::now() + Duration::from_millis(130));
                    info!(effect_id = id, "fingerprint rejection haptic accepted");
                } else {
                    last_tap = Some(Instant::now());
                }
            }
            zbus::Result::Ok(())
        }
        .await;
        if let Err(error) = result {
            debug!(%error, "optional hapticd service unavailable");
            proxy = None;
            connection = None;
            retry_after = Instant::now() + Duration::from_secs(1);
        }
    }
    // Dropping this handle keeps the shared system bus open for other clients.
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_valid_shell_packets_request_taps() {
        let (client, receiver) = HapticsClient::recording();
        for invalid in [&[][..], &[2][..], &[1, 0][..]] {
            assert!(client.handle_packet(invalid).is_err());
        }
        assert!(receiver.try_recv().is_err());
        client.handle_packet(&[0]).unwrap();
        client.handle_packet(&[1]).unwrap();
        assert_eq!(receiver.recv_blocking().unwrap().kind, Kind::Prewarm);
        assert_eq!(receiver.recv_blocking().unwrap().kind, Kind::Tap);
    }
    #[test]
    fn feedback_is_bounded_and_rejection_has_two_pulses() {
        let (client, receiver) = HapticsClient::recording();
        for _ in 0..1000 {
            client.fingerprint_rejected();
        }
        assert_eq!(
            std::iter::from_fn(|| receiver.try_recv().ok()).count(),
            4
        );
        assert_eq!(
            pattern(Kind::FingerprintRejected),
            &[(35, 0.7), (60, 0.0), (35, 0.7)]
        );
        assert!(pattern(Kind::Tap).iter().map(|s| s.0).sum::<u32>() < 20);
    }
}
