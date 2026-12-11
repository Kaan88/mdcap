use crate::{
    AudioResult, Packet,
    loopback::{Admit, ComGuard, PacketGate, clip_at, qpc_100ns},
    recovery::Event,
};
use mdcap_model::recording::{ApplicationIdentity, ProcessIdentity};
use std::{collections::BTreeMap, mem::ManuallyDrop, sync::Arc};
use windows::{
    Win32::{
        Foundation::{E_POINTER, ERROR_TIMEOUT, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::Audio::*,
        System::{
            Com::{
                BLOB, CLSCTX_ALL, CoCreateInstance, IAgileObject, IAgileObject_Impl,
                StructuredStorage::{
                    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
                },
            },
            SystemInformation::GetSystemTimePreciseAsFileTime,
            Threading::{
                GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
                WaitForMultipleObjects, WaitForSingleObject,
            },
            Variant::VT_BLOB,
        },
    },
    core::{HRESULT, Interface, Owned, PWSTR, Ref, implement},
};

pub(super) struct Process(Owned<HANDLE>);

impl Process {
    fn open(pid: u32) -> windows::core::Result<Self> {
        unsafe {
            Ok(Self(Owned::new(OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )?)))
        }
    }

    pub(super) fn verified(
        expected: ProcessIdentity,
        executable: Option<&str>,
    ) -> AudioResult<Self> {
        let process = Self::open(expected.pid)?;
        let observed = process.identity(expected.pid)?;
        if !matches_identity(expected, executable, &observed) {
            return Err("The selected process identity changed".into());
        }
        Ok(process)
    }

    pub(super) fn identity(&self, pid: u32) -> AudioResult<ApplicationIdentity> {
        // Query the creation time and image on the same handle used for the exit wait.
        let (born, _) = self.times()?;
        let mut path = vec![0; 32_768];
        let mut len = path.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                self.handle(),
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut len,
            )?;
        }
        Ok(ApplicationIdentity {
            process: ProcessIdentity {
                pid,
                created_at: born,
            },
            executable: String::from_utf16(&path[..len as usize])?,
        })
    }

    /// Creation and exit time as FILETIME ticks. The exit time is zero while it runs.
    fn times(&self) -> windows::core::Result<(u64, u64)> {
        let [mut born, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe {
            GetProcessTimes(
                self.handle(),
                &mut born,
                &mut exited,
                &mut kernel,
                &mut user,
            )?;
        }
        Ok((ticks(born), ticks(exited)))
    }

    pub(super) fn handle(&self) -> HANDLE {
        *self.0
    }

    pub(super) fn alive(&self) -> windows::core::Result<bool> {
        match unsafe { WaitForSingleObject(self.handle(), 0) } {
            WAIT_TIMEOUT => Ok(true),
            WAIT_OBJECT_0 => Ok(false),
            _ => Err(windows::core::Error::from_thread()),
        }
    }
}

impl ExitTime for Process {
    fn exit_qpc(&self) -> Option<u64> {
        // A failed query is treated as running: a later packet asks again.
        if self.alive().unwrap_or(true) {
            return None;
        }
        let observed = qpc_100ns().unwrap_or(0);
        let exited = self.times().ok().map(|(_, exited)| exited);
        Some(exit_cutoff(exited, system_time(), observed))
    }

    fn now(&self) -> u64 {
        qpc_100ns().unwrap_or(0)
    }
}

