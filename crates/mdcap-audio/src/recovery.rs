use crate::{
    AudioResult, EndpointFormat, Entry, Level, Ring,
    loopback::{ComGuard, EndGuard, Endpoint, UnsupportedMixFormat, qpc_100ns},
};
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::{
            ERROR_NOT_FOUND, ERROR_TIMEOUT, HANDLE, PROPERTYKEY, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Media::Audio::*,
        System::{
            Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree},
            Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
        },
    },
    core::{BOOL, GUID, Owned, PCWSTR, implement},
};

pub(super) struct Event(Owned<HANDLE>);

// SAFETY: The event remains owned for every wait and signal. Windows permits both across threads.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    pub(super) fn new() -> windows::core::Result<Self> {
        unsafe { Ok(Self(Owned::new(CreateEventW(None, false, false, None)?))) }
    }

    pub(super) fn handle(&self) -> HANDLE {
        *self.0
    }

    pub(super) fn signal(&self) {
        unsafe {
            let _ = SetEvent(*self.0);
        }
    }
}

/// The recorder's endpoint supervisor. The PCM consumer and media worker never join the
/// supervisor: even a stalled audio driver can only hold its own thread and resources.
pub struct RecoveringLoopback {
    shared: Arc<Shared>,
    first_open: mpsc::Receiver<FirstOpen>,
    application: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstOpen {
    Ready,
    Unavailable,
    TimedOut,
}

pub const FINAL_CAPTURE_WAIT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalCaptureIssue {
    DeviceChanged,
    TimedOut,
}

struct Shared {
    stop: Event,
    stopping: AtomicBool,
    changed: Arc<AtomicBool>,
    available: Arc<AtomicBool>,
    opened: Arc<AtomicBool>,
    level: Arc<Level>,
    ring: Ring,
    failure: Arc<Mutex<Option<String>>>,
    application_warning: Arc<Mutex<Option<String>>>,
    final_issue: Mutex<Option<FinalCaptureIssue>>,
    #[cfg(feature = "test-hooks")]
    fail_final_drain: AtomicBool,
}

impl Shared {
    fn new() -> windows::core::Result<Self> {
        Ok(Self {
            stop: Event::new()?,
            stopping: AtomicBool::default(),
            changed: Arc::default(),
            available: Arc::default(),
            opened: Arc::default(),
            level: Arc::default(),
            ring: Ring::new(crate::RATE as usize * 20),
            failure: Arc::default(),
            application_warning: Arc::default(),
            final_issue: Mutex::default(),
            #[cfg(feature = "test-hooks")]
            fail_final_drain: AtomicBool::default(),
        })
    }

    fn warn(&self) {
        if !self.changed.swap(true, Ordering::AcqRel) {
            self.ring.notify_capture_change();
        }
    }

    fn silence_application(&self, detail: String) {
        self.available.store(false, Ordering::Release);
        self.level.take();
        *self
            .application_warning
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(detail);
        self.ring.push(Entry::Endpoint {
            generation: 1,
            format: None,
        });
        self.ring.notify_capture_change();
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn mark_open(&self) {
        self.opened.store(true, Ordering::Release);
        self.available.store(true, Ordering::Release);
        self.ring.notify_capture_update();
    }

    fn capture_ended(&self, result: &AudioResult<()>) {
        self.available.store(false, Ordering::Release);
        if let Err(error) = result {
            self.failure
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert_with(|| error.to_string());
        }
        self.ring.close();
    }
}

impl RecoveringLoopback {
    pub fn start() -> AudioResult<Self> {
        Self::spawn(|worker, ready| {
            let _com = ComGuard::enter()?;
            recover(&mut Wasapi::new(worker)?, worker, Some(ready))
        })
    }

    /// Capture only this verified process tree. Unavailable capture leaves the ring open
    /// so the existing PCM worker writes silence on the recording clock.
    pub fn unavailable_application(reason: &'static str) -> AudioResult<Self> {
        let mut capture = Self::spawn(move |worker, ready| {
            worker.silence_application(application_silence(Err(reason.into())));
            let _ = ready.send(FirstOpen::Unavailable);
            wait_for_stop(worker)
        })?;
        capture.application = true;
        Ok(capture)
    }

    pub fn start_application(
        process: mdcap_model::recording::ProcessIdentity,
        executable: Option<String>,
    ) -> AudioResult<Self> {
        let mut capture = Self::spawn(move |worker, ready| {
            run_application(worker, ready, process, executable.as_deref())
        })?;
        capture.application = true;
        Ok(capture)
    }

    pub fn application_warning(&self) -> Option<Arc<Mutex<Option<String>>>> {
        self.application
            .then(|| self.shared.application_warning.clone())
    }

