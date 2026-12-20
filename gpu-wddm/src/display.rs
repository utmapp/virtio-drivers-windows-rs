//! The sizes the host asks the scanouts to be, kept up to date from its display events and handed
//! to the display agent in user mode (see display_uapi.rs).
//!
//! The handler thread clears a display event and sets [`GpuChannel::display_changed`]; a thread
//! of its own here asks for the display info, since the handler thread is the one that answers
//! the request. A new size goes into the modes of its target before the agent hears of it, so the
//! mode the agent then sets is one the target has.

use core::{
    ptr::NonNull,
    sync::atomic::{
        AtomicBool,
        Ordering,
    },
};

use alloc::{
    boxed::Box,
    sync::{
        Arc,
        Weak,
    },
};

use smallvec::SmallVec;
use virtio_drivers::device::gpu;
use winresult::STATUS;

use wdk::{
    dxgkrnl::*,
    spin::SpinMutex,
    wdm::{
        HANDLE,
        KeEvent,
        KeThread,
        NtTime,
    },
};

use crate::adapter::NtStatus;
use crate::device::Device;
use crate::display_uapi::*;
use crate::function;
use crate::queue::GpuChannel;
use crate::vidpn::{MonitorMode, RefreshRate};

/// The smallest size a host request makes a target: below it, the desktop does not fit.
const MIN_SIZE: (u32, u32) = (640, 480);
/// The largest: a primary is a texture, and Direct3D textures go no larger.
const MAX_SIZE: (u32, u32) = (16384, 16384);

/// How often, and how long apart, the worker asks for display info the host did not give.
const RETRIES: u32 = 5;
const RETRY_MS: u32 = 1_000;

/// When the driver stops, it logs a warning if the worker has not finished after this time. That
/// only happens if the host does not answer the worker's request, or if a call into dxgkrnl hangs.
const STOP_WARNING_MS: u32 = 10_000;

#[derive(Clone, Copy, Debug)]
pub struct HostRequest {
    pub mode: MonitorMode,
    pub enabled: bool,
    pub generation: u32,
}

impl HostRequest {
    /// The size the host asks for in `info`, within the sizes a target takes; None when it shows
    /// nothing on the scanout.
    fn requested_mode(info: &gpu::DisplayOne) -> Option<MonitorMode> {
        let (width, height) = (info.rect.width, info.rect.height);
        if info.enabled == 0 || width == 0 || height == 0 {
            return None;
        }

        Some(MonitorMode {
            width: width.clamp(MIN_SIZE.0, MAX_SIZE.0),
            height: height.clamp(MIN_SIZE.1, MAX_SIZE.1),
        })
    }
}

/// A device's event, set when a request changes. The reference to the event is the driver's own,
/// so it stays valid when the process closes its handle; it is let go once the device is gone.
struct Listener {
    device: Weak<Device>,
    event: NonNull<KeEvent>,
}

unsafe impl Send for Listener {}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe { KeEvent::destroy(self.event) };
    }
}

pub struct HostDisplay {
    num_scanouts: u8,
    requests: [SpinMutex<Option<HostRequest>>; DISPLAY_MAX_TARGETS],
    refresh: [RefreshRate; DISPLAY_MAX_TARGETS],
    /// dxgkrnl has asked for the targets (QueryChildRelations): a monitor that comes or goes before
    /// that is in what QueryChildStatus answers.
    children_known: AtomicBool,
    /// For each target, whether we last told dxgkrnl that a monitor is connected.
    told: [AtomicBool; DISPLAY_MAX_TARGETS],
    listeners: SpinMutex<SmallVec<[Listener; 2]>>,
    stop: AtomicBool,
    chan: GpuChannel,
}

// As FlipTimerContext: the channel is shared between threads throughout the driver
unsafe impl Send for HostDisplay {}
unsafe impl Sync for HostDisplay {}

