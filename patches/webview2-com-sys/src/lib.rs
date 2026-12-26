#[allow(
    non_snake_case,
    non_upper_case_globals,
    non_camel_case_types,
    dead_code,
    clippy::all
)]
pub mod Microsoft {
    pub mod Web {
        pub mod WebView2 {
            pub mod Win32 {
                mod windows_core {
                    #[cfg(target_env = "msvc")]
                    macro_rules! link_webview2 {
                        ($library:literal $abi:literal fn $($function:tt)*) => (
                            #[link(name = "WebView2LoaderStatic", kind = "static")]
                            extern $abi {
                                pub fn $($function)*;
                            }
                        )
                    }

                    // On non-MSVC (e.g. x86_64-pc-windows-gnu), embed WebView2Loader.dll directly
                    // inside the executable and load it on demand via LoadLibraryW + GetProcAddress.
                    // This completely eliminates `WebView2Loader.dll not found` errors when moving or
                    // distributing the standalone `.exe`.
                    #[cfg(not(target_env = "msvc"))]
                    macro_rules! link_webview2 {
                        ($library:literal $abi:literal fn $name:ident ($($arg:ident : $ty:ty),* $(,)?) -> $ret:ty) => (
                            #[allow(non_snake_case)]
                            pub unsafe fn $name($($arg: $ty),*) -> $ret {
                                match $crate::embedded_loader::resolve(concat!(stringify!($name), "\0")) {
                                    Some(ptr) => {
                                        let func: unsafe extern $abi fn($($ty),*) -> $ret =
                                            core::mem::transmute(ptr);
                                        func($($arg),*)
                                    }
                                    None => windows_core::HRESULT(-2147024770i32),
                                }
                            }
                        )
                    }

                    pub(crate) use ::windows_core::*;
                    pub(crate) use link_webview2 as link;
                }

                include!("bindings.rs");
            }
        }
    }
}

#[cfg(not(target_env = "msvc"))]
pub(crate) mod embedded_loader {
    use std::ffi::OsStr;
    use std::fs;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    #[cfg(target_arch = "x86_64")]
    const EMBEDDED_DLL: &[u8] = include_bytes!("../x64/WebView2Loader.dll");
    #[cfg(target_arch = "x86")]
    const EMBEDDED_DLL: &[u8] = include_bytes!("../x86/WebView2Loader.dll");
    #[cfg(target_arch = "aarch64")]
    const EMBEDDED_DLL: &[u8] = include_bytes!("../arm64/WebView2Loader.dll");

    static MODULE_HANDLE: OnceLock<isize> = OnceLock::new();

    fn load_embedded_dll() -> Option<HMODULE> {
        let raw = *MODULE_HANDLE.get_or_init(|| {
            // 1. Prefer a WebView2Loader.dll sitting next to the executable if present.
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    let beside = dir.join("WebView2Loader.dll");
                    if beside.exists() {
                        if let Some(h) = try_load_path(&beside) {
                            return h.0 as isize;
                        }
                    }
                }
            }

            // 2. Otherwise extract the embedded DLL once into %LOCALAPPDATA%\RustCast\runtime\
            let base = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let runtime_dir = base.join("RustCast").join("runtime");
            let _ = fs::create_dir_all(&runtime_dir);
            let dll_path = runtime_dir.join("WebView2Loader-0.39.1.dll");

            let needs_write = match fs::metadata(&dll_path) {
                Ok(m) => m.len() as usize != EMBEDDED_DLL.len(),
                Err(_) => true,
            };
            if needs_write {
                let _ = fs::write(&dll_path, EMBEDDED_DLL);
            }

            try_load_path(&dll_path).map(|h| h.0 as isize).unwrap_or(0)
        });

        if raw == 0 {
            None
        } else {
            Some(HMODULE(raw as *mut core::ffi::c_void))
        }
    }

    fn try_load_path(path: &PathBuf) -> Option<HMODULE> {
        let wide: Vec<u16> = OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())).ok() }
    }

    pub unsafe fn resolve(symbol_nul_terminated: &'static str) -> Option<*const core::ffi::c_void> {
        let module = load_embedded_dll()?;
        let proc = GetProcAddress(module, PCSTR(symbol_nul_terminated.as_ptr()))?;
        Some(proc as *const core::ffi::c_void)
    }
}

pub mod declared_interfaces;
