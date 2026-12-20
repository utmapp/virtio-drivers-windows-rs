//! The agent: sets the desktop mode of each target of the driver's adapters to the size the host
//! asks for.
//!
//! It sets a target's mode when the host asks for a new size, and never otherwise: a mode the
//! user picks stays until the host asks for another. When it starts, it takes up a size the host
//! asked for since the driver started; the size the driver started with is the one the host had
//! before anyone asked, and the configuration Windows restored for the monitor goes before it.

use std::{
    cell::Cell,
    ffi::c_void,
    mem::{size_of, zeroed},
    process::ExitCode,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};

use windows_sys::{
    core::GUID,
    Wdk::Graphics::Direct3D::*,
    Win32::{
        Devices::{
            DeviceAndDriverInstallation::*,
            Display::*,
        },
        Foundation::*,
        System::{
            RemoteDesktop::ProcessIdToSessionId,
            StationsAndDesktops::*,
            Threading::*,
        },
    },
};

use crate::display_uapi::*;
use crate::state;
use crate::{log_error, log_event, log_info};

/// The tag of the adapter info the driver gives for KMTQAITYPE_UMDRIVERPRIVATE, which starts with
/// it and the adapter's LUID (AdapterInfo in gpu-wddm/src/uapi.rs).
const ADAPTER_INFO_TAG: u64 = u64::from_ne_bytes(*b"VADAPINF");

/// DISPLAYCONFIG_PATH_MODE_IDX_INVALID: a path's mode the configuration does not give.
const MODE_IDX_INVALID: u32 = 0xFFFF_FFFF;

/// The interface class of display adapters, which dxgkrnl enables and disables with them.
const GUID_DEVINTERFACE_DISPLAY_ADAPTER: GUID = GUID::from_u128(0x5b45201d_f2f2_4f3b_85bb_30ff1f953599);

/// The host sends a display event for each step of a window being resized: the agent takes the
/// size once they stop coming for this long, or this long after the first at most.
const SETTLE: (Duration, Duration) = (Duration::from_millis(250), Duration::from_secs(2));

/// How long the agent leaves Windows to put back its saved layout after a monitor came or went.
const REPLUG_SETTLE: Duration = Duration::from_secs(3);

/// A mode that could not be set (the input desktop was switching, say) is tried again so often.
const RETRY: (Duration, u32) = (Duration::from_secs(1), 10);

fn session_id() -> u32 {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    session
}

fn luid_u64(luid: LUID) -> u64 {
    ((luid.HighPart as u32 as u64) << 32) | luid.LowPart as u64
}

/// One of the driver's adapters, with a device for the escape: the event it registers stays the
/// driver's to set for as long as the device exists.
struct Adapter {
    luid: LUID,
    handle: u32,
    device: u32,
    event: HANDLE,
    /// The generation of each target's request the agent has taken.
    taken: state::Taken,
    /// What the agent's state keeps of `taken`, which a request not set yet is not in, and of
    /// `enabled`.
    kept: state::Kept,
    /// Targets whose mode could not be set, and the tries left.
    pending: [u32; DISPLAY_MAX_TARGETS],
    /// Which targets had a monitor when the agent last looked.
    enabled: [bool; DISPLAY_MAX_TARGETS],
    /// After a monitor came or went, nothing is set before this: Windows puts its saved layout
    /// back in its own time, and a size set before that would be undone.
    settle_until: Option<Instant>,
}

impl Drop for Adapter {
    fn drop(&mut self) {
        unsafe {
            if self.device != 0 {
                D3DKMTDestroyDevice(&D3DKMT_DESTROYDEVICE { hDevice: self.device });
            }
            D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: self.handle });
            if !self.event.is_null() {
                CloseHandle(self.event);
            }
        }
    }
}

