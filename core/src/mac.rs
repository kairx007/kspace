//! How the disks and volumes of this Mac fit together.
//!
//! macOS splits its startup disk into volumes that share one pool of space, an
//! APFS container. The read-only system volume is `/`. Everything else worth
//! showing is on the Data volume, attached at `/System/Volumes/Data`, and
//! "firmlinks" make folders such as `/Users` appear in both. The remaining
//! volumes belong to macOS itself.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, OsStr, OsString, c_char};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::{env, fs, io, ptr};

use plist::Value;
use rustix::io::Errno;

use crate::programs::{Programs, RealPrograms};
use crate::reporter::MacUsage;
use crate::scan::Cause;
use crate::tree::{DiskKind, Unreadable};

const DISKUTIL: &str = "/usr/sbin/diskutil";

/// Holds the Data volume and the volumes macOS keeps for itself.
const SYSTEM_VOLUMES: &str = "System/Volumes";
const DATA_VOLUME: &str = "System/Volumes/Data";

#[derive(Clone, Debug)]
pub(crate) struct Mac {
    /// `/`, except in tests.
    root: PathBuf,
    /// The user's home folder, if it is known.
    home: Option<PathBuf>,
    mounts: Vec<Mount>,
    firmlinks: Vec<Firmlink>,
    /// Whether macOS gave this program Full Disk Access.
    full_disk_access: bool,
    programs: Arc<dyn Programs>,
}

/// A disk or volume attached to a folder.
#[derive(Clone, Debug)]
struct Mount {
    path: PathBuf,
    /// What is attached, such as `/dev/disk3s5` or `//server/share`.
    source: String,
    file_system: String,
    /// False for network shares.
    local: bool,
}

/// The parts of a device name that say what shares what.
struct Device<'a> {
    /// What shares free space: the container, `disk3`, for the APFS volume
    /// `/dev/disk3s1`. Anything but APFS shares none.
    disk: &'a str,
    /// Without the snapshot, if any: `disk3s1` for `/dev/disk3s1s1`.
    volume: &'a str,
}

impl Mount {
    /// `None` for anything but a disk.
    fn device(&self) -> Option<Device<'_>> {
        let name = self.source.strip_prefix("/dev/")?;
        let slices = name.strip_prefix("disk")?;
        if self.file_system != "apfs" {
            return Some(Device {
                disk: name,
                volume: name,
            });
        }
        // The lengths of `disk3` and `disk3s1`, which end where an `s` starts.
        let mut ends = slices.match_indices('s').map(|(at, _)| "disk".len() + at);
        let disk = ends.next().unwrap_or(name.len());
        let volume = ends.next().unwrap_or(name.len());
        Some(Device {
            disk: &name[..disk],
            volume: &name[..volume],
        })
    }
}

/// One folder on the Data volume that has a second path on the system volume.
#[derive(Clone, Debug)]
struct Firmlink {
    system: PathBuf,
    data: PathBuf,
}

/// What to do on reaching a folder where a scan might leave its disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Boundary {
    /// Part of the scanned disk.
    Enter,
    /// Occupies no disk space, so there is nothing to look for.
    Empty,
    /// Already in this scan under its other path.
    Repeated,
    Skip(DiskKind),
    /// Another disk, of the kind that [`Mac::disk_kind`] recognises.
    SkipDevice {
        device: String,
        /// The kind if it recognises none.
        otherwise: DiskKind,
    },
}

/// The boundaries inside one scanned folder.
#[derive(Debug, Default)]
pub(crate) struct Boundaries {
    by_folder: HashMap<PathBuf, HashMap<OsString, Boundary>>,
    /// The volumes the scan covers, such as `disk3s5`.
    volumes: Vec<String>,
    /// The device numbers of those volumes.
    devices: HashSet<i32>,
}

impl Boundaries {
    /// The boundaries directly inside `folder`, by name.
    pub(crate) fn inside(&self, folder: &Path) -> Option<&HashMap<OsString, Boundary>> {
        self.by_folder.get(folder)
    }

    /// Whether a folder with this device number is on a volume the scan covers.
    /// If not, its disk was attached after the scan started.
    pub(crate) fn covers(&self, device: i32) -> bool {
        self.devices.contains(&device)
    }

    fn enter(&mut self, mount: &Mount) {
        self.volumes
            .extend(mount.device().map(|device| device.volume.into()));
        self.devices
            .extend(rustix::fs::lstat(&mount.path).map(|stat| stat.st_dev));
    }

    fn insert(&mut self, path: &Path, boundary: Boundary) {
        if let (Some(folder), Some(name)) = (path.parent(), path.file_name()) {
            self.by_folder
                .entry(folder.into())
                .or_default()
                .insert(name.into(), boundary);
        }
    }
}

