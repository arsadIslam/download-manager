use crate::{DM_INTERNAL, DM_INVALID_HANDLE};
use download_manager_core::DownloadManager;
use std::sync::{Arc, Mutex, OnceLock};

pub(crate) struct Manager {
    pub core: DownloadManager,
    pub shutdown_result: Mutex<Option<u32>>,
}

#[derive(Default)]
struct Registry {
    slots: Vec<Slot>,
}

struct Slot {
    generation: u32,
    manager: Option<Arc<Manager>>,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

pub(crate) fn insert(core: DownloadManager) -> Result<u64, u32> {
    let manager = Arc::new(Manager {
        core,
        shutdown_result: Mutex::new(None),
    });
    let mut registry = registry().lock().map_err(|_| DM_INTERNAL)?;
    registry.insert(manager)
}

pub(crate) fn get(handle: u64) -> Result<Arc<Manager>, u32> {
    let registry = registry().lock().map_err(|_| DM_INTERNAL)?;
    registry
        .slot(handle)?
        .manager
        .clone()
        .ok_or(DM_INVALID_HANDLE)
}

pub(crate) fn release(handle: u64) -> Result<(), u32> {
    let manager = {
        let mut registry = registry().lock().map_err(|_| DM_INTERNAL)?;
        let index = registry.index(handle)?;
        registry.slots[index]
            .manager
            .take()
            .ok_or(DM_INVALID_HANDLE)?
    };
    // Releasing the final core handle can send a shutdown command. Do that outside the registry lock.
    drop(manager);
    Ok(())
}

impl Registry {
    fn insert(&mut self, manager: Arc<Manager>) -> Result<u64, u32> {
        let vacant = self
            .slots
            .iter()
            .position(|slot| slot.manager.is_none() && slot.generation < u32::MAX);
        let index = vacant.unwrap_or(self.slots.len());
        let key = u32::try_from(index)
            .ok()
            .and_then(|index| index.checked_add(1))
            .ok_or(DM_INTERNAL)?;
        if let Some(slot) = self.slots.get_mut(index) {
            slot.generation += 1;
            slot.manager = Some(manager);
        } else {
            self.slots.push(Slot {
                generation: 1,
                manager: Some(manager),
            });
        }
        let generation = self.slots[index].generation;
        Ok((u64::from(generation) << 32) | u64::from(key))
    }

    fn index(&self, handle: u64) -> Result<usize, u32> {
        let key = handle as u32;
        let index = key.checked_sub(1).ok_or(DM_INVALID_HANDLE)? as usize;
        let generation = (handle >> 32) as u32;
        self.slots
            .get(index)
            .filter(|slot| slot.generation == generation)
            .map(|_| index)
            .ok_or(DM_INVALID_HANDLE)
    }

    fn slot(&self, handle: u64) -> Result<&Slot, u32> {
        Ok(&self.slots[self.index(handle)?])
    }
}