impl Adapter {
    fn is_ours(handle: u32, luid: LUID) -> bool {
        let mut info = [0u64; 128];
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: handle,
            Type: KMTQAITYPE_UMDRIVERPRIVATE,
            pPrivateDriverData: info.as_mut_ptr() as *mut c_void,
            PrivateDriverDataSize: size_of::<[u64; 128]>() as u32,
        };
        let status = unsafe { D3DKMTQueryAdapterInfo(&mut query) };
        status >= 0 && info[0] == ADAPTER_INFO_TAG && info[1] == luid_u64(luid)
    }

    /// Takes the adapter `info` names if it is the driver's; closes it otherwise.
    fn open(info: &D3DKMT_ADAPTERINFO) -> Option<Self> {
        if !Self::is_ours(info.hAdapter, info.AdapterLuid) {
            unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: info.hAdapter }) };
            return None;
        }

        let mut adapter = Self {
            luid: info.AdapterLuid,
            handle: info.hAdapter,
            device: 0,
            event: null_mut(),
            taken: [None; DISPLAY_MAX_TARGETS],
            kept: state::Kept::default(),
            pending: [0; DISPLAY_MAX_TARGETS],
            enabled: [false; DISPLAY_MAX_TARGETS],
            settle_until: None,
        };
        adapter.kept = state::load(luid_u64(adapter.luid));
        adapter.taken = adapter.kept.taken;
        adapter.enabled = adapter.kept.connected;

        let mut create: D3DKMT_CREATEDEVICE = unsafe { zeroed() };
        create.Anonymous.hAdapter = adapter.handle;
        let status = unsafe { D3DKMTCreateDevice(&mut create) };
        if status < 0 {
            log_error!("adapter {:#x}: failed to create a device: {:#x}", luid_u64(adapter.luid), status);
            return None;
        }
        adapter.device = create.hDevice;

        adapter.event = unsafe { CreateEventW(null(), FALSE, FALSE, null()) };
        if adapter.event.is_null() {
            log_error!("adapter {:#x}: failed to create an event: {}", luid_u64(adapter.luid), unsafe { GetLastError() });
            return None;
        }

        match adapter.query(true) {
            Ok(requests) => {
                log_event!("adapter {:#x}: {} targets", luid_u64(adapter.luid), requests.num_targets);
                Some(adapter)
            },
            Err(status) => {
                log_error!("adapter {:#x}: the driver has no display requests: {:#x}", luid_u64(adapter.luid), status);
                None
            },
        }
    }

    fn query(&self, register: bool) -> Result<DisplayEscape, NTSTATUS> {
        let mut data = DisplayEscape {
            tag: ESCAPE_DISPLAY_TAG,
            event: if register { self.event as usize as u64 } else { 0 },
            num_targets: 0,
            reserved: 0,
            targets: [DisplayTarget::default(); DISPLAY_MAX_TARGETS],
        };

        let mut escape: D3DKMT_ESCAPE = unsafe { zeroed() };
        escape.hAdapter = self.handle;
        escape.hDevice = self.device;
        escape.Type = D3DKMT_ESCAPE_DRIVERPRIVATE;
        escape.pPrivateDriverData = &mut data as *mut _ as *mut c_void;
        escape.PrivateDriverDataSize = size_of::<DisplayEscape>() as u32;

        let status = unsafe { D3DKMTEscape(&escape) };
        if status < 0 {
            return Err(status);
        }

        data.num_targets = data.num_targets.min(DISPLAY_MAX_TARGETS as u32);
        Ok(data)
    }

    /// Takes what the host asks for now. On the first pass over an adapter no agent has seen, it
    /// takes only what the host asked for after the driver started.
    fn sync(&mut self) -> Result<(), NTSTATUS> {
        let requests = self.query(false)?;
        let first = self.taken.iter().all(Option::is_none);

        // A monitor came or went: Windows puts back the layout it saved for the monitors there are
        // now, which the host's sizes go before, since nobody picked anything since
        let shown = requests.targets.map(|target| target.flags & DISPLAY_TARGET_CONNECTED != 0);
        let replugged = !first && shown[..requests.num_targets as usize] != self.enabled[..requests.num_targets as usize];
        self.enabled = shown;
        if replugged {
            self.settle_until = Some(Instant::now() + REPLUG_SETTLE);
        }
        let settling = self.settle_until.is_some_and(|until| Instant::now() < until);
        if !settling {
            self.settle_until = None;
        }

        for (target, request) in requests.targets[..requests.num_targets as usize].iter().enumerate() {
            let new = self.taken[target] != Some(request.generation);
            self.taken[target] = Some(request.generation);

            if (new && !(first && request.generation == 0)) || replugged {
                self.pending[target] = RETRY.1;
            }

            if self.pending[target] == 0 || settling {
                continue;
            }

            if request.flags & DISPLAY_TARGET_CONNECTED == 0 {
                self.pending[target] = 0;
                continue;
            }

            match set_mode(self.luid, target as u32, request.width, request.height) {
                Ok(()) => self.pending[target] = 0,
                Err(e) => {
                    self.pending[target] -= 1;
                    log_error!("adapter {:#x} target {}: failed to set {}x{} ({} tries left): {}",
                               luid_u64(self.luid), target, request.width, request.height, self.pending[target], e);
                },
            }
        }

        // A request is kept once it is set, or given up, and a monitor that came or went once the
        // sizes it made the agent set again are: what an agent exited before is taken by the next
        let done = |target: usize| self.pending[target] == 0 && !settling;
        let kept = state::Kept {
            taken: core::array::from_fn(|target| if done(target) { self.taken[target] } else { self.kept.taken[target] }),
            connected: core::array::from_fn(|target| if done(target) { self.enabled[target] } else { self.kept.connected[target] }),
        };
        if kept != self.kept {
            self.kept = kept;
            state::store(luid_u64(self.luid), &kept);
        }

        Ok(())
    }

    fn has_pending(&self) -> bool {
        self.pending.iter().any(|&tries| tries > 0)
    }
}

