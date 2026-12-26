//! Authenticated chunked file transfer manager with SHA-256 verification and
//! strict path-traversal protection.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use rustcast_protocol::{FileChunk, FileOffer};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const FILE_CHUNK_SIZE: usize = 64 * 1024; // 64 KiB chunks

#[derive(Debug, Error)]
pub enum FileTransferError {
    #[error("unsafe filename rejected: {0}")]
    UnsafeFileName(String),
    #[error("unknown transfer id: {0}")]
    UnknownTransfer(u64),
    #[error("SHA-256 checksum mismatch (expected {expected}, actual {actual})")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub transfer_id: u64,
    pub file_name: String,
    pub bytes_transferred: u64,
    pub total_size: u64,
    pub completed: bool,
    pub verified: bool,
}

struct IncomingTransfer {
    file_name: String,
    dest_path: PathBuf,
    temp_path: PathBuf,
    file: File,
    total_size: u64,
    bytes_received: u64,
    expected_sha256: String,
}

pub struct FileTransferManager {
    download_dir: PathBuf,
    incoming: Mutex<HashMap<u64, IncomingTransfer>>,
}

impl FileTransferManager {
    pub fn new(download_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&download_dir);
        Self {
            download_dir,
            incoming: Mutex::new(HashMap::new()),
        }
    }

    /// Compute SHA-256 and construct a `FileOffer` for a local file to send.
    pub fn prepare_offer(transfer_id: u64, path: &Path) -> Result<FileOffer, FileTransferError> {
        let meta = fs::metadata(path)?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| FileTransferError::UnsafeFileName(path.display().to_string()))?
            .to_string();
        let sha256_hex = compute_file_sha256(path)?;
        Ok(FileOffer {
            transfer_id,
            file_name,
            total_size: meta.len(),
            sha256_hex,
        })
    }

    /// Read chunks from a local file for streaming over the encrypted control channel.
    pub fn read_chunks(transfer_id: u64, path: &Path) -> Result<Vec<FileChunk>, FileTransferError> {
        let mut f = File::open(path)?;
        let mut chunks = Vec::new();
        let mut offset = 0u64;
        let mut buf = vec![0u8; FILE_CHUNK_SIZE];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            chunks.push(FileChunk {
                transfer_id,
                offset,
                data: buf[..n].to_vec(),
            });
            offset += n as u64;
        }
        Ok(chunks)
    }

    /// Accept an incoming offer after sanitizing the filename against path traversal.
    pub fn accept_offer(&self, offer: &FileOffer) -> Result<PathBuf, FileTransferError> {
        let safe_name = sanitize_filename(&offer.file_name)?;
        fs::create_dir_all(&self.download_dir)?;
        let dest_path = self.download_dir.join(&safe_name);
        let temp_path = self
            .download_dir
            .join(format!(".{}.{}.part", safe_name, offer.transfer_id));
        let file = File::create(&temp_path)?;

        self.incoming.lock().insert(
            offer.transfer_id,
            IncomingTransfer {
                file_name: safe_name,
                dest_path: dest_path.clone(),
                temp_path,
                file,
                total_size: offer.total_size,
                bytes_received: 0,
                expected_sha256: offer.sha256_hex.clone(),
            },
        );
        Ok(dest_path)
    }

    /// Write a received file chunk and return updated progress.
    pub fn write_chunk(&self, chunk: &FileChunk) -> Result<TransferProgress, FileTransferError> {
        let mut map = self.incoming.lock();
        let entry = map
            .get_mut(&chunk.transfer_id)
            .ok_or(FileTransferError::UnknownTransfer(chunk.transfer_id))?;
        entry.file.seek(SeekFrom::Start(chunk.offset))?;
        entry.file.write_all(&chunk.data)?;
        entry.bytes_received += chunk.data.len() as u64;
        Ok(TransferProgress {
            transfer_id: chunk.transfer_id,
            file_name: entry.file_name.clone(),
            bytes_transferred: entry.bytes_received,
            total_size: entry.total_size,
            completed: false,
            verified: false,
        })
    }

    /// Finalize an incoming transfer, verify SHA-256, and atomically move into place.
    pub fn finalize(&self, transfer_id: u64) -> Result<TransferProgress, FileTransferError> {
        let mut entry = self
            .incoming
            .lock()
            .remove(&transfer_id)
            .ok_or(FileTransferError::UnknownTransfer(transfer_id))?;
        entry.file.flush()?;
        drop(entry.file);

        let actual = compute_file_sha256(&entry.temp_path)?;
        if actual != entry.expected_sha256 {
            let _ = fs::remove_file(&entry.temp_path);
            return Err(FileTransferError::ChecksumMismatch {
                expected: entry.expected_sha256,
                actual,
            });
        }

        if entry.dest_path.exists() {
            let _ = fs::remove_file(&entry.dest_path);
        }
        fs::rename(&entry.temp_path, &entry.dest_path)?;

        Ok(TransferProgress {
            transfer_id,
            file_name: entry.file_name,
            bytes_transferred: entry.bytes_received,
            total_size: entry.total_size,
            completed: true,
            verified: true,
        })
    }
}

pub fn sanitize_filename(name: &str) -> Result<String, FileTransferError> {
    if name.is_empty()
        || name.contains("..")
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains(':')
    {
        return Err(FileTransferError::UnsafeFileName(name.into()));
    }
    Ok(name.to_string())
}

pub fn compute_file_sha256(path: &Path) -> Result<String, FileTransferError> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_and_verifies_sha256_transfer() {
        assert!(sanitize_filename("../evil.exe").is_err());
        assert!(sanitize_filename("C:\\Windows\\cmd.exe").is_err());
        assert_eq!(sanitize_filename("report.pdf").unwrap(), "report.pdf");

        let tmp = std::env::temp_dir().join("rustcast_ft_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("sample.bin");
        let payload = vec![0x5Au8; 140_000];
        fs::write(&src, &payload).unwrap();

        let dl_dir = tmp.join("downloads");
        let mgr = FileTransferManager::new(dl_dir.clone());
        let offer = FileTransferManager::prepare_offer(42, &src).unwrap();
        mgr.accept_offer(&offer).unwrap();
        for chunk in FileTransferManager::read_chunks(42, &src).unwrap() {
            mgr.write_chunk(&chunk).unwrap();
        }
        let prog = mgr.finalize(42).unwrap();
        assert!(prog.completed && prog.verified);
        assert_eq!(fs::read(dl_dir.join("sample.bin")).unwrap(), payload);
        let _ = fs::remove_dir_all(&tmp);
    }
}
