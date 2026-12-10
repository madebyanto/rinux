use super::address_space::{AddressSpace, AddressSpaceError};
use super::paging;
use super::uaccess;
use super::vma::{self, VmMap};
use crate::sync::{SpinLock, SpinLockGuard};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapError {
    Invalid,
    NoMemory,
    Protected,
}

pub struct UserMemory {
    pub address_space: AddressSpace,
    pub vma: VmMap,
    pub heap_start: usize,
    pub heap_break: usize,
}

impl UserMemory {
    pub fn new(
        address_space: AddressSpace,
        vma: VmMap,
        heap_start: usize,
        heap_break: usize,
    ) -> Self {
        Self {
            address_space,
            vma,
            heap_start,
            heap_break,
        }
    }

    pub fn try_clone(&self) -> Result<Self, AddressSpaceError> {
        Ok(Self {
            address_space: self.address_space.clone_user()?,
            vma: self.vma.clone(),
            heap_start: self.heap_start,
            heap_break: self.heap_break,
        })
    }

    pub fn brk(&mut self, requested: usize) -> usize {
        let current = self.heap_break;
        if self.heap_start == 0
            || requested == 0
            || requested < self.heap_start
            || requested == current
        {
            return current;
        }
        let plan = match self
            .vma
            .plan_heap_resize(self.heap_start, current, requested)
        {
            Ok(plan) => plan,
            Err(_) => return current,
        };
        if let Some((start, end)) = plan.grow() {
            if !self.map_pages(start, end, vma::HEAP_PROT) {
                return current;
            }
        } else if let Some((start, end)) = plan.shrink() {
            self.unmap_pages(start, end);
        }
        if self.vma.commit_heap_resize(&plan).is_err() {
            if let Some((start, end)) = plan.grow() {
                self.unmap_pages(start, end);
            }
            return current;
        }
        self.heap_break = requested;
        requested
    }

    pub fn mmap(
        &mut self,
        address: usize,
        length: usize,
        prot: u32,
        flags: u32,
    ) -> Result<usize, MapError> {
        if length == 0 || !vma::valid_prot(prot) {
            return Err(MapError::Invalid);
        }
        let length = vma::page_align_up(length).ok_or(MapError::Invalid)?;
        let area_flags = vma::MAP_PRIVATE | vma::MAP_ANONYMOUS;

        if flags & vma::MAP_FIXED != 0 {
            if !uaccess::fixed_mapping_valid(address, length) {
                return Err(MapError::Invalid);
            }
            let end = address.checked_add(length).ok_or(MapError::Invalid)?;
            if self.intersects_heap(address, end) {
                return Err(MapError::Protected);
            }
            self.unmap_pages(address, end);
            self.vma
                .replace_range(address, end, prot, area_flags)
                .map_err(|_| MapError::Invalid)?;
            self.populate(address, end, prot, flags)?;
            return Ok(address);
        }

        let base = self
            .vma
            .place_mapping(address, length, uaccess::MMAP_TOP, uaccess::MMAP_BOTTOM)
            .ok_or(MapError::NoMemory)?;
        let end = base.checked_add(length).ok_or(MapError::NoMemory)?;
        self.vma
            .insert_range(base, end, prot, area_flags)
            .map_err(|_| MapError::NoMemory)?;
        self.populate(base, end, prot, flags)?;
        Ok(base)
    }

    pub fn munmap(&mut self, address: usize, length: usize) -> Result<(), MapError> {
        if length == 0 || address % vma::PAGE_SIZE != 0 {
            return Err(MapError::Invalid);
        }
        let length = vma::page_align_up(length).ok_or(MapError::Invalid)?;
        let end = address.checked_add(length).ok_or(MapError::Invalid)?;
        if end > uaccess::USER_TOP {
            return Err(MapError::Invalid);
        }
        if uaccess::overlaps_trampoline(address, end)
            || uaccess::overlaps_stack(address, end)
            || self.intersects_heap(address, end)
        {
            return Err(MapError::Protected);
        }
        self.unmap_pages(address, end);
        self.vma
            .remove_range(address, end)
            .map_err(|_| MapError::Invalid)?;
        Ok(())
    }

    pub fn mprotect(&mut self, address: usize, length: usize, prot: u32) -> Result<(), MapError> {
        if length == 0 || address % vma::PAGE_SIZE != 0 || !vma::valid_prot(prot) {
            return Err(MapError::Invalid);
        }
        let length = vma::page_align_up(length).ok_or(MapError::Invalid)?;
        let end = address.checked_add(length).ok_or(MapError::Invalid)?;
        if end > uaccess::USER_TOP {
            return Err(MapError::Invalid);
        }
        if uaccess::overlaps_trampoline(address, end)
            || uaccess::overlaps_stack(address, end)
            || self.intersects_heap(address, end)
        {
            return Err(MapError::Protected);
        }
        self.vma
            .protect(address, end, prot)
            .map_err(|_| MapError::NoMemory)?;
        if prot == vma::PROT_NONE {
            self.unmap_pages(address, end);
        } else {
            let writable = prot & vma::PROT_WRITE != 0;
            let executable = prot & vma::PROT_EXEC != 0;
            let mut page = address;
            while page < end {
                self.address_space.protect_user(page, writable, executable);
                page += vma::PAGE_SIZE;
            }
        }
        Ok(())
    }

    pub fn page_flags(prot: u32) -> u64 {
        let mut flags = paging::USER;
        if prot & vma::PROT_WRITE != 0 {
            flags |= paging::WRITABLE;
        }
        if prot & vma::PROT_EXEC == 0 {
            flags |= paging::NO_EXECUTE;
        }
        flags
    }

    fn map_pages(&mut self, start: usize, end: usize, prot: u32) -> bool {
        let flags = Self::page_flags(prot);
        let mut page = start;
        while page < end {
            if self.address_space.map_zeroed_user(page, flags).is_err() {
                self.unmap_pages(start, page);
                return false;
            }
            page += vma::PAGE_SIZE;
        }
        true
    }

    fn unmap_pages(&mut self, start: usize, end: usize) {
        let mut page = start;
        while page < end {
            let _ = self.address_space.unmap_user(page);
            page += vma::PAGE_SIZE;
        }
    }

    fn populate(
        &mut self,
        start: usize,
        end: usize,
        prot: u32,
        flags: u32,
    ) -> Result<(), MapError> {
        if flags & vma::MAP_POPULATE == 0 || prot == vma::PROT_NONE {
            return Ok(());
        }
        if self.map_pages(start, end, prot) {
            return Ok(());
        }
        self.unmap_pages(start, end);
        let _ = self.vma.remove_range(start, end);
        Err(MapError::NoMemory)
    }

    fn heap_extent(&self) -> Option<(usize, usize)> {
        if self.heap_start == 0 || self.heap_break <= self.heap_start {
            return None;
        }
        let end = vma::page_align_up(self.heap_break)?;
        Some((self.heap_start, end))
    }

    fn intersects_heap(&self, start: usize, end: usize) -> bool {
        match self.heap_extent() {
            Some((heap_start, heap_end)) => start < heap_end && heap_start < end,
            None => false,
        }
    }
}

pub struct SharedMemory {
    root: usize,
    state: SpinLock<UserMemory>,
}

impl SharedMemory {
    pub fn new(memory: UserMemory) -> Self {
        Self {
            root: memory.address_space.root(),
            state: SpinLock::new(memory),
        }
    }

    pub fn root(&self) -> usize {
        self.root
    }

    pub fn lock(&self) -> SpinLockGuard<'_, UserMemory> {
        self.state.lock()
    }
}
