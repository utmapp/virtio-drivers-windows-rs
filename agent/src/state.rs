//! What the agent has taken of each adapter, kept in a volatile registry key under the service's,
//! by the adapter's LUID: an agent started again (in a new console session, or after it exited)
//! must not take a request again that a mode the user picked since may have replaced. The key goes
//! at shutdown, and a driver that starts again has another LUID, so nothing outlives the requests
//! it describes.

use std::ptr::{null, null_mut};

use windows_sys::Win32::{
    Foundation::ERROR_SUCCESS,
    System::Registry::*,
};

use crate::display_uapi::DISPLAY_MAX_TARGETS;
use crate::service::wide;

/// Each target's taken generation, if any.
pub type Taken = [Option<u32>; DISPLAY_MAX_TARGETS];

/// What is kept of an adapter.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Kept {
    pub taken: Taken,
    /// Which targets had a monitor: one that comes or goes while no agent runs is a replug too.
    pub connected: [bool; DISPLAY_MAX_TARGETS],
}

/// A target is flags and a generation, both u32 little endian.
const RECORD_SIZE: usize = DISPLAY_MAX_TARGETS * 8;
const FLAG_TAKEN: u32 = 1 << 0;
const FLAG_CONNECTED: u32 = 1 << 1;

fn open() -> Option<HKEY> {
    let path = wide(&format!(r"SYSTEM\CurrentControlSet\Services\{}\State", crate::SERVICE_NAME));
    let mut key: HKEY = null_mut();
    let error = unsafe {
        RegCreateKeyExW(HKEY_LOCAL_MACHINE, path.as_ptr(), 0, null(), REG_OPTION_VOLATILE,
                        KEY_QUERY_VALUE | KEY_SET_VALUE, null(), &mut key, null_mut())
    };
    (error == ERROR_SUCCESS).then_some(key)
}

fn value_name(luid: u64) -> Vec<u16> {
    wide(&format!("{luid:016x}"))
}

/// What the agent took of the adapter, or nothing when no agent has seen it.
pub fn load(luid: u64) -> Kept {
    let mut kept = Kept::default();
    let Some(key) = open() else {
        return kept;
    };

    let mut record = [0u8; RECORD_SIZE];
    let mut size = RECORD_SIZE as u32;
    let mut kind = 0;
    let error = unsafe {
        RegQueryValueExW(key, value_name(luid).as_ptr(), null(), &mut kind, record.as_mut_ptr(), &mut size)
    };
    unsafe { RegCloseKey(key) };
    if error != ERROR_SUCCESS || kind != REG_BINARY || size as usize != RECORD_SIZE {
        return kept;
    }

    for (target, entry) in record.chunks_exact(8).enumerate() {
        let flags = u32::from_le_bytes(entry[..4].try_into().unwrap());
        let generation = u32::from_le_bytes(entry[4..].try_into().unwrap());
        kept.taken[target] = (flags & FLAG_TAKEN != 0).then_some(generation);
        kept.connected[target] = flags & FLAG_CONNECTED != 0;
    }
    kept
}

pub fn store(luid: u64, kept: &Kept) {
    let Some(key) = open() else {
        crate::log_error!("adapter {luid:#x}: the agent's state cannot be kept");
        return;
    };

    let mut record = [0u8; RECORD_SIZE];
    for (target, entry) in record.chunks_exact_mut(8).enumerate() {
        let flags = if kept.taken[target].is_some() { FLAG_TAKEN } else { 0 }
                  | if kept.connected[target] { FLAG_CONNECTED } else { 0 };
        entry[..4].copy_from_slice(&flags.to_le_bytes());
        entry[4..].copy_from_slice(&kept.taken[target].unwrap_or(0).to_le_bytes());
    }
    unsafe {
        RegSetValueExW(key, value_name(luid).as_ptr(), 0, REG_BINARY, record.as_ptr(), RECORD_SIZE as u32);
        RegCloseKey(key);
    }
}
