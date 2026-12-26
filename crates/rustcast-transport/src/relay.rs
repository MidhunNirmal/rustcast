//! Authenticated internet relay tunnel client for `rustcast-server`.
//!
//! When two peers are behind strict symmetric NAT or firewalls that block direct UDP/QUIC,
//! both peers open a shared relay session token on `rustcast-server` and exchange
//! end-to-end encrypted (`ChaCha20-Poly1305`) frames through the relay without ever
//! exposing plaintext to the relay server.

use std::time::Duration;

use rustcast_protocol::{
    decode_signaling_payload, encode_signaling, SignalingMessage, MAX_CONTROL_MESSAGE_BYTES,
};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::tcp_fallback::{read_length_prefixed, write_length_prefixed};
use crate::TransportError;

pub struct RelayTunnel {
    session_token: String,
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
}

impl RelayTunnel {
    /// Connect to `rustcast-server` and join/open an authenticated relay room for `session_token`.
    pub async fn connect(
        relay_server_addr: &str,
        session_token: String,
        from_device_id: String,
        to_device_id: String,
    ) -> Result<(Self, bool), TransportError> {
        let stream = timeout(Duration::from_secs(5), TcpStream::connect(relay_server_addr))
            .await
            .map_err(|_| TransportError::Timeout)??;
        let _ = stream.set_nodelay(true);
        let (mut reader, mut writer) = stream.into_split();

        let open = SignalingMessage::RelayOpen {
            session_token: session_token.clone(),
            from_device_id,
            to_device_id,
        };
        let encoded = encode_signaling(&open)?;
        write_length_prefixed(&mut writer, &encoded[4..]).await?;

        let raw = timeout(
            Duration::from_secs(5),
            read_length_prefixed(&mut reader, MAX_CONTROL_MESSAGE_BYTES),
        )
        .await
        .map_err(|_| TransportError::Timeout)??;

        let peer_connected = match decode_signaling_payload(&raw)? {
            SignalingMessage::RelayReady { peer_connected, .. } => peer_connected,
            SignalingMessage::Error { message } => return Err(TransportError::StunFailed(message)),
            _ => return Err(TransportError::Closed),
        };

        Ok((
            Self {
                session_token,
                reader,
                writer,
            },
            peer_connected,
        ))
    }

    pub fn session_token(&self) -> &str {
        &self.session_token
    }

    /// Forward an already end-to-end encrypted payload frame through the relay server.
    pub async fn send_frame(&mut self, encrypted_payload: Vec<u8>) -> Result<(), TransportError> {
        let msg = SignalingMessage::RelayFrame {
            session_token: self.session_token.clone(),
            payload: encrypted_payload,
        };
        let encoded = encode_signaling(&msg)?;
        write_length_prefixed(&mut self.writer, &encoded[4..]).await
    }

    /// Receive the next encrypted payload frame forwarded by the peer through the relay server.
    pub async fn recv_frame(&mut self) -> Result<Vec<u8>, TransportError> {
        loop {
            let raw = read_length_prefixed(&mut self.reader, MAX_CONTROL_MESSAGE_BYTES).await?;
            match decode_signaling_payload(&raw)? {
                SignalingMessage::RelayFrame { payload, .. } => return Ok(payload),
                SignalingMessage::RelayReady { .. } => continue,
                SignalingMessage::Error { message } => {
                    return Err(TransportError::StunFailed(message));
                }
                _ => continue,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn relay_tunnel_bridges_encrypted_frames_between_two_peers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        // Minimal mock relay broker matching rustcast-server's RelayOpen/RelayFrame protocol.
        tokio::spawn(async move {
            let (s1, _) = listener.accept().await.unwrap();
            let (mut r1, mut w1) = s1.into_split();
            // Reply RelayReady to peer_a immediately before waiting for peer_b to connect.
            let _ = read_length_prefixed(&mut r1, 65536).await.unwrap();
            let ready1 = encode_signaling(&SignalingMessage::RelayReady {
                session_token: "tok-1".into(),
                peer_connected: false,
            })
            .unwrap();
            write_length_prefixed(&mut w1, &ready1[4..]).await.unwrap();

            let (s2, _) = listener.accept().await.unwrap();
            let (mut r2, mut w2) = s2.into_split();
            let (tx1, mut rx1) = mpsc::channel::<Vec<u8>>(8);
            let (tx2, mut rx2) = mpsc::channel::<Vec<u8>>(8);

            let _ = read_length_prefixed(&mut r2, 65536).await.unwrap();
            let ready2 = encode_signaling(&SignalingMessage::RelayReady {
                session_token: "tok-1".into(),
                peer_connected: true,
            })
            .unwrap();
            write_length_prefixed(&mut w2, &ready2[4..]).await.unwrap();

            tokio::spawn(async move {
                while let Ok(p) = read_length_prefixed(&mut r1, 65536).await {
                    let _ = tx2.send(p).await;
                }
            });
            tokio::spawn(async move {
                while let Ok(p) = read_length_prefixed(&mut r2, 65536).await {
                    let _ = tx1.send(p).await;
                }
            });
            tokio::spawn(async move {
                while let Some(p) = rx1.recv().await {
                    let _ = write_length_prefixed(&mut w1, &p).await;
                }
            });
            tokio::spawn(async move {
                while let Some(p) = rx2.recv().await {
                    let _ = write_length_prefixed(&mut w2, &p).await;
                }
            });
        });

        let (mut peer_a, ready_a) =
            RelayTunnel::connect(&addr, "tok-1".into(), "111-111-111".into(), "222-222-222".into())
                .await
                .unwrap();
        assert!(!ready_a);

        let (mut peer_b, ready_b) =
            RelayTunnel::connect(&addr, "tok-1".into(), "222-222-222".into(), "111-111-111".into())
                .await
                .unwrap();
        assert!(ready_b);

        peer_a.send_frame(b"encrypted-video-packet".to_vec()).await.unwrap();
        let rx = peer_b.recv_frame().await.unwrap();
        assert_eq!(rx, b"encrypted-video-packet");
    }
}