    /// Exercise the recorder's real AAC worker with a controllable ring and no audio device.
    #[cfg(feature = "test-hooks")]
    pub fn silent_test_capture() -> AudioResult<Self> {
        Self::test_capture(|| true, || {})
    }

    #[cfg(feature = "test-hooks")]
    pub fn test_application_capture() -> AudioResult<(Self, impl FnOnce() + Send + 'static)> {
        Self::test_application_open(|| true)
    }

    #[cfg(feature = "test-hooks")]
    pub fn test_application_open(
        open: impl FnOnce() -> bool + Send + 'static,
    ) -> AudioResult<(Self, impl FnOnce() + Send + 'static)> {
        let mut capture = Self::test_capture(open, || {})?;
        capture.application = true;
        let shared = capture.shared.clone();
        Ok((capture, move || {
            shared.silence_application(application_silence(Ok(())))
        }))
    }

    #[cfg(feature = "test-hooks")]
    pub fn test_capture(
        open: impl FnOnce() -> bool + Send + 'static,
        close: impl FnOnce() + Send + 'static,
    ) -> AudioResult<Self> {
        Self::spawn(move |worker, ready| {
            let outcome = if open() {
                worker.mark_open();
                FirstOpen::Ready
            } else {
                FirstOpen::Unavailable
            };
            let _ = ready.send(outcome);
            let result = unsafe { WaitForMultipleObjects(&[*worker.stop.0], false, INFINITE) };
            if result != WAIT_OBJECT_0 {
                return Err(windows::core::Error::from_thread().into());
            }
            close();
            Ok(())
        })
    }

    fn spawn(
        capture: impl FnOnce(&Shared, mpsc::Sender<FirstOpen>) -> AudioResult<()> + Send + 'static,
    ) -> AudioResult<Self> {
        let shared = Arc::new(Shared::new()?);
        let worker = shared.clone();
        let (ready, first_open) = mpsc::channel();
        std::thread::Builder::new()
            .name("mdcap-loopback".into())
            .spawn(move || {
                let _end = EndGuard {
                    ring: worker.ring.clone(),
                    failure: worker.failure.clone(),
                };
                worker.capture_ended(&capture(&worker, ready));
            })?;
        Ok(Self {
            shared,
            first_open,
            application: false,
        })
    }

    pub fn application_capture_failed(&self, reason: &str) {
        self.shared
            .silence_application(application_silence(Err(reason.to_owned().into())));
        self.request_stop();
    }

    pub fn await_first_open(&self, timeout: Duration) -> FirstOpen {
        match self.first_open.recv_timeout(timeout) {
            Ok(outcome) => outcome,
            Err(mpsc::RecvTimeoutError::Timeout) => FirstOpen::TimedOut,
            Err(mpsc::RecvTimeoutError::Disconnected) => FirstOpen::Unavailable,
        }
    }

    pub fn warn(&self) {
        self.shared.warn();
    }

    pub fn level(&self) -> Arc<Level> {
        self.shared.level.clone()
    }

    pub fn ring(&self) -> Ring {
        self.shared.ring.clone()
    }

    /// Latches the take's single device-change/unavailable warning.
    pub fn changed(&self) -> Arc<AtomicBool> {
        self.shared.changed.clone()
    }

    pub fn available(&self) -> Arc<AtomicBool> {
        self.shared.available.clone()
    }

    pub fn opened(&self) -> Arc<AtomicBool> {
        self.shared.opened.clone()
    }

    pub fn final_issue(&self) -> Option<FinalCaptureIssue> {
        *self
            .shared
            .final_issue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(feature = "test-hooks")]
    pub fn inject_final_drain_failure(&self) {
        self.shared.fail_final_drain.store(true, Ordering::Release);
    }

