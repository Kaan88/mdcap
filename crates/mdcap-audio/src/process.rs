use crate::{AudioResult, loopback::ComGuard, recovery::Event};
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

    fn identity(&self, pid: u32) -> AudioResult<ApplicationIdentity> {
        let mut born = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // Query the creation time and image on the same handle used for the exit wait.
        let mut path = vec![0; 32_768];
        let mut len = path.len() as u32;
        unsafe {
            GetProcessTimes(
                self.handle(),
                &mut born,
                &mut exited,
                &mut kernel,
                &mut user,
            )?;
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
                created_at: u64::from(born.dwHighDateTime) << 32 | u64::from(born.dwLowDateTime),
            },
            executable: String::from_utf16(&path[..len as usize])?,
        })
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

/// Snapshot non-expired audio sessions across active render devices. Call off the picker
/// UI thread. Inactive (currently quiet) sessions are included and PIDs are deduplicated.
pub fn application_sound_candidates() -> AudioResult<Vec<ApplicationIdentity>> {
    let _com = ComGuard::enter()?;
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
    (active_session() && owner() == Some(pid) && alive(&process)).then_some(identity)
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

        for recycled in [false, true] {
            let alive = Cell::new(true);
            let replacement = ApplicationIdentity {
                process: ProcessIdentity {
                    pid: 42,
                    created_at: 100,
                },
                executable: "player.exe".into(),
            };
            let result = bind_session_owner(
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
            assert_eq!(result, (!recycled).then_some(replacement));
        }

        let switched = Cell::new(false);
        let result = bind_session_owner(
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
}