fn ticks(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

/// The system clock as FILETIME ticks: the clock of process creation and exit times.
pub fn system_time() -> u64 {
    ticks(unsafe { GetSystemTimePreciseAsFileTime() })
}

/// The longest a supervisor is assumed to learn of an exit after it happened: it waits on
/// the process handle, so this is thread wake latency. The exit time comes from the system
/// clock, which can step; a step cannot move the cutoff further back than this, and the
/// gate never moves it before the last QPC reading at which the process was seen running.
const MAX_EXIT_LAG: u64 = 2_500_000;

/// The exit time on the QPC timeline: `observed_qpc` and the system time `now` are read
/// together after the exit, and the exit lies `now - exited` before them.
fn exit_cutoff(exited: Option<u64>, now: u64, observed_qpc: u64) -> u64 {
    let lag = exited
        .filter(|&exited| exited != 0)
        .map_or(0, |exited| now.saturating_sub(exited))
        .min(MAX_EXIT_LAG);
    observed_qpc.saturating_sub(lag)
}

/// When the selected root process exited, on the QPC timeline. `None` while it runs.
pub(super) trait ExitTime {
    fn exit_qpc(&self) -> Option<u64>;
    /// QPC now, 100 ns.
    fn now(&self) -> u64;
}

/// Publishes sound stamped before the root process's exit and nothing after it, whichever
/// thread wake delivers the packet. The exit is checked for every packet, so a drain that
/// is already running cannot publish a surviving child's sound.
pub(super) struct ExitGate<'a, P: ExitTime> {
    process: &'a P,
    /// QPC read just before the last check that found the process running.
    alive_at: u64,
    cutoff: Option<u64>,
}

impl<'a, P: ExitTime> ExitGate<'a, P> {
    pub(super) fn new(process: &'a P) -> Self {
        Self {
            process,
            alive_at: 0,
            cutoff: None,
        }
    }

    pub(super) fn exited(&mut self) -> bool {
        if self.cutoff.is_none() {
            let before = self.process.now();
            match self.process.exit_qpc() {
                None => self.alive_at = before,
                // The exit cannot precede a moment at which the process was running,
                // whatever the system clock says.
                Some(exit) => self.cutoff = Some(exit.max(self.alive_at)),
            }
        }
        self.cutoff.is_some()
    }
}

impl<P: ExitTime> PacketGate for ExitGate<'_, P> {
    fn admit(&mut self, packet: &mut Packet, rate: u32) -> Admit {
        if !self.exited() {
            return Admit::Publish;
        }
        let cutoff = self.cutoff.expect("exited");
        match packet.qpc {
            // Without a stamp it cannot be shown to precede the exit.
            None => Admit::Drop,
            Some(stamp) if stamp >= cutoff => Admit::End,
            Some(stamp) => {
                clip_at(packet, stamp, cutoff, rate);
                if packet.frames == 0 {
                    Admit::End
                } else {
                    Admit::Publish
                }
            }
        }
    }
}

fn matches_identity(
    expected: ProcessIdentity,
    executable: Option<&str>,
    observed: &ApplicationIdentity,
) -> bool {
    expected == observed.process && executable.is_none_or(|path| path == observed.executable)
}

/// Query the same executable identity the recorder verifies. The picker can use this for
/// a selected window's PID, comparing the returned process with its selected window owner.
pub fn application_identity(pid: u32) -> AudioResult<ApplicationIdentity> {
    let process = Process::open(pid)?;
    let identity = process.identity(pid)?;
    if !process.alive()? {
        return Err("The selected process exited".into());
    }
    Ok(identity)
}

/// Binds a PID that was read from another object (a window, an audio session) to one
/// process lifetime. `snapshot` is [`system_time`] read before that object was looked at
/// and `still_owner` reads the PID from it again. The handle is opened first and held
/// throughout: a PID cannot be reused while a handle to its process is open, so an owner
/// that still reports the PID then names this process. A process created after the
/// snapshot can only be a reuse of the PID and is refused.
pub fn bind_application(
    pid: u32,
    snapshot: u64,
    still_owner: impl FnOnce() -> bool,
) -> AudioResult<ApplicationIdentity> {
    let process = Process::open(pid)?;
    let identity = process.identity(pid)?;
    bound(identity, snapshot, still_owner(), process.alive()?)
}

fn bound(
    identity: ApplicationIdentity,
    snapshot: u64,
    still_owner: bool,
    alive: bool,
) -> AudioResult<ApplicationIdentity> {
    if identity.process.created_at > snapshot {
        return Err("The process was created after its owner was looked up".into());
    }
    if !still_owner {
        return Err("The process no longer owns the selection".into());
    }
    if !alive {
        return Err("The selected process exited".into());
    }
    Ok(identity)
}

