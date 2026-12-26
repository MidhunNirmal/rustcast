//! Native OS keyboard and mouse injection.
//!
//! Input events are processed on a dedicated high-priority path and NEVER wait
//! behind video encoding/decoding queues.

use rustcast_protocol::{InputEvent, MonitorInfo, MouseButton};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum InputError {
    #[error("input injection unavailable on this platform: {0}")]
    Unavailable(String),
    #[error("OS input injection failed: {0}")]
    InjectionFailed(String),
}

pub trait InputInjector: Send + Sync {
    fn inject(&self, event: &InputEvent, active_monitor: &MonitorInfo) -> Result<(), InputError>;
}

/// Safe no-op / recording injector used in tests and view-only mode.
pub struct DryRunInjector;

impl InputInjector for DryRunInjector {
    fn inject(&self, _event: &InputEvent, _active_monitor: &MonitorInfo) -> Result<(), InputError> {
        Ok(())
    }
}

pub fn create_native_injector() -> Box<dyn InputInjector> {
    #[cfg(target_os = "windows")]
    {
        return Box::new(WindowsInputInjector);
    }
    #[cfg(not(target_os = "windows"))]
    {
        Box::new(DryRunInjector)
    }
}

#[cfg(target_os = "windows")]
pub struct WindowsInputInjector;

#[cfg(target_os = "windows")]
impl InputInjector for WindowsInputInjector {
    fn inject(&self, event: &InputEvent, active_monitor: &MonitorInfo) -> Result<(), InputError> {
        use std::mem::size_of;
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
            KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC,
            MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
            MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
            MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
            MOUSEEVENTF_XUP, MOUSEINPUT, VIRTUAL_KEY,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SetCursorPos, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
            SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        };

        let input = match *event {
            InputEvent::MouseMoveAbs { x_norm, y_norm } => {
                let x_norm = x_norm.clamp(0.0, 1.0);
                let y_norm = y_norm.clamp(0.0, 1.0);
                let px = active_monitor.origin_x as f64
                    + (x_norm as f64) * (active_monitor.width.saturating_sub(1)) as f64;
                let py = active_monitor.origin_y as f64
                    + (y_norm as f64) * (active_monitor.height.saturating_sub(1)) as f64;

                let (vx, vy, vw, vh) = unsafe {
                    // Also position OS cursor directly for crisp Win32/DPI consistency
                    let _ = SetCursorPos(px.round() as i32, py.round() as i32);
                    (
                        GetSystemMetrics(SM_XVIRTUALSCREEN) as f64,
                        GetSystemMetrics(SM_YVIRTUALSCREEN) as f64,
                        GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as f64,
                        GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as f64,
                    )
                };

                let abs_x = (((px - vx) * 65535.0) / (vw - 1.0).max(1.0)).round() as i32;
                let abs_y = (((py - vy) * 65535.0) / (vh - 1.0).max(1.0)).round() as i32;

                INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: abs_x.clamp(0, 65535),
                            dy: abs_y.clamp(0, 65535),
                            mouseData: 0,
                            dwFlags: MOUSEEVENTF_MOVE
                                | MOUSEEVENTF_ABSOLUTE
                                | MOUSEEVENTF_VIRTUALDESK,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                }
            }
            InputEvent::MouseMoveRel { dx, dy } => INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx,
                        dy,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            InputEvent::MouseButton { button, pressed } => {
                let (flags, data) = match (button, pressed) {
                    (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                    (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
                    (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                    (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
                    (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                    (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                    (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, 1),
                    (MouseButton::Back, false) => (MOUSEEVENTF_XUP, 1),
                    (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, 2),
                    (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, 2),
                };
                INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: 0,
                            dy: 0,
                            mouseData: data,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                }
            }
            InputEvent::MouseWheel { delta_x, delta_y } => {
                let (flags, data) = if delta_y != 0 {
                    (MOUSEEVENTF_WHEEL, (delta_y as i32) as u32)
                } else {
                    (MOUSEEVENTF_HWHEEL, (delta_x as i32) as u32)
                };
                INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: 0,
                            dy: 0,
                            mouseData: data,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                }
            }
            InputEvent::Key {
                key_code,
                scan_code,
                pressed,
            } => {
                let mut flags = Default::default();
                let resolved_scan = if scan_code != 0 {
                    scan_code as u16
                } else if key_code != 0 {
                    unsafe { MapVirtualKeyW(key_code, MAPVK_VK_TO_VSC) as u16 }
                } else {
                    0
                };
                if scan_code != 0 && key_code == 0 {
                    flags |= KEYEVENTF_SCANCODE;
                }
                if is_extended_vk(key_code) {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                if !pressed {
                    flags |= KEYEVENTF_KEYUP;
                }
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(key_code as u16),
                            wScan: resolved_scan,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                }
            }
        };

        let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
        if sent != 1 {
            return Err(InputError::InjectionFailed(
                "SendInput returned 0 (may be blocked by UIPI/elevated window)".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn is_extended_vk(vk: u32) -> bool {
    matches!(
        vk,
        0x21..=0x28 // PgUp, PgDn, End, Home, Left, Up, Right, Down
        | 0x2C..=0x2E // PrintScreen, Insert, Delete
        | 0x5B..=0x5D // LWin, RWin, Apps
        | 0xA3 // RControl
        | 0xA5 // RMenu (Right Alt)
        | 0x6F // Numpad Divide
    )
}
