//! Windows native screen capture backends:
//! 1. DXGI Desktop Duplication (`IDXGIOutputDuplication`) — GPU-accelerated with native dirty rects.
//! 2. Persistent zero-allocation GDI `BitBlt` fallback (handles hybrid/Optimus GPUs, RDP, UAC).

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustcast_protocol::MonitorInfo;
use windows::core::Interface;
use windows::Win32::Foundation::{BOOL, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors,
    EnumDisplaySettingsW, GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DEVMODEW, DIB_RGB_COLORS, ENUM_CURRENT_SETTINGS, HBITMAP, HDC,
    HGDIOBJ, HMONITOR, MONITORINFOEXW, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, ICONINFO,
};

use crate::{
    monotonic_now_us, CaptureConfig, CaptureError, CaptureOutcome, CapturedFrame, DirtyRect,
    DirtyRegionDetector, PixelFormat, ScreenCapturer,
};

/// Enumerate all connected Windows displays via `EnumDisplayMonitors`.
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let mut monitors: Vec<MonitorInfo> = Vec::new();
    unsafe extern "system" fn callback(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let list = &mut *(lparam.0 as *mut Vec<MonitorInfo>);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmonitor, &mut info.monitorInfo as *mut _).as_bool() {
            let r = info.monitorInfo.rcMonitor;
            let name_len = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let name = String::from_utf16_lossy(&info.szDevice[..name_len]);

            let mut dm = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let refresh_hz = if EnumDisplaySettingsW(
                windows::core::PCWSTR(info.szDevice.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut dm,
            )
            .as_bool()
            {
                dm.dmDisplayFrequency.max(30)
            } else {
                60
            };

            let id = list.len() as u32;
            list.push(MonitorInfo {
                id,
                name: if name.is_empty() {
                    format!("Display {}", id + 1)
                } else {
                    name
                },
                width: (r.right - r.left).max(1) as u32,
                height: (r.bottom - r.top).max(1) as u32,
                refresh_hz,
                origin_x: r.left,
                origin_y: r.top,
                is_primary: (info.monitorInfo.dwFlags & 1) != 0,
            });
        }
        BOOL(1)
    }

    unsafe {
        let ptr = &mut monitors as *mut Vec<MonitorInfo> as isize;
        let _ = EnumDisplayMonitors(HDC::default(), None, Some(callback), LPARAM(ptr));
    }
    monitors
}

/// Hardware-accelerated Windows DXGI Desktop Duplication capturer.
pub struct DxgiCapturer {
    config: CaptureConfig,
    monitor: MonitorInfo,
    #[allow(dead_code)]
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    last_emit: Instant,
    last_frame: Option<Arc<Vec<u8>>>,
    dirty_detector: DirtyRegionDetector,
}

// SAFETY: DXGI/D3D11 device & immediate context are owned exclusively by this capturer instance
// and never accessed concurrently across threads (protected by &mut self).
unsafe impl Send for DxgiCapturer {}

impl DxgiCapturer {
    pub fn new(config: CaptureConfig) -> Result<Self, CaptureError> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()
                .map_err(|e| CaptureError::BackendUnavailable(format!("CreateDXGIFactory1: {e}")))?;