/// Snapshot non-expired audio sessions across active render devices. Call off the picker
/// UI thread. Inactive (currently quiet) sessions are included and PIDs are deduplicated.
pub fn application_sound_candidates() -> AudioResult<Vec<ApplicationIdentity>> {
    let _com = ComGuard::enter()?;
    // Taken before any session is read: a process created later reuses a PID.
    let snapshot = system_time();
    let mut identities = BTreeMap::new();
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let endpoints = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..endpoints.GetCount()? {
            let sessions = (|| {
                let endpoint = endpoints.Item(i)?;
                let manager: IAudioSessionManager2 = endpoint.Activate(CLSCTX_ALL, None)?;
                // Keep the manager alive while walking this endpoint's session snapshot.
                Ok::<_, windows::core::Error>((manager.GetSessionEnumerator()?, manager))
            })();
            let Ok((sessions, _manager)) = sessions else {
                continue;
            };
            for j in 0..sessions.GetCount().unwrap_or(0) {
                let Ok(session) = sessions.GetSession(j) else {
                    continue;
                };
                if let Ok(control) = session.cast::<IAudioSessionControl2>()
                    && let Some(identity) = bind_session_owner(
                        snapshot,
                        || session_owner_pid(&control),
                        |pid| Process::open(pid).ok(),
                        |process, pid| process.identity(pid).ok(),
                        |process| process.alive().unwrap_or(false),
                        || {
                            control
                                .GetState()
                                .is_ok_and(|state| state != AudioSessionStateExpired)
                        },
                    )
                {
                    identities.insert(
                        (
                            identity.process.pid,
                            identity.process.created_at,
                            identity.executable.clone(),
                        ),
                        identity,
                    );
                }
            }
        }
    }
    Ok(identities.into_values().collect())
}

fn session_owner_pid(control: &IAudioSessionControl2) -> Option<u32> {
    let mut pid = 0;
    // Preserve HRESULT. The projection turns AUDCLNT_S_NO_SINGLE_PROCESS into Ok(pid).
    let status =
        unsafe { (Interface::vtable(control).GetProcessId)(Interface::as_raw(control), &mut pid) };
    single_process_pid(status, pid)
}

fn single_process_pid(status: HRESULT, pid: u32) -> Option<u32> {
    (status == windows::Win32::Foundation::S_OK && pid != 0).then_some(pid)
}

fn bind_session_owner<H>(
    snapshot: u64,
    owner: impl Fn() -> Option<u32>,
    open: impl FnOnce(u32) -> Option<H>,
    identify: impl FnOnce(&H, u32) -> Option<ApplicationIdentity>,
    alive: impl FnOnce(&H) -> bool,
    active_session: impl Fn() -> bool,
) -> Option<ApplicationIdentity> {
    let pid = owner()?;
    let process = open(pid)?;
    // Hold the handle while validating that the session still belongs to this PID.
    if !active_session() || owner() != Some(pid) {
        return None;
    }
    let identity = identify(&process, pid)?;
    bound(
        identity,
        snapshot,
        active_session() && owner() == Some(pid),
        alive(&process),
    )
    .ok()
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Completion(Arc<Event>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        self.0.signal();
        Ok(())
    }
}

impl IAgileObject_Impl for Completion_Impl {}

