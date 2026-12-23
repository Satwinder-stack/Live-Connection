//! The UDP proxy: one listening socket, one upstream socket per client, an impaired
//! delivery queue per direction.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::{Impairment, Link, LinkStats, Verdict};

const MAX_DATAGRAM: usize = 65_535;
/// Clients idle this long are forgotten (their upstream socket closed).
const CLIENT_IDLE: Duration = Duration::from_secs(120);

/// Proxy settings.
#[derive(Debug, Clone, Copy)]
pub struct ProxyConfig {
    /// Where clients connect.
    pub listen: SocketAddr,
    /// Where traffic is forwarded (the Connected host).
    pub target: SocketAddr,
    /// Client → target.
    pub upstream: Impairment,
    /// Target → client.
    pub downstream: Impairment,
    /// Seed for the random choices.
    pub seed: u64,
}

/// A running proxy. Stops when dropped.
pub struct Proxy {
    local: SocketAddr,
    stats: Arc<Mutex<(LinkStats, LinkStats)>>,
    links: (Arc<Mutex<Link>>, Arc<Mutex<Link>>),
    task: tokio::task::JoinHandle<()>,
}

impl Proxy {
    /// Binds `cfg.listen` and starts forwarding. Call inside a Tokio runtime.
    pub async fn start(cfg: ProxyConfig) -> std::io::Result<Self> {
        let listen = Arc::new(UdpSocket::bind(cfg.listen).await?);
        let local = listen.local_addr()?;
        let stats = Arc::new(Mutex::new((LinkStats::default(), LinkStats::default())));
        let up = Arc::new(Mutex::new(Link::new(cfg.upstream, cfg.seed)));
        let down = Arc::new(Mutex::new(Link::new(cfg.downstream, cfg.seed ^ 0xD0_17_5E_ED)));
        let task = tokio::spawn(run(listen, cfg, stats.clone(), up.clone(), down.clone()));
        Ok(Self { local, stats, links: (up, down), task })
    }

    /// The address clients should send to.
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Changes the impairment while running, e.g. to test recovery after a bad patch. Packets
    /// already scheduled keep their times; counters continue.
    pub fn set_impairment(&self, upstream: Impairment, downstream: Impairment) {
        self.links.0.lock().unwrap_or_else(|p| p.into_inner()).set_config(upstream);
        self.links.1.lock().unwrap_or_else(|p| p.into_inner()).set_config(downstream);
    }

