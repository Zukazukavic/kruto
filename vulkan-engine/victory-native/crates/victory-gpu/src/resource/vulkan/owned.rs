//! A committed allocation or a console heap can come from the process
//! allocator. Hold its storage across command recording, execution and writeback.
use super::*;
use crate::vulkan::runtime::PrivateBacking;
use std::{collections::BTreeMap, sync::Weak};

static ALLOCATIONS: LazyLock<Mutex<BTreeMap<usize, Weak<Owner>>>> = LazyLock::new(Default::default);
pub(super) struct Owner {
    _backing: Backing,
    start: usize,
    len: usize,
    number: u64,
}
// The Arc pins the allocation or its reference-counted console heap. Access to
// its bytes is subject to the same guest fence ordering as mapped title pages.
unsafe impl Send for Owner {}
unsafe impl Sync for Owner {}
impl Drop for Owner {
    fn drop(&mut self) {
        let mut map = ALLOCATIONS.lock().unwrap();
        if map
            .get(&self.start)
            .is_some_and(|w| std::ptr::eq(w.as_ptr(), self))
        {
            map.remove(&self.start);
        }
    }
}
impl std::fmt::Debug for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Allocation").field(&self.number).finish()
    }
}
pub(super) fn take(resource: &mut Resource) -> Option<Arc<Owner>> {
    let address = resource.data();
    let (start, len) = match &resource.backing {
        Backing::Address(_) => return None,
        Backing::Committed(m) => (m.ptr.as_ptr() as usize, m.layout.size()),
        Backing::Placed { heap, .. } => {
            let h = unsafe { &*heap.cast::<Heap>() };
            (h.memory.ptr.as_ptr() as usize, h.memory.layout.size())
        }
    };
    let backing = std::mem::replace(&mut resource.backing, Backing::Address(address));
    let mut map = ALLOCATIONS.lock().unwrap();
    if let Some(owner) = map.get(&start).and_then(Weak::upgrade) {
        drop(map);
        drop(backing);
        return Some(owner);
    }
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let owner = Arc::new(Owner {
        _backing: backing,
        start,
        len,
        number: NEXT.fetch_add(1, Ordering::Relaxed),
    });
    map.insert(start, Arc::downgrade(&owner));
    Some(owner)
}
struct Window {
    owner: Arc<Owner>,
    at: usize,
    len: usize,
}
impl PrivateBacking for Window {
    fn id(&self) -> u64 {
        self.owner.number
    }
    fn owned(&self) -> bool {
        true
    }
    fn read(&self) -> Result<Option<Vec<u8>>> {
        let bytes = unsafe { std::slice::from_raw_parts(self.at as *const u8, self.len) };
        Ok(Some(bytes.to_vec()))
    }
    fn merge(&self, before: &[u8], after: &[u8]) -> Result<bool> {
        anyhow::ensure!(
            before.len() == self.len && after.len() == self.len,
            "owned allocation length"
        );
        for (i, (&a, &b)) in before.iter().zip(after).enumerate() {
            if a != b {
                unsafe { (self.at as *mut u8).add(i).write(b) };
            }
        }
        Ok(true)
    }
}
pub(crate) fn range(at: usize, len: usize) -> Option<Arc<dyn PrivateBacking>> {
    let end = at.checked_add(len)?;
    let owner = ALLOCATIONS
        .lock()
        .unwrap()
        .range(..=at)
        .next_back()?
        .1
        .upgrade()?;
    (end <= owner.start.checked_add(owner.len)?)
        .then(|| Arc::new(Window { owner, at, len }) as Arc<dyn PrivateBacking>)
}