impl HostDisplay {
    /// Each target starts with what the host asked for in `infos`, the display info the driver
    /// started with, the same way refresh() takes it later; one the host shows nothing on, with
    /// its `preferred` mode. A scanout with no preferred mode has no target; the rate is the one
    /// every mode of the target has.
    pub fn new(chan: GpuChannel, num_scanouts: u8, infos: &[gpu::DisplayOne; DISPLAY_MAX_TARGETS],
               preferred: impl Fn(usize) -> Option<(MonitorMode, RefreshRate)>) -> Result<Arc<Self>, NtStatus> {
        let num_scanouts = num_scanouts.min(DISPLAY_MAX_TARGETS as u8);
        Ok(Arc::try_new(Self {
            num_scanouts,
            requests: core::array::from_fn(|scanout| SpinMutex::new(
                preferred(scanout).map(|(preferred, _)| match HostRequest::requested_mode(&infos[scanout]) {
                    Some(mode) => HostRequest { mode, enabled: true, generation: 0 },
                    None => HostRequest { mode: preferred, enabled: false, generation: 0 },
                })
            )),
            refresh: core::array::from_fn(|scanout| preferred(scanout).map_or(RefreshRate::DEFAULT, |(_, rate)| rate)),
            children_known: AtomicBool::new(false),
            told: core::array::from_fn(|_| AtomicBool::new(false)),
            listeners: SpinMutex::new(SmallVec::new()),
            stop: AtomicBool::new(false),
            chan,
        })?)
    }

    pub fn request(&self, scanout: usize) -> Option<HostRequest> {
        *self.requests.get(scanout)?.lock()
    }

    /// Whether the target has a monitor. It has one while the host shows the scanout, so a guest
    /// can end up without any monitor.
    pub fn connected(&self, scanout: usize) -> bool {
        self.request(scanout).is_some_and(|request| request.enabled)
    }

    /// Answers QueryChildStatus, and records the answer in `told`. Both happen while the request is
    /// locked. refresh() changes the request first and compares it with `told` afterwards, so if
    /// our answer becomes outdated, refresh() notices and tells dxgkrnl.
    pub fn child_status(&self, scanout: usize) -> bool {
        let Some(request) = self.requests.get(scanout) else {
            return false;
        };
        let request = request.lock();
        let connected = request.is_some_and(|request| request.enabled);
        self.told[scanout].store(connected, Ordering::Release);
        connected
    }

    pub fn set_children_known(&self) {
        self.children_known.store(true, Ordering::Release);
    }

    /// Asks the host for its display info and takes the sizes it asks for. Each new size is added
    /// to the source mode set of the target's monitor, then the listeners are told. Returns
    /// false if the host sent no info, or if dxgkrnl did not accept that a monitor was connected or
    /// disconnected. The caller has to try again then, because the host does not repeat its event.
    fn refresh(&self) -> bool {
        let infos = match self.chan.get_display_info() {
            Ok(infos) => infos,
            Err(e) => {
                error!("{}: failed to get the display info: {:?}", function!(), e);
                return false;
            },
        };

        let mut changed = false;
        for scanout in 0..self.num_scanouts as usize {
            let requested = HostRequest::requested_mode(&infos[scanout]);
            let new_mode = {
                let mut request = self.requests[scanout].lock();
                let Some(request) = request.as_mut() else {
                    continue;
                };

                let enabled = requested.is_some();
                changed |= request.enabled != enabled;
                request.enabled = enabled;

                match requested {
                    Some(mode) if (mode.width, mode.height) != (request.mode.width, request.mode.height) => {
                        request.mode = mode;
                        request.generation = request.generation.wrapping_add(1);
                        Some((mode, request.generation))
                    },
                    _ => None,
                }
            };

            let Some((mode, generation)) = new_mode else {
                continue;
            };

            info!("{}: scanout {}: the host asks for {}x{} (generation {})", function!(), scanout, mode.width, mode.height, generation);
            changed = true;

            if self.stop.load(Ordering::Acquire) {
                return true;
            }

            // No monitor yet: RecommendMonitorModes offers the size when one arrives
            if let Err(e) = self.chan.dxgk_interface().add_monitor_source_mode(scanout as _, &mode, self.refresh[scanout]) {
                warn!("{}: scanout {}: the monitor takes no {}x{}: {:?}", function!(), scanout, mode.width, mode.height, e);
            }
        }

        // After the new sizes are in the monitors' modes: a monitor that arrives takes its modes
        // from RecommendMonitorModes
        let mut done = true;
        if self.children_known.load(Ordering::Acquire) {
            for scanout in 0..self.num_scanouts as usize {
                let connected = self.connected(scanout);
                if self.told[scanout].load(Ordering::Acquire) == connected {
                    continue;
                }
                info!("{}: scanout {}: the host {} it", function!(), scanout, if connected { "shows" } else { "no longer shows" });
                match self.chan.dxgk_interface().indicate_child_status(scanout as _, connected) {
                    Ok(()) => self.told[scanout].store(connected, Ordering::Release),
                    Err(e) => {
                        error!("{}: scanout {}: failed to indicate the monitor's connection: {:?}", function!(), scanout, e);
                        done = false;
                    },
                }
            }
        }

        if changed {
            self.notify();
        }

        done
    }