fn enumerate() -> Vec<Adapter> {
    loop {
        let mut enumerate = D3DKMT_ENUMADAPTERS2 { NumAdapters: 0, pAdapters: null_mut() };
        let status = unsafe { D3DKMTEnumAdapters2(&mut enumerate) };
        if status < 0 {
            log_error!("failed to count the adapters: {:#x}", status);
            return Vec::new();
        }

        let mut infos: Vec<D3DKMT_ADAPTERINFO> = vec![unsafe { zeroed() }; enumerate.NumAdapters as usize];
        enumerate.pAdapters = infos.as_mut_ptr();
        match unsafe { D3DKMTEnumAdapters2(&mut enumerate) } {
            // An adapter came between the two calls
            STATUS_BUFFER_TOO_SMALL => continue,
            status if status < 0 => {
                log_error!("failed to enumerate the adapters: {:#x}", status);
                return Vec::new();
            },
            _ => {},
        }

        // The adapters are open now: Adapter::open keeps the driver's and closes the others
        return infos[..enumerate.NumAdapters as usize].iter().filter_map(Adapter::open).collect();
    }
}

thread_local! {
    /// The desktop follow_input_desktop() last put the thread on, which is its to close.
    static INPUT_DESKTOP: Cell<HDESK> = const { Cell::new(null_mut()) };
}

/// The desktop the user sees, which SetDisplayConfig needs the thread to be on: the logon
/// desktop until someone logs on, the default desktop after.
fn follow_input_desktop() {
    unsafe {
        let desktop = OpenInputDesktop(0, FALSE, GENERIC_ALL);
        if desktop.is_null() {
            return;
        }

        if SetThreadDesktop(desktop) == 0 {
            CloseDesktop(desktop);
            return;
        }

        let previous = INPUT_DESKTOP.replace(desktop);
        if !previous.is_null() {
            CloseDesktop(previous);
        }
    }
}

fn query_config() -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), String> {
    loop {
        let (mut num_paths, mut num_modes) = (0u32, 0u32);
        let error = unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes) };
        if error != ERROR_SUCCESS {
            return Err(format!("GetDisplayConfigBufferSizes: {error}"));
        }

        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![unsafe { zeroed() }; num_paths as usize];
        let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![unsafe { zeroed() }; num_modes as usize];
        let error = unsafe {
            QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, paths.as_mut_ptr(), &mut num_modes, modes.as_mut_ptr(), null_mut())
        };
        match error {
            ERROR_SUCCESS => {
                paths.truncate(num_paths as usize);
                modes.truncate(num_modes as usize);
                return Ok((paths, modes));
            },
            // The configuration changed between the two calls
            ERROR_INSUFFICIENT_BUFFER => continue,
            _ => return Err(format!("QueryDisplayConfig: {error}")),
        }
    }
}

/// The path of `target` (a VidPN target, as CCD numbers them too) of the adapter, and the index
/// of its source mode.
fn find_path(paths: &[DISPLAYCONFIG_PATH_INFO], modes: &[DISPLAYCONFIG_MODE_INFO], luid: LUID, target: u32) -> Option<(usize, usize)> {
    let index = paths.iter().position(|path| {
        luid_u64(path.targetInfo.adapterId) == luid_u64(luid) && path.targetInfo.id == target
    })?;

    let source = unsafe { paths[index].sourceInfo.Anonymous.modeInfoIdx } as usize;
    if source >= modes.len() || modes[source].infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
        return None;
    }

    Some((index, source))
}

