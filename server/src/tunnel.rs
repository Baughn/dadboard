use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};

use crate::http::ServerToTabletMsg;

const MAX_CHUNK_BYTES: usize = 16 * 1024;
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);

struct StreamEntry {
    open_tx: Option<oneshot::Sender<Result<Option<String>, String>>>,
    from_tablet_tx: mpsc::Sender<Vec<u8>>,
}

/// Bridges local loopback TCP connections (e.g. `adb` -> `127.0.0.1:15555`)
/// over the tablet `:ops` persistent WebSocket to dynamically discovered LAN targets
/// (such as the Altibox TV box on port 5555, with zero static IP assumptions).
pub struct TunnelHub {
    next_id: AtomicU64,
    tablet_connected: AtomicBool,
    streams: Mutex<HashMap<u64, StreamEntry>>,
    ws_tx: broadcast::Sender<ServerToTabletMsg>,
    last_resolved_altibox_ip: Mutex<Option<String>>,
}

impl TunnelHub {
    pub fn new(ws_tx: broadcast::Sender<ServerToTabletMsg>) -> Arc<Self> {
        Arc::new(Self {
            next_id: AtomicU64::new(1),
            tablet_connected: AtomicBool::new(false),
            streams: Mutex::new(HashMap::new()),
            ws_tx,
            last_resolved_altibox_ip: Mutex::new(None),
        })
    }

    pub fn set_tablet_connected(&self, connected: bool) {
        self.tablet_connected.store(connected, Ordering::SeqCst);
    }

    pub fn is_tablet_connected(&self) -> bool {
        self.tablet_connected.load(Ordering::SeqCst)
    }

    pub async fn close_all_streams(&self) {
        self.tablet_connected.store(false, Ordering::SeqCst);
        let drained: Vec<StreamEntry> = {
            let mut map = self.streams.lock().await;
            map.drain().map(|(_, v)| v).collect()
        };
        for mut entry in drained {
            if let Some(tx) = entry.open_tx.take() {
                let _ = tx.send(Err("tablet_disconnected".to_string()));
            }
            // Dropping `from_tablet_tx` signals EOF to the local writer task.
        }
    }

    pub async fn last_resolved_ip(&self) -> Option<String> {
        self.last_resolved_altibox_ip.lock().await.clone()
    }

    pub async fn on_tablet_opened(&self, stream_id: u64, resolved_ip: Option<String>) {
        if let Some(ip) = &resolved_ip {
            *self.last_resolved_altibox_ip.lock().await = Some(ip.clone());
        }
        let mut map = self.streams.lock().await;
        if let Some(entry) = map.get_mut(&stream_id) {
            if let Some(tx) = entry.open_tx.take() {
                let _ = tx.send(Ok(resolved_ip));
            }
        }
    }

    pub async fn on_tablet_data(&self, stream_id: u64, data_b64: &str) {
        let Ok(bytes) = B64.decode(data_b64.trim()) else {
            tracing::warn!(stream_id, "Invalid base64 in tablet tcp_data");
            return;
        };
        let tx = {
            let map = self.streams.lock().await;
            map.get(&stream_id).map(|e| e.from_tablet_tx.clone())
        };
        if let Some(tx) = tx {
            let _ = tx.send(bytes).await;
        }
    }

    pub async fn on_tablet_close(&self, stream_id: u64, error: Option<String>) {
        let entry = {
            let mut map = self.streams.lock().await;
            map.remove(&stream_id)
        };
        if let Some(mut e) = entry {
            if let Some(tx) = e.open_tx.take() {
                let _ = tx.send(Err(error.unwrap_or_else(|| "remote_closed".to_string())));
            }
        }
    }

    /// Spawns a loopback-only TCP listener bridging incoming connections to `(target, remote_port)`
    /// via the connected tablet WebSocket. Returns the bound local socket address.
    pub async fn spawn_loopback_bridge(
        self: &Arc<Self>,
        bind_port: u16,
        target: String,
        remote_port: u16,
    ) -> Result<SocketAddr> {
        let listener = TcpListener::bind(("127.0.0.1", bind_port))
            .await
            .with_context(|| format!("bind loopback tunnel listener on 127.0.0.1:{bind_port}"))?;
        let local_addr = listener.local_addr()?;
        let hub = Arc::clone(self);

        tokio::spawn(async move {
            loop {
                let Ok((stream, _peer)) = listener.accept().await else {
                    break;
                };
                let hub_conn = Arc::clone(&hub);
                let tgt = target.clone();
                tokio::spawn(async move {
                    if let Err(err) = hub_conn.handle_stream(stream, tgt, remote_port).await {
                        tracing::debug!(error = %err, "Tunnel local connection ended");
                    }
                });
            }
        });

        Ok(local_addr)
    }

