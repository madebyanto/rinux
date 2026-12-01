//! Virtual memory areas.
//!
//! A [`VmMap`] is the per-process description of the user address space: a
//! sorted list of non-overlapping [`VmArea`]s. It is deliberately free of
//! hardware access so the whole module can be unit-tested on the host, and so
//! policy (which regions may overlap, where a top-down allocation fits, how
//! `brk` moves) can be changed without touching the page tables.
//!
//! Page tables are a separate concern: callers first ask the map where a
//! region may live or which page range a change covers, then program the
//! `AddressSpace` accordingly.

#![allow(dead_code)] // the full API is consumed incrementally by Phase A steps

use alloc::vec::Vec;

pub const PAGE_SIZE: usize = 4096;

pub const PROT_NONE: u32 = 0;
pub const PROT_READ: u32 = 1;
pub const PROT_WRITE: u32 = 2;
pub const PROT_EXEC: u32 = 4;

pub const MAP_SHARED: u32 = 0x01;
pub const MAP_PRIVATE: u32 = 0x02;
pub const MAP_FIXED: u32 = 0x10;
pub const MAP_ANONYMOUS: u32 = 0x20;

/// Protection of the anonymous heap created by `brk`.
pub const HEAP_PROT: u32 = PROT_READ | PROT_WRITE;
/// Flags describing that same heap.
pub const HEAP_FLAGS: u32 = MAP_PRIVATE | MAP_ANONYMOUS;

pub const fn page_align_down(address: usize) -> usize {
    address & !(PAGE_SIZE - 1)
}

/// Rounds `address` up to the next page, or `None` on overflow.
pub fn page_align_up(address: usize) -> Option<usize> {
    address
        .checked_add(PAGE_SIZE - 1)
        .map(|value| value & !(PAGE_SIZE - 1))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmError {
    /// `start >= end`, or a heap break below the heap start.
    InvalidRange,
    /// One of the bounds is not page aligned.
    Misaligned,
    /// The new area intersects an existing one.
    Overlap,
    /// The requested range is not fully covered by mapped areas.
    Unmapped,
}

/// One contiguous user mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmArea {
    pub start: usize,
    pub end: usize,
    pub prot: u32,
    pub flags: u32,
}

impl VmArea {
    pub fn new(start: usize, end: usize, prot: u32, flags: u32) -> Result<Self, VmError> {
        if start >= end {
            return Err(VmError::InvalidRange);
        }
        if start % PAGE_SIZE != 0 || end % PAGE_SIZE != 0 {
            return Err(VmError::Misaligned);
        }
        Ok(Self {
            start,
            end,
            prot,
            flags,
        })
    }

    pub const fn len(&self) -> usize {
        self.end - self.start
    }

    pub const fn contains(&self, address: usize) -> bool {
        address >= self.start && address < self.end
    }

    pub const fn overlaps(&self, start: usize, end: usize) -> bool {
        start < end && self.start < end && start < self.end
    }

    /// Whether two directly adjacent areas describe the same kind of memory.
    pub const fn compatible(&self, other: &Self) -> bool {
        self.prot == other.prot && self.flags == other.flags
    }
}

/// The page range a `brk` change maps or unmaps.
///
/// `old_page_end`/`new_page_end` are always page aligned: `brk` keeps the
/// byte-exact break in the process, but pages are mapped whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeapResize {
    pub heap_start: usize,
    pub old_page_end: usize,
    pub new_page_end: usize,
}

impl HeapResize {
    /// Pages the caller must map before committing the resize.
    pub const fn grow(&self) -> Option<(usize, usize)> {
        if self.new_page_end > self.old_page_end {
            Some((self.old_page_end, self.new_page_end))
        } else {
            None
        }
    }

    /// Pages the caller must unmap before committing the resize.
    pub const fn shrink(&self) -> Option<(usize, usize)> {
        if self.new_page_end < self.old_page_end {
            Some((self.new_page_end, self.old_page_end))
        } else {
            None
        }
    }
}

/// A sorted, non-overlapping set of user mappings.
///
/// Adjacent areas with the same protection and flags are coalesced, so the
/// map never holds two entries that could be one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VmMap {
    areas: Vec<VmArea>,
}

impl VmMap {
    pub const fn new() -> Self {
        Self { areas: Vec::new() }
    }

    pub fn areas(&self) -> &[VmArea] {
        &self.areas
    }

    pub fn len(&self) -> usize {
        self.areas.len()
    }

    pub fn is_empty(&self) -> bool {
        self.areas.is_empty()
    }

