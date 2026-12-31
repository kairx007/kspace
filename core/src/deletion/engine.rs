//! Deletes items from the disk. Whatever is asked for, an item goes only after
//! a [recheck](super::recheck) of all there is to know about it.

use std::cell::OnceCell;
use std::io;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;

use rustix::fs::Stat;

use super::history::History;
use super::in_use::OpenFiles;
use super::recheck::{Context, Rechecked, uncertain};
use super::removal::{AtMoment, Moment, Removal};
use super::space::{Freed, free_space};
use super::trashing::trash;
use super::{
    Allowed, Checked, Checking, Deleter, Deletion, DeletionReporter, Method, Outcome, Refusal,
    Request,
};
use crate::check::Environment;
use crate::cloud;
use crate::item::ScannedItem;
use crate::mac::Mac;

type FreeSpace = dyn Fn(&OwnedFd) -> Option<u64> + Send + Sync;

/// A [`Deleter`] for a Mac that may be a pretend one. It deletes only inside
/// the root of that Mac.
#[derive(Clone)]
pub(super) struct Engine(Arc<Parts>);

struct Parts {
    /// Reads how the Mac is set up, which can change between two items.
    mac: Box<dyn Fn() -> io::Result<Mac> + Send + Sync>,
    environment: Environment,
    /// A parameter for the same reason as in a scan.
    is_cloud_only: fn(&Stat) -> bool,
    /// How much space is free on the disk that holds a folder, in bytes.
    free_space: Box<FreeSpace>,
    /// Does nothing, except in tests.
    at: Box<AtMoment>,
}

impl Engine {
    #[cfg_attr(test, expect(dead_code, reason = "tests fill in the parts themselves"))]
    pub(super) fn new(
        mac: impl Fn() -> io::Result<Mac> + Send + Sync + 'static,
        environment: Environment,
    ) -> Self {
        Self(Arc::new(Parts {
            mac: Box::new(mac),
            environment,
            is_cloud_only: cloud::is_cloud_only,
            free_space: Box::new(free_space),
            at: Box::new(|_, _| {}),
        }))
    }
}

impl Deleter for Engine {
    fn check(&self, items: Vec<ScannedItem>) -> Checking {
        let (checking, reporter) = Checking::channel(items.len());
        let parts = Arc::clone(&self.0);
        thread::spawn(move || {
            // Asked once for all items, as it is about every program.
            let open = OnceCell::new();
            for (index, item) in items.iter().enumerate() {
                if reporter.is_cancelled() {
                    return;
                }
                reporter.checked(index, parts.check(item, &open, reporter.cancelled()));
            }
        });
        checking
    }

    fn delete(&self, requests: Vec<Request>) -> Deletion {
        let (deletion, reporter) = Deletion::channel(&requests);
        let parts = Arc::clone(&self.0);
        thread::spawn(move || {
            let history = History::new(parts.mac(), &requests, &reporter);
            let mut freed = Freed::default();
            for (index, request) in requests.iter().enumerate() {
                if reporter.is_stopped() {
                    history.ended(index, &Outcome::Refused(Refusal::Stopped));
                    continue;
                }
                reporter.started(index);
                history.started(index);
                let outcome = parts.delete(request, requests.len() == 1, &reporter, &mut freed);
                reporter.ended(index, outcome.clone());
                history.ended(index, &outcome);
            }
            reporter.finish(freed.total());
        });
        deletion
    }
}

impl Parts {
    fn mac(&self) -> Result<Mac, Refusal> {
        // The policy is the thread's, and setting it again does no harm.
        cloud::forbid_downloads().map_err(|error| uncertain(error.to_string()))?;
        (self.mac)().map_err(|error| uncertain(error.to_string()))
    }

    fn context(&self) -> Context<'_> {
        Context {
            environment: &self.environment,
            is_cloud_only: self.is_cloud_only,
        }
    }

    fn check(
        &self,
        item: &ScannedItem,
        open: &OnceCell<OpenFiles>,
        cancelled: Arc<AtomicBool>,
    ) -> Checked {
        let mac = self.mac()?;
        let found = Rechecked::new(item, &mac, &self.context(), cancelled)?;
        let open = open.get_or_init(|| OpenFiles::read(mac.programs()));
        let mut warnings = open.warnings(found.tree());
        warnings.splice(0..0, found.warnings);
        Ok(Allowed {
            level: found.level,
            warnings,
        })
    }

    /// Makes every check right before an item is deleted, whichever way. What
    /// uses the item isn't looked up again, as it is no reason to refuse.
    fn approve(&self, request: &Request, alone: bool) -> Result<(Rechecked, Mac), Refusal> {
        let found = Rechecked::new(
            request.item(),
            &self.mac()?,
            &self.context(),
            Arc::default(),
        )?;
        if found.level > request.seen.level {
            return Err(Refusal::Changed);
        }
        let allowed = Allowed {
            level: found.level,
            warnings: found.warnings.clone(),
        };
        request.confirm(&allowed, alone)?;
        (self.at)(Moment::Rechecked, request.item().path());
        let mac = self.mac()?;
        found.last_look(request, &mac, &self.context())?;
        Ok((found, mac))
    }

    fn delete(
        &self,
        request: &Request,
        alone: bool,
        reporter: &DeletionReporter,
        freed: &mut Freed,
    ) -> Outcome {
        let (item, mac) = match self.approve(request, alone) {
            Ok(approved) => approved,
            Err(refusal) => return Outcome::Refused(refusal),
        };
        match request.method() {
            Method::Trash => trash(&item, mac.programs(), &*self.at),
            Method::Permanent => {
                let report = |size| reporter.removed(size);
                let removal = Removal::new(&item, &*self.at, self.is_cloud_only, &report);
                let free_space = || (self.free_space)(&item.folder);
                freed.measure(free_space, || removal.run())
            }
        }
    }
}

/// Needs a pretend Mac, which only tests inside the crate can pass in.
#[cfg(test)]
mod tests;