    pub async fn handle_stream<S>(
        self: Arc<Self>,
        stream: S,
        target: String,
        remote_port: u16,
    ) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        if !self.tablet_connected.load(Ordering::SeqCst) {
            anyhow::bail!("no tablet connected for TCP tunnel");
        }
        let stream_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (open_tx, open_rx) = oneshot::channel();
        let (from_tablet_tx, mut from_tablet_rx) = mpsc::channel::<Vec<u8>>(64);

        {
            let mut map = self.streams.lock().await;
            map.insert(
                stream_id,
                StreamEntry {
                    open_tx: Some(open_tx),
                    from_tablet_tx,
                },
            );
        }

        let _ = self.ws_tx.send(ServerToTabletMsg::TcpOpen {
            stream_id,
            target,
            port: remote_port,
        });

        // Wait for tablet to resolve target (mDNS / cached IP) and connect
        match tokio::time::timeout(OPEN_TIMEOUT, open_rx).await {
            Ok(Ok(Ok(_ip))) => {}
            Ok(Ok(Err(reason))) => {
                self.streams.lock().await.remove(&stream_id);
                anyhow::bail!("tablet tcp_open failed: {reason}");
            }
            _ => {
                self.streams.lock().await.remove(&stream_id);
                let _ = self.ws_tx.send(ServerToTabletMsg::TcpClose { stream_id });
                anyhow::bail!("tablet tcp_open timed out");
            }
        }

        let (mut rd, mut wr) = tokio::io::split(stream);
        let ws_tx = self.ws_tx.clone();

        let to_tablet = tokio::spawn(async move {
            let mut buf = vec![0u8; MAX_CHUNK_BYTES];
            loop {
                match rd.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let _ = ws_tx.send(ServerToTabletMsg::TcpData {
                            stream_id,
                            data_b64: B64.encode(&buf[..n]),
                        });
                    }
                }
            }
        });

        let from_tablet = tokio::spawn(async move {
            while let Some(chunk) = from_tablet_rx.recv().await {
                if wr.write_all(&chunk).await.is_err() {
                    break;
                }
            }
            let _ = wr.shutdown().await;
        });

        tokio::select! {
            _ = to_tablet => {}
            _ = from_tablet => {}
        }

        self.streams.lock().await.remove(&stream_id);
        let _ = self.ws_tx.send(ServerToTabletMsg::TcpClose { stream_id });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn bridge_tunnels_bytes_bidirectionally_and_cleans_up_on_close() {
        let (ws_tx, mut ws_rx) = broadcast::channel::<ServerToTabletMsg>(64);
        let hub = TunnelHub::new(ws_tx);
        hub.set_tablet_connected(true);

        // Simulate tablet :ops side echoing received bytes back over the WS tunnel
        let hub_tablet = Arc::clone(&hub);
        let tablet_task = tokio::spawn(async move {
            while let Ok(msg) = ws_rx.recv().await {
                match msg {
                    ServerToTabletMsg::TcpOpen { stream_id, target, port } => {
                        assert_eq!(target, "altibox");
                        assert_eq!(port, 5555);
                        hub_tablet
                            .on_tablet_opened(stream_id, Some("192.168.10.201".to_string()))
                            .await;
                    }
                    ServerToTabletMsg::TcpData { stream_id, data_b64 } => {
                        let raw = B64.decode(data_b64).unwrap();
                        let mut reply = b"ECHO:".to_vec();
                        reply.extend_from_slice(&raw);
                        hub_tablet.on_tablet_data(stream_id, &B64.encode(&reply)).await;
                    }
                    ServerToTabletMsg::TcpClose { stream_id } => {
                        hub_tablet.on_tablet_close(stream_id, None).await;
                        break;
                    }
                    _ => {}
                }
            }
        });

        let (mut client, server_side) = tokio::io::duplex(4096);
        let hub_srv = Arc::clone(&hub);
        let bridge_task = tokio::spawn(async move {
            hub_srv.handle_stream(server_side, "altibox".to_string(), 5555).await
        });

        client.write_all(b"CNXN_ADB_HELLO").await.unwrap();
        let mut buf = [0u8; 64];
        let n = client.read(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"ECHO:CNXN_ADB_HELLO");
        assert_eq!(hub.last_resolved_ip().await.as_deref(), Some("192.168.10.201"));

        drop(client);
        tokio::time::timeout(Duration::from_secs(2), tablet_task)
            .await
            .expect("tablet task received TcpClose cleanly")
            .unwrap();
        bridge_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn disconnects_cleanly_when_no_tablet_is_connected() {
        let (ws_tx, _) = broadcast::channel::<ServerToTabletMsg>(16);
        let hub = TunnelHub::new(ws_tx);
        let (_client, server_side) = tokio::io::duplex(1024);
        let err = hub
            .handle_stream(server_side, "altibox".to_string(), 5555)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no tablet connected"));
    }
}
