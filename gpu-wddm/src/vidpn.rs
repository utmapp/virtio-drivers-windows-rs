use core::{
    ptr::{
        null_mut,
    },
    num::NonZero,
    fmt,
    ops::{
        Deref,
        DerefMut,
    },
    sync::atomic::{
        AtomicI64,
        AtomicPtr,
        AtomicBool,
        Ordering,
    },
};
use alloc::{
    vec::Vec,
    boxed::Box,
    sync::{
        Arc,
        Weak,
    },
};

use wdk::{
    dxgkrnl::*,
    wdm::{
        ExTimer,
        NtTime,
    },
    spin::SpinMutex,
    *,
};

use crate::allocation::*;
use crate::adapter::*;
use crate::queue::*;
use crate::atomic_weak::AtomicWeak;
use crate::*;
use crate::display::HostRequest;

use virtio_drivers::{
    BufferDirection,
    Dma,
    device::gpu,
};
use ::spin::mutex;
use zerocopy::*;
use crossbeam_queue::*;
use smallvec::SmallVec;

pub struct VidPnInterface(D3DKMDT_HVIDPN, *const DXGK_VIDPN_INTERFACE);

#[macro_export]
macro_rules! vidpn_call_status {
    ($op:tt $irql:ident | $self:ident . $func:ident ( $($args:expr),* )) => {{
        if let Some(func) = unsafe { (*$self.1).$func } {
            let result = wdm_call_status!($op $irql | func($self.0, $($args),*));
            result.map_err(|e| NtStatus(e))
        } else {
            error!(concat!("func ", stringify!($func), " is none"));
            Err(NtStatus(STATUS::INVALID_PARAMETER))
        }
    }};
}

impl VidPnInterface {
    pub fn new(handle: D3DKMDT_HVIDPN, interface: *const DXGK_VIDPN_INTERFACE) -> Self {
        trace!("{}: {:?}", function!(), handle);
        Self(handle, interface)
    }

    pub fn get_topology(&self) -> Result<VidPnTopologyInterface, NtStatus> {
        trace!("{}", function!());
        let mut handle: D3DKMDT_HVIDPNTOPOLOGY = null_mut();
        let mut interface: *const DXGK_VIDPNTOPOLOGY_INTERFACE = null_mut();
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnGetTopology(&mut handle as _, &mut interface as _))?;
        Ok(VidPnTopologyInterface::new(handle, interface))
    }

    pub fn acquire_source_mode_set(&self, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID) -> Result<VidPnSourceModeSetInterface, NtStatus> {
        trace!("{}", function!());
        let mut handle: D3DKMDT_HVIDPNSOURCEMODESET = null_mut();
        let mut interface: *const DXGK_VIDPNSOURCEMODESET_INTERFACE = null_mut();
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAcquireSourceModeSet(source, &mut handle as _, &mut interface as _))?;
        Ok(VidPnSourceModeSetInterface::new(handle, interface))
    }

    pub fn acquire_source_mode_set_autorelease(&self, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID) -> Result<VidPnSourceModeSetInterfaceGuard<'_>, NtStatus> {
        trace!("{}", function!());
        VidPnSourceModeSetInterfaceGuard::acquire(self, source)
    }

    pub fn release_source_mode_set(&self, set: VidPnSourceModeSetInterface) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnReleaseSourceModeSet(set.0))?;
        Ok(())
    }

    pub fn create_new_source_mode_set(&self, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID) -> Result<VidPnSourceModeSetInterface, NtStatus> {
        trace!("{}", function!());
        let mut handle: D3DKMDT_HVIDPNSOURCEMODESET = null_mut();
        let mut interface: *const DXGK_VIDPNSOURCEMODESET_INTERFACE = null_mut();
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnCreateNewSourceModeSet(source, &mut handle as _, &mut interface as _))?;
        Ok(VidPnSourceModeSetInterface::new(handle, interface))
    }

    pub fn create_new_source_mode_set_autorelease(&self, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID) -> Result<VidPnSourceModeSetInterfaceGuard<'_>, NtStatus> {
        trace!("{}", function!());
        VidPnSourceModeSetInterfaceGuard::create_new(self, source)
    }

    pub fn assign_source_mode_set(&self, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID, handle: D3DKMDT_HVIDPNSOURCEMODESET) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAssignSourceModeSet(source, handle))?;
        Ok(())
    }

    pub fn assign_source_mode_set_autorelease(&self, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID, mut source_mode_set_guard: VidPnSourceModeSetInterfaceGuard) -> Result<(), NtStatus> {
        trace!("{}", function!());
        let source_mode_set = source_mode_set_guard.take().unwrap();
        match self.assign_source_mode_set(source, source_mode_set.0) {
            Ok(()) => {
                trace!("{}: {:?}", function!(), source_mode_set.0);
                Ok(())
            },
            Err(e) => {
                source_mode_set_guard.0.replace(source_mode_set);
                Err(e)
            },
        }
    }

    pub fn acquire_target_mode_set(&self, source: D3DDDI_VIDEO_PRESENT_TARGET_ID) -> Result<VidPnTargetModeSetInterface, NtStatus> {
        trace!("{}", function!());
        let mut handle: D3DKMDT_HVIDPNTARGETMODESET = null_mut();
        let mut interface: *const DXGK_VIDPNTARGETMODESET_INTERFACE = null_mut();
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAcquireTargetModeSet(source, &mut handle as _, &mut interface as _))?;
        Ok(VidPnTargetModeSetInterface::new(handle, interface))
    }

    pub fn acquire_target_mode_set_autorelease(&self, target: D3DDDI_VIDEO_PRESENT_TARGET_ID) -> Result<VidPnTargetModeSetInterfaceGuard<'_>, NtStatus> {
        trace!("{}", function!());
        VidPnTargetModeSetInterfaceGuard::acquire(self, target)
    }

    pub fn release_target_mode_set(&self, set: VidPnTargetModeSetInterface) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnReleaseTargetModeSet(set.0))?;
        Ok(())
    }

    pub fn create_new_target_mode_set(&self, target: D3DDDI_VIDEO_PRESENT_TARGET_ID) -> Result<VidPnTargetModeSetInterface, NtStatus> {
        trace!("{}", function!());
        let mut handle: D3DKMDT_HVIDPNTARGETMODESET = null_mut();
        let mut interface: *const DXGK_VIDPNTARGETMODESET_INTERFACE = null_mut();
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnCreateNewTargetModeSet(target, &mut handle as _, &mut interface as _))?;
        Ok(VidPnTargetModeSetInterface::new(handle, interface))
    }

    pub fn create_new_target_mode_set_autorelease(&self, target: D3DDDI_VIDEO_PRESENT_TARGET_ID) -> Result<VidPnTargetModeSetInterfaceGuard<'_>, NtStatus> {
        trace!("{}", function!());
        VidPnTargetModeSetInterfaceGuard::create_new(self, target)
    }

    pub fn assign_target_mode_set(&self, target: D3DDDI_VIDEO_PRESENT_TARGET_ID, handle: D3DKMDT_HVIDPNTARGETMODESET) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAssignTargetModeSet(target, handle))?;
        Ok(())
    }

    pub fn assign_target_mode_set_autorelease(&self, target: D3DDDI_VIDEO_PRESENT_TARGET_ID, mut target_mode_set_guard: VidPnTargetModeSetInterfaceGuard) -> Result<(), NtStatus> {
        trace!("{}", function!());
        let target_mode_set = target_mode_set_guard.take().unwrap();
        match self.assign_target_mode_set(target, target_mode_set.0) {
            Ok(()) => {
                trace!("{}: {:?}", function!(), target_mode_set.0);
                Ok(())
            },
            Err(e) => {
                target_mode_set_guard.0.replace(target_mode_set);
                Err(e)
            },
        }
    }
}

pub struct VidPnTopologyInterface(D3DKMDT_HVIDPNTOPOLOGY, *const DXGK_VIDPNTOPOLOGY_INTERFACE);

impl VidPnTopologyInterface {
    pub fn new(handle: D3DKMDT_HVIDPNTOPOLOGY, interface: *const DXGK_VIDPNTOPOLOGY_INTERFACE) -> Self {
        trace!("{}: {:?}", function!(), handle);
        Self(handle, interface)
    }

    pub fn get_num_paths_from_source(&self, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID) -> Result<u64, NtStatus> {
        trace!("{}", function!());
        let mut num_paths: u64 = 0;
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnGetNumPathsFromSource(source, &mut num_paths as _))?;
        Ok(num_paths)
    }

    pub fn enum_path_targets_from_source(&self, source_id: D3DDDI_VIDEO_PRESENT_SOURCE_ID, index: u64) -> Result<D3DDDI_VIDEO_PRESENT_TARGET_ID, NtStatus> {
        trace!("{}", function!());
        let mut target_id = !0;
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnEnumPathTargetsFromSource(source_id, index as _, &mut target_id as _))?;
        Ok(target_id)
    }

    pub fn get_num_paths(&self) -> Result<u64, NtStatus> {
        trace!("{}", function!());
        let mut num_paths = 0;
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnGetNumPaths(&mut num_paths as _))?;
        Ok(num_paths)
    }

    pub fn acquire_path_info(&self, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID, target: D3DDDI_VIDEO_PRESENT_TARGET_ID) -> Result<Option<&'static D3DKMDT_VIDPN_PRESENT_PATH>, NtStatus> {
        trace!("{}", function!());
        let mut path_info: *mut D3DKMDT_VIDPN_PRESENT_PATH = null_mut();
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAcquirePathInfo(source, target, &mut path_info as *mut _ as *mut *const _))?;
        Ok(NonNull::new(path_info).and_then(|p| Some(unsafe { p.as_ref() })))
    }

    pub fn acquire_path_info_autorelease(&self, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID, target: D3DDDI_VIDEO_PRESENT_TARGET_ID) -> Result<VidPnPathInfoGuard<'_>, NtStatus> {
        trace!("{}", function!());
        VidPnPathInfoGuard::acquire(self, source, target)
    }

    pub fn release_path_info(&self, path_info: &D3DKMDT_VIDPN_PRESENT_PATH) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnReleasePathInfo(path_info))?;
        Ok(())
    }

    pub fn acquire_first_path_info(&self) -> Result<&'static D3DKMDT_VIDPN_PRESENT_PATH, NtStatus> {
        trace!("{}", function!());
        let mut path_info = null_mut();
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAcquireFirstPathInfo(&mut path_info as *mut _ as *mut *const _))?;
        Ok(NonNull::new(path_info).and_then(|p| Some(unsafe { p.as_ref() })).unwrap())
    }

    pub fn acquire_first_path_info_autorelease(&self) -> Result<Option<VidPnPathInfoGuard<'_>>, NtStatus> {
        trace!("{}", function!());
        VidPnPathInfoGuard::acquire_first(self)
    }

    pub fn acquire_next_path_info(&self, previous: &D3DKMDT_VIDPN_PRESENT_PATH) -> Result<Option<&'static D3DKMDT_VIDPN_PRESENT_PATH>, NtStatus> {
        trace!("{}", function!());
        let mut path_info = null_mut();
        match vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAcquireNextPathInfo(previous, &mut path_info as *mut _ as *mut *const _)) {
            Ok(()) => Ok(NonNull::new(path_info).and_then(|p| Some(unsafe { p.as_ref() }))),
            Err(NtStatus(STATUS::GRAPHICS_NO_MORE_ELEMENTS_IN_DATASET)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn acquire_next_path_info_autorelease(&self, current: &D3DKMDT_VIDPN_PRESENT_PATH) -> Result<Option<VidPnPathInfoGuard<'_>>, NtStatus> {
        VidPnPathInfoGuard::acquire_next(self, current)
    }

    pub fn update_path_support_info(&self, path: &D3DKMDT_VIDPN_PRESENT_PATH) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnUpdatePathSupportInfo(path))?;
        Ok(())
    }
}