    pub fn failure(&self) -> Option<String> {
        self.shared
            .failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for RecoveringLoopback {
    fn drop(&mut self) {
        self.request_stop();
    }
}

impl RecoveringLoopback {
    pub fn request_stop(&self) {
        self.shared.stopping.store(true, Ordering::Release);
        self.shared.stop.signal();
    }
}

fn run_application(
    worker: &Shared,
    ready: mpsc::Sender<FirstOpen>,
    identity: mdcap_model::recording::ProcessIdentity,
    executable: Option<&str>,
) -> AudioResult<()> {
    use crate::process::{Process, activate};

    let result = in_audio_apartment(ComGuard::enter, || {
        let process = Process::verified(identity, executable)?;
        let client = activate(&process, identity.pid, worker.stop.handle())?;
        let Some(mut endpoint) = client.map(Endpoint::open_process).transpose()? else {
            return Ok(());
        };
        if worker.stopping() || !process.alive()? {
            return Ok(());
        }
        endpoint.start(&worker.ring)?;
        worker.ring.push(Entry::Endpoint {
            generation: 0,
            format: Some(endpoint.format),
        });
        worker.mark_open();
        let _ = ready.send(FirstOpen::Ready);
        let result = application_packets(worker, &process, &mut endpoint);
        if !worker.stopping() || result.is_err() || !process.alive().unwrap_or(false) {
            worker.silence_application(application_silence(result));
        }
        if let Err(error) = endpoint.stop()
            && process.alive().unwrap_or(false)
            && worker.stopping()
        {
            worker.silence_application(application_silence(Err(error.into())));
        }
        Ok(())
    });
    // A running source publishes its reason before entering native Stop.
    if !worker.stopping() && !worker.opened.load(Ordering::Acquire) {
        worker.silence_application(application_silence(result));
    }
    let _ = ready.send(FirstOpen::Unavailable);
    wait_for_stop(worker)
}

fn in_audio_apartment<T, E>(
    enter: impl FnOnce() -> Result<T, E>,
    run: impl FnOnce() -> AudioResult<()>,
) -> AudioResult<()>
where
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let _apartment = enter().map_err(Into::into)?;
    run()
}

fn application_silence(result: AudioResult<()>) -> String {
    use mdcap_model::recording::{APPLICATION_SOUND_EXITED, APPLICATION_SOUND_UNAVAILABLE};

    match result {
        Ok(()) => format!("{APPLICATION_SOUND_EXITED} Its audio is silent."),
        Err(error) => {
            format!("{APPLICATION_SOUND_UNAVAILABLE} ({error}). The audio track is silent.")
        }
    }
}

fn wait_for_stop(worker: &Shared) -> AudioResult<()> {
    // stopping is also checked because an earlier wait may have consumed the event.
    if worker.stopping()
        || unsafe { WaitForMultipleObjects(&[worker.stop.handle()], false, INFINITE) }
            == WAIT_OBJECT_0
    {
        Ok(())
    } else {
        Err(windows::core::Error::from_thread().into())
    }
}

fn application_packets(
    worker: &Shared,
    process: &crate::process::Process,
    endpoint: &mut Endpoint,
) -> AudioResult<()> {
    let events = [process.handle(), worker.stop.handle(), *endpoint.event];
    loop {
        match unsafe { WaitForMultipleObjects(&events, false, INFINITE) } {
            WAIT_OBJECT_0 => {
                // Exit wins a simultaneous packet event. Drain what was already queued.
                drain_application_tail(qpc_100ns()?, |cutoff| {
                    endpoint.drain_through(&worker.level, &worker.ring, Some(cutoff))
                })?;
                return Ok(());
            }
            status if status.0 == WAIT_OBJECT_0.0 + 1 => {
                let deadline = Instant::now() + FINAL_CAPTURE_WAIT;
                while process.alive()? && !endpoint.drain(&worker.level, &worker.ring)? {
                    if Instant::now() >= deadline {
                        *worker
                            .final_issue
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) =
                            Some(FinalCaptureIssue::TimedOut);
                        break;
                    }
                }
                return Ok(());
            }
            status if status.0 == WAIT_OBJECT_0.0 + 2 => {
                if let Err(error) = endpoint.drain(&worker.level, &worker.ring) {
                    return if process.alive()? {
                        Err(error.into())
                    } else {
                        Ok(())
                    };
                }
            }
            _ => return Err(windows::core::Error::from_thread().into()),
        }
    }
}

fn drain_application_tail(
    cutoff: u64,
    mut drain: impl FnMut((u64, Instant)) -> windows::core::Result<bool>,
) -> windows::core::Result<()> {
    let deadline = Instant::now() + Duration::from_millis(50);
    while Instant::now() < deadline && !drain((cutoff, deadline))? {}
    Ok(())
}

enum Wake {
    Packets,
    Reopen,
    Stop,
}

trait Capture {
    /// None means the system reports that no default endpoint exists.
    fn open(&mut self) -> AudioResult<Option<EndpointFormat>>;
    fn wait(&mut self, retry: Option<Duration>) -> AudioResult<Wake>;
    fn drain(&mut self) -> windows::core::Result<()>;
    fn final_drain(&mut self) -> windows::core::Result<()> {
        self.drain()
    }
    fn close(&mut self) -> windows::core::Result<()>;
}

fn finish_capture(capture: &mut impl Capture, shared: &Shared) -> AudioResult<()> {
    let drain = capture.final_drain();
    let stop = capture.close();
    let mut errors = drain.as_ref().err().into_iter().chain(stop.as_ref().err());
    let issue = if stop.is_ok()
        && drain
            .as_ref()
            .is_err_and(|e| e.code() == windows::core::HRESULT::from_win32(ERROR_TIMEOUT.0))
    {
        Some(FinalCaptureIssue::TimedOut)
    } else if (drain.is_err() || stop.is_err()) && errors.all(recoverable) {
        Some(FinalCaptureIssue::DeviceChanged)
    } else {
        None
    };
    *shared
        .final_issue
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = issue;
    let result = match (drain, stop) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(drain), Ok(())) => Err(format!("final packet drain failed: {drain}").into()),
        (Ok(()), Err(stop)) => Err(format!("WASAPI Stop failed: {stop}").into()),
        (Err(drain), Err(stop)) => {
            Err(format!("final packet drain failed: {drain}; WASAPI Stop failed: {stop}").into())
        }
    };
    // All final packet and Stop results are known. Release the consumer before
    // unregistering the take-wide MMDevice notification client.
    shared.capture_ended(&result);
    result
}