fn source_size(modes: &[DISPLAYCONFIG_MODE_INFO], source: usize) -> (u32, u32) {
    let mode = unsafe { &modes[source].Anonymous.sourceMode };
    (mode.width, mode.height)
}

/// A desktop in desktop coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// Gives `rects[resized]` the size `width`x`height` and moves the desktops beside it with its
/// edge. The edge that moves is the one away from the primary, which stays at (0, 0): a desktop
/// left of (above) it grows to the left (upwards). A desktop moves with the edge only when it lies
/// on the far side of that edge and along it, so one that touches only another side keeps its
/// place.
fn relayout(rects: &mut [Rect], resized: usize, width: i32, height: i32) {
    let old = rects[resized];
    let (dx, dy) = (width - old.width, height - old.height);
    let (leftward, upward) = (old.x < 0, old.y < 0);
    let new = Rect {
        x: if leftward { old.x - dx } else { old.x },
        y: if upward { old.y - dy } else { old.y },
        width,
        height,
    };
    // The spans along the edges, old and new together
    let rows = (old.y.min(new.y), (old.y + old.height).max(new.y + new.height));
    let columns = (old.x.min(new.x), (old.x + old.width).max(new.x + new.width));

    for (i, rect) in rects.iter_mut().enumerate() {
        if i == resized {
            continue;
        }
        let beside = rect.y < rows.1 && rect.y + rect.height > rows.0;
        let under = rect.x < columns.1 && rect.x + rect.width > columns.0;
        if beside && !leftward && rect.x >= old.x + old.width {
            rect.x += dx;
        }
        if beside && leftward && rect.x + rect.width <= old.x {
            rect.x -= dx;
        }
        if under && !upward && rect.y >= old.y + old.height {
            rect.y += dy;
        }
        if under && upward && rect.y + rect.height <= old.y {
            rect.y -= dy;
        }
    }
    rects[resized] = new;
}

/// Makes `width`x`height` the mode of the path of `target`.
fn set_mode(luid: LUID, target: u32, width: u32, height: u32) -> Result<(), String> {
    follow_input_desktop();

    let (mut paths, mut modes) = query_config()?;
    // A monitor the host just connected has no desktop until Windows gives it one; tried again
    // RETRY.1 times, which also leaves a target the user turned off alone after that
    let Some((index, source)) = find_path(&paths, &modes, luid, target) else {
        return Err("the target has no desktop".into());
    };

    // A duplicated target shares its source with another, whose size the host may ask otherwise:
    // the topology is the user's, and the source is left as it is
    let source_index = unsafe { paths[index].sourceInfo.Anonymous.modeInfoIdx };
    if paths.iter().filter(|path| unsafe { path.sourceInfo.Anonymous.modeInfoIdx } == source_index).count() > 1 {
        log_info!("adapter {:#x} target {}: duplicated, not resized", luid_u64(luid), target);
        return Ok(());
    }

    let current = source_size(&modes, source);
    if current == (width, height) {
        log_info!("adapter {:#x} target {}: already {}x{}", luid_u64(luid), target, width, height);
        return Ok(());
    }

    log_info!("adapter {:#x} target {}: {}x{} -> {}x{}", luid_u64(luid), target, current.0, current.1, width, height);

    // The new source mode, and no target mode: the best mode logic takes the target's mode of the
    // source's size (the driver's paths scale nothing), whose signal the driver derives
    unsafe {
        // The desktops beside the target move with its edge: GDI takes no gap or overlap between
        // them, and SetDisplayConfig rearranges a layout that has one in its own way
        let sources: Vec<usize> = (0..modes.len()).filter(|&i| modes[i].infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE).collect();
        let mut rects: Vec<Rect> = sources.iter().map(|&i| {
            let mode = &modes[i].Anonymous.sourceMode;
            Rect { x: mode.position.x, y: mode.position.y, width: mode.width as i32, height: mode.height as i32 }
        }).collect();
        let resized = sources.iter().position(|&i| i == source).unwrap();
        relayout(&mut rects, resized, width as i32, height as i32);
        for (&i, rect) in sources.iter().zip(&rects) {
            let mode = &mut modes[i].Anonymous.sourceMode;
            mode.position.x = rect.x;
            mode.position.y = rect.y;
            mode.width = rect.width as u32;
            mode.height = rect.height as u32;
        }

        let target_mode = paths[index].targetInfo.Anonymous.modeInfoIdx;
        if (target_mode as usize) < modes.len() && modes[target_mode as usize].infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET {
            modes.remove(target_mode as usize);
            for path in paths.iter_mut() {
                for mode in [&mut path.sourceInfo.Anonymous.modeInfoIdx, &mut path.targetInfo.Anonymous.modeInfoIdx] {
                    if *mode == target_mode {
                        *mode = MODE_IDX_INVALID;
                    } else if *mode != MODE_IDX_INVALID && *mode > target_mode {
                        *mode -= 1;
                    }
                }
            }
        }
    }

    // SDC_ALLOW_CHANGES is not given: for a size the target lacks, it sets the nearest one, which
    // the host would then take up as the size of its window
    let error = unsafe {
        SetDisplayConfig(paths.len() as u32, paths.as_ptr(), modes.len() as u32, modes.as_ptr(),
                         SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE)
    };
    if error != ERROR_SUCCESS as i32 {
        return Err(format!("SetDisplayConfig: {error}"));
    }

    let (paths, modes) = query_config()?;
    match find_path(&paths, &modes, luid, target).map(|(_, source)| source_size(&modes, source)) {
        Some(size) if size == (width, height) => Ok(()),
        other => Err(format!("the mode is {other:?} after SetDisplayConfig")),
    }
}