            let mut current_output_idx = 0u32;
            let mut adapter_idx = 0u32;
            let mut chosen: Option<(IDXGIAdapter1, IDXGIOutput1, MonitorInfo)> = None;

            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                adapter_idx += 1;
                let mut out_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(out_idx) {
                    out_idx += 1;
                    let desc = output.GetDesc().map_err(|e| {
                        CaptureError::BackendUnavailable(format!("IDXGIOutput::GetDesc: {e}"))
                    })?;
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let r = desc.DesktopCoordinates;
                    let w = (r.right - r.left).max(1) as u32;
                    let h = (r.bottom - r.top).max(1) as u32;
                    let name_len = desc
                        .DeviceName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(desc.DeviceName.len());
                    let name = String::from_utf16_lossy(&desc.DeviceName[..name_len]);

                    if current_output_idx == config.monitor_id {
                        let output1: IDXGIOutput1 = output.cast().map_err(|e| {
                            CaptureError::BackendUnavailable(format!("IDXGIOutput1 cast: {e}"))
                        })?;
                        let mon = MonitorInfo {
                            id: current_output_idx,
                            name,
                            width: w,
                            height: h,
                            refresh_hz: 60,
                            origin_x: r.left,
                            origin_y: r.top,
                            is_primary: r.left == 0 && r.top == 0,
                        };
                        chosen = Some((adapter, output1, mon));
                        break;
                    }
                    current_output_idx += 1;
                }
                if chosen.is_some() {
                    break;
                }
            }

            let (adapter, output1, monitor) =
                chosen.ok_or(CaptureError::MonitorNotFound(config.monitor_id))?;

            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;

            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| CaptureError::BackendUnavailable(format!("D3D11CreateDevice: {e}")))?;

            let device = device.ok_or_else(|| {
                CaptureError::BackendUnavailable("D3D11CreateDevice returned null device".into())
            })?;
            let context = context.ok_or_else(|| {
                CaptureError::BackendUnavailable("D3D11CreateDevice returned null context".into())
            })?;

            let duplication = output1.DuplicateOutput(&device).map_err(|e| {
                CaptureError::BackendUnavailable(format!("DuplicateOutput: {e}"))
            })?;

            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: monitor.width,
                Height: monitor.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };

            let mut staging: Option<ID3D11Texture2D> = None;
            device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .map_err(|e| CaptureError::BackendUnavailable(format!("CreateTexture2D: {e}")))?;
            let staging = staging.unwrap();

            Ok(Self {
                config,
                monitor,
                device,
                context,
                duplication,
                staging,
                last_emit: Instant::now() - Duration::from_secs(10),
                last_frame: None,
                dirty_detector: DirtyRegionDetector::new(64),
            })
        }
    }
}