    /// The area containing `address`, if any.
    pub fn find(&self, address: usize) -> Option<&VmArea> {
        let mut low = 0;
        let mut high = self.areas.len();
        while low < high {
            let middle = (low + high) / 2;
            let area = &self.areas[middle];
            if address < area.start {
                high = middle;
            } else if address >= area.end {
                low = middle + 1;
            } else {
                return Some(area);
            }
        }
        None
    }

    /// The area containing `address` mutably, if any.
    pub fn find_mut(&mut self, address: usize) -> Option<&mut VmArea> {
        let index = self.index_of(address)?;
        Some(&mut self.areas[index])
    }

    fn index_of(&self, address: usize) -> Option<usize> {
        let mut low = 0;
        let mut high = self.areas.len();
        while low < high {
            let middle = (low + high) / 2;
            let area = &self.areas[middle];
            if address < area.start {
                high = middle;
            } else if address >= area.end {
                low = middle + 1;
            } else {
                return Some(middle);
            }
        }
        None
    }

    /// Whether any part of `[start, end)` is already mapped.
    pub fn overlaps(&self, start: usize, end: usize) -> bool {
        self.areas
            .iter()
            .any(|area| area.overlaps(start, end))
    }

    /// Inserts `area`, coalescing it with compatible neighbours.
    ///
    /// Overlapping (not merely adjacent) areas are rejected.
    pub fn insert(&mut self, area: VmArea) -> Result<(), VmError> {
        let mut index = self
            .areas
            .iter()
            .position(|existing| existing.start >= area.start)
            .unwrap_or(self.areas.len());

        if index > 0 && self.areas[index - 1].end > area.start {
            return Err(VmError::Overlap);
        }
        if index < self.areas.len() && self.areas[index].start < area.end {
            return Err(VmError::Overlap);
        }

        let mut merged = area;
        if index > 0 {
            let previous = self.areas[index - 1];
            if previous.end == merged.start && previous.compatible(&merged) {
                merged.start = previous.start;
                self.areas.remove(index - 1);
                index -= 1;
            }
        }
        while index < self.areas.len() {
            let next = self.areas[index];
            if next.start != merged.end || !next.compatible(&merged) {
                break;
            }
            merged.end = next.end;
            self.areas.remove(index);
        }
        self.areas.insert(index, merged);
        Ok(())
    }

    pub fn insert_range(
        &mut self,
        start: usize,
        end: usize,
        prot: u32,
        flags: u32,
    ) -> Result<(), VmError> {
        self.insert(VmArea::new(start, end, prot, flags)?)
    }

    /// Removes the mapped part of `[start, end)` and returns how many bytes it
    /// released. Areas straddling a boundary are split; the hole is left
    /// unmapped.
    pub fn remove_range(&mut self, start: usize, end: usize) -> Result<usize, VmError> {
        if start >= end {
            return Err(VmError::InvalidRange);
        }
        if start % PAGE_SIZE != 0 || end % PAGE_SIZE != 0 {
            return Err(VmError::Misaligned);
        }
        let mut removed = 0;
        let mut index = 0;
        while index < self.areas.len() {
            let area = self.areas[index];
            if !area.overlaps(start, end) {
                index += 1;
                continue;
            }
            let overlap_start = area.start.max(start);
            let overlap_end = area.end.min(end);
            removed += overlap_end - overlap_start;
            let keep_head = overlap_start > area.start;
            let keep_tail = overlap_end < area.end;
            match (keep_head, keep_tail) {
                (true, true) => {
                    let tail = VmArea {
                        start: overlap_end,
                        ..area
                    };
                    self.areas[index].end = overlap_start;
                    self.areas.insert(index + 1, tail);
                    index += 2;
                }
                (true, false) => {
                    self.areas[index].end = overlap_start;
                    index += 1;
                }
                (false, true) => {
                    self.areas[index].start = overlap_end;
                    index += 1;
                }
                (false, false) => {
                    self.areas.remove(index);
                }
            }
        }
        Ok(removed)
    }

    /// Changes the protection of a fully mapped range.
    ///
    /// The range is split out of its neighbours first, so partially covered
    /// areas keep their old protection outside `[start, end)`. A range that is
    /// not completely mapped is rejected and leaves the map untouched.
    pub fn protect(&mut self, start: usize, end: usize, prot: u32) -> Result<(), VmError> {
        if start >= end {
            return Err(VmError::InvalidRange);
        }
        if start % PAGE_SIZE != 0 || end % PAGE_SIZE != 0 {
            return Err(VmError::Misaligned);
        }
        if !self.covers(start, end) {
            return Err(VmError::Unmapped);
        }
        self.split_at(start);
        self.split_at(end);
        for area in self.areas.iter_mut() {
            if area.start >= start && area.end <= end {
                area.prot = prot;
            }
        }
        self.coalesce();
        Ok(())
    }