    /// (upstream, downstream) counters.
    pub fn stats(&self) -> (LinkStats, LinkStats) {
        *self.stats.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A packet waiting for its send time. Ordered by (time, sequence) so equal times keep
/// arrival order.
struct Pending {
    at: Instant,
    seq: u64,
    data: Vec<u8>,
    socket: Arc<UdpSocket>,
    dest: SocketAddr,
}

impl PartialEq for Pending {
    fn eq(&self, o: &Self) -> bool {
        (self.at, self.seq) == (o.at, o.seq)
    }
}
impl Eq for Pending {}
impl PartialOrd for Pending {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Pending {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        (self.at, self.seq).cmp(&(o.at, o.seq))
    }
}

/// Sends queued packets at their times, in (time, arrival) order.
async fn scheduler(mut rx: mpsc::UnboundedReceiver<Pending>) {
    let mut heap: BinaryHeap<Reverse<Pending>> = BinaryHeap::new();
    loop {
        let next_at = heap.peek().map(|Reverse(p)| p.at);
        tokio::select! {
            p = rx.recv() => match p {
                Some(p) => heap.push(Reverse(p)),
                None if heap.is_empty() => return,
                None => {}
            },
            _ = async { tokio::time::sleep_until(next_at.expect("guarded")).await }, if next_at.is_some() => {
                let now = Instant::now();
                while heap.peek().is_some_and(|Reverse(p)| p.at <= now) {
                    let Reverse(p) = heap.pop().expect("peeked");
                    let _ = p.socket.send_to(&p.data, p.dest).await;
                }
            }
        }
    }
}

struct Client {
    upstream: Arc<UdpSocket>,
    last_seen: Instant,
    reader: tokio::task::JoinHandle<()>,
}

async fn run(
    listen: Arc<UdpSocket>,
    cfg: ProxyConfig,
    stats: Arc<Mutex<(LinkStats, LinkStats)>>,
    up: Arc<Mutex<Link>>,
    down: Arc<Mutex<Link>>,
) {
    let epoch = Instant::now();
    let (tx, rx) = mpsc::unbounded_channel::<Pending>();
    tokio::spawn(scheduler(rx));
    let seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut clients: HashMap<SocketAddr, Client> = HashMap::new();
    let mut buf = vec![0u8; MAX_DATAGRAM];

    // Queues a packet through `link`; returns nothing, drops are just counted.
    let enqueue = {
        let (tx, seq, stats, up, down) = (tx.clone(), seq.clone(), stats.clone(), up.clone(), down.clone());
        move |upstream: bool, data: &[u8], socket: Arc<UdpSocket>, dest: SocketAddr| {
            let now = Instant::now();
            let link = if upstream { &up } else { &down };
            let mut link = link.lock().unwrap_or_else(|p| p.into_inner());
            let verdict = link.offer(now - epoch, data.len());
            {
                let mut s = stats.lock().unwrap_or_else(|p| p.into_inner());
                if upstream { s.0 = link.stats } else { s.1 = link.stats }
            }
            if let Verdict::Deliver(times) = verdict {
                for t in times {
                    let n = seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let _ = tx.send(Pending { at: epoch + t, seq: n, data: data.to_vec(), socket: socket.clone(), dest });
                }
            }
        }
    };

    let mut sweep = tokio::time::interval(Duration::from_secs(10));
    loop {
        tokio::select! {
            r = listen.recv_from(&mut buf) => {
                let Ok((n, from)) = r else { continue };
                let client = match clients.get_mut(&from) {
                    Some(c) => c,
                    None => {
                        let bind = upstream_bind(cfg.target);
                        let Ok(sock) = UdpSocket::bind(bind).await else { continue };
                        let sock = Arc::new(sock);
                        // Replies from the target go back to this client, impaired downstream.
                        let reader = {
                            let (sock, listen, enqueue) = (sock.clone(), listen.clone(), enqueue.clone());
                            tokio::spawn(async move {
                                let mut b = vec![0u8; MAX_DATAGRAM];
                                while let Ok((m, _)) = sock.recv_from(&mut b).await {
                                    enqueue(false, &b[..m], listen.clone(), from);
                                }
                            })
                        };
                        tracing::info!(%from, "new client");
                        clients.entry(from).or_insert(Client { upstream: sock, last_seen: Instant::now(), reader })
                    }
                };
                client.last_seen = Instant::now();
                enqueue(true, &buf[..n], client.upstream.clone(), cfg.target);
            }
            _ = sweep.tick() => {
                clients.retain(|addr, c| {
                    let keep = c.last_seen.elapsed() < CLIENT_IDLE;
                    if !keep {
                        tracing::info!(%addr, "client idle; forgetting it");
                        c.reader.abort();
                    }
                    keep
                });
            }
        }
    }
}

/// Local address for a client's upstream socket. A loopback target gets a loopback socket, so
/// local testing never binds a wildcard address, which can make Windows Firewall show a prompt.
fn upstream_bind(target: SocketAddr) -> SocketAddr {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    let ip = match (target.ip().is_loopback(), target.is_ipv4()) {
        (true, true) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        (true, false) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        (false, true) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        (false, false) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    SocketAddr::new(ip, 0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn loopback_targets_never_bind_a_wildcard() {
        assert_eq!(upstream_bind("127.0.0.1:21117".parse().unwrap()), "127.0.0.1:0".parse().unwrap());
        assert_eq!(upstream_bind("[::1]:21117".parse().unwrap()), "[::1]:0".parse().unwrap());
        assert_eq!(upstream_bind("192.168.1.5:21117".parse().unwrap()), "0.0.0.0:0".parse().unwrap());
    }

    use super::*;

    async fn echo_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = s.local_addr().unwrap();
        let h = tokio::spawn(async move {
            let mut b = [0u8; 2048];
            while let Ok((n, from)) = s.recv_from(&mut b).await {
                let _ = s.send_to(&b[..n], from).await;
            }
        });
        (addr, h)
    }

    fn cfg(target: SocketAddr, up: Impairment, down: Impairment) -> ProxyConfig {
        ProxyConfig { listen: "127.0.0.1:0".parse().unwrap(), target, upstream: up, downstream: down, seed: 3 }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn round_trip_through_the_proxy_adds_latency_both_ways() {
        let (target, _echo) = echo_server().await;
        let lat = Impairment { latency: Duration::from_millis(40), ..Default::default() };
        let proxy = Proxy::start(cfg(target, lat, lat)).await.unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut b = [0u8; 64];
        let t0 = std::time::Instant::now();
        client.send_to(b"ping", proxy.local_addr()).await.unwrap();
        let (n, from) = tokio::time::timeout(Duration::from_secs(2), client.recv_from(&mut b)).await.unwrap().unwrap();
        let rtt = t0.elapsed();
        assert_eq!(&b[..n], b"ping");
        assert_eq!(from, proxy.local_addr(), "replies come from the proxy");
        assert!(rtt >= Duration::from_millis(78), "{rtt:?}");
        assert!(rtt < Duration::from_millis(400), "{rtt:?}");
        let (up, down) = proxy.stats();
        assert_eq!((up.packets, down.packets), (1, 1));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn order_is_kept_and_total_loss_drops_everything() {
        let (target, _echo) = echo_server().await;
        let proxy = Proxy::start(cfg(target, Impairment::default(), Impairment::default())).await.unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        for i in 0u8..50 {
            client.send_to(&[i], proxy.local_addr()).await.unwrap();
        }
        let mut got = vec![];
        let mut b = [0u8; 8];
        while got.len() < 50 {
            let (n, _) = tokio::time::timeout(Duration::from_secs(2), client.recv_from(&mut b)).await.unwrap().unwrap();
            assert_eq!(n, 1);
            got.push(b[0]);
        }
        assert_eq!(got, (0u8..50).collect::<Vec<_>>());

        let lossy = Impairment { loss: 1.0, ..Default::default() };
        let proxy = Proxy::start(cfg(target, lossy, Impairment::default())).await.unwrap();
        client.send_to(b"gone", proxy.local_addr()).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), client.recv_from(&mut b)).await.is_err());
        assert_eq!(proxy.stats().0.lost, 1);

        // Switching the impairment at run time takes effect for the next packet.
        proxy.set_impairment(Impairment::default(), Impairment::default());
        client.send_to(b"back", proxy.local_addr()).await.unwrap();
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), client.recv_from(&mut b)).await.unwrap().unwrap();
        assert_eq!(&b[..n], b"back");
    }
}
