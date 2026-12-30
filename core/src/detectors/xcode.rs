use std::ffi::OsStr;
use std::io::Cursor;
use std::path::Path;

use plist::Value;

use crate::detector::{Candidate, Category, Detection, Detector, Evidence, read_mark};
use crate::tree::EntryKind;

const FOLDER: &str = "DerivedData";

/// What Xcode builds and indexes. Each project's folder in `DerivedData` is an
/// item of its own, as one may be all that is left of a project.
pub(super) struct DerivedData;

impl Detector for DerivedData {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Xcode DerivedData");
        const INFO: &str = "info.plist";
        if candidate.kind() != EntryKind::Folder {
            return None;
        }
        if is_xcodes_name(candidate.name()) && candidate.folder().ends_with(FOLDER) {
            return Some(if has_project(&candidate.path().join(INFO)) {
                Detection::safe(CATEGORY, Evidence::new(INFO))
            } else {
                Detection::careful(CATEGORY, None)
            });
        }
        // Laid out in another way, which a project can ask for.
        let is_other = candidate.name() == FOLDER && {
            let mut entries = candidate.path().read_dir().into_iter().flatten().flatten();
            !entries.any(|entry| is_xcodes_name(&entry.file_name()))
        };
        is_other.then(|| Detection::careful(CATEGORY, None))
    }
}

/// Whether Xcode noted in this file which project the folder is for, and that
/// project is still there to be built again.
fn has_project(info: &Path) -> bool {
    let info = read_mark(info).and_then(|text| Value::from_reader(Cursor::new(text)).ok());
    let project = info.as_ref().and_then(|info| {
        let project = info.as_dictionary()?.get("WorkspacePath")?;
        project.as_string().map(Path::new)
    });
    // Looking on another disk could mean waiting for a server.
    project.is_some_and(|project| {
        project.is_absolute()
            && !project.starts_with("/Volumes")
            && project.symlink_metadata().is_ok()
    })
}

/// Such as `App-auhphbgexasooyejoigdrhjxwcis` for a project, and
/// `ModuleCache.noindex` for what projects share.
fn is_xcodes_name(name: &OsStr) -> bool {
    let name = name.as_encoded_bytes();
    let is_project = name.len().checked_sub(29).is_some_and(|end| {
        let (project, hash) = name.split_at(end);
        !project.is_empty() && hash[0] == b'-' && hash[1..].iter().all(u8::is_ascii_lowercase)
    });
    is_project || name.ends_with(b".noindex")
}

/// The simulated devices, with the apps on them. Always careful, as the data of
/// those apps is nowhere else.
pub(super) struct Simulators;

impl Detector for Simulators {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Xcode simulators");
        const MARK: &str = "device_set.plist";
        // The second is for devices that tests run on.
        const PLACES: [&str; 2] = ["CoreSimulator/Devices", "Developer/XCTestDevices"];
        let mut names = ["Devices", "XCTestDevices"].iter();
        if !names.any(|name| candidate.is_folder_named(name)) {
            return None;
        }
        let mark = candidate.has_file_inside(MARK).then(|| Evidence::new(MARK));
        let known = mark.is_some() || PLACES.iter().any(|place| candidate.path().ends_with(place));
        known.then(|| Detection::careful(CATEGORY, mark))
    }
}