    /// Whether every page of `[start, end)` belongs to some area.
    pub fn covers(&self, start: usize, end: usize) -> bool {
        if start >= end {
            return false;
        }
        let mut cursor = start;
        for area in &self.areas {
            if area.end <= cursor {
                continue;
            }
            if area.start > cursor {
                return false;
            }
            cursor = cursor.max(area.end);
            if cursor >= end {
                return true;
            }
        }
        false
    }

    /// Splits the area containing `address`, if `address` is strictly inside
    /// it, so that a boundary exists at `address`.
    fn split_at(&mut self, address: usize) {
        let Some(index) = self.index_of(address) else {
            return;
        };
        let area = self.areas[index];
        if address == area.start {
            return;
        }
        let tail = VmArea {
            start: address,
            ..area
        };
        self.areas[index].end = address;
        self.areas.insert(index + 1, tail);
    }

    /// Merges every pair of adjacent compatible areas.
    fn coalesce(&mut self) {
        let mut index = 0;
        while index + 1 < self.areas.len() {
            let current = self.areas[index];
            let next = self.areas[index + 1];
            if current.end == next.start && current.compatible(&next) {
                self.areas[index].end = next.end;
                self.areas.remove(index + 1);
            } else {
                index += 1;
            }
        }
    }

    /// Finds the highest aligned base for `size` bytes inside
    /// `[bottom, top)` that no area occupies.
    ///
    /// This is the allocation primitive for top-down `mmap`: callers pass the
    /// user-space ceiling and floor and get `None` when the gap does not fit.
    pub fn find_free_gap(
        &self,
        size: usize,
        align: usize,
        top: usize,
        bottom: usize,
    ) -> Option<usize> {
        if size == 0 || align == 0 || !align.is_power_of_two() || align % PAGE_SIZE != 0 {
            return None;
        }
        if size % PAGE_SIZE != 0 {
            return None;
        }
        if top < bottom || top - bottom < size {
            return None;
        }
        let mut candidate = page_align_down(top - size) & !(align - 1);
        loop {
            if candidate < bottom {
                return None;
            }
            let Some(conflict) = self
                .areas
                .iter()
                .rev()
                .find(|area| area.overlaps(candidate, candidate + size))
            else {
                return Some(candidate);
            };
            if conflict.start < size {
                return None;
            }
            let below = conflict.start - size;
            candidate = page_align_down(below) & !(align - 1);
        }
    }

    /// Validates a `brk` change and reports the pages it affects.
    ///
    /// The map is not modified: the caller maps or unmaps the reported pages
    /// first and only then calls [`Self::commit_heap_resize`].
    pub fn plan_heap_resize(
        &self,
        heap_start: usize,
        old_break: usize,
        new_break: usize,
    ) -> Result<HeapResize, VmError> {
        if heap_start % PAGE_SIZE != 0 {
            return Err(VmError::Misaligned);
        }
        if old_break < heap_start || new_break < heap_start {
            return Err(VmError::InvalidRange);
        }
        let old_page_end = page_align_up(old_break).ok_or(VmError::InvalidRange)?;
        let new_page_end = page_align_up(new_break).ok_or(VmError::InvalidRange)?;
        // The live heap occupies [heap_start, old_page_end), so growth starts
        // exactly at its aligned end and may only collide with another area.
        if new_page_end > old_page_end && self.overlaps(old_page_end, new_page_end) {
            return Err(VmError::Overlap);
        }
        Ok(HeapResize {
            heap_start,
            old_page_end,
            new_page_end,
        })
    }

    /// Applies a previously planned `brk` change to the map.
    ///
    /// Only call this after the page tables match the plan; committing first
    /// would describe memory that is not mapped.
    pub fn commit_heap_resize(&mut self, plan: &HeapResize) -> Result<(), VmError> {
        if plan.old_page_end > plan.heap_start {
            self.remove_range(plan.heap_start, plan.old_page_end)?;
        }
        if plan.new_page_end > plan.heap_start {
            self.insert_range(
                plan.heap_start,
                plan.new_page_end,
                HEAP_PROT,
                HEAP_FLAGS,
            )?;
        }
        Ok(())
    }
}
