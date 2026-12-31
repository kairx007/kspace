//! How much space a deletion freed.

use super::*;

/// An engine that asks this about free space.
fn engine(
    setup: &Setup,
    free_space: impl Fn(&OwnedFd) -> Option<u64> + Send + Sync + 'static,
    at: impl Fn(Moment, &Path) + Send + Sync + 'static,
) -> Engine {
    let mac = setup.pretend.mac.clone();
    setup.engine_with(move || Ok(mac.clone()), free_space, at)
}

/// A disk with these readings of free space, one after another.
fn readings(readings: &[Option<u64>]) -> impl Fn(&OwnedFd) -> Option<u64> + use<> {
    let left = Mutex::new(Vec::from(readings).into_iter());
    move |_| left.lock().unwrap().next().expect("no more readings")
}

/// The space freed on such a disk by deleting both `node_modules` in these
/// ways.
fn freed(read: &[Option<u64>], methods: [Method; 2]) -> Option<u64> {
    let setup = Setup::new();
    let engine = engine(&setup, readings(read), |_, _| {});
    let paths = ["shop/node_modules", "site/node_modules"];
    let requests = paths.into_iter().zip(methods);
    let requests =
        requests.map(|(path, method)| Request::new(setup.item(path), method, allowed(Safe)));
    let mut deletion = engine.delete(requests.collect());
    deletion.wait();
    let done =
        |outcome: Option<&Outcome>| matches!(outcome, Some(Outcome::Deleted | Outcome::Trashed));
    assert!(deletion.results().all(|result| done(result.outcome)));
    deletion.space().freed
}

#[test]
fn only_what_changes_during_permanent_deletions_counts() {
    use Method::{Permanent, Trash};
    // Between the two, another program wrote 50.
    let readings = [100, 130, 80, 87].map(Some);
    assert_eq!(freed(&readings, [Permanent; 2]), Some(37));
    assert_eq!(freed(&readings[..2], [Trash, Permanent]), Some(30));
    assert_eq!(freed(&[], [Trash; 2]), Some(0));
}

#[test]
fn freed_space_is_unknown_if_it_makes_no_sense() {
    for (readings, expected) in [
        ([Some(100), Some(90), Some(90), Some(130)], Some(30)),
        ([Some(100), Some(90), Some(90), Some(95)], None),
        ([Some(100), Some(100), Some(100), Some(100)], Some(0)),
        ([None, Some(100), Some(100), Some(130)], None),
        ([Some(100), Some(130), Some(130), None], None),
    ] {
        let freed = freed(&readings, [Method::Permanent; 2]);
        assert_eq!(freed, expected, "{readings:?}");
    }
}

#[test]
fn an_item_left_as_it_was_freed_nothing() {
    let setup = Setup::new();
    let item = setup.item("notes");
    let new = setup.path("notes/new");
    // Another program writes 50 meanwhile, which must not count.
    let read = readings(&[Some(100), Some(50)]);
    let engine = engine(&setup, read, move |moment, _| {
        if moment == Moment::Opening {
            fs::write(&new, "").unwrap();
        }
    });

    for failed in [true, false] {
        let mut deletion = engine.delete(vec![request(&item)]);
        deletion.wait();
        let outcome = deletion.results().next().unwrap().outcome.unwrap();
        assert_eq!(matches!(outcome, Outcome::Failed(_)), failed);
        assert_eq!(deletion.space().freed, Some(0));
    }
}

/// A disk of its own, so that no other program changes its free space.
#[test]
fn the_space_freed_on_a_real_disk_is_measured() {
    let setup = Setup::new();
    let image = Image::new();
    let disk = setup.path("notes/inner");
    image.attach(&disk);
    let write = |name: &str| {
        let mut file = File::create(disk.join(name)).unwrap();
        io::Write::write_all(&mut file, &vec![1; 1 << 20]).unwrap();
        file.sync_all().unwrap();
    };
    write("large");
    // Another link holds the space of this one.
    write("linked");
    fs::hard_link(disk.join("linked"), disk.join("other")).unwrap();
    let engine = engine(&setup, free_space, |_, _| {});

    for (name, megabytes) in [("large", 1), ("linked", 0)] {
        let scan = setup.pretend.scan(&format!("{HOME}/projects/notes/inner"));
        let item = item_of(&scan, name);
        assert_eq!(item.size(), 1 << 20);
        let mut deletion = engine.delete(vec![request(&item)]);
        deletion.wait();
        let outcome = deletion.results().next().unwrap().outcome;
        assert_eq!(outcome, Some(&Outcome::Deleted));
        let freed = deletion.space().freed.unwrap();
        // The disk's own records may take or free a little.
        assert!(freed.abs_diff(megabytes << 20) < 100_000, "{name}: {freed}");
    }
}