impl ScreenCapturer for DxgiCapturer {
    fn backend_name(&self) -> &'static str {
        "Windows DXGI Desktop Duplication"
    }

    fn monitor_info(&self) -> MonitorInfo {
        self.monitor.clone()
    }

    fn capture_next(&mut self, timeout: Duration) -> Result<CaptureOutcome, CaptureError> {
        let start = Instant::now();
        let timeout_ms = timeout.as_millis().min(1000) as u32;

        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            let acquire_res =
                self.duplication
                    .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource);

            if let Err(err) = acquire_res {
                if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    let elapsed = start.elapsed();
                    // On a completely static desktop, emit a periodic keepalive frame (or grab an
                    // initial GDI snapshot if DXGI hasn't delivered frame #1 yet) so viewers never
                    // stall on a black screen.
                    let needs_refresh = self.last_frame.is_none()
                        || !self.config.skip_unchanged
                        || self.last_emit.elapsed() >= self.config.max_unchanged_interval;
                    if needs_refresh {
                        if self.last_frame.is_none() {
                            if let Ok(mut gdi) = GdiCapturer::new(CaptureConfig {
                                monitor_id: self.monitor.id,
                                skip_unchanged: false,
                                ..self.config.clone()
                            }) {
                                if let Ok(CaptureOutcome::Frame(f)) = gdi.capture_next(timeout) {
                                    self.last_frame = Some(f.data.clone());
                                    self.last_emit = Instant::now();
                                    return Ok(CaptureOutcome::Frame(f));
                                }
                            }
                        }
                        if let Some(ref cached) = self.last_frame {
                            self.last_emit = Instant::now();
                            return Ok(CaptureOutcome::Frame(CapturedFrame {
                                monitor_id: self.monitor.id,
                                width: self.monitor.width,
                                height: self.monitor.height,
                                stride: (self.monitor.width * 4) as usize,
                                format: PixelFormat::Bgra8,
                                data: cached.clone(),
                                dirty_rects: Vec::new(),
                                dirty_ratio: 0.0,
                                capture_timestamp_us: monotonic_now_us(),
                                capture_duration: elapsed,
                                backend_name: self.backend_name(),
                            }));
                        }
                    }
                    return Ok(CaptureOutcome::Unchanged {
                        capture_duration: elapsed,
                    });
                }
                if err.code() == DXGI_ERROR_ACCESS_LOST {
                    return Err(CaptureError::GeometryChanged {
                        width: self.monitor.width,
                        height: self.monitor.height,
                    });
                }
                return Err(CaptureError::CaptureFailed(format!("AcquireNextFrame: {err}")));
            }

            // Collect hardware-reported dirty rects from DXGI Desktop Duplication metadata.
            let mut hw_dirty_rects = Vec::new();
            if frame_info.TotalMetadataBufferSize > 0 {
                let mut rect_buf = vec![RECT::default(); 64];
                let mut req_size = 0u32;
                let buf_bytes = (rect_buf.len() * size_of::<RECT>()) as u32;
                if self
                    .duplication
                    .GetFrameDirtyRects(buf_bytes, rect_buf.as_mut_ptr(), &mut req_size)
                    .is_ok()
                {
                    let count = (req_size as usize) / size_of::<RECT>();
                    for r in &rect_buf[..count.min(rect_buf.len())] {
                        hw_dirty_rects.push(DirtyRect {
                            x: r.left.max(0) as u32,
                            y: r.top.max(0) as u32,
                            width: (r.right - r.left).max(0) as u32,
                            height: (r.bottom - r.top).max(0) as u32,
                        });
                    }
                }
            }

            let tex: ID3D11Texture2D = resource
                .ok_or_else(|| CaptureError::CaptureFailed("Missing DXGI resource".into()))?
                .cast()
                .map_err(|e| CaptureError::CaptureFailed(format!("Texture2D cast: {e}")))?;

            self.context.CopyResource(&self.staging, &tex);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            let map_res = self
                .context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped));
            if let Err(e) = map_res {
                let _ = self.duplication.ReleaseFrame();
                return Err(CaptureError::CaptureFailed(format!("Map staging: {e}")));
            }

            let w = self.monitor.width as usize;
            let h = self.monitor.height as usize;
            let row_bytes = w * 4;
            let mut pixels = vec![0u8; row_bytes * h];
            let src_ptr = mapped.pData as *const u8;
            let src_pitch = mapped.RowPitch as usize;

            if src_pitch == row_bytes {
                std::ptr::copy_nonoverlapping(src_ptr, pixels.as_mut_ptr(), pixels.len());
            } else {
                for y in 0..h {
                    std::ptr::copy_nonoverlapping(
                        src_ptr.add(y * src_pitch),
                        pixels.as_mut_ptr().add(y * row_bytes),
                        row_bytes,
                    );
                }
            }

            self.context.Unmap(&self.staging, 0);
            let _ = self.duplication.ReleaseFrame();

            // Composite the live Windows OS hardware cursor (arrow, I-beam, hand, resize, etc.)
            // directly onto the captured BGRA frame so the remote viewer always sees exact cursor shapes.
            composite_os_cursor_bgra(
                &mut pixels,
                self.monitor.width,
                self.monitor.height,
                self.monitor.origin_x,
                self.monitor.origin_y,
            );

            // Verify actual visual delta if hardware metadata was empty or skip_unchanged is enabled.
            let analysis = self
                .dirty_detector
                .detect(self.monitor.width, self.monitor.height, row_bytes, &pixels);
            let elapsed = start.elapsed();

            if self.config.skip_unchanged
                && !analysis.has_changes
                && hw_dirty_rects.is_empty()
                && self.last_emit.elapsed() < self.config.max_unchanged_interval
            {
                return Ok(CaptureOutcome::Unchanged {
                    capture_duration: elapsed,
                });
            }

            self.last_emit = Instant::now();
            let shared_pixels = Arc::new(pixels);
            self.last_frame = Some(shared_pixels.clone());
            let dirty_rects = if !hw_dirty_rects.is_empty() {
                hw_dirty_rects
            } else {
                analysis.dirty_rects
            };

            Ok(CaptureOutcome::Frame(CapturedFrame {
                monitor_id: self.monitor.id,
                width: self.monitor.width,
                height: self.monitor.height,
                stride: row_bytes,
                format: PixelFormat::Bgra8,
                data: shared_pixels,
                dirty_rects,
                dirty_ratio: analysis.dirty_ratio.max(0.01),
                capture_timestamp_us: monotonic_now_us(),
                capture_duration: elapsed,
                backend_name: self.backend_name(),
            }))
        }
    }
}

