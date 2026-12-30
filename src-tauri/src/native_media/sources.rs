//! Monitor and window discovery with scoped WGC/D3D11 thumbnail capture.
//!
//! All D3D11 and WGC handles created for thumbnail previews are strictly scoped
//! to a single `list_capture_sources()` call, immediately torn down on return
//! (calling `IDXGIDevice3::Trim()`), and abort early if
//! `release_preview_resources()` is invoked when the picker modal closes.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const THUMB_MAX_WIDTH: u32 = 320;
const THUMB_MAX_HEIGHT: u32 = 180;
const MIN_WINDOW_WIDTH: i32 = 80;
const MIN_WINDOW_HEIGHT: i32 = 60;

static PREVIEW_GENERATION: AtomicU64 = AtomicU64::new(1);
static PREVIEW_CANCELLED: AtomicBool = AtomicBool::new(false);

/// Known Windows shell, overlay, IME, and cloaked host window classes that
/// should never appear in the screen share picker.
const EXCLUDED_WINDOW_CLASSES: &[&str] = &[
    "progman",
    "workerw",
    "shell_traywnd",
    "shell_secondarytraywnd",
    "windows.ui.core.corewindow",
    "dv2controlhost",
    "sysshadow",
    "ime",
    "msctfime ui",
    "edgeuiinputtopwndclass",
    "notifyiconoverflowwindow",
    "tasklistthumbnailwnd",
    "dummydwmlistenerwindow",
    "multitaskingviewframe",
    "foregroundstaging",
    "xaml_windowedpopupclass",
    "applicationmanager_desktopshellwindow",
    "windows.internal.shell.tabproxywindow",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureSourceKind {
    Monitor,
    Window,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeCaptureSource {
    pub id: String,
    pub kind: CaptureSourceKind,
    pub title: String,
    pub process_name: Option<String>,
    pub pid: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
    pub is_minimized: bool,
    pub is_elevated: bool,
    pub thumbnail_data_url: Option<String>,
}

/// Return true if a process image name belongs to the UWP `ApplicationFrameHost.exe` wrapper.
pub(crate) fn is_uwp_frame_host_name(name: Option<&str>) -> bool {
    name.map(|n| n.trim().eq_ignore_ascii_case("applicationframehost.exe"))
        .unwrap_or(false)
}

/// Return true if the target HWND belongs to a higher-privilege (UAC/Admin)
/// process than the current Velavox process.
#[cfg(windows)]
pub fn is_hwnd_elevated(raw_hwnd: usize) -> bool {
    win_impl::is_hwnd_elevated_win(raw_hwnd)
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeCaptureSourceList {
    pub monitors: Vec<NativeCaptureSource>,
    pub windows: Vec<NativeCaptureSource>,
    pub wgc_supported: bool,
    pub process_loopback_supported: bool,
}

/// Pure metadata snapshot used to decide whether a top-level window should be
/// shown to the user (kept OS-independent for direct unit testing).
#[derive(Debug, Clone)]
pub struct WindowFilterCandidate<'a> {
    pub pid: u32,
    pub self_pid: u32,
    pub is_visible: bool,
    pub is_cloaked: bool,
    pub title: &'a str,
    pub class_name: &'a str,
    pub width: i32,
    pub height: i32,
    pub is_tool_window: bool,
    pub is_app_window: bool,
    pub has_owner: bool,
    pub is_layered_transparent: bool,
}

pub fn should_include_window(c: &WindowFilterCandidate<'_>) -> bool {
    if c.pid == 0 || c.pid == c.self_pid {
        return false;
    }
    if !c.is_visible || c.is_cloaked || c.is_layered_transparent {
        return false;
    }
    if c.title.trim().is_empty() {
        return false;
    }
    if c.width < MIN_WINDOW_WIDTH || c.height < MIN_WINDOW_HEIGHT {
        return false;
    }
    if (c.is_tool_window || c.has_owner) && !c.is_app_window {
        return false;
    }
    let class_lower = c.class_name.trim().to_ascii_lowercase();
    if EXCLUDED_WINDOW_CLASSES.iter().any(|&ex| class_lower == ex) {
        return false;
    }
    true
}

/// Downscale a BGRA8 pixel buffer preserving aspect ratio and encode it as a
/// compact `data:image/png;base64,...` URI (R/B swapped to RGB).
pub fn encode_bgra_thumbnail_png_data_url(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    row_pitch: usize,
    max_w: u32,
    max_h: u32,
) -> Option<String> {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return None;
    }
    let min_row_bytes = (src_w as usize).checked_mul(4)?;
    if row_pitch < min_row_bytes {
        return None;
    }
    let required = row_pitch
        .checked_mul(src_h.saturating_sub(1) as usize)?
        .checked_add(min_row_bytes)?;
    if bgra.len() < required {
        return None;
    }

    let scale_x = max_w as f64 / src_w as f64;
    let scale_y = max_h as f64 / src_h as f64;
    let scale = scale_x.min(scale_y).min(1.0);
    let dst_w = ((src_w as f64 * scale).round() as u32).max(1).min(max_w);
    let dst_h = ((src_h as f64 * scale).round() as u32).max(1).min(max_h);

    let mut rgb = Vec::with_capacity((dst_w as usize) * (dst_h as usize) * 3);
    for dy in 0..dst_h {
        let sy = (((dy as f64 + 0.5) * src_h as f64) / dst_h as f64)
            .floor()
            .clamp(0.0, (src_h - 1) as f64) as usize;
        let row_off = sy * row_pitch;
        for dx in 0..dst_w {
            let sx = (((dx as f64 + 0.5) * src_w as f64) / dst_w as f64)
                .floor()
                .clamp(0.0, (src_w - 1) as f64) as usize;
            let px = row_off + sx * 4;
            let b = bgra[px];
            let g = bgra[px + 1];
            let r = bgra[px + 2];
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        }
    }

    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, dst_w, dst_h);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&rgb).ok()?;
    }

    Some(format!("data:image/png;base64,{}", STANDARD.encode(png_bytes)))
}

