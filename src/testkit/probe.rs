//! What a test can see of an open from inside it: how many rows each migration source scan read, and the room checks
//! made before a copy, whose free figure a test can force. Each is per thread, since an open runs on the thread that
//! asked for it, so tests running side by side never see each other's.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

thread_local! {
    static SCANNED: RefCell<BTreeMap<&'static str, u64>> = const { RefCell::new(BTreeMap::new()) };
    static FORCED_FREE: Cell<Option<u64>> = const { Cell::new(None) };
    static ROOM_CHECKS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// Counts a row read from the old space `source` by a migration's scan
pub(crate) fn scanned(source: &'static str) {
    SCANNED.with_borrow_mut(|scanned| *scanned.entry(source).or_default() += 1);
}

/// How many rows each old space's scans have read on this thread since the last call, by full name
pub fn take_scans() -> BTreeMap<&'static str, u64> {
    SCANNED.take()
}

/// Records a check that a copy of `size` bytes fits, and gives the free figure it goes by: the forced one if a test
/// set one, or `free`
pub(crate) fn checking_room(size: u64, free: u64) -> u64 {
    ROOM_CHECKS.with_borrow_mut(|checks| checks.push(size));
    FORCED_FREE.get().unwrap_or(free)
}

/// The size of each copy this thread has checked room for since the last call, in order
pub fn take_room_checks() -> Vec<u64> {
    ROOM_CHECKS.take()
}

/// Makes every room check on this thread find `bytes` free until the guard is dropped
pub fn force_free_space(bytes: u64) -> ForcedFreeSpace {
    FORCED_FREE.set(Some(bytes));
    ForcedFreeSpace(())
}

/// See [`force_free_space`]
#[must_use = "the free space is only forced while this is held"]
pub struct ForcedFreeSpace(());

impl Drop for ForcedFreeSpace {
    fn drop(&mut self) {
        FORCED_FREE.set(None);
    }
}
