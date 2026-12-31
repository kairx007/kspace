//! Measuring how much space a deletion really freed.
//!
//! In trials on APFS the space of removed files was free at once, so it is read
//! right after each item. Waiting would add more of what other programs write,
//! and of the history, than of what may be freed late. Space that a snapshot, a
//! copy or a program with the file open still holds isn't free, and rightly
//! doesn't count. Nor does what macOS calls purgeable, as that is still in use
//! until it is purged.

use std::os::fd::OwnedFd;

use super::{Failure, Gone, Outcome};

/// How much space is free on the disk that holds an open folder, in bytes.
pub(super) fn free_space(folder: &OwnedFd) -> Option<u64> {
    let space = rustix::fs::fstatfs(folder).ok()?;
    space.f_bfree.checked_mul(space.f_bsize.into())
}

/// The change in free space over all permanent deletions so far, in bytes.
/// `None` once it couldn't be measured for one.
pub(super) struct Freed(Option<i128>);

impl Default for Freed {
    fn default() -> Self {
        Self(Some(0))
    }
}

impl Freed {
    /// Deletes one item, and adds the change in free space meanwhile.
    pub(super) fn measure(
        &mut self,
        free_space: impl Fn() -> Option<u64>,
        delete: impl FnOnce() -> Outcome,
    ) -> Outcome {
        let before = free_space();
        let outcome = delete();
        let untouched = matches!(
            outcome,
            Outcome::Refused(_)
                | Outcome::Failed(Failure {
                    gone: Gone::Nothing,
                    ..
                })
        );
        if !untouched {
            let change = || Some(i128::from(free_space()?) - i128::from(before?));
            self.0 = self.0.and_then(|total| Some(total + change()?));
        }
        outcome
    }

    /// `None` if free space shrank too, as other programs then wrote more than
    /// was freed, and nobody knows how much that was.
    pub(super) fn total(&self) -> Option<u64> {
        u64::try_from(self.0?).ok()
    }
}
