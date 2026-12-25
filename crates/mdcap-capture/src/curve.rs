//! Resolve the desktop capture curve without inferring it from captured pixels.
use std::{
    mem::size_of,
    sync::atomic::{AtomicBool, Ordering},
};

use windows::{
    Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{
            HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD,
            RRF_SUBKEY_WOW6464KEY, RegGetValueW,
        },
    },
    core::{PCWSTR, w},
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Curve {
    #[default]
    Srgb,
    Gamma(f32),
}

impl Curve {
    pub(crate) fn current() -> Self {
        Self::resolve(manual(), published)
    }

    fn resolve(setting: u32, auto: impl FnOnce() -> Option<Self>) -> Self {
        match setting {
            1 => Self::Srgb,
            2 => Self::Gamma(2.2),
            _ => auto().unwrap_or_default(),
        }
    }

    pub(crate) fn exponent(self) -> Option<f32> {
        match self {
            Self::Srgb => None,
            Self::Gamma(gamma) => Some(gamma),
        }
    }
}

/// Current SDR desktop capture gamma, or `None` for sRGB; BGRA and HDR10 bypass it.
pub fn desktop_capture_gamma() -> Option<f32> {
    Curve::current().exponent()
}

fn manual() -> u32 {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: The data and size pointers describe a live DWORD.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\mdcap"),
            w!("CaptureCurve"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    if status == ERROR_SUCCESS && size as usize == size_of::<u32>() {
        value
    } else {
        0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct State {
    pid: u32,
    created: u64,
    gamma: f32,
    brightness: f32,
}

impl State {
    fn decode(data: [u8; 20]) -> Option<Self> {
        let (pid, rest) = data.split_first_chunk::<4>()?;
        let (created, rest) = rest.split_first_chunk::<8>()?;
        let (gamma, brightness) = rest.split_first_chunk::<4>()?;
        let state = Self {
            pid: u32::from_le_bytes(*pid),
            created: u64::from_le_bytes(*created),
            gamma: f32::from_le_bytes(*gamma),
            brightness: f32::from_le_bytes(brightness.try_into().ok()?),
        };
        (state.pid != 0
            && state.created != 0
            && (1.0..=3.0).contains(&state.gamma)
            && state.brightness.is_finite()
            && state.brightness > 0.0)
            .then_some(state)
    }

    fn unit_brightness(self) -> bool {
        (self.brightness - 1.0).abs() <= 0.01
    }
}

fn published() -> Option<Curve> {
    static WARNED_BRIGHTNESS: AtomicBool = AtomicBool::new(false);

    let session = crate::current_session_id().ok()?;
    let name: Vec<u16> = session.to_string().encode_utf16().chain([0]).collect();
    let mut data = [0u8; 20];
    let mut size = data.len() as u32;
    // SAFETY: The name is terminated and the data pointer/length describe writable storage.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\DwmEotfRsCaptureV1"),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_BINARY | RRF_SUBKEY_WOW6464KEY,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS || size as usize != data.len() {
        return None;
    }
    let state = State::decode(data)?;
    if !state.unit_brightness() {
        if !WARNED_BRIGHTNESS.swap(true, Ordering::Relaxed) {
            eprintln!(
                "capture: ignoring dwm_eotf_rs Auto curve because brightness factor {:.3} is not 1.0; \
                 set HKCU\\Software\\mdcap\\CaptureCurve to override",
                state.brightness
            );
        }
        return None;
    }
    let processes = process_snapshot()?;
    matches_process(&processes, state, session, Some("dwm.exe"))
        .then_some(Curve::Gamma(state.gamma))
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, data: *mut u8, len: u32, used: *mut u32) -> i32;
}

// Use the process list because even PROCESS_QUERY_LIMITED_INFORMATION can be denied for DWM.
// Only the prefix through SessionId is needed; no returned pointers are dereferenced.
#[repr(C)]
struct ProcessEntry {
    next: u32,
    before_created: [u8; 28],
    created: u64,
    user_and_kernel_times: [u64; 2],
    name_lengths: [u16; 2],
    name_buffer: usize,
    base_priority: i32,
    pid: usize,
    parent_pid: usize,
    handles: u32,
    session: u32,
}

fn process_snapshot() -> Option<Vec<u8>> {
    const SYSTEM_PROCESS_INFORMATION: u32 = 5;
    const INFO_LENGTH_MISMATCH: i32 = 0xc000_0004_u32 as i32;
    let mut capacity = 64 * 1024;
    while capacity <= 32 * 1024 * 1024 {
        let mut data = vec![0u8; capacity];
        let mut used = 0u32;
        // SAFETY: The supplied buffer is writable for capacity bytes. The API writes used.
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PROCESS_INFORMATION,
                data.as_mut_ptr(),
                capacity as u32,
                &mut used,
            )
        };
        match status {
            0 if used as usize <= capacity => {
                data.truncate(used as usize);
                return Some(data);
            }
            INFO_LENGTH_MISMATCH => capacity = (used as usize).max(capacity * 2),
            _ => return None,
        }
    }
    None
}

