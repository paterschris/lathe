use crate::util::atomic_incr_if_not_zero;
use parking_lot::{RwLock, RwLockUpgradableReadGuard};
use slotmap::SlotMap;
use smallvec::SmallVec;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicUsize, Ordering::SeqCst},
};

slotmap::new_key_type! {
    /// A globally unique identifier for a focusable element.
    pub struct FocusId;
}

#[derive(Default)]
pub(crate) struct FocusRegistry {
    inner: Arc<RwLock<FocusMap>>,
}

#[derive(Default)]
struct FocusMap {
    handles: SlotMap<FocusId, FocusRef>,
    dropped_handles: SmallVec<[FocusId; 4]>,
}

struct FocusRef {
    ref_count: AtomicUsize,
    tab_index: isize,
    tab_stop: bool,
}

/// A handle which can be used to track and manipulate the focused element in a window.
pub struct FocusHandle {
    pub(crate) id: FocusId,
    handles: Arc<RwLock<FocusMap>>,
    /// The index of this element in the tab order.
    pub tab_index: isize,
    /// Whether this element can be focused by tab navigation.
    pub tab_stop: bool,
}

impl std::fmt::Debug for FocusHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!("FocusHandle({:?})", self.id))
    }
}

impl FocusRegistry {
    pub(crate) fn allocate(&self) -> FocusHandle {
        let id = self.inner.write().handles.insert(FocusRef {
            ref_count: AtomicUsize::new(1),
            tab_index: 0,
            tab_stop: false,
        });

        FocusHandle {
            id,
            tab_index: 0,
            tab_stop: false,
            handles: self.inner.clone(),
        }
    }

    pub(crate) fn get(&self, id: FocusId) -> Option<FocusHandle> {
        FocusHandle::for_id(id, &self.inner)
    }

    pub(crate) fn weak(&self, id: FocusId) -> WeakFocusHandle {
        WeakFocusHandle {
            id,
            handles: Arc::downgrade(&self.inner),
        }
    }

    pub(crate) fn reclaim_dropped(&self) -> SmallVec<[FocusId; 4]> {
        let mut map = self.inner.write();
        let dropped = std::mem::take(&mut map.dropped_handles);
        for id in &dropped {
            map.handles.remove(*id);
        }
        dropped
    }
}

impl FocusHandle {
    fn for_id(id: FocusId, handles: &Arc<RwLock<FocusMap>>) -> Option<Self> {
        let lock = handles.read();
        let focus = lock.handles.get(id)?;
        if atomic_incr_if_not_zero(&focus.ref_count) == 0 {
            return None;
        }
        Some(Self {
            id,
            tab_index: focus.tab_index,
            tab_stop: focus.tab_stop,
            handles: handles.clone(),
        })
    }

    /// Sets the tab index of the element associated with this handle.
    pub fn tab_index(mut self, index: isize) -> Self {
        self.tab_index = index;
        if let Some(focus) = self.handles.write().handles.get_mut(self.id) {
            focus.tab_index = index;
        }
        self
    }

    /// Sets whether the element associated with this handle is a tab stop.
    ///
    /// When `false`, the element will not be included in the tab order.
    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.tab_stop = tab_stop;
        if let Some(focus) = self.handles.write().handles.get_mut(self.id) {
            focus.tab_stop = tab_stop;
        }
        self
    }

    /// Converts this focus handle into a weak variant, which does not prevent it from being released.
    pub fn downgrade(&self) -> WeakFocusHandle {
        WeakFocusHandle {
            id: self.id,
            handles: Arc::downgrade(&self.handles),
        }
    }
}

impl Clone for FocusHandle {
    fn clone(&self) -> Self {
        Self::for_id(self.id, &self.handles).unwrap()
    }
}

impl PartialEq for FocusHandle {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for FocusHandle {}

impl Drop for FocusHandle {
    fn drop(&mut self) {
        let handles = self.handles.upgradable_read();
        let focus = handles.handles.get(self.id).expect("focus handle missing");
        let previous_count = focus.ref_count.fetch_sub(1, SeqCst);
        assert_ne!(previous_count, 0, "over-released focus handle");
        if previous_count == 1 {
            RwLockUpgradableReadGuard::upgrade(handles)
                .dropped_handles
                .push(self.id);
        }
    }
}

/// A weak reference to a focus handle.
#[derive(Clone, Debug)]
pub struct WeakFocusHandle {
    id: FocusId,
    handles: Weak<RwLock<FocusMap>>,
}

impl WeakFocusHandle {
    /// Attempts to upgrade the [WeakFocusHandle] to a [FocusHandle].
    pub fn upgrade(&self) -> Option<FocusHandle> {
        let handles = self.handles.upgrade()?;
        FocusHandle::for_id(self.id, &handles)
    }
}

impl PartialEq for WeakFocusHandle {
    fn eq(&self, other: &WeakFocusHandle) -> bool {
        self.id == other.id
    }
}

impl Eq for WeakFocusHandle {}

impl PartialEq<FocusHandle> for WeakFocusHandle {
    fn eq(&self, other: &FocusHandle) -> bool {
        self.id == other.id
    }
}

impl PartialEq<WeakFocusHandle> for FocusHandle {
    fn eq(&self, other: &WeakFocusHandle) -> bool {
        self.id == other.id
    }
}

#[cfg(test)]
mod tests {
    use crate::{self as gpui, AppContext as _, TestAppContext};

    #[gpui::test]
    async fn test_focus_handle_release(cx: &mut TestAppContext) {
        let (handle, survivor) = cx.update(|cx| (cx.focus_handle(), cx.focus_handle()));
        let handle_id = handle.id;
        let registry = handle.handles.clone();
        let weak_handle = handle.downgrade();
        let retained = handle.clone();
        drop(handle);

        cx.update(|_| {});
        {
            let handles = registry.read();
            assert_eq!(handles.handles.len(), 2);
            assert!(handles.dropped_handles.is_empty());
        }
        assert_eq!(weak_handle.upgrade().as_ref(), Some(&retained));

        cx.background_spawn(async move { drop(retained) }).await;
        assert_eq!(weak_handle.upgrade(), None);
        assert_eq!(registry.read().dropped_handles.as_slice(), [handle_id]);
        cx.update(|_| {});
        {
            let handles = registry.read();
            assert_eq!(handles.handles.keys().collect::<Vec<_>>(), [survivor.id]);
            assert!(handles.dropped_handles.is_empty());
        }

        let replacements = cx.update(|cx| [cx.focus_handle(), cx.focus_handle()]);
        assert_eq!(weak_handle.upgrade(), None);
        cx.update(|cx| {
            drop(replacements);
            cx.defer(move |_| drop(survivor));
        });
        {
            let handles = registry.read();
            assert_eq!(handles.handles.len(), 0);
            assert!(handles.dropped_handles.is_empty());
        }
    }
}