pub struct VidPnPathInfoIter<'a> {
    current: Option<&'static D3DKMDT_VIDPN_PRESENT_PATH>,
    topology: &'a VidPnTopologyInterface,
}

impl<'a> VidPnPathInfoIter<'a> {
    pub fn new(topology: &'a VidPnTopologyInterface) -> Result<Self, NtStatus> {
        trace!("{}", function!());
        let current = Some(topology.acquire_first_path_info()?);

        Ok(Self {
            current,
            topology,
        })
    }

    pub fn try_next(&mut self) -> Result<Option<VidPnPathInfoGuard<'_>>, NtStatus> {
        trace!("{}", function!());
        let Some(current) = self.current.take() else {
            return Ok(None);
        };

        match self.topology.acquire_next_path_info(current) {
            Ok(Some(next)) => {
                self.current = Some(next);
                //let _ = self.current.replace(next);
                Ok(Some(VidPnPathInfoGuard(Some(current), self.topology)))
            },
            Ok(None) => {
                Ok(Some(VidPnPathInfoGuard(Some(current), self.topology)))
            },
            Err(e) => {
                let _ = self.topology.release_path_info(current).inspect_err(|e|
                    error!("{}: failed to release path info: {:?}", function!(), e)
                );
                //let _ = self.current.replace(current);
                Err(e)
            }
        }

        //if let Some(next) = self.topology.acquire_next_path_info(current)? {
        //    let _ = self.current.replace(next);
        //}
        //
        //Ok(Some(VidPnPathInfoGuard(Some(current), self.topology)))
    }
}

impl<'a> Drop for VidPnPathInfoIter<'a> {
    fn drop(&mut self) {
        if let Some(v) = self.current.take() {
            trace!("{}", function!());
            let _ = self.topology.release_path_info(v).inspect_err(|e|
                error!("{}: failed to release path info: {:?}", function!(), e)
            );
        }
    }
}

pub struct VidPnPathInfoGuard<'a>(Option<&'static D3DKMDT_VIDPN_PRESENT_PATH>, &'a VidPnTopologyInterface);

impl<'a> VidPnPathInfoGuard<'a> {
    pub fn acquire(topology: &'a VidPnTopologyInterface, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID, target: D3DDDI_VIDEO_PRESENT_TARGET_ID) -> Result<Self, NtStatus> {
        trace!("{}", function!());
        let Some(path_info) = topology.acquire_path_info(source, target)? else {
            error!("{}: failed to acquire path info for source {}, target {}: no path available", function!(), source, target);
            return Err(NtStatus(STATUS::GRAPHICS_INVALID_VIDPN_TOPOLOGY));
        };
        trace!("{}: {:?}", function!(), path_info as *const _ as HANDLE);
        Ok(Self(Some(path_info), topology))
    }

    pub fn acquire_first(topology: &'a VidPnTopologyInterface) -> Result<Option<Self>, NtStatus> {
        trace!("{}", function!());
        let first = topology.acquire_first_path_info()?;
        trace!("{}: {:?}", function!(), first as *const _ as HANDLE);
        Ok(Some(Self(Some(first), topology)))
    }

    pub fn acquire_next(topology: &'a VidPnTopologyInterface, current: &D3DKMDT_VIDPN_PRESENT_PATH) -> Result<Option<Self>, NtStatus> {
        trace!("{}", function!());
        let next = topology.acquire_next_path_info(current)?;
        if let Some(next) = next {
            trace!("{}: {:?}", function!(), next as *const _ as HANDLE);
            Ok(Some(Self(Some(next), topology)))
        } else {
            Ok(None)
        }
    }

    pub fn take(&mut self) -> Option<&'static D3DKMDT_VIDPN_PRESENT_PATH> {
        self.0.take()
    }
}

impl<'a> Drop for VidPnPathInfoGuard<'a> {
    fn drop(&mut self) {
        if let Some(v) = self.take() {
            trace!("{}: {:?}", function!(), v as *const _ as HANDLE);
            let _ = self.1.release_path_info(v).inspect_err(|e|
                error!("{}: failed to release path info: {:?}", function!(), e)
            );
        }
    }
}

impl<'a> Deref for VidPnPathInfoGuard<'a> {
    type Target = D3DKMDT_VIDPN_PRESENT_PATH;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}

pub struct VidPnSourceModeSetInterface(D3DKMDT_HVIDPNSOURCEMODESET, *const DXGK_VIDPNSOURCEMODESET_INTERFACE);

impl VidPnSourceModeSetInterface {
    pub fn new(handle: D3DKMDT_HVIDPNSOURCEMODESET, interface: *const DXGK_VIDPNSOURCEMODESET_INTERFACE) -> Self {
        trace!("{}: {:?}", function!(), handle);
        Self(handle, interface)
    }

    pub fn acquire_pinned_mode_info(&self) -> Result<Option<&'static D3DKMDT_VIDPN_SOURCE_MODE>, NtStatus> {
        trace!("{}", function!());
        let mut mode_info: *mut D3DKMDT_VIDPN_SOURCE_MODE = null_mut();
        match vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAcquirePinnedModeInfo(&mut mode_info as *mut _ as *mut *const _)) {
            Ok(()) => Ok(NonNull::new(mode_info).and_then(|m| Some(unsafe { m.as_ref() }))),
            Err(NtStatus(STATUS::GRAPHICS_MODE_NOT_PINNED)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn acquire_pinned_mode_info_autorelease(&self) -> Result<Option<VidPnSourceModeGuard<'_>>, NtStatus> {
        trace!("{}", function!());
        VidPnSourceModeGuard::acquire(self)
    }

    pub fn create_new_mode_info(&self) -> Result<&'static mut D3DKMDT_VIDPN_SOURCE_MODE, NtStatus> {
        trace!("{}", function!());
        let mut mode_info: *mut D3DKMDT_VIDPN_SOURCE_MODE = null_mut();
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnCreateNewModeInfo(&mut mode_info as *mut _ as *mut *mut _))?;

        Ok(NonNull::new(mode_info).and_then(|mut p| Some(unsafe { p.as_mut() })).unwrap())
    }

    pub fn create_new_mode_info_autorelease(&self) -> Result<VidPnSourceModeGuardMut<'_>, NtStatus> {
        trace!("{}", function!());
        VidPnSourceModeGuardMut::create_new(self)
    }

    pub fn release_mode_info(&self, mode_info: &D3DKMDT_VIDPN_SOURCE_MODE) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnReleaseModeInfo(mode_info as _))?;
        Ok(())
    }

    pub fn add_mode(&self, mode_info: &mut D3DKMDT_VIDPN_SOURCE_MODE) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAddMode(mode_info as _))?;
        Ok(())
    }

    pub fn add_mode_autorelease(&self, mut mode_info_guard: VidPnSourceModeGuardMut) -> Result<(), NtStatus> {
        trace!("{}", function!());
        let mode_info = mode_info_guard.take().unwrap();
        match self.add_mode(mode_info) {
            Ok(()) => {
                trace!("{}: {:?}", function!(), mode_info as *const _ as HANDLE);
                Ok(())
            },
            Err(NtStatus(STATUS::GRAPHICS_MODE_ALREADY_IN_MODESET)) => {
                // Already in set, release and continue
                mode_info_guard.0.replace(mode_info);
                Ok(())
            },
            Err(e) => {
                error!("{}: failed to add mode: {:?}", function!(), e);
                mode_info_guard.0.replace(mode_info);
                Err(e)
            }
        }
    }
}

pub struct VidPnSourceModeSetInterfaceGuard<'a>(Option<VidPnSourceModeSetInterface>, &'a VidPnInterface);

impl<'a> VidPnSourceModeSetInterfaceGuard<'a> {
    pub fn acquire(vidpn: &'a VidPnInterface, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID) -> Result<Self, NtStatus> {
        trace!("{}", function!());
        let source_mode_set = vidpn.acquire_source_mode_set(source)?;
        trace!("{}: {:?}", function!(), source_mode_set.0);
        Ok(Self(Some(source_mode_set), vidpn))
    }

    pub fn create_new(vidpn: &'a VidPnInterface, source: D3DDDI_VIDEO_PRESENT_SOURCE_ID) -> Result<Self, NtStatus> {
        trace!("{}", function!());
        let source_mode_set = vidpn.create_new_source_mode_set(source)?;
        trace!("{}: {:?}", function!(), source_mode_set.0);
        Ok(Self(Some(source_mode_set), vidpn))
    }

    pub fn take(&mut self) -> Option<VidPnSourceModeSetInterface> {
        self.0.take()
    }
}

impl<'a> Drop for VidPnSourceModeSetInterfaceGuard<'a> {
    fn drop(&mut self) {
        if let Some(v) = self.take() {
            trace!("{}: {:?}", function!(), v.0);
            let _ = self.1.release_source_mode_set(v).inspect_err(|e|
                error!("{}: failed to release source mode set: {:?}", function!(), e)
            );
        }
    }
}

