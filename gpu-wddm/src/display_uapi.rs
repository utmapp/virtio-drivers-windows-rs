//! The escape between the driver and its display agent (the `agent` crate), which includes this
//! file as well: it uses nothing but `core`.
//!
//! The host asks for a size per scanout (the size of its window, for one) with a display event.
//! The driver keeps what each target was last asked for, and the agent, which runs in the console
//! session, makes it the target's desktop mode. A request is only a request: the user may pick
//! another mode afterwards, and the agent applies a target's size again only when the host asks
//! for a new one.

/// [`DisplayEscape::tag`].
pub const ESCAPE_DISPLAY_TAG: u64 = u64::from_ne_bytes(*b"VESCDISP");

pub const DISPLAY_MAX_TARGETS: usize = 16;

/// [`DisplayTarget::flags`]: the host shows the scanout, so the target has a monitor. When a
/// monitor is connected or disconnected, Windows restores the layout that it saved for the
/// remaining set of monitors.
pub const DISPLAY_TARGET_CONNECTED: u32 = 1 << 0;

/// What the host asks of one target (a VidPN target, numbered as the scanout).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayTarget {
    pub width: u32,
    pub height: u32,
    /// Counts the sizes the host has asked this target for since the driver started: it changes
    /// when the size does, and only then.
    pub generation: u32,
    pub flags: u32,
}

/// The private data of the escape. It needs the escape's hDevice when `event` is not 0.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DisplayEscape {
    pub tag: u64,
    /// In: an event of the caller's, as a handle in its process, which the driver sets each time
    /// the host asks for a new size, for as long as the escape's device exists; it replaces the
    /// event the device registered before. 0 registers nothing.
    pub event: u64,
    /// Out: the number of targets, each of which has an entry in `targets`.
    pub num_targets: u32,
    pub reserved: u32,
    pub targets: [DisplayTarget; DISPLAY_MAX_TARGETS],
}

const _: () = assert!(core::mem::size_of::<DisplayTarget>() == 16);
const _: () = assert!(core::mem::size_of::<DisplayEscape>() == 24 + 16 * DISPLAY_MAX_TARGETS);
