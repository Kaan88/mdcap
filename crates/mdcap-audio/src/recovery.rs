use crate::{
    AudioResult, EndpointFormat, Entry, Level, Ring,
    loopback::{ComGuard, EndGuard, Endpoint},
};
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, PROPERTYKEY, WAIT_OBJECT_0},
        Media::Audio::*,
        System::{
            Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree},
            Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
        },
    },
    core::{BOOL, GUID, Owned, PCWSTR, implement},
};

struct Event(Owned<HANDLE>);

// SAFETY: The event remains owned for every wait and signal. Windows permits both across threads.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    fn new() -> windows::core::Result<Self> {
        unsafe { Ok(Self(Owned::new(CreateEventW(None, false, false, None)?))) }
    }

    fn signal(&self) {
        unsafe {
            let _ = SetEvent(*self.0);
        }
    }
}

/// The recorder's endpoint supervisor. The PCM consumer and media worker never join the
/// supervisor: even a stalled audio driver can only hold its own thread and resources.
pub struct RecoveringLoopback {
    shared: Arc<Shared>,
}

struct Shared {
    stop: Event,
    changed: Arc<AtomicBool>,
    level: Arc<Level>,
    ring: Ring,
    failure: Arc<Mutex<Option<String>>>,
}

impl RecoveringLoopback {
    pub fn start() -> AudioResult<Self> {
        let shared = Arc::new(Shared {
            stop: Event::new()?,
            changed: Arc::default(),
            level: Arc::default(),
            ring: Ring::new(crate::RATE as usize * 20),
            failure: Arc::default(),
        });
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("mdcap-loopback".into())
            .spawn(move || {
                let _end = EndGuard {
                    ring: worker.ring.clone(),
                    failure: worker.failure.clone(),
                };
                let result = (|| {
                    let _com = ComGuard::enter()?;
                    recover(&mut Wasapi::new(&worker)?, &worker)
                })();
                if let Err(error) = result {
                    *worker
                        .failure
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(error.to_string());
                }
            })?;
        Ok(Self { shared })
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
        self.shared.stop.signal();
    }
}

enum Wake {
    Packets,
    Reopen,
    Stop,
}

trait Capture {
    fn open(&mut self) -> AudioResult<EndpointFormat>;
    fn wait(&mut self) -> AudioResult<Wake>;
    fn drain(&mut self) -> windows::core::Result<()>;
    fn close(&mut self);
}

fn recover(capture: &mut impl Capture, shared: &Shared) -> AudioResult<()> {
    let mut generation = 0;
    let mut missing = false;
    loop {
        match capture.open() {
            Ok(format) => {
                eprintln!(
                    "record: loopback endpoint {generation} opened at {} Hz",
                    format.rate
                );
                shared.ring.push(Entry::Endpoint {
                    generation,
                    format: Some(format),
                });
                missing = false;
            }
            Err(error) => {
                eprintln!("record: waiting for a default render endpoint ({error})");
                if !missing {
                    shared.changed.store(true, Ordering::Release);
                    shared.ring.push(Entry::Endpoint {
                        generation,
                        format: None,
                    });
                    missing = true;
                }
            }
        }

        loop {
            match capture.wait()? {
                Wake::Packets => match capture.drain() {
                    Ok(()) => continue,
                    Err(error)
                        if matches!(
                            error.code(),
                            AUDCLNT_E_DEVICE_INVALIDATED
                                | AUDCLNT_E_RESOURCES_INVALIDATED
                                | AUDCLNT_E_SERVICE_NOT_RUNNING
                        ) => {}
                    Err(error) => return Err(error.into()),
                },
                Wake::Reopen => {
                    // Keep packets already available from the old endpoint before closing it.
                    let _ = capture.drain();
                }
                Wake::Stop => {
                    let _ = capture.drain();
                    capture.close();
                    return Ok(());
                }
            }
            if !missing {
                generation += 1;
                missing = true;
                shared.changed.store(true, Ordering::Release);
                shared.ring.push(Entry::Endpoint {
                    generation,
                    format: None,
                });
                shared.level.take();
            }
            capture.close();
            break;
        }
    }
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

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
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
    fn open(&mut self) -> AudioResult<EndpointFormat> {
        let (device, id) = self.default()?;
        let mut endpoint = Endpoint::open(&device)?;
        let session = Session::register(&endpoint)?;
        endpoint.start(&self.shared.ring)?;
        let format = endpoint.format;
        self.stream = Some(Stream {
            session,
            endpoint,
            id,
        });
        Ok(format)
    }

    fn wait(&mut self) -> AudioResult<Wake> {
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
            let index = unsafe { WaitForMultipleObjects(&events[..len], false, INFINITE) };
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

    fn close(&mut self) {
        if let Some(Stream {
            session, endpoint, ..
        }) = self.stream.take()
        {
            drop(session);
            let _ = endpoint.stop();
        }
    }
}

impl Drop for Wasapi<'_> {
    fn drop(&mut self) {
        self.close();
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

    struct Fake<'a> {
        ring: &'a Ring,
        devices: VecDeque<Option<MixFormat>>,
        wakes: VecDeque<Wake>,
        formats: VecDeque<u32>,
        open: Option<MixFormat>,
        invalidated: bool,
        closed: usize,
    }

    impl Capture for Fake<'_> {
        fn open(&mut self) -> AudioResult<EndpointFormat> {
            assert!(self.open.is_none());
            self.open = self
                .devices
                .pop_front()
                .expect("only open on an endpoint event");
            let rate = self.open.ok_or("no endpoint")?.sample_rate;
            self.formats.push_back(rate);
            Ok(EndpointFormat {
                rate,
                period: Duration::from_millis(10),
                delivery_latency: Duration::from_millis(210),
            })
        }

        fn wait(&mut self) -> AudioResult<Wake> {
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

        fn close(&mut self) {
            self.closed += usize::from(self.open.take().is_some());
        }
    }

    #[test]
    fn invalidation_reopens_and_notification_recovers_an_empty_default() {
        let shared = Shared {
            stop: Event::new().unwrap(),
            changed: Arc::default(),
            level: Arc::default(),
            ring: Ring::new(48_000),
            failure: Arc::default(),
        };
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
            devices: [Some(stereo), None, Some(mono), Some(stereo)].into(),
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
            formats: VecDeque::new(),
            open: None,
            invalidated: true,
            closed: 0,
        };
        recover(&mut fake, &shared).unwrap();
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