impl<'a> Deref for VidPnSourceModeSetInterfaceGuard<'a> {
    type Target = VidPnSourceModeSetInterface;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}

pub struct VidPnSourceModeGuard<'a>(Option<&'static D3DKMDT_VIDPN_SOURCE_MODE>, &'a VidPnSourceModeSetInterface);

impl<'a> VidPnSourceModeGuard<'a> {
    pub fn acquire(source_mode_set: &'a VidPnSourceModeSetInterface) -> Result<Option<Self>, NtStatus> {
        trace!("{}", function!());
        if let Some(mode_info) = source_mode_set.acquire_pinned_mode_info()? {
            trace!("{}: {:?}", function!(), mode_info as *const _ as HANDLE);
            Ok(Some(Self(Some(mode_info), source_mode_set)))
        } else {
            Ok(None)
        }
    }

    pub fn create_new(source_mode_set: &'a VidPnSourceModeSetInterface) -> Result<Self, NtStatus> {
        trace!("{}", function!());
        let mode_info = source_mode_set.create_new_mode_info()?;
        trace!("{}: {:?}", function!(), mode_info as *const _ as HANDLE);
        Ok(Self(Some(mode_info), source_mode_set))
    }

    pub fn take(&mut self) -> Option<&'static D3DKMDT_VIDPN_SOURCE_MODE> {
        self.0.take()
    }

    pub fn resolution(&self) -> Option<(u32, u32)> {
        let mode = self.0.as_ref()?;
        if mode.Type != D3DKMDT_VIDPN_SOURCE_MODE_TYPE::D3DKMDT_RMT_GRAPHICS {
            return None
        }

        Some(unsafe { (mode.Format.Graphics.PrimSurfSize.cx, mode.Format.Graphics.PrimSurfSize.cy) })
    }
}

impl<'a> Drop for VidPnSourceModeGuard<'a> {
    fn drop(&mut self) {
        if let Some(v) = self.take() {
            trace!("{}: {:?}", function!(), v as *const _ as HANDLE);
            let _ = self.1.release_mode_info(v).inspect_err(|e|
                error!("{}: failed to release source mode info: {:?}", function!(), e)
            );
        }
    }
}

impl<'a> Deref for VidPnSourceModeGuard<'a> {
    type Target = D3DKMDT_VIDPN_SOURCE_MODE;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}

pub struct VidPnSourceModeGuardMut<'a>(Option<&'static mut D3DKMDT_VIDPN_SOURCE_MODE>, &'a VidPnSourceModeSetInterface);

impl<'a> VidPnSourceModeGuardMut<'a> {
    pub fn create_new(source_mode_set: &'a VidPnSourceModeSetInterface) -> Result<Self, NtStatus> {
        trace!("{}", function!());
        let mode_info = source_mode_set.create_new_mode_info()?;
        trace!("{}: {:?}", function!(), mode_info as *const _ as HANDLE);
        Ok(Self(Some(mode_info), source_mode_set))
    }

    pub fn take(&mut self) -> Option<&'static mut D3DKMDT_VIDPN_SOURCE_MODE> {
        self.0.take()
    }
}

impl<'a> Drop for VidPnSourceModeGuardMut<'a> {
    fn drop(&mut self) {
        if let Some(v) = self.take() {
            trace!("{}: {:?}", function!(), v as *const _ as HANDLE);
            let _ = self.1.release_mode_info(v).inspect_err(|e|
                error!("{}: failed to release source mode info: {:?}", function!(), e)
            );
        }
    }
}

impl<'a> Deref for VidPnSourceModeGuardMut<'a> {
    type Target = D3DKMDT_VIDPN_SOURCE_MODE;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}

impl<'a> DerefMut for VidPnSourceModeGuardMut<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().unwrap()
    }
}

pub struct VidPnTargetModeSetInterface(D3DKMDT_HVIDPNTARGETMODESET, *const DXGK_VIDPNTARGETMODESET_INTERFACE);

impl VidPnTargetModeSetInterface {
    pub fn new(handle: D3DKMDT_HVIDPNTARGETMODESET, interface: *const DXGK_VIDPNTARGETMODESET_INTERFACE) -> Self {
        trace!("{}: {:?}", function!(), handle);
        Self(handle, interface)
    }

    pub fn get_num_modes(&self) -> Result<u64, NtStatus> {
        trace!("{}", function!());
        let mut num_modes: u64 = 0;
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnGetNumModes(&mut num_modes as _))?;
        Ok(num_modes)
    }

    pub fn create_new_mode_info(&self) -> Result<&'static mut D3DKMDT_VIDPN_TARGET_MODE, NtStatus> {
        trace!("{}", function!());
        let mut mode_info: *mut D3DKMDT_VIDPN_TARGET_MODE = null_mut();
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnCreateNewModeInfo(&mut mode_info as _))?;
        Ok(NonNull::new(mode_info).and_then(|mut p| Some(unsafe { p.as_mut() })).unwrap())
    }

    pub fn acquire_pinned_mode_info(&self) -> Result<Option<&'static D3DKMDT_VIDPN_TARGET_MODE>, NtStatus> {
        trace!("{}", function!());
        let mut mode_info: *mut D3DKMDT_VIDPN_TARGET_MODE = null_mut();
        match vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAcquirePinnedModeInfo(&mut mode_info as *mut _ as *mut *const _)) {
            Ok(()) => Ok(NonNull::new(mode_info).and_then(|m| Some(unsafe { m.as_ref() }))),
            Err(NtStatus(STATUS::GRAPHICS_MODE_NOT_PINNED)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn acquire_pinned_mode_info_autorelease(&self) -> Result<Option<VidPnTargetModeGuard<'_>>, NtStatus> {
        trace!("{}", function!());
        VidPnTargetModeGuard::acquire(self)
    }

    pub fn create_new_mode_info_autorelease(&self) -> Result<VidPnTargetModeGuardMut<'_>, NtStatus> {
        trace!("{}", function!());
        VidPnTargetModeGuardMut::create_new(self)
    }

    pub fn add_mode(&self, mode_info: &mut D3DKMDT_VIDPN_TARGET_MODE) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAddMode(mode_info as _))?;
        Ok(())
    }

    pub fn release_mode_info(&self, mode_info: &D3DKMDT_VIDPN_TARGET_MODE) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnReleaseModeInfo(mode_info as _))?;
        Ok(())
    }

    pub fn add_mode_autorelease(&self, mut mode_info_guard: VidPnTargetModeGuardMut) -> Result<(), NtStatus> {
        trace!("{}", function!());
        let mode_info = mode_info_guard.take().unwrap();
        match self.add_mode(mode_info) {
            Ok(()) => {
                trace!("{}: {:?}", function!(), mode_info as *const _ as HANDLE);
                Ok(())
            },
            Err(NtStatus(STATUS::GRAPHICS_MODE_ALREADY_IN_MODESET)) => {
                // Already in set, release and continue
                mode_info_guard.0.replace(mode_info);
                Ok(())
            },
            Err(e) => {
                error!("{}: failed to add mode: {:?}", function!(), e);
                mode_info_guard.0.replace(mode_info);
                Err(e)
            }
        }
    }
}

pub struct VidPnTargetModeSetInterfaceGuard<'a>(Option<VidPnTargetModeSetInterface>, &'a VidPnInterface);

impl<'a> VidPnTargetModeSetInterfaceGuard<'a> {
    pub fn acquire(vidpn: &'a VidPnInterface, target: D3DDDI_VIDEO_PRESENT_TARGET_ID) -> Result<Self, NtStatus> {
        trace!("{}", function!());
        let target_mode_set = vidpn.acquire_target_mode_set(target)?;

        trace!("{}: {:?}", function!(), target_mode_set.0);
        Ok(Self(Some(target_mode_set), vidpn))
    }

    pub fn create_new(vidpn: &'a VidPnInterface, target: D3DDDI_VIDEO_PRESENT_TARGET_ID) -> Result<Self, NtStatus> {
        trace!("{}", function!());
        let target_mode_set = vidpn.create_new_target_mode_set(target)?;
        trace!("{}: {:?}", function!(), target_mode_set.0);
        Ok(Self(Some(target_mode_set), vidpn))
    }

    pub fn take(&mut self) -> Option<VidPnTargetModeSetInterface> {
        self.0.take()
    }
}

impl<'a> Drop for VidPnTargetModeSetInterfaceGuard<'a> {
    fn drop(&mut self) {
        if let Some(v) = self.take() {
            trace!("{}: {:?}", function!(), v.0);
            let _ = self.1.release_target_mode_set(v).inspect_err(|e|
                error!("{}: failed to release target mode set: {:?}", function!(), e)
            );
        }
    }
}

impl<'a> Deref for VidPnTargetModeSetInterfaceGuard<'a> {
    type Target = VidPnTargetModeSetInterface;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}

pub struct VidPnTargetModeGuard<'a>(Option<&'static D3DKMDT_VIDPN_TARGET_MODE>, &'a VidPnTargetModeSetInterface);

impl<'a> VidPnTargetModeGuard<'a> {
    pub fn acquire(target_mode_set: &'a VidPnTargetModeSetInterface) -> Result<Option<Self>, NtStatus> {
        trace!("{}", function!());
        if let Some(mode_info) = target_mode_set.acquire_pinned_mode_info()? {
            trace!("{}: {:?}", function!(), mode_info as *const _ as HANDLE);
            Ok(Some(Self(Some(mode_info), target_mode_set)))
        } else {
            Ok(None)
        }
    }

    pub fn create_new(target_mode_set: &'a VidPnTargetModeSetInterface) -> Result<Self, NtStatus> {
        trace!("{}", function!());
        let mode_info = target_mode_set.create_new_mode_info()?;
        trace!("{}: {:?}", function!(), mode_info as *const _ as HANDLE);
        Ok(Self(Some(mode_info), target_mode_set))
    }

    pub fn take(&mut self) -> Option<&'static D3DKMDT_VIDPN_TARGET_MODE> {
        self.0.take()
    }

    pub fn resolution(&self) -> Option<(u32, u32)> {
        let mode = self.0.as_ref()?;
        Some((mode.VideoSignalInfo.ActiveSize.cx, mode.VideoSignalInfo.ActiveSize.cy))
    }
}

impl<'a> Drop for VidPnTargetModeGuard<'a> {
    fn drop(&mut self) {
        if let Some(v) = self.take() {
            trace!("{}: {:?}", function!(), v as *const _ as HANDLE);
            let _ = self.1.release_mode_info(v).inspect_err(|e|
                error!("{}: failed to release target mode info: {:?}", function!(), e)
            );
        }
    }
}