impl Mac {
    /// Reads how this Mac is set up. Asks only the kernel and the startup
    /// disk, so a disk or share that doesn't answer can't hold it up.
    pub(crate) fn read() -> io::Result<Self> {
        let root = PathBuf::from("/");
        let data = root.join(DATA_VOLUME);
        // Without this list the Data volume is left out, not counted twice.
        let list = fs::read_to_string("/usr/share/firmlinks").unwrap_or_default();
        let mut firmlinks = parse_firmlinks(&list, &data);
        // Some lead nowhere on some Macs. What is on the Data volume then has
        // only the one path.
        firmlinks.retain(|link| {
            let identity = |path| rustix::fs::lstat(path).map(|stat| (stat.st_dev, stat.st_ino));
            matches!(
                (identity(&link.system), identity(&link.data)),
                (Ok(system), Ok(data)) if system == data
            )
        });
        let home = env::home_dir().filter(|home| home.is_absolute());
        Ok(Self {
            root,
            home: home.map(|home| fs::canonicalize(&home).unwrap_or(home)),
            mounts: mounts()?,
            firmlinks,
            // macOS has no way to ask, but reading this folder takes it and
            // never makes macOS ask the user.
            full_disk_access: fs::read_dir("/Library/Application Support/com.apple.TCC").is_ok(),
            programs: Arc::new(RealPrograms {
                limit: Duration::from_secs(10),
            }),
        })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    pub(crate) fn programs(&self) -> &dyn Programs {
        &*self.programs
    }

    /// Where a disk or volume is attached at `path` or anywhere inside it, by
    /// whichever path. Asks no disk about it.
    pub(crate) fn attached_in(&self, path: &Path) -> Option<&Path> {
        let paths: Vec<_> = self.paths(path).collect();
        let inside = |mount: &&Mount| {
            let mut mounts = self.paths(&mount.path);
            mounts.any(|mount| paths.iter().any(|path| mount.starts_with(path)))
        };
        self.mounts.iter().find(inside).map(|m| m.path.as_path())
    }

    /// Whether looking at `path` can't end up waiting for a server.
    pub(crate) fn is_local(&self, path: &Path) -> bool {
        self.share(path).is_none()
    }

    /// Where the network share holding `path` is attached, if it is on one.
    pub(crate) fn share(&self, path: &Path) -> Option<&Path> {
        // Letter case makes no difference on most disks.
        let lowercase = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        let path = lowercase(&without_dots(path));
        let mut remote = self.mounts.iter().filter(|mount| !mount.local);
        let holding = remote.find(|mount| {
            let mut mounts = self.paths(&mount.path);
            mounts.any(|mount| path.starts_with(lowercase(&mount)))
        });
        holding.map(|mount| mount.path.as_path())
    }

    /// Whether scanning `path` covers the whole Mac.
    pub(crate) fn is_root(&self, path: &Path) -> bool {
        path == self.root
    }

    /// Works out where a scan of `root` has to stop.
    ///
    /// It stays on the disk that holds `root`. That includes all volumes
    /// sharing its container, apart from those macOS keeps for itself.
    pub(crate) fn boundaries(&self, root: &Path) -> Boundaries {
        let mut boundaries = Boundaries::default();
        boundaries
            .devices
            .extend(rustix::fs::lstat(root).map(|stat| stat.st_dev));
        let holding = self
            .mounts
            .iter()
            .filter(|mount| self.paths(&mount.path).any(|path| root.starts_with(path)))
            // Of several at one path, the last hides the others.
            .max_by_key(|mount| mount.path.components().count());
        if let Some(holding) = holding {
            boundaries.enter(holding);
        }
        let disk = holding.and_then(Mount::device).map(|device| device.disk);
        for mount in &self.mounts {
            let boundary = self.boundary(mount, disk, &boundaries.volumes);
            // Firmlinks lead to the Data volume even when they aren't known.
            if boundary == Boundary::Enter || mount.path == self.root.join(DATA_VOLUME) {
                boundaries.enter(mount);
            }
            for path in self.paths(&mount.path) {
                boundaries.insert(&path, boundary.clone());
            }
        }
        for link in &self.firmlinks {
            if link.system.starts_with(root) {
                boundaries.insert(&link.data, Boundary::Repeated);
            }
        }
        boundaries
    }

    /// Decides about one mount, given the disk being scanned and the volumes
    /// already part of the scan.
    fn boundary(&self, mount: &Mount, disk: Option<&str>, volumes: &[String]) -> Boundary {
        if matches!(mount.file_system.as_str(), "autofs" | "devfs") {
            return Boundary::Empty;
        }
        if !mount.local {
            return Boundary::Skip(DiskKind::Network);
        }
        let is_data = mount.path == self.root.join(DATA_VOLUME);
        let for_macos = mount.path.parent() == Some(&self.root.join(SYSTEM_VOLUMES))
            && (!is_data || self.firmlinks.is_empty());
        let otherwise = if for_macos {
            DiskKind::SystemVolume
        } else {
            DiskKind::Other
        };
        match mount.device() {
            // An attached snapshot, say, which repeats what is on its volume.
            None => Boundary::Skip(otherwise),
            Some(device) if disk != Some(device.disk) => Boundary::SkipDevice {
                device: mount.source.clone(),
                otherwise,
            },
            Some(_) if for_macos => Boundary::Skip(otherwise),
            Some(device) if volumes.iter().any(|volume| volume == device.volume) => {
                Boundary::Skip(DiskKind::Other)
            }
            Some(_) => Boundary::Enter,
        }
    }

    /// Every path that leads to `path`, itself included.
    pub(crate) fn paths(&self, path: &Path) -> impl Iterator<Item = PathBuf> {
        let others = self.firmlinks.iter().filter_map(move |link| {
            let swap = |from: &Path, to: &Path| Some(to.join(path.strip_prefix(from).ok()?));
            swap(&link.system, &link.data).or_else(|| swap(&link.data, &link.system))
        });
        std::iter::once(path.to_path_buf()).chain(others)
    }

    /// Tells why the folder at `path` couldn't be read.
    ///
    /// File permissions fail with "permission denied", and macOS's own
    /// protection with "operation not permitted". The latter also guards
    /// stores that open only to Apple's programs, whatever access the user
    /// gives, and nothing tells the two apart. So this claims privacy
    /// protection only among users' files and on other disks, and only while
    /// Full Disk Access is still to be had.
    pub(crate) fn unreadable(&self, errno: Errno, path: &Path) -> Unreadable {
        let personal = || {
            self.paths(path).any(|path| {
                ["Users", "Volumes"]
                    .iter()
                    .any(|folder| path.starts_with(self.root.join(folder)))
            })
        };
        match errno {
            Errno::ACCESS => Unreadable::Permission,
            Errno::PERM if !self.full_disk_access && personal() => Unreadable::PrivacyProtection,
            _ => Unreadable::Other,
        }
    }

    /// Whether a device other than the scanned one is an external disk or a
    /// disk image. `None` if it is neither, or can't be found out.
    pub(crate) fn disk_kind(&self, device: &str) -> Option<DiskKind> {
        let info = self.diskutil(&["info", "-plist", device]).ok()?;
        let info = info.as_dictionary()?;
        let get = |key| info.get(key);
        let is = |key, value| get(key).and_then(Value::as_boolean) == Some(value);
        if get("BusProtocol").and_then(Value::as_string) == Some("Disk Image") {
            Some(DiskKind::DiskImage)
        } else if is("Internal", false) || is("RemovableMediaOrExternalDevice", true) {
            Some(DiskKind::External)
        } else {
            None
        }
    }

    /// What macOS says about its startup disk. `boundaries` are those of the
    /// scan it is compared with.
    ///
    /// Volumes in a container share its free space, so macOS's figures for a
    /// single volume don't add up to the disk. "Used" is therefore everything
    /// in the container that isn't free, whichever volume it is on. The volumes
    /// macOS keeps for itself are part of it, so those not scanned are causes.
    pub(crate) fn usage(&self, boundaries: &Boundaries) -> io::Result<MacUsage> {
        let space = rustix::fs::statfs(&self.root)?;
        let mut causes = Vec::new();
        // Causes are only a help, so one that can't be found out is left out.
        causes.extend(self.snapshots());
        causes.extend(self.other_volumes(boundaries).unwrap_or_default());
        Ok(MacUsage {
            used: (space.f_blocks - space.f_bfree) * u64::from(space.f_bsize),
            causes,
        })
    }

    /// Snapshots of the Data volume. The system volume is itself a snapshot,
    /// and its contents have been found.
    fn snapshots(&self) -> Option<Cause> {
        let data = self.root.join(DATA_VOLUME);
        let device = &self.mounts.iter().find(|mount| mount.path == data)?.source;
        let list = self
            .diskutil(&["apfs", "listSnapshots", "-plist", device])
            .ok()?;
        let snapshots = list.as_dictionary()?.get("Snapshots")?.as_array()?;
        (!snapshots.is_empty()).then_some(Cause::Snapshots {
            count: snapshots.len() as u64,
        })
    }

    /// The volumes macOS keeps for itself on the startup disk, if they weren't
    /// scanned.
    fn other_volumes(&self, boundaries: &Boundaries) -> Option<Vec<Cause>> {
        let system = self.mounts.iter().find(|mount| mount.path == self.root)?;
        let list = self
            .diskutil(&["apfs", "list", "-plist", system.device()?.disk])
            .ok()?;
        let containers = list.as_dictionary()?.get("Containers")?.as_array()?;
        let volumes = containers.first()?.as_dictionary()?.get("Volumes")?;
        let unscanned = |volume: &Value| {
            let volume = volume.as_dictionary()?;
            let device = volume.get("DeviceIdentifier")?.as_string()?;
            let size = volume.get("CapacityInUse")?.as_unsigned_integer()?;
            // Volumes without a role are the user's own.
            let for_macos = !volume.get("Roles")?.as_array()?.is_empty();
            let scanned = boundaries.volumes.iter().any(|scanned| scanned == device);
            let mut mounts = self.mounts.iter();
            let attached = mounts.find(|mount| mount.device().is_some_and(|d| d.volume == device));
            (for_macos && !scanned && size > 0).then_some(Cause::SystemVolume {
                name: volume.get("Name")?.as_string()?.into(),
                size,
                path: attached.map(|mount| mount.path.clone()),
            })
        };
        Some(volumes.as_array()?.iter().filter_map(unscanned).collect())
    }

    fn diskutil(&self, arguments: &[&str]) -> io::Result<Value> {
        let printed = self.programs.run(DISKUTIL, arguments)?;
        Value::from_reader_xml(printed.as_slice()).map_err(io::Error::other)
    }
}

/// The path with `..` worked out from the names alone.
fn without_dots(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                plain.pop();
            }
            component => plain.push(component),
        }
    }
    plain
}

