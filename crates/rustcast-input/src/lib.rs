//! Low-latency remote input injection, bidirectional clipboard sync,
//! authenticated chunked file transfer, and audio framing.

pub mod clipboard;
pub mod file_transfer;
pub mod injector;

pub use clipboard::ClipboardSyncManager;
pub use file_transfer::{FileTransferError, FileTransferManager, TransferProgress};
pub use injector::{InputError, InputInjector, create_native_injector};
