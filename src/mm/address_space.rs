use super::frame::{FrameError, FRAME_SIZE};
use super::pte::{frame_address, make_writable, validate_cow_leaf, with_frame, CowLeafError};
use super::{allocate_frame, frame_refcount, paging, release_frame};
use crate::arch::x86_64::cpu;
use core::ptr::{copy_nonoverlapping, write_bytes};

const PML4_SHIFT: usize = 39;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressSpaceError {
    OutOfMemory,
    UserRange,
    MapFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CowError {
    Leaf(CowLeafError),
    Frame(FrameError),
    OutOfMemory,
}

pub struct AddressSpace {
    root: usize,
}

impl AddressSpace {
    pub fn new() -> Result<Self, AddressSpaceError> {
        let root = paging::create_kernel_root().map_err(|_| AddressSpaceError::OutOfMemory)?;
        Ok(Self { root })
    }

    pub fn root(&self) -> usize {
        self.root
    }

    pub fn clone_user(&self) -> Result<Self, AddressSpaceError> {
        let root = paging::create_kernel_root().map_err(|_| AddressSpaceError::OutOfMemory)?;
        let child = Self { root };
        paging::clone_user_mappings(self.root, child.root)
            .map_err(|_| AddressSpaceError::MapFailed)?;
        Ok(child)
    }

    /// Resolves a write fault on a copy-on-write leaf in this address space.
    ///
    /// A last remaining reference is simply promoted to writable. A shared
    /// frame is copied into a fresh frame, the old reference is dropped, and
    /// the leaf is rewritten to point at the private copy.
    pub fn handle_cow_fault(&mut self, virt: usize) -> Result<(), CowError> {
        let slot = paging::leaf_slot_in(self.root, virt)
            .map_err(|_| CowError::Leaf(CowLeafError::NotPresent))?;
        let entry = paging::read_entry(slot);
        validate_cow_leaf(entry).map_err(CowError::Leaf)?;
        let old_phys = frame_address(entry);
        let refcount = frame_refcount(old_phys).map_err(CowError::Frame)?;
        let new_entry = if refcount > 1 {
            let new_phys = allocate_frame().ok_or(CowError::OutOfMemory)?;
            unsafe {
                copy_nonoverlapping(old_phys as *const u8, new_phys as *mut u8, FRAME_SIZE);
            }
            if let Err(error) = release_frame(old_phys) {
                let _ = release_frame(new_phys);
                return Err(CowError::Frame(error));
            }
            make_writable(with_frame(entry, new_phys))
        } else {
            make_writable(entry)
        };
        paging::write_entry(slot, new_entry);
        if self.root == paging::active_root() {
            cpu::invlpg(virt);
        }
        Ok(())
    }

    pub fn map_user(
        &mut self,
        virt: usize,
        phys: usize,
        flags: u64,
    ) -> Result<(), AddressSpaceError> {
        if virt >> PML4_SHIFT != paging::USER_PML4_INDEX {
            return Err(AddressSpaceError::UserRange);
        }
        paging::map_in(self.root, virt, phys, flags | paging::USER)
            .map_err(|_| AddressSpaceError::MapFailed)
    }

    /// Maps a fresh zero-filled page at `virt`.
    ///
    /// Used for anonymous memory (`brk` today, `mmap` next). The frame is
    /// released again when the mapping itself fails, so a partial map never
    /// leaks.
    pub fn map_zeroed_user(&mut self, virt: usize, flags: u64) -> Result<(), AddressSpaceError> {
        let phys = allocate_frame().ok_or(AddressSpaceError::OutOfMemory)?;
        unsafe { write_bytes(phys as *mut u8, 0, FRAME_SIZE) };
        if let Err(error) = self.map_user(virt, phys, flags) {
            let _ = release_frame(phys);
            return Err(error);
        }
        Ok(())
    }

    /// Removes a user page and drops this address space's frame reference.
    ///
    /// A shared copy-on-write frame survives through the other references;
    /// only the last one is returned to the allocator.
    pub fn unmap_user(&mut self, virt: usize) -> Result<(), AddressSpaceError> {
        if virt >> PML4_SHIFT != paging::USER_PML4_INDEX {
            return Err(AddressSpaceError::UserRange);
        }
        let phys = paging::unmap_in(self.root, virt).map_err(|_| AddressSpaceError::MapFailed)?;
        release_frame(phys).map_err(|_| AddressSpaceError::MapFailed)?;
        Ok(())
    }

    /// Rewrites the write/execute bits of a present user leaf.
    ///
    /// A copy-on-write leaf stays read-only even when `writable` is requested,
    /// so the next write still enters the COW path. A read-only leaf whose
    /// frame is shared with another address space is promoted to copy-on-write
    /// instead of writable: `mprotect(PROT_WRITE)` on a page inherited from
    /// `fork` must not hand two processes the same writable frame. Returns
    /// `false` when the page is not present (a lazy mapping that has not been
    /// faulted in yet).
    pub fn protect_user(&mut self, virt: usize, writable: bool, executable: bool) -> bool {
        if virt >> PML4_SHIFT != paging::USER_PML4_INDEX {
            return false;
        }
        paging::protect_leaf(self.root, virt, writable, executable)
    }

    /// Releases every user mapping while keeping the P4 root alive.
    ///
    /// Used when a process exits: its kernel stack, PID and zombie status must
    /// survive until `waitpid`, but the user frames can return to the allocator
    /// immediately instead of being pinned until the parent reaps the zombie.
    /// Shared copy-on-write frames only lose this address space's reference.
    ///
    /// `free_user_subtree` overwrites table entries the CPU may still walk, so
    /// an active root is replaced by the kernel root first; switching CR3 also
    /// discards the stale TLB entries for the released range.
    pub fn release_user_mappings(&mut self) {
        if paging::active_root() == self.root {
            cpu::write_cr3(paging::kernel_root());
        }
        paging::free_user_subtree(self.root);
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        self.release_user_mappings();
        let _ = release_frame(self.root);
    }
}