/// Signal any in-flight thumbnail listing to abort immediately and drop all
/// temporary WGC/D3D11 resources.
pub fn release_preview_resources() {
    PREVIEW_CANCELLED.store(true, Ordering::SeqCst);
    PREVIEW_GENERATION.fetch_add(1, Ordering::SeqCst);
}

fn is_preview_aborted(my_gen: u64) -> bool {
    PREVIEW_CANCELLED.load(Ordering::SeqCst) || PREVIEW_GENERATION.load(Ordering::SeqCst) != my_gen
}

/// Enumerate real visible monitors and user/game windows, optionally capturing
/// one-shot live thumbnail previews. All GPU capture objects are released
/// before this function returns.
pub fn list_capture_sources(include_thumbnails: bool) -> NativeCaptureSourceList {
    list_capture_sources_filtered(include_thumbnails, None)
}

/// Enumerate capture sources optionally limiting thumbnail capture to a single
/// source kind (`"window"` or `"monitor"`) for two-phase progressive loading.
pub fn list_capture_sources_filtered(
    include_thumbnails: bool,
    only_kind: Option<CaptureSourceKind>,
) -> NativeCaptureSourceList {
    let share_busy = crate::native_media::publisher::is_native_share_busy_fast();
    let is_phase2_thumb = include_thumbnails && only_kind.is_some();
    let already_cancelled = PREVIEW_CANCELLED.load(Ordering::SeqCst);

    let (my_gen, effective_thumbnails) = if share_busy {
        // Never open WGC thumbnail sessions while a native share is starting or active.
        (PREVIEW_GENERATION.load(Ordering::SeqCst), false)
    } else if is_phase2_thumb && already_cancelled {
        // Late Phase 2 IPC after release_preview_resources(): preserve cancel flag and skip WGC.
        (PREVIEW_GENERATION.load(Ordering::SeqCst), false)
    } else if !include_thumbnails {
        // Phase 1 picker open/refresh: start a fresh preview generation.
        let g = PREVIEW_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
        PREVIEW_CANCELLED.store(false, Ordering::SeqCst);
        (g, false)
    } else {
        let g = PREVIEW_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
        if !is_phase2_thumb {
            PREVIEW_CANCELLED.store(false, Ordering::SeqCst);
        }
        let still_ok = !is_phase2_thumb || !PREVIEW_CANCELLED.load(Ordering::SeqCst);
        (g, still_ok)
    };

    #[cfg(windows)]
    {
        win_impl::list_capture_sources_win(effective_thumbnails, only_kind, my_gen)
    }

    #[cfg(not(windows))]
    {
        let _ = (effective_thumbnails, only_kind, my_gen);
        NativeCaptureSourceList {
            monitors: Vec::new(),
            windows: Vec::new(),
            wgc_supported: false,
            process_loopback_supported: false,
        }
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::path::Path;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;
    use windows::core::{Interface, BOOL, PWSTR};
    use windows::Foundation::TypedEventHandler;
    use windows::Graphics::Capture::{
        Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, RECT, TRUE};
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIDevice3};
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
        BI_RGB, DIB_RGB_COLORS, EnumDisplayMonitors, HDC, HMONITOR, MONITORINFOEXW, SRCCOPY,
    };
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, EnumWindows, GetClassNameW, GetWindow, GetWindowLongW,
        GetWindowPlacement, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_EXSTYLE, GW_OWNER,
        WINDOWPLACEMENT, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    };

    const MONITORINFOF_PRIMARY_FLAG: u32 = 1;
    const PW_RENDERFULLCONTENT: u32 = 2;

    struct RawMonitor {
        hmonitor: HMONITOR,
        rect: RECT,
        is_primary: bool,
    }

    struct RawWindow {
        hwnd: HWND,
        title: String,
        process_name: Option<String>,
        pid: u32,
        width: u32,
        height: u32,
        is_minimized: bool,
        is_elevated: bool,
    }

    struct ScopedD3d11 {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        winrt_device: IDirect3DDevice,
    }

    impl ScopedD3d11 {
        fn new() -> Option<Self> {
            unsafe {
                let mut device: Option<ID3D11Device> = None;
                let mut context: Option<ID3D11DeviceContext> = None;
                let feature_levels = [D3D_FEATURE_LEVEL_11_0];
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .ok()?;
                let device = device?;
                let context = context?;
                let dxgi_device: IDXGIDevice = device.cast().ok()?;
                let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device).ok()?;
                let winrt_device: IDirect3DDevice = inspectable.cast().ok()?;
                Some(Self {
                    device,
                    context,
                    winrt_device,
                })
            }
        }

        fn capture_item_thumbnail(
            &self,
            item: &GraphicsCaptureItem,
            timeout_ms: u64,
        ) -> Option<String> {
            let size = item.Size().ok()?;
            if size.Width <= 0 || size.Height <= 0 {
                return None;
            }
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &self.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                1,
                size,
            )
            .ok()?;

            let arrived = Arc::new((Mutex::new(false), Condvar::new()));
            let arrived_cb = Arc::clone(&arrived);
            let token = pool
                .FrameArrived(&TypedEventHandler::<
                    Direct3D11CaptureFramePool,
                    windows::core::IInspectable,
                >::new(move |_, _| {
                    let (lock, cvar) = &*arrived_cb;
                    if let Ok(mut ready) = lock.lock() {
                        *ready = true;
                        cvar.notify_one();
                    }
                    Ok(())
                }))
                .ok();

            let session = pool.CreateCaptureSession(item).ok();
            let thumb = if let Some(ref sess) = session {
                let _ = sess.SetIsCursorCaptureEnabled(false);
                let _ = sess.SetIsBorderRequired(false);
                if sess.StartCapture().is_ok() {
                    let (lock, cvar) = &*arrived;
                    let got_frame = match lock.lock() {
                        Ok(guard) if *guard => true,
                        Ok(guard) => cvar
                            .wait_timeout(guard, Duration::from_millis(timeout_ms))
                            .map(|(g, _)| *g)
                            .unwrap_or(false),
                        Err(_) => false,
                    };
                    if got_frame {
                        pool.TryGetNextFrame()
                            .ok()
                            .and_then(|frame| self.read_frame_surface_thumbnail(&frame))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

            if let Some(tok) = token {
                let _ = pool.RemoveFrameArrived(tok);
            }
            if let Some(sess) = session {
                let _ = sess.Close();
            }
            let _ = pool.Close();
            thumb
        }

        fn read_frame_surface_thumbnail(
            &self,
            frame: &windows::Graphics::Capture::Direct3D11CaptureFrame,
        ) -> Option<String> {
            unsafe {
                let surface = frame.Surface().ok()?;
                let access: IDirect3DDxgiInterfaceAccess = surface.cast().ok()?;
                let tex: ID3D11Texture2D = access.GetInterface().ok()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                if desc.Width == 0 || desc.Height == 0 {
                    return None;
                }

                let mut staging_desc = desc;
                staging_desc.Usage = D3D11_USAGE_STAGING;
                staging_desc.BindFlags = 0;
                staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                staging_desc.MiscFlags = 0;
                staging_desc.MipLevels = 1;
                staging_desc.ArraySize = 1;
                staging_desc.SampleDesc.Count = 1;
                staging_desc.SampleDesc.Quality = 0;

                let mut staging: Option<ID3D11Texture2D> = None;
                self.device
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                    .ok()?;
                let staging = staging?;
                self.context.CopyResource(&staging, &tex);

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .ok()?;
                let res = if !mapped.pData.is_null() && mapped.RowPitch > 0 {
                    let total_bytes = (mapped.RowPitch as usize).saturating_mul(desc.Height as usize);
                    let slice = std::slice::from_raw_parts(mapped.pData as *const u8, total_bytes);
                    encode_bgra_thumbnail_png_data_url(
                        slice,
                        desc.Width,
                        desc.Height,
                        mapped.RowPitch as usize,
                        THUMB_MAX_WIDTH,
                        THUMB_MAX_HEIGHT,
                    )
                } else {
                    None
                };
                self.context.Unmap(&staging, 0);
                res
            }
        }
    }

    impl Drop for ScopedD3d11 {
        fn drop(&mut self) {
            unsafe {
                self.context.ClearState();
                self.context.Flush();
                let _ = self.winrt_device.Close();
                if let Ok(dxgi3) = self.device.cast::<IDXGIDevice3>() {
                    dxgi3.Trim();
                }
            }
        }
    }

    pub fn list_capture_sources_win(
        include_thumbnails: bool,
        only_kind: Option<CaptureSourceKind>,
        my_gen: u64,
    ) -> NativeCaptureSourceList {
        let caps_build = crate::native_media::query_windows_build_number_pub();
        let wgc_supported =
            GraphicsCaptureSession::IsSupported().unwrap_or(false);
        let process_loopback_supported =
            caps_build >= crate::native_media::MIN_PROCESS_LOOPBACK_BUILD;

        let want_monitors = only_kind.is_none() || only_kind == Some(CaptureSourceKind::Monitor);
        let want_windows = only_kind.is_none() || only_kind == Some(CaptureSourceKind::Window);

        let mut raw_monitors = if want_monitors {
            enumerate_monitors()
        } else {
            Vec::new()
        };
        raw_monitors.sort_by_key(|m| !m.is_primary);
        let raw_windows = if want_windows {
            enumerate_windows(std::process::id())
        } else {
            Vec::new()
        };

        let d3d = if include_thumbnails && wgc_supported && !is_preview_aborted(my_gen) {
            ScopedD3d11::new()
        } else {
            None
        };
        let interop = if d3d.is_some() {
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ok()
        } else {
            None
        };

        let mut monitors = Vec::with_capacity(raw_monitors.len());
        for (idx, m) in raw_monitors.into_iter().enumerate() {
            let w = (m.rect.right - m.rect.left).max(0) as u32;
            let h = (m.rect.bottom - m.rect.top).max(0) as u32;
            let title = if m.is_primary {
                format!("Ekran {} (Ana Ekran)", idx + 1)
            } else {
                format!("Ekran {}", idx + 1)
            };

            let thumb = if include_thumbnails && !is_preview_aborted(my_gen) {
                let wgc_thumb = match (&d3d, &interop) {
                    (Some(ctx), Some(it)) => unsafe {
                        it.CreateForMonitor::<GraphicsCaptureItem>(m.hmonitor)
                            .ok()
                            .and_then(|item| ctx.capture_item_thumbnail(&item, 180))
                    },
                    _ => None,
                };
                wgc_thumb.or_else(|| capture_monitor_gdi_thumbnail(m.rect))
            } else {
                None
            };

            monitors.push(NativeCaptureSource {
                id: format!("monitor:0x{:x}", m.hmonitor.0 as usize),
                kind: CaptureSourceKind::Monitor,
                title,
                process_name: None,
                pid: None,
                width: w,
                height: h,
                is_primary: m.is_primary,
                is_minimized: false,
                is_elevated: false,
                thumbnail_data_url: thumb,
            });
        }

        let mut windows_out = Vec::with_capacity(raw_windows.len());
        for w in raw_windows {
            let thumb = if include_thumbnails
                && !w.is_minimized
                && !w.is_elevated
                && !is_preview_aborted(my_gen)
            {
                let wgc_thumb = match (&d3d, &interop) {
                    (Some(ctx), Some(it)) => unsafe {
                        it.CreateForWindow::<GraphicsCaptureItem>(w.hwnd)
                            .ok()
                            .and_then(|item| ctx.capture_item_thumbnail(&item, 160))
                    },
                    _ => None,
                };
                wgc_thumb.or_else(|| capture_window_gdi_thumbnail(w.hwnd, w.width, w.height))
            } else {
                None
            };

            windows_out.push(NativeCaptureSource {
                id: format!("window:0x{:x}", w.hwnd.0 as usize),
                kind: CaptureSourceKind::Window,
                title: w.title,
                process_name: w.process_name,
                pid: Some(w.pid),
                width: w.width,
                height: w.height,
                is_primary: false,
                is_minimized: w.is_minimized,
                is_elevated: w.is_elevated,
                thumbnail_data_url: thumb,
            });
        }

        // Explicitly drop capture interfaces before returning so GPU memory is trimmed immediately.
        drop(interop);
        drop(d3d);

        NativeCaptureSourceList {
            monitors,
            windows: windows_out,
            wgc_supported,
            process_loopback_supported,
        }
    }

    fn enumerate_monitors() -> Vec<RawMonitor> {
        unsafe extern "system" fn proc_cb(
            hmonitor: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            data: LPARAM,
        ) -> BOOL {
            let list = &mut *(data.0 as *mut Vec<RawMonitor>);
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(hmonitor, &mut info.monitorInfo as *mut _ as *mut _).as_bool() {
                list.push(RawMonitor {
                    hmonitor,
                    rect: info.monitorInfo.rcMonitor,
                    is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY_FLAG) != 0,
                });
            }
            TRUE
        }

        let mut list = Vec::<RawMonitor>::new();
        unsafe {
            let _ = EnumDisplayMonitors(
                None,
                None,
                Some(proc_cb),
                LPARAM(&mut list as *mut _ as isize),
            );
        }
        list
    }

    fn enumerate_windows(self_pid: u32) -> Vec<RawWindow> {
        struct EnumCtx {
            self_pid: u32,
            self_elevated: bool,
            out: Vec<RawWindow>,
        }

        unsafe extern "system" fn proc_cb(hwnd: HWND, data: LPARAM) -> BOOL {
            let ctx = &mut *(data.0 as *mut EnumCtx);

            if !IsWindowVisible(hwnd).as_bool() {
                return TRUE;
            }

            let title_len = GetWindowTextLengthW(hwnd);
            if title_len <= 0 {
                return TRUE;
            }

            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == ctx.self_pid {
                return TRUE;
            }

            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut _,
                std::mem::size_of::<u32>() as u32,
            );
            let is_cloaked = cloaked != 0;

            let mut title_buf = vec![0u16; (title_len as usize) + 2];
            let read_len = GetWindowTextW(hwnd, &mut title_buf);
            let title = String::from_utf16_lossy(&title_buf[..read_len.max(0) as usize])
                .trim()
                .to_string();

            let mut class_buf = [0u16; 128];
            let class_len = GetClassNameW(hwnd, &mut class_buf);
            let class_name = String::from_utf16_lossy(&class_buf[..class_len.max(0) as usize]);

            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let is_tool_window = (ex_style & WS_EX_TOOLWINDOW.0) != 0;
            let is_app_window = (ex_style & WS_EX_APPWINDOW.0) != 0;
            let is_layered_transparent =
                (ex_style & WS_EX_LAYERED.0) != 0 && (ex_style & WS_EX_TRANSPARENT.0) != 0;
            let has_owner = GetWindow(hwnd, GW_OWNER).map(|h| !h.is_invalid()).unwrap_or(false);

            let is_minimized = IsIconic(hwnd).as_bool();
            let (width, height) = if is_minimized {
                let mut wp = WINDOWPLACEMENT {
                    length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                if GetWindowPlacement(hwnd, &mut wp).is_ok() {
                    let r = wp.rcNormalPosition;
                    (r.right - r.left, r.bottom - r.top)
                } else {
                    (0, 0)
                }
            } else {
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    (rect.right - rect.left, rect.bottom - rect.top)
                } else {
                    (0, 0)
                }
            };

            let candidate = WindowFilterCandidate {
                pid,
                self_pid: ctx.self_pid,
                is_visible: true,
                is_cloaked,
                title: &title,
                class_name: &class_name,
                width,
                height,
                is_tool_window,
                is_app_window,
                has_owner,
                is_layered_transparent,
            };

            if should_include_window(&candidate) {
                let mut process_name = lookup_process_name(pid);
                let mut effective_pid = pid;
                if is_uwp_frame_host_name(process_name.as_deref()) {
                    if let Some(child_pid) = resolve_uwp_child_pid(hwnd, pid) {
                        effective_pid = child_pid;
                        process_name = lookup_process_name(child_pid).or(process_name);
                    }
                }
                let is_elevated = !ctx.self_elevated && is_process_elevated(effective_pid);
                ctx.out.push(RawWindow {
                    hwnd,
                    title,
                    process_name,
                    pid: effective_pid,
                    width: width.max(0) as u32,
                    height: height.max(0) as u32,
                    is_minimized,
                    is_elevated,
                });
            }

            TRUE
        }

        let mut ctx = EnumCtx {
            self_pid,
            self_elevated: is_process_elevated(self_pid),
            out: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(Some(proc_cb), LPARAM(&mut ctx as *mut _ as isize));
        }
        ctx.out
    }

    pub(super) fn is_hwnd_elevated_win(raw_hwnd: usize) -> bool {
        if raw_hwnd == 0 {
            return false;
        }
        let self_elevated = is_process_elevated(std::process::id());
        if self_elevated {
            return false;
        }
        let hwnd = HWND(raw_hwnd as *mut _);
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid == 0 {
            return false;
        }
        let proc_name = lookup_process_name(pid);
        let effective_pid = if is_uwp_frame_host_name(proc_name.as_deref()) {
            resolve_uwp_child_pid(hwnd, pid).unwrap_or(pid)
        } else {
            pid
        };
        is_process_elevated(effective_pid)
    }

    fn is_process_elevated(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        unsafe {
            let handle = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(h) => h,
                Err(e) => {
                    let code = e.code().0 as u32;
                    return code == ERROR_ACCESS_DENIED.to_hresult().0 as u32
                        || code == ERROR_ACCESS_DENIED.0;
                }
            };
            let mut token = HANDLE::default();
            if let Err(e) = OpenProcessToken(handle, TOKEN_QUERY, &mut token) {
                let _ = CloseHandle(handle);
                let code = e.code().0 as u32;
                return code == ERROR_ACCESS_DENIED.to_hresult().0 as u32
                    || code == ERROR_ACCESS_DENIED.0;
            }
            let mut elev = TOKEN_ELEVATION::default();
            let mut ret_len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut elev as *mut TOKEN_ELEVATION as *mut _),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok();
            let _ = CloseHandle(token);
            let _ = CloseHandle(handle);
            ok && elev.TokenIsElevated != 0
        }
    }

    fn resolve_uwp_child_pid(hwnd: HWND, host_pid: u32) -> Option<u32> {
        struct ChildSearch {
            host_pid: u32,
            core_window_pid: Option<u32>,
            first_other_pid: Option<u32>,
        }

        unsafe extern "system" fn child_cb(child: HWND, data: LPARAM) -> BOOL {
            let s = &mut *(data.0 as *mut ChildSearch);
            let mut cpid = 0u32;
            GetWindowThreadProcessId(child, Some(&mut cpid));
            if cpid != 0 && cpid != s.host_pid {
                let mut cbuf = [0u16; 64];
                let clen = GetClassNameW(child, &mut cbuf);
                let cname = String::from_utf16_lossy(&cbuf[..clen.max(0) as usize]);
                if cname.eq_ignore_ascii_case("Windows.UI.Core.CoreWindow") {
                    s.core_window_pid = Some(cpid);
                    return BOOL(0);
                }
                if s.first_other_pid.is_none() {
                    s.first_other_pid = Some(cpid);
                }
            }
            TRUE
        }

        let mut search = ChildSearch {
            host_pid,
            core_window_pid: None,
            first_other_pid: None,
        };
        unsafe {
            let _ = EnumChildWindows(
                Some(hwnd),
                Some(child_cb),
                LPARAM(&mut search as *mut _ as isize),
            );
        }
        search.core_window_pid.or(search.first_other_pid)
    }

    fn lookup_process_name(pid: u32) -> Option<String> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(handle);
            if !ok || len == 0 {
                return None;
            }
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            Path::new(&full)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
        }
    }

    fn capture_monitor_gdi_thumbnail(rect: RECT) -> Option<String> {
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        if w <= 0 || h <= 0 {
            return None;
        }
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
                return None;
            }
            let bmp = CreateCompatibleBitmap(screen_dc, w, h);
            if bmp.is_invalid() {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return None;
            }
            let old = SelectObject(mem_dc, bmp.into());
            let ok = BitBlt(mem_dc, 0, 0, w, h, Some(screen_dc), rect.left, rect.top, SRCCOPY).is_ok();
            let thumb = if ok {
                dib_to_thumbnail(mem_dc, bmp, w as u32, h as u32)
            } else {
                None
            };
            SelectObject(mem_dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            thumb
        }
    }

    fn capture_window_gdi_thumbnail(hwnd: HWND, w: u32, h: u32) -> Option<String> {
        if w == 0 || h == 0 {
            return None;
        }
        unsafe {
            let win_dc = GetDC(Some(hwnd));
            if win_dc.is_invalid() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(Some(win_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(Some(hwnd), win_dc);
                return None;
            }
            let bmp = CreateCompatibleBitmap(win_dc, w as i32, h as i32);
            if bmp.is_invalid() {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(Some(hwnd), win_dc);
                return None;
            }
            let old = SelectObject(mem_dc, bmp.into());
            let ok = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
            let thumb = if ok {
                dib_to_thumbnail(mem_dc, bmp, w, h)
            } else {
                None
            };
            SelectObject(mem_dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(Some(hwnd), win_dc);
            thumb
        }
    }

    unsafe fn dib_to_thumbnail(
        hdc: HDC,
        bmp: windows::Win32::Graphics::Gdi::HBITMAP,
        w: u32,
        h: u32,
    ) -> Option<String> {
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let row_pitch = (w as usize).checked_mul(4)?;
        let mut buf = vec![0u8; row_pitch.checked_mul(h as usize)?];
        let lines = GetDIBits(
            hdc,
            bmp,
            0,
            h,
            Some(buf.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        if lines == 0 {
            return None;
        }
        encode_bgra_thumbnail_png_data_url(&buf, w, h, row_pitch, THUMB_MAX_WIDTH, THUMB_MAX_HEIGHT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_candidate<'a>() -> WindowFilterCandidate<'a> {
        WindowFilterCandidate {
            pid: 4242,
            self_pid: 1000,
            is_visible: true,
            is_cloaked: false,
            title: "Cyberpunk 2077",
            class_name: "W2ViewportClass",
            width: 1920,
            height: 1080,
            is_tool_window: false,
            is_app_window: false,
            has_owner: false,
            is_layered_transparent: false,
        }
    }

    #[test]
    fn window_filter_excludes_self_cloaked_ghost_and_shell_windows() {
        let mut c = base_candidate();
        c.pid = c.self_pid;
        assert!(!should_include_window(&c), "must exclude Velavox own window");

        let mut c = base_candidate();
        c.is_cloaked = true;
        assert!(!should_include_window(&c), "must exclude cloaked UWP/shell window");

        let mut c = base_candidate();
        c.is_visible = false;
        assert!(!should_include_window(&c), "must exclude invisible window");

        let mut c = base_candidate();
        c.width = 0;
        c.height = 0;
        assert!(!should_include_window(&c), "must exclude 0x0 ghost window");

        let mut c = base_candidate();
        c.title = "   ";
        assert!(!should_include_window(&c), "must exclude empty title window");

        for cls in ["Progman", "WorkerW", "Shell_TrayWnd", "Windows.UI.Core.CoreWindow", "MSCTFIME UI"] {
            let mut c = base_candidate();
            c.class_name = cls;
            assert!(!should_include_window(&c), "must exclude shell class {cls}");
        }

        let mut c = base_candidate();
        c.is_tool_window = true;
        assert!(!should_include_window(&c), "must exclude tool window without WS_EX_APPWINDOW");

        let mut c = base_candidate();
        c.has_owner = true;
        assert!(!should_include_window(&c), "must exclude owned popup without WS_EX_APPWINDOW");

        let mut c = base_candidate();
        c.is_layered_transparent = true;
        assert!(!should_include_window(&c), "must exclude click-through layered transparent overlay");
    }

    #[test]
    fn window_filter_includes_real_games_and_uncloaked_apps() {
        assert!(should_include_window(&base_candidate()));

        let mut app_owned = base_candidate();
        app_owned.has_owner = true;
        app_owned.is_app_window = true;
        assert!(should_include_window(&app_owned));
    }

    #[test]
    fn thumbnail_encoder_downscales_preserving_aspect_and_swaps_bgra_to_rgb() {
        let w = 640u32;
        let h = 360u32;
        let pitch = (w as usize) * 4;
        // Pure red in BGRA byte order: B=0, G=0, R=255, A=255.
        let mut bgra = vec![0u8; pitch * (h as usize)];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 0;
            px[1] = 0;
            px[2] = 255;
            px[3] = 255;
        }
        let url = encode_bgra_thumbnail_png_data_url(&bgra, w, h, pitch, 320, 180)
            .expect("expected valid PNG data URL");
        assert!(url.starts_with("data:image/png;base64,"));

        let b64 = url.strip_prefix("data:image/png;base64,").unwrap();
        let bytes = STANDARD.decode(b64).expect("valid base64");
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().expect("valid PNG header");
        assert_eq!(reader.info().width, 320);
        assert_eq!(reader.info().height, 180);
        let mut out = vec![0u8; reader.output_buffer_size().expect("buf size")];
        let info = reader.next_frame(&mut out).expect("decoded frame");
        assert!(info.buffer_size() >= 3);
        assert_eq!(&out[0..3], &[255, 0, 0], "BGRA red must decode as RGB red");
    }

    #[test]
    fn uwp_frame_host_detection_is_case_insensitive() {
        assert!(is_uwp_frame_host_name(Some("ApplicationFrameHost.exe")));
        assert!(is_uwp_frame_host_name(Some("applicationframehost.exe")));
        assert!(is_uwp_frame_host_name(Some("  APPLICATIONFRAMEHOST.EXE  ")));
        assert!(!is_uwp_frame_host_name(Some("explorer.exe")));
        assert!(!is_uwp_frame_host_name(None));
    }

    #[test]
    fn capture_source_serializes_is_elevated() {
        let src = NativeCaptureSource {
            id: "window:0x123".to_string(),
            kind: CaptureSourceKind::Window,
            title: "Admin Game".to_string(),
            process_name: Some("game.exe".to_string()),
            pid: Some(42),
            width: 1920,
            height: 1080,
            is_primary: false,
            is_minimized: false,
            is_elevated: true,
            thumbnail_data_url: None,
        };
        let v = serde_json::to_value(&src).expect("serialize NativeCaptureSource");
        assert_eq!(v["is_elevated"], true);
    }

    #[cfg(windows)]
    #[test]
    fn live_list_sources_excludes_self_and_releases_resources() {
        let list = list_capture_sources(true);
        assert!(!list.monitors.is_empty(), "expected at least one monitor");
        let self_pid = std::process::id();
        assert!(
            list.windows.iter().all(|w| w.pid != Some(self_pid)),
            "must never include own process in window list"
        );
        release_preview_resources();
    }

    #[test]
    fn late_phase2_thumbnail_ipc_preserves_cancel_and_skips_thumbnails() {
        release_preview_resources();
        assert!(PREVIEW_CANCELLED.load(Ordering::SeqCst));
        let list = list_capture_sources_filtered(true, Some(CaptureSourceKind::Window));
        assert!(
            PREVIEW_CANCELLED.load(Ordering::SeqCst),
            "late Phase 2 IPC must not clear PREVIEW_CANCELLED"
        );
        assert!(
            list.windows.iter().all(|w| w.thumbnail_data_url.is_none()),
            "cancelled Phase 2 IPC must never capture WGC thumbnails"
        );
    }

    #[test]
    fn thumbnail_capture_skipped_while_share_start_guard_held() {
        let _guard = crate::native_media::publisher::begin_share_start_guard();
        let list = list_capture_sources_filtered(true, Some(CaptureSourceKind::Monitor));
        assert!(
            list.monitors.iter().all(|m| m.thumbnail_data_url.is_none()),
            "must never capture WGC thumbnails while a native share is starting or active"
        );
        release_preview_resources();
    }
}