impl<'a> Deref for VidPnTargetModeGuard<'a> {
    type Target = D3DKMDT_VIDPN_TARGET_MODE;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}

pub struct VidPnTargetModeGuardMut<'a>(Option<&'static mut D3DKMDT_VIDPN_TARGET_MODE>, &'a VidPnTargetModeSetInterface);

impl<'a> VidPnTargetModeGuardMut<'a> {
    pub fn create_new(target_mode_set: &'a VidPnTargetModeSetInterface) -> Result<Self, NtStatus> {
        trace!("{}", function!());
        let mode_info = target_mode_set.create_new_mode_info()?;
        trace!("{}: {:?}", function!(), mode_info as *const _ as HANDLE);
        Ok(Self(Some(mode_info), target_mode_set))
    }

    pub fn take(&mut self) -> Option<&'static mut D3DKMDT_VIDPN_TARGET_MODE> {
        self.0.take()
    }
}

impl<'a> Drop for VidPnTargetModeGuardMut<'a> {
    fn drop(&mut self) {
        if let Some(v) = self.take() {
            trace!("{}: {:?}", function!(), v as *const _ as HANDLE);
            let _ = self.1.release_mode_info(v).inspect_err(|e|
                error!("{}: failed to release target mode info: {:?}", function!(), e)
            );
        }
    }
}

impl<'a> Deref for VidPnTargetModeGuardMut<'a> {
    type Target = D3DKMDT_VIDPN_TARGET_MODE;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}

impl<'a> DerefMut for VidPnTargetModeGuardMut<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().unwrap()
    }
}

pub struct MonitorSourceModeSetInterface(D3DKMDT_HMONITORSOURCEMODESET, *const DXGK_MONITORSOURCEMODESET_INTERFACE);

impl MonitorSourceModeSetInterface {
    pub fn new(handle: D3DKMDT_HMONITORSOURCEMODESET, interface: *const DXGK_MONITORSOURCEMODESET_INTERFACE) -> Self {
        trace!("{}: {:?}", function!(), handle);
        Self(handle, interface)
    }

    pub fn get_num_modes(&self) -> Result<u64, NtStatus> {
        trace!("{}", function!());
        let mut num_modes: u64 = 0;
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnGetNumModes(&mut num_modes as _))?;
        Ok(num_modes)
    }

    pub fn create_new_mode_info(&self) -> Result<&'static mut D3DKMDT_MONITOR_SOURCE_MODE, NtStatus> {
        trace!("{}", function!());
        let mut mode_info: *mut D3DKMDT_MONITOR_SOURCE_MODE = null_mut();
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnCreateNewModeInfo(&mut mode_info as _))?;
        Ok(NonNull::new(mode_info).and_then(|mut p| Some(unsafe { p.as_mut() })).unwrap())
    }

    pub fn create_new_mode_info_autorelease(&self) -> Result<MonitorModeGuardMut<'_>, NtStatus> {
        trace!("{}", function!());
        MonitorModeGuardMut::create_new(self)
    }

    pub fn add_mode(&self, mode_info: &mut D3DKMDT_MONITOR_SOURCE_MODE) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnAddMode(mode_info as _))?;
        Ok(())
    }

    pub fn add_mode_autorelease(&self, mut mode_info_guard: MonitorModeGuardMut) -> Result<(), NtStatus> {
        trace!("{}", function!());
        let mode_info = mode_info_guard.take().unwrap();
        match self.add_mode(mode_info) {
            Ok(()) => {
                trace!("{}: {:?}", function!(), mode_info as *const _ as HANDLE);
                Ok(())
            },
            Err(NtStatus(STATUS::GRAPHICS_MODE_ALREADY_IN_MODESET)) => {
                // Already in set, release and continue
                trace!("{}: duplicate mode", function!());
                mode_info_guard.0.replace(mode_info);
                Ok(())
            },
            Err(e) => {
                error!("{}: failed to add mode: {:?}", function!(), e);
                mode_info_guard.0.replace(mode_info);
                Err(e)
            }
        }
    }

    pub fn release_mode_info(&self, mode_info: &mut D3DKMDT_MONITOR_SOURCE_MODE) -> Result<(), NtStatus> {
        trace!("{}", function!());
        vidpn_call_status!(<= PASSIVE_LEVEL | self.pfnReleaseModeInfo(mode_info as _))?;
        Ok(())
    }
}

pub struct MonitorModeGuardMut<'a>(Option<&'static mut D3DKMDT_MONITOR_SOURCE_MODE>, &'a MonitorSourceModeSetInterface);

impl<'a> MonitorModeGuardMut<'a> {
    pub fn create_new(source_mode_set: &'a MonitorSourceModeSetInterface) -> Result<Self, NtStatus> {
        trace!("{}", function!());
        let mode_info = source_mode_set.create_new_mode_info()?;

        trace!("{}: {:?}", function!(), mode_info as *const _ as HANDLE);
        Ok(Self(Some(mode_info), source_mode_set))
    }

    pub fn take(&mut self) -> Option<&'static mut D3DKMDT_MONITOR_SOURCE_MODE> {
        self.0.take()
    }
}

impl<'a> Drop for MonitorModeGuardMut<'a> {
    fn drop(&mut self) {
        if let Some(v) = self.take() {
            trace!("{}: {:?}", function!(), v as *const _ as HANDLE);
            let _ = self.1.release_mode_info(v).inspect_err(|e|
                error!("{}: failed to release source mode info: {:?}", function!(), e)
            );
        }
    }
}

impl<'a> Deref for MonitorModeGuardMut<'a> {
    type Target = D3DKMDT_MONITOR_SOURCE_MODE;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}

impl<'a> DerefMut for MonitorModeGuardMut<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().unwrap()
    }
}

pub fn check_vidpn_present_path(num_scanouts: u8, path: &D3DKMDT_VIDPN_PRESENT_PATH) -> Result<(), NtStatus> {
    trace!("{}", function!());
    if path.VidPnSourceId >= num_scanouts as _ {
        error!("{}: invalid source id: {:?} (max {})", function!(), path.VidPnSourceId, num_scanouts);
        return Err(NtStatus(STATUS::GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE));
    }

    if path.VidPnTargetId >= num_scanouts as _ {
        error!("{}: invalid target id: {:?} (max {})", function!(), path.VidPnTargetId, num_scanouts);
        return Err(NtStatus(STATUS::GRAPHICS_INVALID_VIDEO_PRESENT_TARGET));
    }

    if path.GammaRamp.Type != D3DDDI_GAMMARAMP_TYPE::D3DDDI_GAMMARAMP_DEFAULT {
        error!("{}: invalid gamma ramp type: {:?}", function!(), path.GammaRamp.Type);
        return Err(NtStatus(STATUS::GRAPHICS_GAMMA_RAMP_NOT_SUPPORTED));
    }
    match path.ContentTransformation.Scaling {
        D3DKMDT_VIDPN_PRESENT_PATH_SCALING::D3DKMDT_VPPS_IDENTITY |
        D3DKMDT_VIDPN_PRESENT_PATH_SCALING::D3DKMDT_VPPS_CENTERED |
        D3DKMDT_VIDPN_PRESENT_PATH_SCALING::D3DKMDT_VPPS_NOTSPECIFIED |
        D3DKMDT_VIDPN_PRESENT_PATH_SCALING::D3DKMDT_VPPS_UNINITIALIZED => {},
        _ => {
            error!("{}: invalid scaling: {:?}", function!(), path.ContentTransformation.Scaling);
            return Err(NtStatus(STATUS::GRAPHICS_VIDPN_MODALITY_NOT_SUPPORTED))
        },
    }
    match path.ContentTransformation.Rotation {
        D3DKMDT_VIDPN_PRESENT_PATH_ROTATION::D3DKMDT_VPPR_IDENTITY |
        D3DKMDT_VIDPN_PRESENT_PATH_ROTATION::D3DKMDT_VPPR_ROTATE90 |
        D3DKMDT_VIDPN_PRESENT_PATH_ROTATION::D3DKMDT_VPPR_NOTSPECIFIED |
        D3DKMDT_VIDPN_PRESENT_PATH_ROTATION::D3DKMDT_VPPR_UNINITIALIZED => {},
        _ => {
            error!("{}: invalid rotation: {:?}", function!(), path.ContentTransformation.Scaling);
            return Err(NtStatus(STATUS::GRAPHICS_VIDPN_MODALITY_NOT_SUPPORTED))
        },
    }
    match path.VidPnTargetColorBasis {
        D3DKMDT_COLOR_BASIS::D3DKMDT_CB_SCRGB |
        D3DKMDT_COLOR_BASIS::D3DKMDT_CB_UNINITIALIZED => {},
        _ => {
            error!("{}: invalid color basis: {:?}", function!(), path.VidPnTargetColorBasis);
            return Err(NtStatus(STATUS::GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE_MODE))
        },
    }
    Ok(())
}

pub fn check_vidpn_source_mode(source_mode: &D3DKMDT_VIDPN_SOURCE_MODE) -> Result<(), NtStatus> {
    trace!("{}", function!());
    if source_mode.Type != D3DKMDT_VIDPN_SOURCE_MODE_TYPE::D3DKMDT_RMT_GRAPHICS {
        error!("{}: invalid source mode type: {:?}", function!(), source_mode.Type);
        return Err(NtStatus(STATUS::GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE_MODE));
    }

    let graphics = unsafe { &source_mode.Format.Graphics };

    match graphics.ColorBasis {
        D3DKMDT_COLOR_BASIS::D3DKMDT_CB_SCRGB |
        D3DKMDT_COLOR_BASIS::D3DKMDT_CB_UNINITIALIZED => {},
        _ => {
            error!("{}: invalid color basis: {:?}", function!(), graphics.ColorBasis);
            return Err(NtStatus(STATUS::GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE_MODE))
        },
    }
    if graphics.PixelValueAccessMode != D3DKMDT_PIXEL_VALUE_ACCESS_MODE::D3DKMDT_PVAM_DIRECT {
        error!("{}: invalid pixel access mode: {:?}", function!(), graphics.PixelValueAccessMode);
        return Err(NtStatus(STATUS::GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE_MODE));
    }

    if !SOURCE_MODE_FORMATS.contains(&graphics.PixelFormat) {
        error!("{}: invalid pixel format: {:?}", function!(), graphics.PixelFormat);
        return Err(NtStatus(STATUS::GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE_MODE));
    }

    Ok(())
}

