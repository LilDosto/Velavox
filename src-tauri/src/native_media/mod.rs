//! Native Rust media engine (companion `screen:<userId>` publisher).
//!
//! Phase 0 implements read-only capability probing (Windows Graphics Capture,
//! WASAPI process loopback OS build check, DXGI GPU adapters, Media Foundation
//! hardware video encoders, and LiveKit `0.15.0` SFrame E2EE `HKDF` interop).
//!
//! Invariant for subsequent phases:
//! - The companion publisher uses identity `screen:<userId>` (`canPublish: true`,
//!   `canSubscribe: false`, `canPublishData: false`).
//! - The owning WebView2 client (`<userId>`) must NEVER subscribe back to audio
//!   or video tracks published by its own `screen:<ownUserId>` publisher.

use serde::Serialize;

pub mod sources;
pub mod video_capture;
pub mod audio_capture;
pub mod encoder;
pub mod publisher;

/// Supported Media Foundation hardware video encoder names per codec.
#[derive(Debug, Clone, Default, Serialize)]
pub struct HardwareEncoderSupport {
    pub av1: Vec<String>,
    pub vp9: Vec<String>,
    pub h264: Vec<String>,
    pub hevc: Vec<String>,
}

/// Snapshot of native media capabilities on the host machine.
#[derive(Debug, Clone, Serialize)]
pub struct NativeMediaCapabilities {
    pub wgc_supported: bool,
    pub windows_build: u32,
    pub process_loopback_supported: bool,
    pub gpu_adapters: Vec<String>,
    pub hw_encoders: HardwareEncoderSupport,
    pub e2ee_kdf: String,
    pub livekit_sdk_version: String,
    pub webrtc_builtin_win_hw_encoder: bool,
    pub webrtc_pre_encoded_supported: bool,
}

/// Windows 10 20H2 / Server 2022 build introducing `AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`.
pub const MIN_PROCESS_LOOPBACK_BUILD: u32 = 20348;

/// LiveKit crate version pinned in `src-tauri/Cargo.toml`.
pub const LIVEKIT_SDK_VERSION: &str = "0.15.0";

/// Probe host capabilities without opening any capture session or network socket.
pub fn probe_capabilities() -> NativeMediaCapabilities {
    #[cfg(windows)]
    {
        let windows_build = query_windows_build_number();
        let wgc_supported = windows::Graphics::Capture::GraphicsCaptureSession::IsSupported()
            .unwrap_or(false);
        let gpu_adapters = enumerate_dxgi_adapters();
        let hw_encoders = enumerate_hw_video_encoders();
        NativeMediaCapabilities {
            wgc_supported,
            windows_build,
            process_loopback_supported: windows_build >= MIN_PROCESS_LOOPBACK_BUILD,
            gpu_adapters,
            hw_encoders,
            e2ee_kdf: "hkdf".to_string(),
            livekit_sdk_version: LIVEKIT_SDK_VERSION.to_string(),
            webrtc_builtin_win_hw_encoder: false,
            webrtc_pre_encoded_supported: true,
        }
    }

    #[cfg(not(windows))]
    {
        NativeMediaCapabilities {
            wgc_supported: false,
            windows_build: 0,
            process_loopback_supported: false,
            gpu_adapters: Vec::new(),
            hw_encoders: HardwareEncoderSupport::default(),
            e2ee_kdf: "hkdf".to_string(),
            livekit_sdk_version: LIVEKIT_SDK_VERSION.to_string(),
            webrtc_builtin_win_hw_encoder: false,
            webrtc_pre_encoded_supported: true,
        }
    }
}

#[cfg(windows)]
pub(crate) fn query_windows_build_number_pub() -> u32 {
    query_windows_build_number()
}

#[cfg(windows)]
fn query_windows_build_number() -> u32 {
    use windows::core::w;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        REG_VALUE_TYPE,
    };

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return 0;
        }

        let mut buf = [0u16; 64];
        let mut size = (buf.len() * std::mem::size_of::<u16>()) as u32;
        let mut value_type = REG_VALUE_TYPE::default();
        let ok = RegQueryValueExW(
            hkey,
            w!("CurrentBuildNumber"),
            None,
            Some(&mut value_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);

        if !ok {
            return 0;
        }
        let u16_len = (size as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..u16_len]);
        s.trim_end_matches('\0').trim().parse::<u32>().unwrap_or(0)
    }
}

#[cfg(windows)]
fn enumerate_dxgi_adapters() -> Vec<String> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

    let mut adapters = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return adapters;
        };
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            idx += 1;
            if let Ok(desc) = adapter.GetDesc1() {
                let end = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end])
                    .trim()
                    .to_string();
                if !name.is_empty() {
                    adapters.push(format!(
                        "{} (VRAM: {} MB)",
                        name,
                        desc.DedicatedVideoMemory / (1024 * 1024)
                    ));
                }
            }
        }
    }
    adapters
}