    fn notify(&self) {
        let mut listeners = self.listeners.lock();
        listeners.retain(|listener| listener.device.strong_count() > 0);
        for listener in listeners.iter() {
            unsafe { listener.event.as_ref().set() };
        }
    }

    /// Registers `event`, a handle of the calling process, as `device`'s: the escape runs in the
    /// context of the process that sent it. There is no limit but the devices: an entry is far
    /// smaller than the device it belongs to and goes with it, and a limit would let any process
    /// keep the agent from registering.
    fn register(&self, device: &Arc<Device>, event: HANDLE) -> Result<(), NtStatus> {
        let event = KeEvent::from_usermode_handle(event)?;
        let listener = Listener { device: Arc::downgrade(device), event };

        let mut listeners = self.listeners.lock();
        listeners.retain(|listener| listener.device.strong_count() > 0);
        if let Some(existing) = listeners.iter_mut().find(|l| Weak::ptr_eq(&l.device, &listener.device)) {
            *existing = listener;
        } else {
            listeners.push(listener);
        }

        Ok(())
    }

    /// The ESCAPE_DISPLAY_TAG escape.
    pub fn escape(&self, escape: &mut DisplayEscape, device: Option<Arc<Device>>) -> Result<(), NtStatus> {
        if escape.event != 0 {
            let device = device.ok_or_else(|| {
                error!("{}: an event needs the escape's device", function!());
                NtStatus(STATUS::INVALID_PARAMETER)
            })?;
            self.register(&device, escape.event as usize as HANDLE)?;
        }

        escape.num_targets = self.num_scanouts as u32;
        escape.reserved = 0;
        for (scanout, target) in escape.targets.iter_mut().enumerate() {
            *target = match self.request(scanout) {
                Some(request) => DisplayTarget {
                    width: request.mode.width,
                    height: request.mode.height,
                    generation: request.generation,
                    flags: if request.enabled { DISPLAY_TARGET_CONNECTED } else { 0 },
                },
                None => DisplayTarget::default(),
            };
        }

        Ok(())
    }
}

/// The thread which takes the host's display events. Dropping it stops the thread and waits for it.
pub struct DisplayWorker {
    display: Arc<HostDisplay>,
    context: *mut Arc<HostDisplay>,
    thread: Option<KeThread>,
}

unsafe impl Send for DisplayWorker {}
unsafe impl Sync for DisplayWorker {}

impl DisplayWorker {
    pub fn start(display: Arc<HostDisplay>) -> Result<Self, NtStatus> {
        let context = Box::into_raw(Box::try_new(display.clone())?);
        let thread = match KeThread::spawn(Self::run, context) {
            Ok(thread) => thread,
            Err(e) => {
                drop(unsafe { Box::from_raw(context) });
                return Err(e.into());
            },
        };

        Ok(Self { display, context, thread: Some(thread) })
    }

    fn run(display: &mut Arc<HostDisplay>) {
        info!("running display worker thread");
        let mut retries = 0;
        loop {
            // Signalled from the start: the first pass takes a size asked for after the driver
            // read the display info. A pass the host gave no info for is tried again, a few times
            let timeout = if retries > 0 { NtTime::relative_ms(RETRY_MS) } else { NtTime::INFINITE };
            match display.chan.display_changed().wait(timeout) {
                Err(NtStatus(STATUS::TIMEOUT)) => {},
                Err(e) => error!("{}: failed to wait for a display event: {:?}", function!(), e),
                Ok(()) => retries = 0,
            }

            if display.stop.load(Ordering::Acquire) {
                return;
            }

            if display.refresh() {
                retries = 0;
            } else if retries < RETRIES {
                retries += 1;
            } else {
                error!("{}: giving up on the display info until the next display event", function!());
                retries = 0;
            }
        }
    }
}

impl Drop for DisplayWorker {
    fn drop(&mut self) {
        self.display.stop.store(true, Ordering::Release);
        self.display.chan.display_changed().set();

        // Never returns while the thread runs: the driver's image may go once the stop is done
        if let Some(thread) = self.thread.take() {
            if thread.join(NtTime::relative_ms(STOP_WARNING_MS)).is_err() {
                error!("{}: the display worker has not stopped in {} ms", function!(), STOP_WARNING_MS);
                let _ = thread.join(NtTime::INFINITE).inspect_err(|e|
                    error!("{}: failed to wait for the display worker: {:?}", function!(), e)
                );
            }
        }

        drop(unsafe { Box::from_raw(self.context) });
    }
}