/// A refresh rate: `numerator` frames every `denominator` seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefreshRate {
    pub numerator: u32,
    pub denominator: u32,
}

impl RefreshRate {
    /// 60 Hz, for a scanout without an EDID or with one that has no usable timing. A QEMU display that does not know its
    /// rate does not get here: QEMU writes 75 Hz into the EDID then.
    pub const DEFAULT: Self = Self { numerator: 148500000, denominator: 2475000 };

    /// The rate of a timing whose pixel clock is a whole number of `clock_unit` Hz; None for one
    /// no display runs at. A whole number of Hz within a clock unit of it is taken for the rate:
    /// a generated EDID rounds the clock of a 120 Hz timing down to 119.998 Hz, and QEMU stores
    /// the clock of a DisplayID timing without taking one off, so it reads up to a whole unit
    /// above the rate.
    fn from_timing(pixel_clock_hz: u64, clock_unit: u64, h_total: u64, v_total: u64) -> Option<Self> {
        let frame = h_total.checked_mul(v_total).filter(|&f| f > 0)?;
        let whole = (pixel_clock_hz + frame / 2) / frame;
        // Before anything is narrowed to u32: a malformed timing can give any clock
        if !(23..=500).contains(&whole) {
            return None;
        }
        Some(if (whole * frame).abs_diff(pixel_clock_hz) <= clock_unit {
            Self { numerator: whole as u32, denominator: 1 }
        } else {
            Self::fit(pixel_clock_hz, frame)
        })
    }

    /// `n / d` in lowest terms, halved until both fit a u32.
    fn fit(mut n: u64, mut d: u64) -> Self {
        let (mut a, mut b) = (n, d);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        if a > 1 {
            n /= a;
            d /= a;
        }
        while n > u32::MAX as u64 || d > u32::MAX as u64 {
            n >>= 1;
            d = (d >> 1).max(1);
        }
        Self { numerator: n as u32, denominator: d as u32 }
    }

    /// A frame, in the 100 ns units of NtTime.
    pub fn frame_time(&self) -> i64 {
        (10_000_000u64 * self.denominator as u64 / self.numerator.max(1) as u64) as i64
    }

    pub fn rational(&self) -> D3DDDI_RATIONAL {
        D3DDDI_RATIONAL { Numerator: self.numerator, Denominator: self.denominator }
    }
}

/// The refresh rate of the host's display, from the preferred timing of the EDID it generates:
/// a detailed timing descriptor or, for a size too large for one, the detailed timing of a
/// DisplayID extension (type I in DisplayID 1.x, pixel clock in 10 kHz units; type VII in 2.x,
/// 1 kHz units; every field stored minus one). Read before normalize_host_edid() takes both out.
pub fn host_refresh_rate(edid: &gpu::Edid) -> Option<RefreshRate> {
    const BLOCK: usize = 128;
    const DISPLAYID: u8 = 0x70;
    const TYPE_I: u8 = 0x03;
    const TYPE_VII: u8 = 0x22;
    const TIMING: usize = 20;

    if let Ok(timing) = edid.preferred_timing() {
        return RefreshRate::from_timing(timing.pixel_clock_hz as u64, 10_000,
                                        (timing.h_active + timing.h_blank) as u64,
                                        (timing.v_active + timing.v_blank) as u64);
    }

    let size = (edid.size as usize).min(edid.data.len());
    if size < BLOCK {
        return None;
    }
    let field = |p: &[u8], at: usize| u16::from_le_bytes([p[at], p[at + 1]]) as u64 + 1;
    for block in 1..=edid.data[126] as usize {
        let Some(ext) = edid.data.get(block * BLOCK..(block + 1) * BLOCK).filter(|_| (block + 1) * BLOCK <= size) else {
            break;
        };
        if ext[0] != DISPLAYID {
            continue;
        }
        // The section: version, length, product type, extension count, then its data blocks
        let end = (5 + ext[2] as usize).min(BLOCK - 1);
        let mut at = 5;
        while at + 3 <= end {
            let (tag, len) = (ext[at], ext[at + 2] as usize);
            let payload = &ext[at + 3..(at + 3 + len).min(end)];
            if (tag == TYPE_I || tag == TYPE_VII) && payload.len() >= TIMING {
                let unit = if tag == TYPE_I { 10_000 } else { 1_000 };
                let clock = (payload[0] as u64 | (payload[1] as u64) << 8 | (payload[2] as u64) << 16) + 1;
                return RefreshRate::from_timing(clock * unit, unit,
                                                field(payload, 4) + field(payload, 6),
                                                field(payload, 12) + field(payload, 14));
            }
            at += 3 + len;
        }
    }
    None
}

/// Makes the host's EDID the same whatever the size of its window.
///
/// The host generates its EDID for the window as it is when the EDID is read: the image size,
/// the preferred timing and, for a size too large for a detailed timing descriptor, a DisplayID
/// extension in its place. Windows keeps a monitor's resolution and scaling under a key that
/// includes the EDID's checksum, so a start at another window size was a new monitor, with
/// neither. And Windows derives the scaling it recommends from the image size and the current
/// mode, so with the image size of one window the scaling followed every resize.
///
/// The preferred timing becomes a fixed 1024x768, the display descriptors follow it, the
/// extensions from the DisplayID block on go, and the image size is left undefined. The driver's
/// modes take the host's size from the display info and its rate from host_refresh_rate(), not
/// from here; the range limits go too, since those modes' line and pixel rates need not be in the
/// ranges the host gives for its own timings.
pub fn normalize_host_edid(edid: &mut gpu::Edid) {
    const BLOCK: usize = 128;
    const DESCRIPTORS: usize = 54;
    const DESCRIPTOR: usize = 18;
    const IMAGE_SIZE: usize = 21;
    const EXTENSIONS: usize = 126;
    const CHECKSUM: usize = 127;
    const DISPLAYID: u8 = 0x70;
    const DUMMY_TAG: u8 = 0x10;
    const RANGE_LIMITS_TAG: u8 = 0xFD;
    // 1024x768 at 60 Hz (VESA DMT), with no image size
    const PREFERRED: [u8; DESCRIPTOR] = [
        0x64, 0x19, 0x00, 0x40, 0x41, 0x00, 0x26, 0x30, 0x18, 0x88, 0x36, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x18,
    ];
    const DUMMY: [u8; DESCRIPTOR] = [0x00, 0x00, 0x00, DUMMY_TAG, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];

    let size = (edid.size as usize).min(edid.data.len());
    if size < BLOCK {
        return;
    }

    // The preferred timing, then the display descriptors (range limits, name, ...) in their
    // order, whichever slots the host put them in
    let mut descriptors = [DUMMY; 4];
    descriptors[0] = PREFERRED;
    let mut count = 1;
    for i in 0..4 {
        let descriptor = &edid.data[DESCRIPTORS + i * DESCRIPTOR..][..DESCRIPTOR];
        let is_timing = descriptor[0] != 0 || descriptor[1] != 0;
        if !is_timing && descriptor[3] != DUMMY_TAG && descriptor[3] != RANGE_LIMITS_TAG && count < 4 {
            descriptors[count].copy_from_slice(descriptor);
            count += 1;
        }
    }
    for (i, descriptor) in descriptors.iter().enumerate() {
        edid.data[DESCRIPTORS + i * DESCRIPTOR..][..DESCRIPTOR].copy_from_slice(descriptor);
    }

    let mut extensions = edid.data[EXTENSIONS] as usize;
    for block in 1..=extensions {
        if (block + 1) * BLOCK > size || edid.data[block * BLOCK] == DISPLAYID {
            extensions = block - 1;
            break;
        }
    }
    edid.data[EXTENSIONS] = extensions as u8;
    edid.size = ((extensions + 1) * BLOCK) as u32;

    edid.data[IMAGE_SIZE] = 0;
    edid.data[IMAGE_SIZE + 1] = 0;

    edid.data[CHECKSUM] = 0;
    let sum = edid.data[..BLOCK].iter().fold(0u8, |sum, &b| sum.wrapping_add(b));
    edid.data[CHECKSUM] = 0u8.wrapping_sub(sum);
}

