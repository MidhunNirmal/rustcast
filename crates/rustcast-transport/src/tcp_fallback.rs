//! Reliable TCP_NODELAY fallback framing helpers for control streams and firewall-restricted links.

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::TransportError;

/// Write a 4-byte length-prefixed binary frame.
pub async fn write_length_prefixed<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    payload: &[u8],
) -> Result<(), TransportError> {
    let len = (payload.len() as u32).to_be_bytes();
    writer.write_all(&len).await?;
    writer.write_all(payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a 4-byte length-prefixed binary frame with an upper size guard.
pub async fn read_length_prefixed<R: AsyncReadExt + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Vec<u8>, TransportError> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max_bytes {
        return Err(TransportError::Protocol(
            rustcast_protocol::ProtocolError::PayloadTooLarge(len),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}