fn recoverable(error: &windows::core::Error) -> bool {
    matches!(
        error.code(),
        AUDCLNT_E_DEVICE_INVALIDATED
            | AUDCLNT_E_RESOURCES_INVALIDATED
            | AUDCLNT_E_SERVICE_NOT_RUNNING
    )
}

fn unsupported(error: &(dyn std::error::Error + 'static)) -> bool {
    error.is::<UnsupportedMixFormat>()
        || error
            .downcast_ref::<windows::core::Error>()
            .is_some_and(|error| error.code() == AUDCLNT_E_UNSUPPORTED_FORMAT)
}

fn recover(
    capture: &mut impl Capture,
    shared: &Shared,
    mut ready: Option<mpsc::Sender<FirstOpen>>,
) -> AudioResult<()> {
    let mut generation = 0;
    let mut missing = false;
    let initial_backoff = Duration::from_millis(250);
    let max_backoff = Duration::from_secs(5);
    let mut backoff = initial_backoff;
    while !shared.stopping() {
        let open = capture.open();
        if shared.stopping() {
            return finish_capture(capture, shared);
        }
        let retry = match open {
            Ok(Some(format)) => {
                eprintln!(
                    "record: loopback endpoint {generation} opened at {} Hz",
                    format.rate
                );
                shared.ring.push(Entry::Endpoint {
                    generation,
                    format: Some(format),
                });
                shared.mark_open();
                missing = false;
                backoff = initial_backoff;
                if let Some(ready) = ready.take() {
                    let _ = ready.send(FirstOpen::Ready);
                }
                None
            }
            unavailable => {
                if !missing {
                    // A successful first retry can coalesce the missing marker, but
                    // its generation still identifies the initial outage.
                    generation += 1;
                    if shared.opened.load(Ordering::Acquire) {
                        shared.warn();
                    }
                    shared.ring.push(Entry::Endpoint {
                        generation,
                        format: None,
                    });
                    missing = true;
                }
                if let Some(ready) = ready.take() {
                    let _ = ready.send(FirstOpen::Unavailable);
                }
                if let Err(error) = unavailable.as_ref()
                    && !unsupported(error.as_ref())
                {
                    eprintln!("record: reopening loopback in {backoff:?} ({error})");
                    let delay = backoff;
                    backoff = (backoff * 2).min(max_backoff);
                    Some(delay)
                } else {
                    backoff = initial_backoff;
                    None
                }
            }
        };

        loop {
            match capture.wait(retry)? {
                Wake::Packets => match capture.drain() {
                    Ok(()) => continue,
                    Err(error) if recoverable(&error) => {}
                    Err(error) => return Err(error.into()),
                },
                Wake::Reopen => {
                    // Keep packets already available from the old endpoint before closing it.
                    let _ = capture.drain();
                }
                Wake::Stop => {
                    return finish_capture(capture, shared);
                }
            }
            if !missing {
                generation += 1;
                missing = true;
                shared.available.store(false, Ordering::Release);
                shared.warn();
                shared.ring.push(Entry::Endpoint {
                    generation,
                    format: None,
                });
                shared.level.take();
            }
            if let Err(error) = capture.close() {
                eprintln!("record: retiring loopback endpoint ({error})");
            }
            break;
        }
    }
    Ok(())
}

// The callback never enters MMDevice/WASAPI, takes a lock, or waits. State, arrival and
// removal notifications also wake a recorder whose last open found no endpoint.
#[implement(IMMNotificationClient)]
struct Notifications(Arc<Event>);

impl IMMNotificationClient_Impl for Notifications_Impl {
    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender && role == eConsole {
            self.0.signal();
        }
        Ok(())
    }

    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        self.0.signal();
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.0.signal();
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.0.signal();
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, key: &PROPERTYKEY) -> windows::core::Result<()> {
        if key.fmtid == PKEY_AudioEngine_DeviceFormat.fmtid
            && key.pid == PKEY_AudioEngine_DeviceFormat.pid
        {
            self.0.signal();
        }
        Ok(())
    }
}