#[cfg(windows)]
fn enumerate_hw_video_encoders() -> HardwareEncoderSupport {
    use windows::Win32::Media::MediaFoundation::{
        MFShutdown, MFStartup, MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC,
        MFVideoFormat_VP90, MFSTARTUP_NOSOCKET, MF_VERSION,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    let mut support = HardwareEncoderSupport::default();
    unsafe {
        let com_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let did_com = com_hr.is_ok();
        let did_mf = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok();

        if did_mf {
            support.av1 = enum_mft_encoders(MFVideoFormat_AV1);
            support.vp9 = enum_mft_encoders(MFVideoFormat_VP90);
            support.h264 = enum_mft_encoders(MFVideoFormat_H264);
            support.hevc = enum_mft_encoders(MFVideoFormat_HEVC);
            let _ = MFShutdown();
        }
        if did_com {
            CoUninitialize();
        }
    }
    support
}

#[cfg(windows)]
fn enum_mft_encoders(subtype: windows::core::GUID) -> Vec<String> {
    use windows::core::PWSTR;
    use windows::Win32::Media::MediaFoundation::{
        IMFActivate, MFMediaType_Video, MFTEnumEx, MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
        MFT_ENUM_HARDWARE_URL_Attribute, MFT_FRIENDLY_NAME_Attribute, MFT_REGISTER_TYPE_INFO,
    };
    use windows::Win32::System::Com::CoTaskMemFree;

    let mut names = Vec::new();
    let out_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };

    let collect_activates = |flags, require_hw_url: bool, names: &mut Vec<String>| unsafe {
        let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        if MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&out_info),
            &mut activates_ptr,
            &mut count,
        )
        .is_err()
        {
            return;
        }
        if !activates_ptr.is_null() && count > 0 {
            let slice = std::slice::from_raw_parts(activates_ptr, count as usize);
            for slot in slice {
                if let Some(activate) = slot {
                    if require_hw_url {
                        let mut hw_ptr = PWSTR::null();
                        let mut hw_len = 0u32;
                        let has_hw = activate
                            .GetAllocatedString(
                                &MFT_ENUM_HARDWARE_URL_Attribute,
                                &mut hw_ptr,
                                &mut hw_len,
                            )
                            .is_ok()
                            && !hw_ptr.is_null();
                        if !hw_ptr.is_null() {
                            CoTaskMemFree(Some(hw_ptr.0 as *const std::ffi::c_void));
                        }
                        if !has_hw || hw_len == 0 {
                            continue;
                        }
                    }
                    let mut name_ptr = PWSTR::null();
                    let mut name_len = 0u32;
                    if activate
                        .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name_ptr, &mut name_len)
                        .is_ok()
                        && !name_ptr.is_null()
                    {
                        let s = name_ptr.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(name_ptr.0 as *const std::ffi::c_void));
                        let trimmed = s.trim().to_string();
                        if !trimmed.is_empty() && !names.contains(&trimmed) {
                            names.push(trimmed);
                        }
                    }
                }
            }
            for idx in 0..count as usize {
                std::ptr::drop_in_place(activates_ptr.add(idx));
            }
            CoTaskMemFree(Some(activates_ptr as *const std::ffi::c_void));
        }
    };

    collect_activates(MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, false, &mut names);
    if names.is_empty() {
        collect_activates(
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            true,
            &mut names,
        );
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase0_probe_windows_capabilities_and_hw_encoders() {
        let caps = probe_capabilities();
        println!("NATIVE_MEDIA_CAPS={:?}", caps);
        assert_eq!(caps.e2ee_kdf, "hkdf");
        assert_eq!(caps.livekit_sdk_version, "0.15.0");
        assert!(caps.webrtc_pre_encoded_supported);
        #[cfg(windows)]
        {
            assert!(caps.windows_build > 0, "expected readable Windows build number");
        }
    }

    #[test]
    fn phase0_livekit_e2ee_key_provider_accepts_mls_epoch_index() {
        use livekit::e2ee::key_provider::{
            KeyDerivationAlgorithm, KeyProvider, KeyProviderOptions,
        };

        let opts = KeyProviderOptions {
            ratchet_salt: b"LKFrameEncryptionKey".to_vec(),
            ratchet_window_size: 4,
            key_ring_size: 16,
            key_derivation_algorithm: KeyDerivationAlgorithm::HKDF,
            ..Default::default()
        };
        let epoch0 = vec![0x11u8; 32];
        let epoch1 = vec![0x22u8; 32];
        let kp = KeyProvider::with_shared_key(opts, epoch0.clone());
        assert_eq!(kp.key_ring_size(), 16);
        assert!(kp.set_shared_key(epoch1.clone(), 1));
        assert_eq!(kp.get_shared_key(0), Some(epoch0));
        assert_eq!(kp.get_shared_key(1), Some(epoch1));
        assert_eq!(kp.get_latest_key_index(), 1);
    }
}
