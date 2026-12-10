use super::signal::{SigAction, NSIG};
use crate::fs::fd::FdTable;
use crate::mm::address_space::AddressSpaceError;
use crate::mm::user_memory::SharedMemory;
use crate::sync::SpinLock;
use alloc::sync::Arc;

pub const USER_FS_BASE_LIMIT: u64 = 1 << 47;

pub type SigActions = [SigAction; NSIG];
pub type SharedActions = Arc<SpinLock<SigActions>>;
pub type SharedFiles = Arc<SpinLock<FdTable>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sharing {
    pub vm: bool,
    pub files: bool,
    pub sighand: bool,
}

impl Sharing {
    pub const FORK: Self = Self {
        vm: false,
        files: false,
        sighand: false,
    };

    #[allow(dead_code)]
    pub const THREAD: Self = Self {
        vm: true,
        files: true,
        sighand: true,
    };
}

pub struct Resources {
    pub memory: Arc<SharedMemory>,
    pub files: SharedFiles,
    pub actions: SharedActions,
}

impl Resources {
    pub fn derive(&self, sharing: Sharing) -> Result<Self, AddressSpaceError> {
        let memory = if sharing.vm {
            self.memory.clone()
        } else {
            let copy = self.memory.lock().try_clone()?;
            Arc::new(SharedMemory::new(copy))
        };
        let files = if sharing.files {
            self.files.clone()
        } else {
            copy_files(&self.files)
        };
        let actions = if sharing.sighand {
            self.actions.clone()
        } else {
            let copy = *self.actions.lock();
            new_actions(copy)
        };
        Ok(Self {
            memory,
            files,
            actions,
        })
    }
}

pub fn new_files(table: FdTable) -> SharedFiles {
    Arc::new(SpinLock::new(table))
}

pub fn copy_files(files: &SharedFiles) -> SharedFiles {
    let copy = files.lock().clone();
    new_files(copy)
}

pub fn release_files(files: SharedFiles) -> Option<FdTable> {
    Arc::into_inner(files).map(SpinLock::into_inner)
}

pub fn new_actions(actions: SigActions) -> SharedActions {
    Arc::new(SpinLock::new(actions))
}

pub fn reset_actions_for_exec(actions: &SigActions) -> SigActions {
    let mut reset = *actions;
    for action in reset.iter_mut() {
        if action.is_caught() {
            *action = SigAction::DEFAULT;
        }
    }
    reset
}

pub const fn valid_user_fs_base(address: u64) -> bool {
    address < USER_FS_BASE_LIMIT
}