/// Every resolution is a source mode in each of these formats. DXGI builds
/// IDXGIOutput::GetDisplayModeList() from the source modes: A8R8G8B8 gives the list for
/// B8G8R8A8_UNORM and its sRGB format, A8B8G8R8 the one for R8G8B8A8_UNORM and its sRGB format.
/// An application which asks for the format of its back buffer gets an empty list without the
/// second one.
pub const SOURCE_MODE_FORMATS: [D3DDDIFORMAT; 2] = [
    D3DDDIFORMAT::D3DDDIFMT_A8R8G8B8,
    D3DDDIFORMAT::D3DDDIFMT_A8B8G8R8,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorMode {
    pub width: u32,
    pub height: u32,
    // TODO
    //pub refresh_rate: (u32, u32), /* (numerator, denomenator) */
}

impl MonitorMode {
    /// The signal of the mode at `rate`, with no blanking: the line and pixel rates follow from
    /// the size, so every size has the rate the host's display runs at.
    pub fn fill_video_signal_info(&self, info: &mut D3DKMDT_VIDEO_SIGNAL_INFO, rate: RefreshRate) {
        info.VideoStandard = D3DKMDT_VIDEO_SIGNAL_STANDARD::D3DKMDT_VSS_OTHER;
        info.TotalSize.cx = self.width;
        info.TotalSize.cy = self.height;
        info.ActiveSize = info.TotalSize;
        info.VSyncFreq = rate.rational();
        info.HSyncFreq = RefreshRate::fit(rate.numerator as u64 * self.height as u64, rate.denominator as u64).rational();
        info.PixelRate = (rate.numerator as u64 * self.width as u64 * self.height as u64 / rate.denominator.max(1) as u64) as _;
        info.__bindgen_anon_1.ScanLineOrdering = D3DDDI_VIDEO_SIGNAL_SCANLINE_ORDERING::D3DDDI_VSSLO_PROGRESSIVE;
    }

    pub fn fill_monitor_source_mode(&self, info: &mut D3DKMDT_MONITOR_SOURCE_MODE, preferred: bool, rate: RefreshRate) {
        self.fill_video_signal_info(&mut info.VideoSignalInfo, rate);

        info.Origin = D3DKMDT_MONITOR_CAPABILITIES_ORIGIN::D3DKMDT_MCO_DRIVER;
        info.ColorBasis = D3DKMDT_COLOR_BASIS::D3DKMDT_CB_SRGB;
        info.ColorCoeffDynamicRanges.FirstChannel = 8;
        info.ColorCoeffDynamicRanges.SecondChannel = 8;
        info.ColorCoeffDynamicRanges.ThirdChannel = 8;
        info.ColorCoeffDynamicRanges.FourthChannel = 8;
        info.Preference = if preferred {
            D3DKMDT_MODE_PREFERENCE::D3DKMDT_MP_PREFERRED
        } else {
            D3DKMDT_MODE_PREFERENCE::D3DKMDT_MP_NOTPREFERRED
        };
    }

    pub fn fill_graphics_info(&self, info: &mut D3DKMDT_GRAPHICS_RENDERING_FORMAT, format: D3DDDIFORMAT) {
        info.PrimSurfSize.cx = self.width;
        info.PrimSurfSize.cy = self.height;
        info.VisibleRegionSize = info.PrimSurfSize;
        info.Stride = self.width * 4;
        info.PixelFormat = format;
        info.ColorBasis = D3DKMDT_COLOR_BASIS::D3DKMDT_CB_SCRGB;
        info.PixelValueAccessMode = D3DKMDT_PIXEL_VALUE_ACCESS_MODE::D3DKMDT_PVAM_DIRECT;
    }
}


pub struct FlipTimerContext {
    // The flip each scanout shows, which a vsync without a new flip repeats
    pub shown: [SpinMutex<ScanoutFlip>; 16],
    pub flipq: [Option<Arc<ArrayQueue<(Arc<Allocation>, ScanoutFlip)>>>; 16],
    pub current: [AtomicWeak<Allocation>; 16],
    pub num_scanouts: u8,
    pub vsync_enabled: AtomicBool,
    pub vsync_timestamp: AtomicI64,
    pub chan: GpuChannel,
    /// A frame of the primary's refresh rate, in 100 ns: one timer serves every scanout.
    pub frame_time: i64,
}

unsafe impl Send for FlipTimerContext {}

impl FlipTimerContext {
    fn has_scanout(&self, scanout: usize) -> bool {
        scanout < self.num_scanouts as usize
    }

    fn flip(&self) {
        let mut scanouts = [None; 16];
        let mut scanout_sent = false;

        for i in 0..self.num_scanouts as usize {
            let Some(q) = self.flipq[i].as_ref() else {
                continue;
            };

            let Some((alloc, flip)) = q.pop() else {
                if !self.chan.flips_pending(i as _) {
                    let flip = *self.shown[i].lock();

                    if let Some(alloc) = self.current[i].load(Ordering::Acquire).as_ref().and_then(Weak::upgrade) && alloc.take_dirty() {
                        if let Some(res_id) = alloc.id() && let Some(rect) = alloc.rect() {
                            if let Err(e) = self.chan.resource_flush_and_vsync(res_id, rect, i as _, flip) {
                                error!("{}: failed to flush resource: {:?}", function!(), e);
                                // Try again on the next tick rather than lose the write
                                alloc.mark_dirty();
                            } else {
                                // Report vsync when flush actually succeeds
                                continue;
                            }
                        } else {
                            error!("{}: unflushable resource: id {:?}, rect {:?}", function!(), alloc.id(), alloc.rect());
                        }
                    }
                    scanouts[i] = Some(flip);
                }
                continue;
            };

            *self.shown[i].lock() = flip;
            // The flip shows whatever was written to it so far
            alloc.take_dirty();
            self.current[i].swap(Some(Arc::downgrade(&alloc)), Ordering::Release);

            trace!("{}: alloc id {:?}: strong: {}, weak: {}", function!(), alloc.id(), Arc::strong_count(&alloc), Arc::weak_count(&alloc));
            trace!("{}: scanout {}: vsync {:?} for alloc {:?}", function!(), i, flip, alloc.id());

            let _ = VidPnOutput::scanout(i as _, &self.chan, &alloc, flip);
            scanout_sent = true;
        }

        if scanouts.iter().any(|flip| flip.is_some()) && self.vsync_enabled.load(Ordering::SeqCst) {
            let _ = self.chan.dxgk_interface().notify_interrupt_synchronized(Interrupt::VSync(scanouts)).inspect_err(|e|
                error!("{}: failed to notify about vsync: {:?}", function!(), e)
            );
        }

        if scanout_sent {
            self.chan.kick();
        } else {
            self.chan.kick_destroyed();
        }
    }
}

/*
impl Drop for FlipTimerContext {
    fn drop(&mut self) {
        for (addr, weak) in &mut self.addrs {
            let alloc = weak.swap(null_mut(), Ordering::SeqCst) as *const Allocation;
            if !alloc.is_null() {
                drop(unsafe { Weak::from_raw(alloc) });
            }
        }
    }
}
*/

pub struct FlipTimer {
    pub timer: ExTimer<FlipTimerContext>,
    pub inner: Box<FlipTimerContext>,
}

impl FlipTimer {
    pub fn try_new(data: FlipTimerContext) -> Result<Self, NtStatus> {
        let inner = Box::new(data);
        let timer = ExTimer::new_hires(|timer: &ExTimer<FlipTimerContext>, context: &FlipTimerContext| {
            //trace!("{}: flip", function!());
            let frame_dt = context.frame_time;

            let (now_ts, freq) = ke_query_performance_counter();
            let now = NtTime::performance_counter(now_ts, freq).0.unwrap();

            let expected = context.vsync_timestamp.fetch_add(frame_dt as _, Ordering::AcqRel) as i64;
            let delta = now - expected;

            let timeout = if frame_dt - delta > 0 {
                NtTime(Some(frame_dt - delta))
            } else {
                debug!("{}: timer missed too much, resyncing: now {}, delta {}", function!(), now, delta);
                context.vsync_timestamp.store(now + frame_dt, Ordering::Release);

                NtTime(Some(frame_dt))
            };

            let _ = timer.start_oneshot(timeout);

            context.flip();
        }, &*inner as *const _)?;

        Ok(Self {
            timer,
            inner,
        })
    }

    pub fn start(&self) -> Result<(), NtStatus> {
        let timeout = NtTime(Some(self.inner.frame_time));

        let (now_ts, freq) = ke_query_performance_counter();
        let timestamp = NtTime::performance_counter(now_ts, freq).0.unwrap() + timeout.0.unwrap();

        self.inner.vsync_timestamp.store(timestamp as _, Ordering::Release);
        Ok(self.timer.start_periodic(timeout, true)?)
    }

    /// The line a display of so many lines would be at, or None in the vertical blank. The host reports no scan
    /// position, so it follows from the time to the next vsync, with a twentieth of a frame as the vertical blank.
    pub fn scan_line(&self, height: u32) -> Option<u32> {
        let frame = self.inner.frame_time;
        let blank = frame / 20;

        let (now_ts, freq) = ke_query_performance_counter();
        let now = NtTime::performance_counter(now_ts, freq).0?;
        let next_vsync = self.inner.vsync_timestamp.load(Ordering::Acquire);

        // The vertical blank begins with the vsync
        let position = (now - next_vsync).rem_euclid(frame) - blank;
        (position >= 0).then(|| (position * height as i64 / (frame - blank)) as u32)
    }

    pub fn stop(&self) -> Result<(), NtStatus> {
        self.inner.vsync_timestamp.store(0, Ordering::Release);
        self.timer.cancel();
        Ok(())
    }
}

impl Drop for FlipTimer {
    fn drop(&mut self) {
        info!("{}: stopping flip timer", function!());
    }
}

#[repr(packed(4))]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Immutable, IntoBytes, KnownLayout, FromBytes)]
struct BGRA {
    b: u8,
    g: u8,
    r: u8,
    a: u8,
}

impl BGRA {
    fn read_from_prefix_into_u32(slice: &[u8]) -> u32 {
        BGRA::read_from_prefix(slice).unwrap().0.into()
    }
}

impl From<u32> for BGRA {
    fn from(pix: u32) -> Self {
        let b = ((pix >> (8 * 0)) & 0xFF) as u8;
        let g = ((pix >> (8 * 1)) & 0xFF) as u8;
        let r = ((pix >> (8 * 2)) & 0xFF) as u8;
        let a = ((pix >> (8 * 3)) & 0xFF) as u8;

        Self { b, g, r, a}
    }
}

impl Into<u32> for BGRA {
    fn into(self) -> u32 {
        ((self.a as u32) << (8 * 3)) |
        ((self.r as u32) << (8 * 2)) |
        ((self.g as u32) << (8 * 1)) |
        ((self.b as u32) << (8 * 0))
    }
}

pub struct Cursor {
    pixels: Framebuffer,
    hotspot: (u32, u32),
    position: (u32, u32),
    hidden: bool,
}

impl Cursor {
    const BACKGROUND:  u32 = 0x00000000;
    const FOREGROUND:  u32 = 0x00FFFFFF;
    const TRANSPARENT: u32 = 0x00000000;
    const OPAQUE:      u32 = 0xFF000000;
    const INVERTED:    u32 = 0x80000000;

    pub fn try_new(chan: &GpuChannel, width: u32, height: u32, x_hot: u32, y_hot: u32, x: u32, y: u32) -> Result<Self, NtStatus> {
        // A8R8G8B8UNORM
        let pixels = Framebuffer::try_new(chan, width, height, gpu::Format::B8G8R8A8UNORM)?;
        let hotspot = (x_hot, y_hot);
        let position = (x, y);
        let hidden = false;

        Ok(Self {
            pixels,
            hotspot,
            position,
            hidden,
        })
    }

    fn set_position(&mut self, x: u32, y: u32) {
        self.position = (x, y);
    }

    fn set_hotspot(&mut self, x_hot: u32, y_hot: u32) {
        self.hotspot = (x_hot, y_hot);
    }

    fn apply_offset(&mut self, x_off: u32, y_off: u32) {
        self.hotspot.0 += x_off;
        self.position.0 = self.position.0.saturating_sub(x_off);

        self.hotspot.1 += y_off;
        self.position.1 = self.position.1.saturating_sub(y_off);
    }

    fn write_bgra(&mut self, src: &[u8], src_stride: usize) {
        let dst_stride = (self.pixels.width as usize) * self.pixels.format.stride();
        let rows = src.len() / src_stride;
        let pixels = self.pixels.pixels.as_mut();

        for row in 0..rows {
            pixels[row * dst_stride..row * dst_stride + src_stride].copy_from_slice(&src[row * src_stride..(row + 1) * src_stride]);
        }
    }

    fn mono_offset(&self, mask: &[u8], mask_stride: usize) -> (usize, usize) {
        let dst_w = self.pixels.width as usize;
        let dst_h = self.pixels.height as usize;
        let w = mask_stride * 8;
        let h = mask.len() / (mask_stride * 2);

        let and_mask = &mask[..mask.len() / 2];
        let xor_mask = &mask[mask.len() / 2..];

        let mut x_off = 0;
        let mut y_off = 0;

        let mut x_max = 0;
        let mut y_max = 0;

        for y in 0..h {
            let mut bit = 0x80u8;
            for x in 0..w {
                let byte_idx = y * mask_stride + x / 8;
                let and = (and_mask[byte_idx] & bit) != 0;
                let xor = (xor_mask[byte_idx] & bit) != 0;

                if and && xor {
                    if x == 0 {
                        x_off = 1;
                    } else {
                        x_max = core::cmp::max(x_max, x);
                    }

                    if y == 0 {
                        y_off = 1;
                    } else {
                        y_max = core::cmp::max(y_max, y);
                    }
                }

                bit >>= 1;
                if bit == 0 {
                    bit = 0x80;
                }
            }
        }

        /* TODO: how to handle this better? We need to offset the cursor to make the outline fit,
         * but this will cut off the outline on the other side instead. */
        if x_max + x_off + 1 >= dst_w {
            x_off = 0;
        }
        if y_max + y_off + 1 >= dst_h {
            y_off = 0;
        }

        (x_off, y_off)
    }

    fn write_mono(&mut self, mask: &[u8], mask_stride: usize) {
        let (x_off, y_off) = self.mono_offset(mask, mask_stride);
        self.apply_offset(x_off as _, y_off as _);

        let dst_w = self.pixels.width as usize;
        let dst_h = self.pixels.height as usize;
        let w = mask_stride * 8;
        let h = mask.len() / (mask_stride * 2);
        let pixels = self.pixels.pixels.as_mut();
        pixels.fill(0);

        let and_mask = &mask[..mask.len() / 2];
        let xor_mask = &mask[mask.len() / 2..];

        //info!("{}: and: {:?}", function!(), and_mask);
        //info!("{}: xor: {:?}", function!(), xor_mask);
        //info!("{}: dst_w {}, w {}, h {}", function!(), dst_w, w, h);

        let mut has_inverted = false;

        for y in 0..h {
            let mut bit = 0x80u8;
            for x in 0..w {
                let byte_idx = y * mask_stride + x / 8;
                let and = (and_mask[byte_idx] & bit) != 0;
                let xor = (xor_mask[byte_idx] & bit) != 0;

                let pix = if and {
                    if xor {
                        has_inverted = true;
                        Self::INVERTED
                    } else {
                        Self::TRANSPARENT
                    }
                } else {
                    if xor {
                        Self::OPAQUE | Self::FOREGROUND
                    } else {
                        Self::OPAQUE | Self::BACKGROUND
                    }
                };

                if (x + x_off < dst_w) && (y + y_off < dst_h) {
                    BGRA::from(pix).write_to_prefix(&mut pixels[((y + y_off) * dst_w + (x + x_off)) * 4..]).unwrap();
                }

                bit >>= 1;
                if bit == 0 {
                    bit = 0x80;
                }
            }
        }

        if has_inverted {
            for y in 0..h {
                for x in 0..w {
                    let idx = y * dst_w + x;
                    if BGRA::read_from_prefix_into_u32(&pixels[idx * 4..]) != Self::TRANSPARENT {
                        continue;
                    }

                    let has_inverted_neighbor =
                        (x     > 0 && BGRA::read_from_prefix_into_u32(&pixels[(idx - 1    ) * 4..]) == Self::INVERTED) ||
                        (x + 1 < w && BGRA::read_from_prefix_into_u32(&pixels[(idx + 1    ) * 4..]) == Self::INVERTED) ||
                        (y > 0     && BGRA::read_from_prefix_into_u32(&pixels[(idx - dst_w) * 4..]) == Self::INVERTED) ||
                        (y + 1 < h && BGRA::read_from_prefix_into_u32(&pixels[(idx + dst_w) * 4..]) == Self::INVERTED);

                    if has_inverted_neighbor {
                        BGRA::from(Self::OPAQUE | Self::BACKGROUND).write_to_prefix(&mut pixels[idx * 4..]).unwrap();
                    }
                }
            }

            for y in 0..h {
                for x in 0..w {
                    let idx = y * dst_w + x;
                    if BGRA::read_from_prefix_into_u32(&pixels[idx * 4..]) == Self::INVERTED {
                        BGRA::from(Self::OPAQUE | Self::FOREGROUND).write_to_prefix(&mut pixels[idx * 4..]).unwrap();
                    }
                }
            }
        }
    }

    fn masked_color_offset(&self, masked_color: &[u8], mask_stride: usize) -> (usize, usize) {
        let dst_w = self.pixels.width as usize;
        let dst_h = self.pixels.height as usize;
        let w = mask_stride / 4;
        let h = masked_color.len() / mask_stride;

        let mut x_off = 0;
        let mut y_off = 0;

        let mut x_max = 0;
        let mut y_max = 0;

        for y in 0..h {
            for x in 0..w {
                let b = masked_color[y * mask_stride + x * 4 + 0];
                let g = masked_color[y * mask_stride + x * 4 + 1];
                let r = masked_color[y * mask_stride + x * 4 + 2];
                let mask = masked_color[y * mask_stride + x * 4 + 3];

                let bgr = ((r as u32) << (8 * 2)) | ((g as u32) << (8 * 1)) | ((b as u32) << (8 * 0));

                if mask == 0xFF && bgr != 0 {
                    if x == 0 {
                        x_off = 1;
                    } else {
                        x_max = core::cmp::max(x_max, x);
                    }

                    if y == 0 {
                        y_off = 1;
                    } else {
                        y_max = core::cmp::max(y_max, y);
                    }
                }
            }
        }

        /* TODO: how to handle this better? We need to offset the cursor to make the outline fit,
         * but this will cut off the outline on the other side instead. */
        if x_max + x_off + 1 >= dst_w {
            x_off = 0;
        }
        if y_max + y_off + 1 >= dst_h {
            y_off = 0;
        }


        (x_off, y_off)
    }

    // TODO: this seems to work for grab/grabbing cursors, but is it correct for others?
    fn write_masked_color(&mut self, masked_color: &[u8], mask_stride: usize) {
        let (x_off, y_off) = self.masked_color_offset(masked_color, mask_stride);
        self.apply_offset(x_off as _, y_off as _);
        let dst_w = self.pixels.width as usize;
        let dst_h = self.pixels.height as usize;
        let w = mask_stride / 4;
        let h = masked_color.len() / mask_stride;
        let pixels = self.pixels.pixels.as_mut();
        pixels.fill(0);

        let mut has_inverted = false;

        for y in 0..h {
            for x in 0..w {
                let b = masked_color[y * mask_stride + x * 4 + 0];
                let g = masked_color[y * mask_stride + x * 4 + 1];
                let r = masked_color[y * mask_stride + x * 4 + 2];
                let mask = masked_color[y * mask_stride + x * 4 + 3];

                let bgr = ((r as u32) << (8 * 2)) | ((g as u32) << (8 * 1)) | ((b as u32) << (8 * 0));

                let pix = match (mask, bgr) {
                    (0xFF, 0) => {
                        Self::TRANSPARENT
                    },
                    (0xFF, bgr) => {
                        has_inverted = true;
                        Self::INVERTED
                    },
                    (0x00, bgr) => {
                        Self::OPAQUE | bgr
                    },
                    _ => unreachable!("invalid mask value: {:x}", mask),
                };
                if (x + x_off < dst_w) && (y + y_off < dst_h) {
                    BGRA::from(pix).write_to_prefix(&mut pixels[((y + y_off) * dst_w + (x + x_off)) * 4..]).unwrap();
                }
            }
        }

        if has_inverted {
            for y in 0..h {
                for x in 0..w {
                    let idx = y * dst_w + x;
                    if BGRA::read_from_prefix_into_u32(&pixels[idx * 4..]) != Self::TRANSPARENT {
                        continue;
                    }
                    let idx = y * dst_w + x;
                    if BGRA::read_from_prefix_into_u32(&pixels[idx * 4..]) != Self::TRANSPARENT {
                        continue;
                    }

                    let has_inverted_neighbor =
                        (x     > 0 && BGRA::read_from_prefix_into_u32(&pixels[(idx - 1    ) * 4..]) == Self::INVERTED) ||
                        (x + 1 < w && BGRA::read_from_prefix_into_u32(&pixels[(idx + 1    ) * 4..]) == Self::INVERTED) ||
                        (y > 0     && BGRA::read_from_prefix_into_u32(&pixels[(idx - dst_w) * 4..]) == Self::INVERTED) ||
                        (y + 1 < h && BGRA::read_from_prefix_into_u32(&pixels[(idx + dst_w) * 4..]) == Self::INVERTED);

                    if has_inverted_neighbor {
                        BGRA::from(Self::OPAQUE | Self::BACKGROUND).write_to_prefix(&mut pixels[idx * 4..]).unwrap();
                    }
                }
            }

            for y in 0..h {
                for x in 0..w {
                    let idx = y * dst_w + x;
                    if BGRA::read_from_prefix_into_u32(&pixels[idx * 4..]) == Self::INVERTED {
                        BGRA::from(Self::OPAQUE | Self::FOREGROUND).write_to_prefix(&mut pixels[idx * 4..]).unwrap();
                    }
                }
            }
        }
    }

    fn r#move(&self, chan: &GpuChannel, scanout: u32) -> Result<(), NtStatus> {
        let (x, y) = self.position;
        chan.move_cursor(scanout, x, y)
    }

    pub fn update(&self, chan: &GpuChannel, scanout: u32) -> Result<(), NtStatus> {
        let (x, y) = self.position;
        let (x_hot, y_hot) = self.hotspot;
        let res_id = self.pixels.id;
        chan.update_cursor(scanout, res_id, x_hot, y_hot, x, y)
    }

    fn transfer_and_update_async(&self, chan: &GpuChannel, event: &SyncEvent, scanout: u32) -> Result<(), NtStatus> {
        let (x, y) = self.position;
        let (x_hot, y_hot) = self.hotspot;
        let res_id = self.pixels.id;

        let rect = gpu::Rect {
            x: 0,
            y: 0,
            width: self.pixels.width,
            height: self.pixels.height,
        };
        chan.resource_transfer_to_cursor_async(rect, 0, self.pixels.id, scanout, x_hot, y_hot, x, y, event)
    }
}

