//! Bidirectional clipboard synchronization with SHA-256 loop prevention.

use parking_lot::Mutex;
use rustcast_protocol::ControlMessage;
use sha2::{Digest, Sha256};

const MAX_CLIPBOARD_BYTES: usize = 2 * 1024 * 1024; // 2 MiB guard

pub struct ClipboardSyncManager {
    last_hash: Mutex<Option<[u8; 32]>>,
}

impl ClipboardSyncManager {
    pub fn new() -> Self {
        Self {
            last_hash: Mutex::new(None),
        }
    }

    /// Read local OS text clipboard; returns a `ClipboardSync` message only if content changed.
    pub fn poll_local_change(&self) -> Option<ControlMessage> {
        let text = read_os_clipboard_text()?;
        if text.len() > MAX_CLIPBOARD_BYTES {
            return None;
        }
        let hash: [u8; 32] = Sha256::digest(text.as_bytes()).into();
        let mut last = self.last_hash.lock();
        if *last == Some(hash) {
            return None;
        }
        *last = Some(hash);
        Some(ControlMessage::ClipboardSync {
            mime_type: "text/plain;charset=utf-8".into(),
            content: text.into_bytes(),
            sha256: hash,
        })
    }

    /// Apply a remote clipboard update while recording its hash to prevent echo loops.
    pub fn apply_remote(&self, content: &[u8], expected_sha256: [u8; 32]) -> bool {
        if content.len() > MAX_CLIPBOARD_BYTES {
            return false;
        }
        let actual: [u8; 32] = Sha256::digest(content).into();
        if actual != expected_sha256 {
            return false;
        }
        let Ok(text) = std::str::from_utf8(content) else {
            return false;
        };
        *self.last_hash.lock() = Some(actual);
        write_os_clipboard_text(text)
    }
}

impl Default for ClipboardSyncManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "windows")]
fn read_os_clipboard_text() -> Option<String> {
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let hglobal = windows::Win32::Foundation::HGLOBAL(handle.0);
            let ptr = GlobalLock(hglobal) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < MAX_CLIPBOARD_BYTES / 2 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let s = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hglobal);
            Some(s)
        })();
        let _ = CloseClipboard();
        result
    }
}

#[cfg(target_os = "windows")]
fn write_os_clipboard_text(text: &str) -> bool {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_UNICODETEXT: u32 = 13;

    let mut utf16: Vec<u16> = text.encode_utf16().collect();
    utf16.push(0);
    let bytes = utf16.len() * 2;

    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let ok = (|| {
            if EmptyClipboard().is_err() {
                return false;
            }
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
                return false;
            };
            let ptr = GlobalLock(hmem) as *mut u16;
            if ptr.is_null() {
                return false;
            }
            std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
            let _ = GlobalUnlock(hmem);
            SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)).is_ok()
        })();
        let _ = CloseClipboard();
        ok
    }
}

#[cfg(not(target_os = "windows"))]
fn read_os_clipboard_text() -> Option<String> {
    None
}

#[cfg(not(target_os = "windows"))]
fn write_os_clipboard_text(_text: &str) -> bool {
    false
}