unsafe extern "system" fn on_adapter_change(_notify: HCMNOTIFICATION, context: *const c_void, action: CM_NOTIFY_ACTION,
                                            _data: *const CM_NOTIFY_EVENT_DATA, _size: u32) -> u32 {
    if action == CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL || action == CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL {
        unsafe { SetEvent(context as HANDLE) };
    }
    ERROR_SUCCESS
}

/// Waits until `event` has not been set for SETTLE.0 (or SETTLE.1 has passed).
fn settle(event: HANDLE) {
    let start = Instant::now();
    while start.elapsed() < SETTLE.1 {
        if unsafe { WaitForSingleObject(event, SETTLE.0.as_millis() as u32) } != WAIT_OBJECT_0 {
            break;
        }
    }
}

pub fn run() -> ExitCode {
    log_event!("agent running in session {}", session_id());

    let adapters_changed = unsafe { CreateEventW(null(), FALSE, FALSE, null()) };
    if adapters_changed.is_null() {
        log_error!("failed to create an event: {}", unsafe { GetLastError() });
        return ExitCode::FAILURE;
    }

    let mut filter: CM_NOTIFY_FILTER = unsafe { zeroed() };
    filter.cbSize = size_of::<CM_NOTIFY_FILTER>() as u32;
    filter.FilterType = CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE;
    filter.u.DeviceInterface.ClassGuid = GUID_DEVINTERFACE_DISPLAY_ADAPTER;
    let mut notification: HCMNOTIFICATION = null_mut();
    let result = unsafe { CM_Register_Notification(&filter, adapters_changed as *const c_void, Some(on_adapter_change), &mut notification) };
    if result != CR_SUCCESS {
        // Adapters that come later are not seen, the ones here are served
        log_error!("failed to register for adapter changes: {}", result);
    }

    // Enumerating again, for any display adapter that comes or goes, opens the adapters with what
    // the agent took of them before (state.rs)
    let mut adapters = enumerate();
    loop {
        // An adapter whose driver went away cannot be served: the driver is enumerated again
        let mut lost = false;
        for adapter in adapters.iter_mut() {
            if let Err(status) = adapter.sync() {
                log_error!("adapter {:#x}: lost: {:#x}", luid_u64(adapter.luid), status);
                lost = true;
            }
        }
        if lost {
            unsafe { SetEvent(adapters_changed) };
        }

        let mut handles = vec![adapters_changed];
        handles.extend(adapters.iter().map(|adapter| adapter.event));
        let timeout = if adapters.iter().any(Adapter::has_pending) { RETRY.0.as_millis() as u32 } else { INFINITE };

        let woken = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), FALSE, timeout) };
        match woken {
            WAIT_OBJECT_0 => {
                // dxgkrnl enables the interface before the driver has its displays
                settle(adapters_changed);
                adapters.clear();
                adapters = enumerate();
            },
            WAIT_TIMEOUT => {},
            WAIT_FAILED => {
                log_error!("failed to wait: {}", unsafe { GetLastError() });
                return ExitCode::FAILURE;
            },
            woken => {
                let index = (woken - WAIT_OBJECT_0) as usize;
                if index < handles.len() {
                    settle(handles[index]);
                }
            },
        }
    }
}