// Each endpoint owns its own disconnect event, so a retiring session cannot wake its
// replacement. A silent endpoint can disconnect without another packet-ready event.
#[implement(IAudioSessionEvents)]
struct SessionEvents(Arc<Event>);

impl IAudioSessionEvents_Impl for SessionEvents_Impl {
    fn OnSessionDisconnected(&self, _: AudioSessionDisconnectReason) -> windows::core::Result<()> {
        self.0.signal();
        Ok(())
    }

    fn OnDisplayNameChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnIconPathChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnSimpleVolumeChanged(&self, _: f32, _: BOOL, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnChannelVolumeChanged(
        &self,
        _: u32,
        _: *const f32,
        _: u32,
        _: *const GUID,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnGroupingParamChanged(&self, _: *const GUID, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnStateChanged(&self, _: AudioSessionState) -> windows::core::Result<()> {
        Ok(())
    }
}

struct Session {
    control: IAudioSessionControl,
    events: IAudioSessionEvents,
    disconnected: Arc<Event>,
}

impl Session {
    fn register(endpoint: &Endpoint) -> windows::core::Result<Self> {
        unsafe {
            let control: IAudioSessionControl = endpoint.client.GetService()?;
            let disconnected = Arc::new(Event::new()?);
            let events = SessionEvents(disconnected.clone()).into();
            control.RegisterAudioSessionNotification(&events)?;
            Ok(Self {
                control,
                events,
                disconnected,
            })
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .control
                .UnregisterAudioSessionNotification(&self.events);
        }
    }
}

struct Stream {
    session: Session,
    endpoint: Endpoint,
    id: Vec<u16>,
}

struct Wasapi<'a> {
    shared: &'a Shared,
    enumerator: IMMDeviceEnumerator,
    notifications: IMMNotificationClient,
    changed: Arc<Event>,
    stream: Option<Stream>,
}

impl<'a> Wasapi<'a> {
    fn new(shared: &'a Shared) -> windows::core::Result<Self> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let changed = Arc::new(Event::new()?);
            let notifications = Notifications(changed.clone()).into();
            enumerator.RegisterEndpointNotificationCallback(&notifications)?;
            Ok(Self {
                shared,
                enumerator,
                notifications,
                changed,
                stream: None,
            })
        }
    }

    fn default(&self) -> windows::core::Result<(IMMDevice, Vec<u16>)> {
        unsafe {
            let device = self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let id = device.GetId()?;
            let owned = id.as_wide().to_vec();
            CoTaskMemFree(Some(id.0.cast()));
            Ok((device, owned))
        }
    }
}

impl Capture for Wasapi<'_> {
    fn open(&mut self) -> AudioResult<Option<EndpointFormat>> {
        let (device, id) = match self.default() {
            Err(error) if error.code() == windows::core::HRESULT::from_win32(ERROR_NOT_FOUND.0) => {
                return Ok(None);
            }
            default => default?,
        };
        if self.shared.stopping() {
            return Ok(None);
        }
        let mut endpoint = Endpoint::open(&device)?;
        let session = Session::register(&endpoint)?;
        if self.shared.stopping() {
            return Ok(None);
        }
        endpoint.start(&self.shared.ring)?;
        let format = endpoint.format;
        self.stream = Some(Stream {
            session,
            endpoint,
            id,
        });
        Ok(Some(format))
    }

    fn wait(&mut self, retry: Option<Duration>) -> AudioResult<Wake> {
        let mut events = [
            *self.shared.stop.0,
            *self.changed.0,
            HANDLE::default(),
            HANDLE::default(),
        ];
        let len = if let Some(stream) = &self.stream {
            events[2] = *stream.session.disconnected.0;
            events[3] = *stream.endpoint.event;
            4
        } else {
            2
        };
        loop {
            let timeout = retry.map_or(INFINITE, |delay| delay.as_millis() as u32);
            let index = unsafe { WaitForMultipleObjects(&events[..len], false, timeout) };
            if index == WAIT_TIMEOUT {
                return Ok(Wake::Reopen);
            }
            match index.0 - WAIT_OBJECT_0.0 {
                0 => return Ok(Wake::Stop),
                1 if self
                    .stream
                    .as_ref()
                    .is_some_and(|stream| self.default().is_ok_and(|(_, id)| id == stream.id)) => {} // Invalidation and the associated default notification can race.
                1 | 2 => return Ok(Wake::Reopen),
                3 => return Ok(Wake::Packets),
                _ => return Err(windows::core::Error::from_thread().into()),
            }
        }
    }