fn name_equals_ascii_ignore_case(
    full: &[u8],
    base: usize,
    entry: &ProcessEntry,
    want: &str,
) -> bool {
    let byte_len = entry.name_lengths[0] as usize;
    if byte_len % 2 != 0 || byte_len / 2 != want.len() {
        return false;
    }
    let Some(offset) = entry.name_buffer.checked_sub(base) else {
        return false;
    };
    let Some(raw) = full.get(offset..offset + byte_len) else {
        return false;
    };
    raw.as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .zip(want.bytes())
        .all(|(ch, expected)| u8::try_from(ch).is_ok_and(|b| b.eq_ignore_ascii_case(&expected)))
}

fn matches_process(full: &[u8], state: State, session: u32, expected_exe: Option<&str>) -> bool {
    let base = full.as_ptr() as usize;
    let mut data = full;
    while data.len() >= size_of::<ProcessEntry>() {
        // SAFETY: The prefix is in bounds; its fields are all integers, including name_buffer.
        let entry = unsafe { data.as_ptr().cast::<ProcessEntry>().read_unaligned() };
        if entry.pid == state.pid as usize
            && entry.created == state.created
            && entry.session == session
            && expected_exe
                .is_none_or(|want| name_equals_ascii_ignore_case(full, base, &entry, want))
        {
            return true;
        }
        let next = entry.next as usize;
        if next < size_of::<ProcessEntry>() || next > data.len() {
            break;
        }
        data = &data[next..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_bypass_detection_and_auto_falls_back_to_srgb() {
        assert_eq!(
            Curve::resolve(1, || panic!("unexpected probe")),
            Curve::Srgb
        );
        assert_eq!(
            Curve::resolve(2, || panic!("unexpected probe")),
            Curve::Gamma(2.2)
        );
        assert_eq!(
            Curve::resolve(0, || Some(Curve::Gamma(2.4))),
            Curve::Gamma(2.4)
        );
        assert_eq!(Curve::resolve(0, || None), Curve::Srgb);
    }

    #[test]
    fn reads_the_wire_format_and_rejects_invalid_values() {
        let mut bytes = [
            0x34, 0x12, 0, 0, 8, 7, 6, 5, 4, 3, 2, 1, 0xcd, 0xcc, 0x0c, 0x40, 0, 0, 0x80, 0x3f,
        ];
        let decoded = State::decode(bytes).unwrap();
        assert_eq!(
            decoded,
            State {
                pid: 0x1234,
                created: 0x0102_0304_0506_0708,
                gamma: 2.2,
                brightness: 1.0,
            }
        );
        assert!(decoded.unit_brightness());
        for bad_gamma in [f32::NAN, 0.5, 3.5, 1e30] {
            let mut bad = bytes;
            bad[12..16].copy_from_slice(&bad_gamma.to_le_bytes());
            assert_eq!(State::decode(bad), None, "{bad_gamma}");
        }
        bytes[16..20].copy_from_slice(&1.25f32.to_le_bytes());
        assert!(!State::decode(bytes).unwrap().unit_brightness());
    }

    #[test]
    fn verifies_creation_session_and_name_without_opening_the_process() {
        let pid = std::process::id();
        let (_, created) = crate::process_identity_of(pid).unwrap();
        let session = crate::current_session_id().unwrap();
        let exe = std::env::current_exe()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let state = State {
            pid,
            created,
            gamma: 2.2,
            brightness: 1.0,
        };
        let processes = process_snapshot().unwrap();
        assert!(matches_process(&processes, state, session, Some(&exe)));
        assert!(!matches_process(
            &processes,
            state,
            session,
            Some("dwm.exe")
        ));
        assert!(!matches_process(
            &processes,
            State {
                created: created - 1,
                ..state
            },
            session,
            None
        ));
        assert!(!matches_process(&processes, state, session + 1, None));
        assert!(!matches_process(&[], state, session, Some("dwm.exe")));
    }
}