/// Reads lines such as `/Users`, a tab and `Users`, the second being relative
/// to the Data volume.
fn parse_firmlinks(list: &str, data: &Path) -> Vec<Firmlink> {
    list.lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(system, target)| Firmlink {
            system: system.into(),
            data: data.join(target.trim_start_matches('/')),
        })
        .collect()
}

/// Everything attached right now, in the order it was attached.
fn mounts() -> io::Result<Vec<Mount>> {
    let mut found: Vec<libc::statfs> = Vec::new();
    loop {
        // MNT_NOWAIT returns what the kernel already knows, without asking
        // any disk or server.
        // SAFETY: the buffer is as long as stated.
        let count = unsafe {
            let length = size_of_val(found.as_slice());
            let buffer = match found.len() {
                0 => ptr::null_mut(),
                _ => found.as_mut_ptr(),
            };
            libc::getfsstat(buffer, length as i32, libc::MNT_NOWAIT)
        };
        let count = usize::try_from(count).map_err(|_| io::Error::last_os_error())?;
        // A full buffer may have left some out.
        if count < found.len() {
            found.truncate(count);
            break;
        }
        // SAFETY: statfs is plain numbers, for which zero is valid.
        found.resize(count + 8, unsafe { std::mem::zeroed() });
    }
    Ok(found
        .iter()
        .map(|mount| Mount {
            path: OsStr::from_bytes(text(&mount.f_mntonname)).into(),
            source: String::from_utf8_lossy(text(&mount.f_mntfromname)).into(),
            file_system: String::from_utf8_lossy(text(&mount.f_fstypename)).into(),
            local: mount.f_flags & libc::MNT_LOCAL as u32 != 0,
        })
        .collect())
}

