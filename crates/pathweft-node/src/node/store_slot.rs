//! One shared HTTPS store transfer slot (E-134). Sending (uploads and deletes) and
//! receiving share it, so the phone runs at most one store transfer at a time. The
//! guard clears the slot on drop, including when its task panics or is dropped, and
//! wakes the item tick.

use super::*;
use std::sync::Mutex;

#[derive(Default)]
struct SlotInner {
    busy: bool,
    upload_wire: Option<Uuid>,
}

pub(crate) struct StoreSlot {
    inner: Mutex<SlotInner>,
    wake: Arc<Notify>,
}

/// Held for the whole transfer; dropping it (finish, panic or cancelled task) frees the slot.
pub(crate) struct StoreTransferGuard {
    slot: Arc<StoreSlot>,
}

impl StoreSlot {
    pub(crate) fn new(wake: Arc<Notify>) -> Self {
        Self {
            inner: Mutex::new(SlotInner::default()),
            wake,
        }
    }

    /// Take the slot when free. `upload_wire` is the item shown as "uploading" (the
    /// receiving side passes `None`). The returned guard frees the slot on drop.
    pub(crate) fn try_take(
        self: &Arc<Self>,
        upload_wire: Option<Uuid>,
    ) -> Option<StoreTransferGuard> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.busy {
            return None;
        }
        inner.busy = true;
        inner.upload_wire = upload_wire;
        Some(StoreTransferGuard {
            slot: Arc::clone(self),
        })
    }

    pub(crate) fn busy(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).busy
    }

    pub(crate) fn upload_wire(&self) -> Option<Uuid> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upload_wire
    }
}

impl Drop for StoreTransferGuard {
    fn drop(&mut self) {
        {
            let mut inner = self.slot.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.busy = false;
            inner.upload_wire = None;
        }
        self.slot.wake.notify_one();
    }
}