pub struct VidPnOutput {
    pub edid: Box<gpu::Edid>,
    /// The rate of the host's display, which every mode of the target has.
    pub refresh: RefreshRate,
    pub current_mode: Option<MonitorMode>,
    /// The modes of the EDID, after the size the host asked for when the driver started: see
    /// [`VidPnOutput::modes`].
    pub modes: Vec<MonitorMode>,
    pub flipq: Arc<ArrayQueue<(Arc<Allocation>, ScanoutFlip)>>,
    // TODO: FAST_MUTEX
    pub cursor: mutex::SpinMutex<Option<Cursor>>,
    // pub framebuffer: Option<(NonZero<u32>, Box<[u8]>)>, // res_id, buf

    async_cursor_transfer: SyncEvent,
}

impl VidPnOutput {
    pub fn new(info: gpu::DisplayOne, edid: Box<gpu::Edid>, refresh: RefreshRate) -> Result<Self, NtStatus> {
        let async_cursor_transfer = SyncEvent::new()?;

        let preferred = if info.rect.width < 640 || info.rect.height < 480 {
            edid.preferred_resolution().unwrap()
        } else {
            (info.rect.width, info.rect.height)
        };

        let modes = [MonitorMode { width: preferred.0, height: preferred.1 }]
            .into_iter()
            .chain(edid
                .standard_timings()
                .iter()
                .filter_map(|resolution|
                    if *resolution != preferred {
                        Some(MonitorMode { width: resolution.0, height: resolution.1 })
                    } else {
                        None
                    }
                )
            )
            .collect();

        let flipq = Arc::new(ArrayQueue::new(128));

        let current_mode = if info.enabled == 0 {
            None
        } else {
            Some(MonitorMode { width: preferred.0, height: preferred.1 })
        };

        let cursor = mutex::SpinMutex::new(None);

        Ok(Self {
            current_mode,
            edid,
            refresh,
            modes,
            flipq,
            cursor,
            async_cursor_transfer,
        })
    }