/// None indicates Stop or process exit won the race with activation.
pub(super) fn activate(
    process: &Process,
    pid: u32,
    stop: HANDLE,
) -> windows::core::Result<Option<IAudioClient>> {
    // Check again immediately before using a PID-only Windows API. The process handle is
    // retained, and a second exit check below prevents using an activation that raced exit.
    if !process.alive()? {
        return Ok(None);
    }
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: std::mem::size_of_val(&params) as u32,
                        pBlobData: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast(),
                    },
                },
            }),
        },
    });
    let event = Arc::new(Event::new()?);
    let completion: IActivateAudioInterfaceCompletionHandler = Completion(event.clone()).into();
    unsafe {
        // The API takes the BLOB as input during the call. Its completion handler owns the
        // event, so a callback arriving after Stop or timeout remains safe.
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*variant),
            &completion,
        )?;
        match WaitForMultipleObjects(&[stop, process.handle(), event.handle()], false, 500) {
            WAIT_OBJECT_0 => Ok(None),
            WAIT_TIMEOUT => Err(HRESULT::from_win32(ERROR_TIMEOUT.0).into()),
            status if status.0 == WAIT_OBJECT_0.0 + 1 => Ok(None),
            status if status.0 == WAIT_OBJECT_0.0 + 2 => {
                let mut code = HRESULT(0);
                let mut result = None;
                operation.GetActivateResult(&mut code, &mut result)?;
                code.ok()?;
                if !process.alive()? {
                    return Ok(None);
                }
                Ok(Some(result.ok_or(E_POINTER)?.cast()?))
            }
            _ => Err(windows::core::Error::from_thread()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_discovery_requires_one_still_living_owner() {
        use std::cell::Cell;
        // AUDCLNT_SUCCESS(0x00d) becomes Ok(pid) through the Windows projection.
        assert_eq!(single_process_pid(HRESULT(0x0889_000d), 42), None);
        assert_eq!(
            single_process_pid(windows::Win32::Foundation::S_OK, 42),
            Some(42)
        );

        let replacement = ApplicationIdentity {
            process: ProcessIdentity {
                pid: 42,
                created_at: 100,
            },
            executable: "player.exe".into(),
        };
        for recycled in [false, true] {
            let alive = Cell::new(true);
            let result = bind_session_owner(
                100,
                || Some(42),
                Some,
                |handle, pid| {
                    assert_eq!(*handle, pid);
                    alive.set(!recycled);
                    Some(replacement.clone())
                },
                |_| alive.get(),
                || true,
            );
            assert_eq!(result, (!recycled).then(|| replacement.clone()));
        }

        // A living process with the session's PID, created after the snapshot began: the
        // session still reports the number, but it now names another lifetime.
        let result = bind_session_owner(
            99,
            || Some(42),
            Some,
            |_, _| Some(replacement.clone()),
            |_| true,
            || true,
        );
        assert_eq!(result, None);

        let switched = Cell::new(false);
        let result = bind_session_owner(
            u64::MAX,
            || Some(if switched.get() { 43 } else { 42 }),
            |pid| {
                switched.set(true);
                Some(pid)
            },
            |_, _| panic!("must revalidate the audio session before identifying its owner"),
            |_| true,
            || true,
        );
        assert_eq!(result, None);
    }

    #[test]
    fn checks_creation_time_and_executable_for_the_same_pid() {
        let process = ProcessIdentity {
            pid: 42,
            created_at: 100,
        };
        let executable = r"C:\Audio\Player.exe";
        let observed = ApplicationIdentity {
            process,
            executable: executable.into(),
        };
        assert!(matches_identity(process, Some(executable), &observed));
        assert!(!matches_identity(
            ProcessIdentity {
                created_at: 101,
                ..process
            },
            Some(executable),
            &observed
        ));
        assert!(!matches_identity(
            process,
            Some(r"C:\Other\Player.exe"),
            &observed
        ));
        assert!(!matches_identity(
            ProcessIdentity { pid: 43, ..process },
            Some(executable),
            &observed
        ));
    }

    #[test]
    fn current_executable_identity_round_trips_through_a_process_handle() {
        let identity = application_identity(std::process::id()).unwrap();
        assert!(
            Process::verified(identity.process, Some(&identity.executable))
                .unwrap()
                .alive()
                .unwrap()
        );
    }

    #[test]
    fn a_pid_is_bound_only_to_a_process_older_than_the_lookup() {
        let identity = |created_at| ApplicationIdentity {
            process: ProcessIdentity { pid: 7, created_at },
            executable: "app.exe".into(),
        };
        assert_eq!(bound(identity(50), 50, true, true).unwrap(), identity(50));
        assert!(bound(identity(51), 50, true, true).is_err());
        assert!(bound(identity(50), 50, false, true).is_err());
        assert!(bound(identity(50), 50, true, false).is_err());

        let snapshot = system_time();
        let own = bind_application(std::process::id(), snapshot, || true).unwrap();
        assert_eq!(own, application_identity(std::process::id()).unwrap());
        assert!(bind_application(std::process::id(), own.process.created_at - 1, || true).is_err());
        assert!(bind_application(std::process::id(), snapshot, || false).is_err());
    }

    #[test]
    fn the_exit_cutoff_is_the_exit_time_bounded_against_clock_steps() {
        // Observed 30 ms after the exit.
        assert_eq!(
            exit_cutoff(Some(1_000_000), 1_300_000, 9_000_000),
            8_700_000
        );
        // No exit time, or a system clock that stepped back: the observation itself.
        assert_eq!(exit_cutoff(None, 1_300_000, 9_000_000), 9_000_000);
        assert_eq!(exit_cutoff(Some(0), 1_300_000, 9_000_000), 9_000_000);
        assert_eq!(
            exit_cutoff(Some(2_000_000), 1_300_000, 9_000_000),
            9_000_000
        );
        // A clock that stepped forward cannot move the cutoff back by more than the bound,
        // which is wake latency, not seconds.
        assert_eq!(
            exit_cutoff(Some(1), u64::MAX, 90_000_000),
            90_000_000 - MAX_EXIT_LAG
        );
        assert_eq!(MAX_EXIT_LAG, 2_500_000);
    }

    struct Exits(std::cell::Cell<Option<u64>>, std::cell::Cell<u64>);

    impl ExitTime for Exits {
        fn exit_qpc(&self) -> Option<u64> {
            self.0.get()
        }
        fn now(&self) -> u64 {
            self.1.get()
        }
    }

    /// Review finding 7: a system clock step must not cut sound that was captured while
    /// the process was observed running.
    #[test]
    fn the_cutoff_never_precedes_the_last_moment_the_process_was_seen_running() {
        let root = Exits(std::cell::Cell::new(None), std::cell::Cell::new(5_000_000));
        let mut gate = ExitGate::new(&root);
        assert_eq!(
            gate.admit(&mut packet(Some(4_900_000)), crate::RATE),
            Admit::Publish
        );
        // The exit time maps to QPC 3,000,000 because the wall clock stepped.
        root.0.set(Some(3_000_000));
        root.1.set(5_200_000);
        let mut late = packet(Some(4_950_000));
        assert_eq!(gate.admit(&mut late, crate::RATE), Admit::Publish);
        assert_eq!(late.frames, 240, "kept up to the last running observation");
        assert_eq!(
            gate.admit(&mut packet(Some(5_000_000)), crate::RATE),
            Admit::End
        );
    }

    fn packet(qpc: Option<u64>) -> Packet {
        Packet {
            frames: 480,
            device_frame: 0,
            qpc,
            discontinuity: false,
            silent: false,
            samples: vec![0.5; 960],
        }
    }

    #[test]
    fn the_exit_gate_cuts_at_the_root_exit_even_inside_a_running_drain() {
        let root = Exits(std::cell::Cell::new(None), std::cell::Cell::new(0));
        let mut gate = ExitGate::new(&root);
        // While the root runs everything is published, a child's sound included.
        let mut first = packet(Some(900_000));
        assert_eq!(gate.admit(&mut first, crate::RATE), Admit::Publish);
        assert_eq!(first.frames, 480);
        // The root exits at 1,000,000 while this drain is still running. A packet that
        // began before the exit keeps only its frames up to the exit.
        root.0.set(Some(1_000_000));
        let mut straddling = packet(Some(950_000));
        assert_eq!(gate.admit(&mut straddling, crate::RATE), Admit::Publish);
        assert_eq!((straddling.frames, straddling.samples.len()), (240, 480));
        // A stampless packet cannot be shown to precede the exit.
        assert_eq!(gate.admit(&mut packet(None), crate::RATE), Admit::Drop);
        // A surviving renderer's sound after the exit ends the capture.
        assert_eq!(
            gate.admit(&mut packet(Some(1_000_000)), crate::RATE),
            Admit::End
        );
        assert_eq!(
            gate.admit(&mut packet(Some(5_000_000)), crate::RATE),
            Admit::End
        );
        // The cutoff is the first one observed.
        root.0.set(Some(9_000_000));
        assert_eq!(
            gate.admit(&mut packet(Some(1_000_000)), crate::RATE),
            Admit::End
        );
    }
}