    fn drain(&mut self) -> windows::core::Result<()> {
        if let Some(stream) = &mut self.stream {
            stream
                .endpoint
                .drain(&self.shared.level, &self.shared.ring)?;
        }
        Ok(())
    }

    fn final_drain(&mut self) -> windows::core::Result<()> {
        #[cfg(feature = "test-hooks")]
        if self.shared.fail_final_drain.load(Ordering::Acquire) {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "injected GetNextPacketSize failure",
            ));
        }
        if let Some(stream) = &mut self.stream {
            let deadline = Instant::now() + FINAL_CAPTURE_WAIT;
            while !stream
                .endpoint
                .drain(&self.shared.level, &self.shared.ring)?
            {
                if Instant::now() >= deadline {
                    return Err(windows::core::HRESULT::from_win32(ERROR_TIMEOUT.0).into());
                }
            }
        }
        Ok(())
    }

    fn close(&mut self) -> windows::core::Result<()> {
        if let Some(Stream {
            session, endpoint, ..
        }) = self.stream.take()
        {
            drop(session);
            endpoint.stop()?;
        }
        Ok(())
    }
}

impl Drop for Wasapi<'_> {
    fn drop(&mut self) {
        let _ = self.close();
        unsafe {
            let _ = self
                .enumerator
                .UnregisterEndpointNotificationCallback(&self.notifications);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MixFormat, Packet, to_stereo_f32};
    use std::{collections::VecDeque, time::Duration};

    #[test]
    fn cancellation_drops_capture_interfaces_before_exiting_com() {
        struct Lifetime<'a>(&'a std::cell::RefCell<Vec<&'static str>>, &'static str);
        impl Drop for Lifetime<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push(self.1);
            }
        }

        for cancelled_with_error in [false, true] {
            let dropped = std::cell::RefCell::new(Vec::new());
            let result = in_audio_apartment(
                || Ok::<_, windows::core::Error>(Lifetime(&dropped, "COM")),
                || {
                    let _client = Lifetime(&dropped, "client");
                    let _capture = Lifetime(&dropped, "capture");
                    if cancelled_with_error {
                        return Err("cancelled".into());
                    }
                    Ok(())
                },
            );
            assert_eq!(result.is_err(), cancelled_with_error);
            assert_eq!(*dropped.borrow(), ["capture", "client", "COM"]);
        }
    }

    #[test]
    fn process_exit_drains_the_queued_marker_but_stops_at_the_cutoff() {
        let mut queue = VecDeque::from([
            (900_000, 480, 0.25),
            (950_000, 480, 0.75),
            (1_050_000, 480, 1.0),
        ]);
        let mut played = Vec::new();
        drain_application_tail(1_000_000, |(cutoff, _)| {
            let Some((stamp, frames, value)) = queue.pop_front() else {
                return Ok(true);
            };
            let mut packet = Packet {
                frames,
                device_frame: 0,
                qpc: Some(stamp),
                discontinuity: false,
                silent: false,
                samples: vec![value; frames as usize * crate::CHANNELS],
            };
            crate::loopback::clip_at(&mut packet, stamp, cutoff, crate::RATE);
            if packet.frames != 0 {
                played.push((value, packet.frames));
            }
            Ok(packet.frames == 0)
        })
        .unwrap();
        assert_eq!(played, [(0.25, 480), (0.75, 240)]);
    }

    #[test]
    fn a_stale_process_identity_reports_silence_before_wasapi_activation() {
        let mut identity = crate::application_identity(std::process::id()).unwrap();
        identity.process.created_at += 1;
        let capture =
            RecoveringLoopback::start_application(identity.process, Some(identity.executable))
                .unwrap();
        assert_eq!(
            capture.await_first_open(Duration::from_secs(2)),
            FirstOpen::Unavailable
        );
        assert!(!capture.opened().load(Ordering::Acquire));
        assert!(!capture.ring().is_closed());
        let warning = capture.application_warning().unwrap();
        assert!(
            warning
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|detail| detail.contains("identity changed"))
        );
        let ring = capture.ring();
        ring.take();
        capture.request_stop();
        assert!(ring.wait(Duration::from_secs(2)).closed);
    }

    struct Fake<'a> {
        ring: &'a Ring,
        devices: VecDeque<AudioResult<Option<MixFormat>>>,
        wakes: VecDeque<Wake>,
        waits: Vec<Option<Duration>>,
        formats: VecDeque<u32>,
        open: Option<MixFormat>,
        invalidated: bool,
        closed: usize,
        stop_on_close: Option<&'a Shared>,
        stop_error: Option<windows::core::HRESULT>,
    }

    impl Capture for Fake<'_> {
        fn open(&mut self) -> AudioResult<Option<EndpointFormat>> {
            assert!(self.open.is_none());
            self.open = self
                .devices
                .pop_front()
                .expect("only open on an endpoint event")?;
            let Some(format) = self.open else {
                return Ok(None);
            };
            let rate = format.sample_rate;
            self.formats.push_back(rate);
            Ok(Some(EndpointFormat {
                rate,
                period: Duration::from_millis(10),
                delivery_latency: Duration::from_millis(210),
            }))
        }

        fn wait(&mut self, retry: Option<Duration>) -> AudioResult<Wake> {
            self.waits.push(retry);
            Ok(self.wakes.pop_front().unwrap())
        }

        fn drain(&mut self) -> windows::core::Result<()> {
            if std::mem::take(&mut self.invalidated) {
                return Err(AUDCLNT_E_DEVICE_INVALIDATED.into());
            }
            if let Some(format) = self.open {
                let samples = vec![0.25f32; format.channels.into()];
                self.ring.push(Entry::Packet(Packet {
                    frames: 1,
                    device_frame: 0,
                    qpc: Some(10_000_000),
                    discontinuity: false,
                    silent: false,
                    samples: to_stereo_f32(
                        &samples
                            .iter()
                            .flat_map(|sample| sample.to_le_bytes())
                            .collect::<Vec<_>>(),
                        &format,
                    ),
                }));
            }
            Ok(())
        }

        fn close(&mut self) -> windows::core::Result<()> {
            self.closed += usize::from(self.open.take().is_some());
            if let Some(shared) = self.stop_on_close {
                shared.stopping.store(true, Ordering::Release);
            }
            self.stop_error
                .take()
                .map_or(Ok(()), |error| Err(error.into()))
        }
    }

    #[test]
    fn first_open_timeout_keeps_capture_alive_without_a_warning() {
        let (release, blocked) = mpsc::channel();
        let capture = RecoveringLoopback::spawn(move |worker, ready| {
            blocked.recv()?;
            worker.ring.push(Entry::Endpoint {
                generation: 0,
                format: Some(EndpointFormat {
                    rate: 48_000,
                    period: Duration::from_millis(10),
                    delivery_latency: Duration::from_millis(210),
                }),
            });
            let _ = ready.send(FirstOpen::Ready);
            Ok(())
        })
        .unwrap();
        let readiness = capture.await_first_open(Duration::from_millis(5));
        let warned = capture.changed().load(Ordering::Acquire);
        release.send(()).unwrap();
        assert_eq!(readiness, FirstOpen::TimedOut);
        assert!(!warned);
        assert_eq!(
            capture.await_first_open(Duration::from_secs(1)),
            FirstOpen::Ready
        );
        assert!(matches!(
            capture.ring().take().as_slice(),
            [Entry::Endpoint {
                format: Some(_),
                ..
            }]
        ));
    }

    #[test]
    fn transient_open_uses_backoff_until_true_absence_or_success() {
        let shared = Shared::new().unwrap();
        let stereo = MixFormat {
            sample_rate: 48_000,
            channels: 2,
            bits: 32,
            float: true,
            channel_mask: 0,
        };
        let mut fake = Fake {
            ring: &shared.ring,
            devices: [
                Err("device in use".into()),
                Err("service starting".into()),
                Err("service starting".into()),
                Err("service starting".into()),
                Err("service starting".into()),
                Err("service starting".into()),
                Err("service starting".into()),
                Ok(None),
                Err("Initialize failed".into()),
                Ok(Some(stereo)),
            ]
            .into(),
            wakes: (0..9).map(|_| Wake::Reopen).chain([Wake::Stop]).collect(),
            waits: Vec::new(),
            formats: VecDeque::new(),
            open: None,
            invalidated: false,
            closed: 0,
            stop_on_close: None,
            stop_error: None,
        };
        recover(&mut fake, &shared, None).unwrap();
        let ms = |n| Some(Duration::from_millis(n));
        assert_eq!(
            fake.waits,
            [
                ms(250),
                ms(500),
                ms(1_000),
                ms(2_000),
                ms(4_000),
                ms(5_000),
                ms(5_000),
                None,
                ms(250),
                None
            ]
        );
        assert!(matches!(
            shared.ring.take().first(),
            Some(Entry::Endpoint {
                generation: 1,
                format: Some(_)
            })
        ));
    }

    #[test]
    fn final_drain_reports_the_device_error() {
        let shared = Shared::new().unwrap();
        let mut fake = Fake {
            ring: &shared.ring,
            devices: [Ok(Some(MixFormat {
                sample_rate: 48_000,
                channels: 2,
                bits: 32,
                float: true,
                channel_mask: 0,
            }))]
            .into(),
            wakes: [Wake::Stop].into(),
            waits: Vec::new(),
            formats: VecDeque::new(),
            open: None,
            invalidated: true,
            closed: 0,
            stop_on_close: None,
            stop_error: Some(AUDCLNT_E_DEVICE_INVALIDATED),
        };
        let failure = recover(&mut fake, &shared, None).unwrap_err().to_string();
        assert!(failure.contains("final packet drain failed"), "{failure}");
        assert!(failure.contains("WASAPI Stop failed"), "{failure}");
        assert_eq!(
            *shared.final_issue.lock().unwrap(),
            Some(FinalCaptureIssue::DeviceChanged)
        );
        assert_eq!(
            fake.closed, 1,
            "stop must run even if the final drain fails"
        );
    }

    #[test]
    fn unsupported_format_disarms_retries_until_the_next_notification() {
        let shared = Shared::new().unwrap();
        let supported = MixFormat {
            sample_rate: 48_000,
            channels: 2,
            bits: 32,
            float: true,
            channel_mask: 0,
        };
        let unsupported_mix = MixFormat {
            bits: 8,
            ..supported
        };
        let mut fake = Fake {
            ring: &shared.ring,
            devices: [
                Err("service starting".into()),
                Err(UnsupportedMixFormat(unsupported_mix).into()),
                Err(windows::core::Error::from(AUDCLNT_E_UNSUPPORTED_FORMAT).into()),
                Err("device in use".into()),
                Ok(Some(supported)),
            ]
            .into(),
            wakes: [
                Wake::Reopen,
                Wake::Reopen,
                Wake::Reopen,
                Wake::Reopen,
                Wake::Stop,
            ]
            .into(),
            waits: Vec::new(),
            formats: VecDeque::new(),
            open: None,
            invalidated: false,
            closed: 0,
            stop_on_close: None,
            stop_error: None,
        };
        let (ready, outcome) = mpsc::channel();
        recover(&mut fake, &shared, Some(ready)).unwrap();
        assert_eq!(outcome.try_recv(), Ok(FirstOpen::Unavailable));
        assert_eq!(
            fake.waits,
            [
                Some(Duration::from_millis(250)),
                None,
                None,
                Some(Duration::from_millis(250)),
                None,
            ]
        );
        assert!(shared.opened.load(Ordering::Acquire));
        assert!(
            !shared.changed.load(Ordering::Acquire),
            "recovered before the gate"
        );
    }

    #[test]
    fn cancelling_during_retirement_skips_the_next_open() {
        let shared = Shared::new().unwrap();
        let mut fake = Fake {
            ring: &shared.ring,
            devices: [Ok(Some(MixFormat {
                sample_rate: 48_000,
                channels: 2,
                bits: 32,
                float: true,
                channel_mask: 0,
            }))]
            .into(),
            wakes: [Wake::Reopen].into(),
            waits: Vec::new(),
            formats: VecDeque::new(),
            open: None,
            invalidated: false,
            closed: 0,
            stop_on_close: Some(&shared),
            stop_error: None,
        };
        recover(&mut fake, &shared, None).unwrap();
        assert_eq!(fake.formats, [48_000]);
        assert_eq!(fake.closed, 1);
    }

    #[test]
    fn invalidation_reopens_and_notification_recovers_an_empty_default() {
        let shared = Shared::new().unwrap();
        let stereo = MixFormat {
            sample_rate: 48_000,
            channels: 2,
            bits: 32,
            float: true,
            channel_mask: 0,
        };
        let mono = MixFormat {
            sample_rate: 44_100,
            channels: 1,
            ..stereo
        };
        let mut fake = Fake {
            ring: &shared.ring,
            devices: [Ok(Some(stereo)), Ok(None), Ok(Some(mono)), Ok(Some(stereo))].into(),
            // Packet delivery reports invalidation, a topology event makes the mono
            // default available, then another default change selects stereo again.
            wakes: [
                Wake::Packets,
                Wake::Reopen,
                Wake::Reopen,
                Wake::Packets,
                Wake::Stop,
            ]
            .into(),
            waits: Vec::new(),
            formats: VecDeque::new(),
            open: None,
            invalidated: true,
            closed: 0,
            stop_on_close: None,
            stop_error: None,
        };
        recover(&mut fake, &shared, None).unwrap();
        assert!(fake.devices.is_empty());
        assert_eq!(fake.formats, [48_000, 44_100, 48_000]);
        assert_eq!(fake.closed, 3);
        let entries = shared.ring.take();
        let generations: Vec<_> = entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Endpoint { generation, format } => Some((*generation, format.unwrap().rate)),
                Entry::Packet(packet) => {
                    assert_eq!(packet.samples, [0.25, 0.25]);
                    None
                }
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(generations, [(1, 44_100), (2, 48_000)]);
        assert!(shared.changed.load(Ordering::Acquire));
    }
}