    /// The modes of the target: the size the host asks for now first, as the preferred mode,
    /// then the desktop's current mode, which an earlier request may have been and which the OS
    /// has to find again to keep or restore it, then the others.
    pub fn modes(&self, request: Option<HostRequest>) -> SmallVec<[MonitorMode; 16]> {
        let mut modes: SmallVec<[MonitorMode; 16]> = SmallVec::new();
        for mode in request.map(|r| r.mode).into_iter().chain(self.current_mode).chain(self.modes.iter().copied()) {
            if !modes.contains(&mode) {
                modes.push(mode);
            }
        }
        modes
    }

    pub fn hide_cursor(&self, scanout: u32, chan: &GpuChannel, empty: &Cursor) -> Result<(), NtStatus> {
        let mut cursor = self.cursor.lock();

        let ((x, y), (x_hot, y_hot)) = if let Some(cursor) = cursor.as_mut() {
            cursor.hidden = true;
            (cursor.position, cursor.hotspot)
        } else {
            (empty.position, empty.hotspot)
        };

        let res_id = empty.pixels.id;
        chan.update_cursor(scanout, res_id, x_hot, y_hot, x, y)
    }

    pub fn move_cursor(&self, scanout: u32, chan: &GpuChannel, x: i32, y: i32) -> Result<(), NtStatus> {
        let mut cursor = self.cursor.lock();

        let mode = self.current_mode.unwrap_or(self.modes[0]);
        let (w, h) = (mode.width, mode.height);
        let x = x.clamp(0, w as i32) as u32;
        let y = y.clamp(0, h as i32) as u32;

        if let Some(cursor) = cursor.as_mut() {
            cursor.set_position(x, y);

            if cursor.hidden {
                cursor.hidden = false;
                cursor.update(chan, scanout)?;
            } else {
                cursor.r#move(chan, scanout)?;
            }
        } else {
            *cursor = Some(Cursor::try_new(chan, 64, 64, 0, 0, x, y)?);
        }

        Ok(())
    }

    fn update_cursor(&self, scanout: u32, chan: &GpuChannel, x_hot: u32, y_hot: u32, write: impl FnOnce(&mut Cursor)) -> Result<(), NtStatus> {
        self.async_cursor_transfer.wait_exp(chan, Some(1_000))?;
        let mut cursor = self.cursor.lock();

        let cursor = match cursor.as_mut() {
            Some(cursor) => {
                cursor.set_hotspot(x_hot, y_hot);
                Ok(cursor)
            },
            None => Cursor::try_new(chan, 64, 64, x_hot, y_hot, 0, 0).map(|new| cursor.insert(new)),
        };

        cursor.and_then(|cursor| {
            write(cursor);
            cursor.transfer_and_update_async(chan, &self.async_cursor_transfer, scanout)
        }).inspect_err(|_| {
            // No transfer is queued that would set it, and the next shape waits for it
            self.async_cursor_transfer.set();
        })
    }

    pub fn update_cursor_bgra(&self, scanout: u32, chan: &GpuChannel, x_hot: u32, y_hot: u32, pixels: &[u8], stride: usize) -> Result<(), NtStatus> {
        self.update_cursor(scanout, chan, x_hot, y_hot, |cursor| cursor.write_bgra(pixels, stride))
    }

    pub fn update_cursor_mono(&self, scanout: u32, chan: &GpuChannel, x_hot: u32, y_hot: u32, mask: &[u8], stride: usize) -> Result<(), NtStatus> {
        self.update_cursor(scanout, chan, x_hot, y_hot, |cursor| cursor.write_mono(mask, stride))
    }

    pub fn update_cursor_masked_color(&self, scanout: u32, chan: &GpuChannel, x_hot: u32, y_hot: u32, masked_color: &[u8], stride: usize) -> Result<(), NtStatus> {
        self.update_cursor(scanout, chan, x_hot, y_hot, |cursor| cursor.write_masked_color(masked_color, stride))
    }

    pub fn scanout(scanout: u32, chan: &GpuChannel, alloc: &Allocation, flip: ScanoutFlip) -> Result<(), NtStatus> {
        let res_id = alloc.id().ok_or(STATUS::PENDING).inspect_err(|e|
            error!("{}: allocation {:?} was not created yet", function!(), alloc)
        )?;

        let rect = match alloc.resource() {
            VirtioResource::_3D { width, height, .. } => {
                let rect = gpu::Rect {
                    x: 0,
                    y: 0,
                    width: *width,
                    height: *height,
                };

                let _ = chan.set_scanout(rect, scanout, res_id).inspect_err(|e|
                    error!("{}: failed to set scanout: {:?}", function!(), e)
                );

                rect
            },
            VirtioResource::Blob { layout, .. } => {
                let layout = layout.ok_or(STATUS::INVALID_PARAMETER).inspect_err(|e|
                    error!("{}: allocation {:?} does not have blob layout yet", function!(), alloc)
                )?;

                if layout.modifier != 0 {
                    error!("{}: blob is not linear: {:?}", function!(), alloc);
                }

                let rect = gpu::Rect {
                    x: 0,
                    y: 0,
                    width: layout.info.width,
                    height: layout.info.height,
                };

                let _ = chan.set_scanout_blob(rect, scanout, res_id, layout).inspect_err(|e|
                    error!("{}: failed to set scanout: {:?}", function!(), e)
                );

                rect
            },
        };

        // TODO: it should be enough to flush each resource once, but it only
        // matters when monitors are duplicated which isn't a common use case
        chan.resource_flush_and_vsync(res_id, rect, scanout, flip)
    }
}

impl fmt::Debug for VidPnOutput {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("VidPnOutput")
            .field("modes", &self.modes)
            .field("current_mode", &self.current_mode)
            .field("flipq", &self.flipq)
            .finish()
    }
}

pub struct Framebuffer {
    pub width: u32,
    pub height: u32,
    pub format: gpu::Format,
    pub pixels: AlignedBox<[u8]>,
    pub id: NonZero<u32>,
}

impl Framebuffer {
    pub fn try_new(chan: &GpuChannel, width: u32, height: u32, format: gpu::Format) -> Result<Self, NtStatus> {
        let size = (width as usize) * (height as usize) * format.stride();
        let pixels = {
            let data = Box::<[u8], _>::try_new_zeroed_slice_in(size, AlignedAlloc)?;
            unsafe { data.assume_init() }
        };
        let id = chan.resource_create_2d(width, height, format)?;

        let framebuffer = Self {
            width,
            height,
            format,
            pixels,
            id,
        };

        if let Err(e) = framebuffer.attach(chan) {
            // The host does not have the pixels
            let _ = chan.resource_unref(framebuffer.id);
            return Err(e);
        }

        if let Err(e) = framebuffer.transfer_to_host(chan) {
            let _ = framebuffer.destroy(chan).inspect_err(|e| error!("{}: failed to destroy the framebuffer: {:?}", function!(), e));
            return Err(e);
        }

        Ok(framebuffer)
    }

    fn attach(&self, chan: &GpuChannel) -> Result<(), NtStatus> {
        let attach_pages = Command::attach_backing_dma_len(self.pixels.len().div_ceil(PAGE_SIZE as usize)).div_ceil(PAGE_SIZE as usize);
        let dma = Dma::<DxgkInterface>::new(attach_pages, BufferDirection::DriverToDevice, false)?;
        let dmabuf = unsafe { dma.raw_slice().as_mut() };
        let cmd = Command::attach_backing_box(chan, self.id, &self.pixels, dmabuf);
        chan.submit_command_sync(&cmd)
    }

    // TODO: partial transfers
    pub fn transfer_to_host(&self, chan: &GpuChannel) -> Result<(), NtStatus> {
        let rect = gpu::Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        };

        chan.resource_transfer_to_host_2d(rect, 0, self.id)
    }

    pub fn destroy(self, chan: &GpuChannel) -> Result<(), NtStatus> {
        let detached = chan.resource_detach_backing(self.id);
        if detached.is_err() {
            // The host may still have the pages
            core::mem::forget(self.pixels);
        }
        chan.resource_unref(self.id)?;
        detached
    }
}
