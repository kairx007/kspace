//! Keeping macOS from downloading anything while a scan looks around.
//!
//! macOS calls entries whose contents are only in the cloud "dataless".
//! Reading a dataless file downloads it, and so does listing a dataless
//! folder or looking up a path inside one. Reading an entry's metadata from
//! the folder that holds it does not.

use std::ffi::c_int;
use std::fs::Metadata;
use std::io;
use std::os::macos::fs::MetadataExt;

// From <sys/stat.h> and <sys/resource.h>.
const SF_DATALESS: u32 = 0x4000_0000;
const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: c_int = 3;
const IOPOL_SCOPE_THREAD: c_int = 1;
const IOPOL_MATERIALIZE_DATALESS_FILES_OFF: c_int = 1;

unsafe extern "C" {
    safe fn setiopolicy_np(iotype: c_int, scope: c_int, policy: c_int) -> c_int;
    #[cfg(test)]
    safe fn getiopolicy_np(iotype: c_int, scope: c_int) -> c_int;
}

/// Whether an entry's contents are in the cloud and not on this Mac.
pub(crate) fn is_cloud_only(metadata: &Metadata) -> bool {
    metadata.st_flags() & SF_DATALESS != 0
}

/// Makes macOS refuse, with [`io::ErrorKind::Deadlock`], whatever would make
/// the current thread download something. This covers what checking
/// [`is_cloud_only`] can't, such as a folder whose contents are removed from
/// this Mac just after the check.
///
/// Threads don't pass this on to threads they start, so each needs its own
/// call. The policy could cover the whole process instead, but that is for the
/// program to decide, not this crate.
pub(crate) fn forbid_downloads() -> io::Result<()> {
    match setiopolicy_np(
        IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
        IOPOL_SCOPE_THREAD,
        IOPOL_MATERIALIZE_DATALESS_FILES_OFF,
    ) {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(test)]
pub(crate) fn downloads_forbidden() -> bool {
    getiopolicy_np(
        IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
        IOPOL_SCOPE_THREAD,
    ) == IOPOL_MATERIALIZE_DATALESS_FILES_OFF
}