fn text(field: &[c_char]) -> &[u8] {
    // SAFETY: c_char and u8 have the same layout.
    let bytes = unsafe { &*(ptr::from_ref(field) as *const [u8]) };
    CStr::from_bytes_until_nul(bytes).map_or(bytes, CStr::to_bytes)
}

/// A pretend Mac in a temporary folder, scanned as `core` scans the real one.
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::disk::walk;
    use crate::programs::tests::PretendPrograms;
    use crate::scan::{Scan, ScanState};
    use crate::tree::{Entry, EntryKind};

    const MB: usize = 1 << 20;

    /// A Mac with nothing but the folder at `root`.
    pub(crate) fn bare(root: &Path) -> Mac {
        Mac {
            root: root.into(),
            home: None,
            mounts: Vec::new(),
            firmlinks: Vec::new(),
            full_disk_access: false,
            programs: Arc::new(PretendPrograms::default()),
        }
    }

    impl Mac {
        /// The same Mac with other programs.
        pub(crate) fn with_programs(self, programs: impl Programs + 'static) -> Self {
            Self {
                programs: Arc::new(programs),
                ..self
            }
        }

        /// The same Mac with this home folder.
        pub(crate) fn with_home(self, home: &Path) -> Self {
            Self {
                home: Some(home.into()),
                ..self
            }
        }
    }

    fn plist(content: &str) -> String {
        format!("<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>{content}</dict></plist>")
    }

    /// Shaped like the answer of `diskutil info` for a disk.
    fn info(protocol: &str, internal: bool) -> String {
        plist(&format!(
            "<key>BusProtocol</key><string>{protocol}</string><key>Internal</key><{internal}/>"
        ))
    }

    /// Shaped like the answer of `diskutil apfs list` for the startup disk.
    fn volumes(volumes: &[(&str, &str, &str, u64)]) -> String {
        let volumes: String = volumes
            .iter()
            .map(|(device, name, role, size)| {
                let role = match *role {
                    "" => String::new(),
                    role => format!("<string>{role}</string>"),
                };
                format!(
                    "<dict><key>CapacityInUse</key><integer>{size}</integer>\
                     <key>DeviceIdentifier</key><string>{device}</string>\
                     <key>Name</key><string>{name}</string>\
                     <key>Roles</key><array>{role}</array></dict>"
                )
            })
            .collect();
        plist(&format!(
            "<key>Containers</key><array><dict><key>Volumes</key><array>{volumes}</array></dict></array>"
        ))
    }

    pub(crate) struct Pretend {
        _temp: tempfile::TempDir,
        pub(crate) root: PathBuf,
        pub(crate) mac: Mac,
        pub(crate) programs: PretendPrograms,
    }

    impl Pretend {
        /// A system and a Data volume. As no test can make a firmlink, what
        /// is behind one is written to both of its paths.
        pub(crate) fn new(answers: Vec<(&'static str, String)>) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(temp.path()).unwrap();
            let programs = PretendPrograms::default();
            for (command, printed) in answers {
                programs.answer(command, 0, &printed);
            }
            let data = root.join("System/Volumes/Data");
            let mut pretend = Self {
                mac: Mac {
                    firmlinks: ["Users", "usr/local", "Volumes"]
                        .map(|path| Firmlink {
                            system: root.join(path),
                            data: data.join(path),
                        })
                        .into(),
                    programs: Arc::new(programs.clone()),
                    ..bare(&root)
                },
                _temp: temp,
                root,
                programs,
            };
            pretend.attach("", "/dev/disk3s1s1", "apfs", true);
            pretend.attach("System/Volumes/Data", "/dev/disk3s5", "apfs", true);
            pretend.write("usr/bin/tool");
            for way in ["", "System/Volumes/Data/"] {
                pretend.write(&format!("{way}Users/sam/movie"));
                pretend.write(&format!("{way}usr/local/brew"));
            }
            pretend.write("System/Volumes/Data/usr/data only");
            pretend.write("System/Volumes/Data/hidden/index");
            pretend
        }

        pub(crate) fn attach(&mut self, path: &str, source: &str, file_system: &str, local: bool) {
            // Joining an empty path would add a slash.
            let path = match path {
                "" => self.root.clone(),
                path => self.root.join(path),
            };
            fs::create_dir_all(&path).unwrap();
            self.mac.mounts.push(Mount {
                path,
                source: source.into(),
                file_system: file_system.into(),
                local,
            });
        }

        /// Sets the home folder, and with it the Trash inside. Whatever else
        /// belongs to a user should also be found through [`Mac::home`], so
        /// that no test can reach the real one.
        pub(crate) fn set_home(&mut self, path: &str) {
            let home = self.root.join(path);
            self.programs.set_trash(&self.root, home.join(".Trash"));
            self.mac.home = Some(home);
        }

        /// Creates an empty file, with the folders around it.
        pub(crate) fn touch(&self, path: &str) {
            let path = self.root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }

        /// Writes a file of 1 MB, with the folders around it.
        fn write(&self, path: &str) {
            let path = self.root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, vec![1; MB]).unwrap();
        }

        pub(crate) fn scan(&self, folder: &str) -> Scan {
            let root = match folder {
                "" => self.root.clone(),
                folder => self.root.join(folder),
            };
            let (mut scan, reporter) = Scan::channel(&root, 0);
            walk(root, &reporter, &self.mac, |_| false);
            scan.wait();
            assert_eq!(scan.state(), ScanState::Finished);
            scan
        }
    }

    fn find<'a>(scan: &'a Scan, path: &str) -> Option<Entry<'a>> {
        let tree = scan.tree();
        Path::new(path)
            .iter()
            .try_fold(tree.root(), |folder, name| {
                tree.children(folder.id).find(|entry| entry.name == name)
            })
    }

    fn skipped(scan: &Scan, root: &Path) -> Vec<(String, DiskKind)> {
        let mut disks: Vec<_> = scan
            .skipped_disks()
            .into_iter()
            .map(|disk| {
                let path = disk.path.strip_prefix(root).unwrap();
                (path.to_str().unwrap().to_owned(), disk.kind)
            })
            .collect();
        disks.sort_by(|a, b| a.0.cmp(&b.0));
        disks
    }

    /// Whole megabytes, as folders may take a little space themselves.
    fn megabytes(entry: Entry) -> u64 {
        entry.size / MB as u64
    }

    #[test]
    fn system_and_data_volumes_appear_as_one_tree_counted_once() {
        let pretend = Pretend::new(vec![]);

        let scan = pretend.scan("");

        assert_eq!(megabytes(scan.tree().root()), 5);
        assert!(find(&scan, "Users/sam/movie").is_some());
        assert!(find(&scan, "usr/local/brew").is_some());
        assert!(find(&scan, "System/Volumes/Data/Users").is_none());
        assert!(find(&scan, "System/Volumes/Data/usr/local").is_none());
        // On the Data volume, but at no other path.
        assert!(find(&scan, "System/Volumes/Data/usr/data only").is_some());
        assert!(find(&scan, "System/Volumes/Data/hidden/index").is_some());
        assert_eq!(scan.skipped_disks(), []);
    }

    #[test]
    fn the_data_volume_can_be_scanned_by_itself() {
        let pretend = Pretend::new(vec![]);

        let scan = pretend.scan("System/Volumes/Data");

        assert_eq!(megabytes(scan.tree().root()), 4);
        assert!(find(&scan, "Users/sam/movie").is_some());
        assert_eq!(scan.summary(), None);
    }

    #[test]
    fn only_paths_inside_the_scanned_folder_count_as_repeated() {
        let pretend = Pretend::new(vec![]);

        let scan = pretend.scan("System");

        assert!(find(&scan, "Volumes/Data/Users/sam/movie").is_some());
        assert_eq!(megabytes(scan.tree().root()), 4);
    }

    /// A Mac with one of everything attached.
    fn crowded() -> Pretend {
        let mut pretend = Pretend::new(vec![
            (
                "/usr/sbin/diskutil info -plist /dev/disk7s1",
                info("USB", false),
            ),
            (
                "/usr/sbin/diskutil info -plist /dev/disk9s1",
                info("Disk Image", false),
            ),
            (
                "/usr/sbin/diskutil info -plist /dev/disk5s2",
                info("Apple Fabric", true),
            ),
            (
                "/usr/sbin/diskutil info -plist /dev/disk1s1",
                info("Apple Fabric", true),
            ),
            (
                "/usr/sbin/diskutil info -plist /dev/disk8s1",
                info("USB", false),
            ),
        ]);
        for (path, source, file_system, local) in [
            ("dev", "devfs", "devfs", true),
            ("System/Volumes/VM", "/dev/disk3s6", "apfs", true),
            ("System/Volumes/Hardware", "/dev/disk1s1", "apfs", true),
            // Nothing answers about this one.
            ("System/Volumes/xarts", "/dev/disk1s2", "apfs", true),
            // Not where macOS puts disks, but nothing prevents it.
            ("System/Volumes/Stick", "/dev/disk8s1", "exfat", true),
            ("System/Volumes/Share", "//sam@nas/share", "smbfs", false),
            ("System/Volumes/Data/home", "map auto_home", "autofs", false),
            ("Volumes/Backup", "/dev/disk7s1", "exfat", true),
            ("Volumes/Second", "/dev/disk5s2", "apfs", true),
            ("Volumes/Team Share", "//sam@nas/team", "smbfs", false),
            ("Users/sam/Runtimes/iOS", "/dev/disk9s1", "apfs", true),
            (
                "Volumes/snapshot",
                "com.apple.TimeMachine.local@/dev/disk3s5",
                "apfs",
                true,
            ),
            ("nix", "/dev/disk3s7", "apfs", true),
        ] {
            pretend.attach(path, source, file_system, local);
            pretend.write(&format!("{path}/inside"));
        }
        pretend
    }

    #[test]
    fn other_disks_are_skipped_and_named_wherever_they_are() {
        let pretend = crowded();

        let scan = pretend.scan("");

        assert_eq!(
            skipped(&scan, &pretend.root),
            [
                ("System/Volumes/Hardware", DiskKind::SystemVolume),
                ("System/Volumes/Share", DiskKind::Network),
                ("System/Volumes/Stick", DiskKind::External),
                ("System/Volumes/VM", DiskKind::SystemVolume),
                ("System/Volumes/xarts", DiskKind::SystemVolume),
                ("Users/sam/Runtimes/iOS", DiskKind::DiskImage),
                ("Volumes/Backup", DiskKind::External),
                ("Volumes/Second", DiskKind::Other),
                ("Volumes/Team Share", DiskKind::Network),
                ("Volumes/snapshot", DiskKind::Other),
            ]
            .map(|(path, kind)| (path.to_owned(), kind))
        );
        for entry in ["dev", "System/Volumes/Data/home"] {
            let entry = find(&scan, entry).unwrap();
            assert_eq!((entry.kind, entry.size), (EntryKind::Folder, 0));
            assert!(entry.finished);
        }
        // A volume of its own on the startup disk is part of the Mac.
        assert!(find(&scan, "nix/inside").is_some());
        assert_eq!(megabytes(scan.tree().root()), 6);
        // Nothing asks about a network share.
        assert!(
            !pretend
                .programs
                .recorded()
                .iter()
                .any(|c| c.contains("nas"))
        );
    }

    #[test]
    fn a_disk_is_recognised_by_either_path_through_a_firmlink() {
        let pretend = crowded();
        pretend.write("System/Volumes/Data/Volumes/Backup/inside");

        let scan = pretend.scan("System/Volumes/Data");

        let backup = find(&scan, "Volumes/Backup").unwrap();
        assert_eq!(backup.kind, EntryKind::SkippedDisk(DiskKind::External));
    }

    #[test]
    fn another_disk_can_be_scanned_directly() {
        let mut pretend = crowded();
        pretend.attach("Volumes/Backup/nested", "/dev/disk3s9", "apfs", true);

        let scan = pretend.scan("Volumes/Backup");

        assert!(find(&scan, "inside").is_some());
        assert_eq!(
            skipped(&scan, &pretend.root),
            [("Volumes/Backup/nested".to_owned(), DiskKind::Other)]
        );
        assert_eq!(scan.summary(), None);
        // A folder further down is no different.
        pretend.write("Volumes/Backup/photos/beach");
        assert!(find(&pretend.scan("Volumes/Backup/photos"), "beach").is_some());
    }

    #[test]
    fn the_summary_compares_with_what_macos_reports() {
        let mut pretend = Pretend::new(vec![
            (
                "/usr/sbin/diskutil apfs list -plist disk3",
                volumes(&[
                    ("disk3s1", "Macintosh HD", "System", 13),
                    ("disk3s2", "Preboot", "Preboot", 9),
                    ("disk3s3", "Recovery", "Recovery", 2),
                    ("disk3s4", "Empty", "Update", 0),
                    ("disk3s5", "Data", "Data", 198),
                    // Its device starts like that of Preboot.
                    ("disk3s20", "Nix Store", "", 7),
                    ("disk3s6", "VM", "VM", 1),
                    // Someone's own volume, not attached.
                    ("disk3s8", "Archive", "", 5),
                ]),
            ),
            (
                "/usr/sbin/diskutil apfs listSnapshots -plist /dev/disk3s5",
                plist("<key>Snapshots</key><array><dict/><dict/></array>"),
            ),
        ]);
        for (path, source) in [
            ("nix", "/dev/disk3s20"),
            ("System/Volumes/Preboot", "/dev/disk3s2"),
            ("System/Volumes/Update", "/dev/disk3s4"),
            ("System/Volumes/VM", "/dev/disk3s6"),
            ("System/Volumes/xarts", "/dev/disk1s2"),
            // The name of a cause, but another disk.
            ("Volumes/Preboot", "/dev/disk7s1"),
        ] {
            pretend.attach(path, source, "apfs", true);
        }

        let scan = pretend.scan("");

        let summary = scan.summary().unwrap();
        assert_eq!(summary.found, scan.tree().root().size);
        let volume = |name: &str, size, path: Option<&str>| Cause::SystemVolume {
            name: name.into(),
            size,
            path: path.map(|path| pretend.root.join(path)),
        };
        assert_eq!(
            summary.causes,
            [
                Cause::Snapshots { count: 2 },
                volume("Preboot", 9, Some("System/Volumes/Preboot")),
                volume("Recovery", 2, None),
                volume("VM", 1, Some("System/Volumes/VM")),
            ]
        );
        // Whatever isn't a cause is still named, but nothing is named twice.
        let mut skipped: Vec<_> = summary
            .skipped_disks
            .iter()
            .map(|disk| disk.path.strip_prefix(&pretend.root).unwrap())
            .collect();
        skipped.sort();
        assert_eq!(
            skipped,
            [
                "System/Volumes/Update",
                "System/Volumes/xarts",
                "Volumes/Preboot"
            ]
            .map(Path::new)
        );
        assert_eq!(scan.skipped_disks().len(), 5);

        // Another disk may hide a volume that is a cause.
        pretend.attach("System/Volumes/VM", "//sam@nas/vm", "smbfs", false);
        let summary = pretend.scan("").summary().unwrap();
        let vm = pretend.root.join("System/Volumes/VM");
        let share = summary.skipped_disks.iter().find(|disk| disk.path == vm);
        assert_eq!(share.unwrap().kind, DiskKind::Network);
        // The temporary folder's disk, for want of a pretend one.
        let df = std::process::Command::new("/bin/df")
            .arg("-k")
            .arg(&pretend.root)
            .output()
            .unwrap();
        let df = String::from_utf8(df.stdout).unwrap();
        let columns: Vec<_> = df.lines().last().unwrap().split_whitespace().collect();
        let kilobytes = |column: usize| columns[column].parse::<u64>().unwrap();
        let used = (kilobytes(1) - kilobytes(3)) * 1024;
        // Other programs use the disk meanwhile.
        assert!(summary.used.abs_diff(used) < used / 10);
    }

    #[test]
    fn causes_that_cannot_be_found_out_are_left_out() {
        let pretend = Pretend::new(vec![]);

        let summary = pretend.scan("").summary().unwrap();

        assert!(summary.used > 0);
        assert_eq!(summary.causes, []);
    }

    #[test]
    fn a_network_share_is_not_local_by_any_path() {
        let mac = crowded().mac;
        for (path, local) in [
            ("Volumes/Team Share/project", false),
            ("Users/sam/../../Volumes/Team Share", false),
            ("System/Volumes/Data/Volumes/Team Share", false),
            ("Volumes/Team Share/../Backup", true),
            ("Users/sam", true),
        ] {
            assert_eq!(mac.is_local(&mac.root.join(path)), local, "{path}");
        }
    }

    #[test]
    fn having_no_snapshots_is_no_cause() {
        let pretend = Pretend::new(vec![(
            "/usr/sbin/diskutil apfs listSnapshots -plist /dev/disk3s5",
            plist("<key>Snapshots</key><array/>"),
        )]);

        assert_eq!(pretend.scan("").summary().unwrap().causes, []);
    }

    #[test]
    fn without_a_list_of_firmlinks_nothing_is_counted_twice() {
        let mut pretend = Pretend::new(vec![(
            "/usr/sbin/diskutil apfs list -plist disk3",
            volumes(&[("disk3s5", "Data", "Data", 198)]),
        )]);
        pretend.mac.firmlinks.clear();

        let scan = pretend.scan("");

        assert_eq!(megabytes(scan.tree().root()), 3);
        assert_eq!(
            skipped(&scan, &pretend.root),
            [("System/Volumes/Data".to_owned(), DiskKind::SystemVolume)]
        );
        // Most of it was found through the firmlinks, even so.
        assert_eq!(scan.summary().unwrap().causes, []);
    }

    #[test]
    fn a_volume_attached_twice_is_counted_once() {
        let mut pretend = Pretend::new(vec![]);
        for (path, source) in [
            ("Volumes/live", "/dev/disk3s1"),
            ("Volumes/snapshot", "/dev/disk3s5s1"),
        ] {
            pretend.attach(path, source, "apfs", true);
            pretend.write(&format!("{path}/inside"));
        }

        let scan = pretend.scan("");

        assert_eq!(megabytes(scan.tree().root()), 5);
        assert_eq!(scan.skipped_disks().len(), 2);
    }

    #[test]
    fn partitions_without_shared_space_are_separate_disks() {
        let mut pretend = Pretend::new(vec![]);
        pretend.attach("Volumes/One", "/dev/disk7s1", "exfat", true);
        pretend.attach("Volumes/One/Two", "/dev/disk7s2", "exfat", true);

        let scan = pretend.scan("Volumes/One");

        assert_eq!(scan.skipped_disks().len(), 1);
    }

    #[test]
    fn a_disk_attached_during_the_scan_is_not_part_of_it() {
        let temp = tempfile::tempdir().unwrap();
        let boundaries = bare(temp.path()).boundaries(temp.path());
        let device = |path: &Path| rustix::fs::lstat(path).unwrap().st_dev;

        assert!(boundaries.covers(device(temp.path())));
        // Always attached, so it can stand in for a disk no one expected.
        assert!(!boundaries.covers(device(Path::new("/dev"))));
    }

    #[test]
    fn privacy_protection_is_claimed_only_where_full_disk_access_would_help() {
        let mut pretend = Pretend::new(vec![]);
        let reason = |mac: &Mac, errno, path| mac.unreadable(errno, &pretend.root.join(path));
        let mail = "Users/sam/Library/Mail";

        for (errno, path, expected) in [
            (Errno::PERM, mail, Unreadable::PrivacyProtection),
            (
                Errno::PERM,
                "System/Volumes/Data/Users/sam/Library/Mail",
                Unreadable::PrivacyProtection,
            ),
            (Errno::PERM, "Volumes/Backup", Unreadable::PrivacyProtection),
            (Errno::PERM, "private/var/db/oah", Unreadable::Other),
            (Errno::ACCESS, mail, Unreadable::Permission),
            (Errno::IO, mail, Unreadable::Other),
        ] {
            assert_eq!(reason(&pretend.mac, errno, path), expected, "{path}");
        }

        pretend.mac.full_disk_access = true;
        let reason = pretend
            .mac
            .unreadable(Errno::PERM, &pretend.root.join(mail));
        assert_eq!(reason, Unreadable::Other);
    }

    #[test]
    fn this_mac_has_a_startup_disk_and_firmlinks() {
        let mac = Mac::read().unwrap();

        let startup = mac.mounts.iter().find(|m| m.path == Path::new("/"));
        assert!(startup.unwrap().device().is_some());
        assert!(startup.unwrap().local);
        let users = mac
            .firmlinks
            .iter()
            .find(|l| l.system == Path::new("/Users"));
        assert_eq!(users.unwrap().data, Path::new("/System/Volumes/Data/Users"));
        assert_eq!(
            mac.boundaries(Path::new("/"))
                .inside(Path::new("/System/Volumes"))
                .unwrap()[OsStr::new("Data")],
            Boundary::Enter
        );
    }
}