/// Persistent zero-allocation GDI `BitBlt` fallback capturer.
/// Pre-allocates the compatible DC & top-down 32-bit DIBSection once for ultra-low overhead.
pub struct GdiCapturer {
    config: CaptureConfig,
    monitor: MonitorInfo,
    screen_dc: HDC,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits_ptr: *mut c_void,
    dirty_detector: DirtyRegionDetector,
    last_emit: Instant,
}

unsafe impl Send for GdiCapturer {}

impl GdiCapturer {
    pub fn new(config: CaptureConfig) -> Result<Self, CaptureError> {
        let monitors = enumerate_monitors();
        let monitor = monitors
            .into_iter()
            .find(|m| m.id == config.monitor_id)
            .ok_or(CaptureError::MonitorNotFound(config.monitor_id))?;

        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err(CaptureError::BackendUnavailable("GetDC failed".into()));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
                return Err(CaptureError::BackendUnavailable(
                    "CreateCompatibleDC failed".into(),
                ));
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: monitor.width as i32,
                    biHeight: -(monitor.height as i32), // Top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
                .map_err(|e| {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(None, screen_dc);
                    CaptureError::BackendUnavailable(format!("CreateDIBSection: {e}"))
                })?;

            let old_obj = SelectObject(mem_dc, bitmap);

            Ok(Self {
                config,
                monitor,
                screen_dc,
                mem_dc,
                bitmap,
                old_obj,
                bits_ptr,
                dirty_detector: DirtyRegionDetector::new(64),
                last_emit: Instant::now() - Duration::from_secs(10),
            })
        }
    }
}

impl Drop for GdiCapturer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
            ReleaseDC(None, self.screen_dc);
        }
    }
}

impl ScreenCapturer for GdiCapturer {
    fn backend_name(&self) -> &'static str {
        "Windows GDI BitBlt (Persistent DIB)"
    }

    fn monitor_info(&self) -> MonitorInfo {
        self.monitor.clone()
    }

    fn capture_next(&mut self, _timeout: Duration) -> Result<CaptureOutcome, CaptureError> {
        let start = Instant::now();
        unsafe {
            BitBlt(
                self.mem_dc,
                0,
                0,
                self.monitor.width as i32,
                self.monitor.height as i32,
                self.screen_dc,
                self.monitor.origin_x,
                self.monitor.origin_y,
                SRCCOPY,
            )
            .map_err(|e| CaptureError::CaptureFailed(format!("BitBlt: {e}")))?;

            let stride = (self.monitor.width * 4) as usize;
            let total_bytes = stride * self.monitor.height as usize;
            let slice = std::slice::from_raw_parts(self.bits_ptr as *const u8, total_bytes);
            let mut pixels = slice.to_vec();
            composite_os_cursor_bgra(
                &mut pixels,
                self.monitor.width,
                self.monitor.height,
                self.monitor.origin_x,
                self.monitor.origin_y,
            );

            let analysis = self
                .dirty_detector
                .detect(self.monitor.width, self.monitor.height, stride, &pixels);
            let elapsed = start.elapsed();

            if self.config.skip_unchanged
                && !analysis.has_changes
                && self.last_emit.elapsed() < self.config.max_unchanged_interval
            {
                return Ok(CaptureOutcome::Unchanged {
                    capture_duration: elapsed,
                });
            }

            self.last_emit = Instant::now();
            Ok(CaptureOutcome::Frame(CapturedFrame {
                monitor_id: self.monitor.id,
                width: self.monitor.width,
                height: self.monitor.height,
                stride,
                format: PixelFormat::Bgra8,
                data: Arc::new(pixels),
                dirty_rects: analysis.dirty_rects,
                dirty_ratio: analysis.dirty_ratio,
                capture_timestamp_us: monotonic_now_us(),
                capture_duration: elapsed,
                backend_name: self.backend_name(),
            }))
        }
    }
}

