//! Play silently into VLC's dummy outputs. The FFmpeg checks cover every frame separately.
use crate::fail;
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    path::Path,
    time::{Duration, Instant},
};
use windows::{
    core::*,
    Win32::{Foundation::FreeLibrary, System::LibraryLoader::*},
};

type Handle = *mut c_void;
#[repr(C)]
#[derive(Default)]
struct Stats {
    read_bytes: i32,
    input_bitrate: f32,
    demux_bytes: i32,
    demux_bitrate: f32,
    corrupted: i32,
    discontinuities: i32,
    video: i32,
    audio: i32,
    displayed: i32,
    lost: i32,
    played_audio: i32,
    lost_audio: i32,
    sent_packets: i32,
    sent_bytes: i32,
    send_bitrate: f32,
}

pub unsafe fn play(file: &Path, require_audio: bool) -> Result<String> {
    // Load the installed release from its absolute path, including its sibling libvlccore.dll.
    let dll = LoadLibraryExW(
        w!(r"C:\Program Files\VideoLAN\VLC\libvlc.dll"),
        None,
        LOAD_WITH_ALTERED_SEARCH_PATH,
    )?;
    let run = (|| -> Result<String> {
        macro_rules! api {
            ($name:literal,$sig:ty) => {{
                let address = GetProcAddress(dll, PCSTR(concat!($name, "\0").as_ptr()))
                    .ok_or_else(|| fail(concat!("missing ", $name)))?;
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $sig>(address)
            }};
        }
        let version = api!(
            "libvlc_get_version",
            unsafe extern "C" fn() -> *const c_char
        );
        if !CStr::from_ptr(version()).to_bytes().starts_with(b"3.") {
            return Err(fail("headless player check requires libVLC 3"));
        }
        let create = api!(
            "libvlc_new",
            unsafe extern "C" fn(c_int, *const *const c_char) -> Handle
        );
        let media = api!(
            "libvlc_media_new_path",
            unsafe extern "C" fn(Handle, *const c_char) -> Handle
        );
        let player = api!(
            "libvlc_media_player_new_from_media",
            unsafe extern "C" fn(Handle) -> Handle
        );
        let play = api!(
            "libvlc_media_player_play",
            unsafe extern "C" fn(Handle) -> c_int
        );
        let state = api!(
            "libvlc_media_player_get_state",
            unsafe extern "C" fn(Handle) -> c_int
        );
        let stats = api!(
            "libvlc_media_get_stats",
            unsafe extern "C" fn(Handle, *mut Stats) -> c_int
        );
        let free_player = api!("libvlc_media_player_release", unsafe extern "C" fn(Handle));
        let free_media = api!("libvlc_media_release", unsafe extern "C" fn(Handle));
        let release = api!("libvlc_release", unsafe extern "C" fn(Handle));
        let options = [
            c"--ignore-config",
            c"--intf=dummy",
            c"--vout=dummy",
            c"--aout=dummy",
            c"--no-video-title-show",
            c"--no-osd",
            c"--no-drop-late-frames",
            c"--no-skip-frames",
            c"--quiet",
            c"--stats",
        ];
        let ptrs = options.map(|s| s.as_ptr());
        let path = CString::new(file.to_string_lossy().as_bytes())
            .map_err(|_| fail("VLC path contains NUL"))?;
        let instance = create(ptrs.len() as i32, ptrs.as_ptr());
        if instance.is_null() {
            return Err(fail("libvlc_new"));
        }
        let m = media(instance, path.as_ptr());
        if m.is_null() {
            release(instance);
            return Err(fail("libvlc_media_new_path"));
        }
        let p = player(m);
        if p.is_null() {
            free_media(m);
            release(instance);
            return Err(fail("libvlc_media_player_new_from_media"));
        }
        let start = Instant::now();
        let (mut video, mut audio, mut corrupt) = (0, 0, 0);
        let result = if play(p) != 0 {
            Err(fail("libVLC playback failed to start"))
        } else {
            loop {
                let mut s = Stats::default();
                if stats(m, &mut s) != 0 {
                    video = video.max(s.video);
                    audio = audio.max(s.audio);
                    corrupt = corrupt.max(s.corrupted);
                }
                let player_state = state(p);
                match player_state {
                    6 if video > 0 && (!require_audio || audio > 0) && corrupt == 0 => {
                        break Ok(format!(
                            "VLC EOF decoded_video={video} decoded_audio={audio} corrupt={corrupt}"
                        ));
                    }
                    6 | 7 => {
                        break Err(fail(&format!("VLC state {player_state}, decoded video {video}, audio {audio}, corruption {corrupt}")));
                    }
                    _ if start.elapsed() > Duration::from_secs(25) => {
                        break Err(fail("VLC playback deadline"));
                    }
                    _ => std::thread::sleep(Duration::from_millis(30)),
                }
            }
        };
        free_player(p);
        free_media(m);
        release(instance);
        result
    })();
    FreeLibrary(dll)?;
    run
}