/// Composite the real Windows OS hardware cursor (arrow, text I-beam, resize, hand pointer)
/// onto a captured BGRA32 frame buffer using `GetCursorInfo` + `DrawIconEx`.
unsafe fn composite_os_cursor_bgra(
    bgra: &mut [u8],
    frame_w: u32,
    frame_h: u32,
    origin_x: i32,
    origin_y: i32,
) {
    let mut ci = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    if GetCursorInfo(&mut ci).is_err() || (ci.flags.0 & CURSOR_SHOWING.0) == 0 {
        return;
    }

    let mut hot_x = 0i32;
    let mut hot_y = 0i32;
    let mut icon_info = ICONINFO::default();
    if GetIconInfo(ci.hCursor, &mut icon_info).is_ok() {
        hot_x = icon_info.xHotspot as i32;
        hot_y = icon_info.yHotspot as i32;
        if !icon_info.hbmMask.is_invalid() {
            let _ = DeleteObject(icon_info.hbmMask);
        }
        if !icon_info.hbmColor.is_invalid() {
            let _ = DeleteObject(icon_info.hbmColor);
        }
    }

    let cx = ci.ptScreenPos.x - origin_x - hot_x;
    let cy = ci.ptScreenPos.y - origin_y - hot_y;
    const CUR_SIZE: i32 = 32;
    if cx >= frame_w as i32 || cy >= frame_h as i32 || cx + CUR_SIZE <= 0 || cy + CUR_SIZE <= 0 {
        return;
    }

    let screen_dc = GetDC(None);
    if screen_dc.is_invalid() {
        return;
    }
    let mem_dc = CreateCompatibleDC(screen_dc);
    if mem_dc.is_invalid() {
        ReleaseDC(None, screen_dc);
        return;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: CUR_SIZE,
            biHeight: -CUR_SIZE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    if let Ok(bmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
        let old = SelectObject(mem_dc, bmp);
        let patch_bytes = (CUR_SIZE * CUR_SIZE * 4) as usize;
        let patch = std::slice::from_raw_parts_mut(bits as *mut u8, patch_bytes);

        // Copy background pixels from the captured frame into the 32x32 scratch DIB so
        // XOR/monochrome cursors (like the text I-beam!) blend accurately via DrawIconEx.
        for py in 0..CUR_SIZE {
            let fy = cy + py;
            if fy < 0 || fy >= frame_h as i32 {
                continue;
            }
            for px in 0..CUR_SIZE {
                let fx = cx + px;
                if fx < 0 || fx >= frame_w as i32 {
                    continue;
                }
                let src_off = ((fy as u32 * frame_w + fx as u32) * 4) as usize;
                let dst_off = ((py * CUR_SIZE + px) * 4) as usize;
                if src_off + 4 <= bgra.len() {
                    patch[dst_off..dst_off + 4].copy_from_slice(&bgra[src_off..src_off + 4]);
                }
            }
        }

        if DrawIconEx(
            mem_dc,
            0,
            0,
            ci.hCursor,
            CUR_SIZE,
            CUR_SIZE,
            0,
            None,
            DI_NORMAL,
        )
        .is_ok()
        {
            for py in 0..CUR_SIZE {
                let fy = cy + py;
                if fy < 0 || fy >= frame_h as i32 {
                    continue;
                }
                for px in 0..CUR_SIZE {
                    let fx = cx + px;
                    if fx < 0 || fx >= frame_w as i32 {
                        continue;
                    }
                    let src_off = ((py * CUR_SIZE + px) * 4) as usize;
                    let dst_off = ((fy as u32 * frame_w + fx as u32) * 4) as usize;
                    if dst_off + 4 <= bgra.len() {
                        bgra[dst_off] = patch[src_off];
                        bgra[dst_off + 1] = patch[src_off + 1];
                        bgra[dst_off + 2] = patch[src_off + 2];
                        bgra[dst_off + 3] = 255;
                    }
                }
            }
        }

        SelectObject(mem_dc, old);
        let _ = DeleteObject(bmp);
    }

    let _ = DeleteDC(mem_dc);
    ReleaseDC(None, screen_dc);
}
