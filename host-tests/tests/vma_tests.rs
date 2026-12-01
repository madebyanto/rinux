use hosttest::vma::{
    page_align_down, page_align_up, valid_prot, FaultKind, HeapResize, VmAccess, VmArea, VmError,
    VmMap, HEAP_FLAGS, HEAP_PROT, MAP_ANONYMOUS, MAP_FIXED, MAP_POPULATE, MAP_PRIVATE,
    MAP_SUPPORTED, PAGE_SIZE, PROT_ALL, PROT_EXEC, PROT_NONE, PROT_READ, PROT_WRITE,
};

const BASE: usize = 0x0000_0080_0000_0000;
const READ_WRITE: u32 = PROT_READ | PROT_WRITE;
const READ_EXEC: u32 = PROT_READ | PROT_EXEC;

fn map_with(areas: &[(usize, usize, u32, u32)]) -> VmMap {
    let mut map = VmMap::new();
    for &(start, end, prot, flags) in areas {
        map.insert_range(start, end, prot, flags)
            .expect("test area should not overlap");
    }
    map
}

#[test]
fn page_helpers_round_outwards_and_detect_overflow() {
    assert_eq!(page_align_down(0), 0);
    assert_eq!(page_align_down(PAGE_SIZE + 7), PAGE_SIZE);
    assert_eq!(page_align_up(0), Some(0));
    assert_eq!(page_align_up(1), Some(PAGE_SIZE));
    assert_eq!(page_align_up(PAGE_SIZE), Some(PAGE_SIZE));
    assert_eq!(page_align_up(usize::MAX), None);
}

#[test]
fn new_area_rejects_empty_and_misaligned_ranges() {
    assert_eq!(VmArea::new(BASE, BASE, PROT_READ, 0), Err(VmError::InvalidRange));
    assert_eq!(
        VmArea::new(BASE + PAGE_SIZE, BASE, PROT_READ, 0),
        Err(VmError::InvalidRange)
    );
    assert_eq!(
        VmArea::new(BASE + 1, BASE + PAGE_SIZE, PROT_READ, 0),
        Err(VmError::Misaligned)
    );
    assert_eq!(
        VmArea::new(BASE, BASE + 1, PROT_READ, 0),
        Err(VmError::Misaligned)
    );
    let area = VmArea::new(BASE, BASE + 2 * PAGE_SIZE, READ_WRITE, MAP_PRIVATE).unwrap();
    assert_eq!(area.len(), 2 * PAGE_SIZE);
    assert!(area.contains(BASE));
    assert!(area.contains(BASE + 2 * PAGE_SIZE - 1));
    assert!(!area.contains(BASE + 2 * PAGE_SIZE));
}

#[test]
fn insert_keeps_areas_sorted_and_find_uses_half_open_ranges() {
    let mut map = VmMap::new();
    map.insert_range(BASE + 0x3000, BASE + 0x4000, READ_WRITE, MAP_PRIVATE)
        .unwrap();
    map.insert_range(BASE + 0x1000, BASE + 0x2000, READ_EXEC, MAP_PRIVATE)
        .unwrap();

    assert_eq!(map.len(), 2);
    assert_eq!(map.areas()[0].start, BASE + 0x1000);
    assert_eq!(map.areas()[1].start, BASE + 0x3000);
    assert_eq!(map.find(BASE + 0x1500).map(|area| area.start), Some(BASE + 0x1000));
    assert_eq!(map.find(BASE + 0x2FFF), None);
    assert_eq!(map.find(BASE), None);
}

#[test]
fn insert_rejects_any_overlap() {
    let mut map = map_with(&[(BASE, BASE + 0x3000, READ_WRITE, MAP_PRIVATE)]);

    assert_eq!(
        map.insert_range(BASE + 0x2000, BASE + 0x4000, READ_WRITE, MAP_PRIVATE),
        Err(VmError::Overlap)
    );
    assert_eq!(
        map.insert_range(BASE + 0x1000, BASE + 0x2000, READ_WRITE, MAP_PRIVATE),
        Err(VmError::Overlap)
    );
    assert_eq!(
        map.insert_range(BASE - 0x1000, BASE + 0x4000, READ_WRITE, MAP_PRIVATE),
        Err(VmError::Overlap)
    );
    assert_eq!(map.len(), 1);
    assert_eq!(map.areas()[0].end, BASE + 0x3000);
}

#[test]
fn insert_coalesces_compatible_neighbours() {
    let mut map = VmMap::new();
    map.insert_range(BASE + 0x1000, BASE + 0x2000, READ_WRITE, MAP_PRIVATE)
        .unwrap();
    map.insert_range(BASE, BASE + 0x1000, READ_WRITE, MAP_PRIVATE)
        .unwrap();
    map.insert_range(BASE + 0x2000, BASE + 0x3000, READ_WRITE, MAP_PRIVATE)
        .unwrap();

    assert_eq!(map.len(), 1);
    assert_eq!(map.areas()[0].start, BASE);
    assert_eq!(map.areas()[0].end, BASE + 0x3000);
}

#[test]
fn insert_does_not_coalesce_different_permissions_or_flags() {
    let mut map = VmMap::new();
    map.insert_range(BASE, BASE + 0x1000, READ_WRITE, MAP_PRIVATE)
        .unwrap();
    map.insert_range(BASE + 0x1000, BASE + 0x2000, READ_EXEC, MAP_PRIVATE)
        .unwrap();
    map.insert_range(BASE + 0x2000, BASE + 0x3000, READ_WRITE, MAP_ANONYMOUS)
        .unwrap();

    assert_eq!(map.len(), 3);
}

#[test]
fn remove_middle_splits_the_area() {
    let mut map = map_with(&[(BASE, BASE + 0x4000, READ_WRITE, MAP_PRIVATE)]);

    assert_eq!(map.remove_range(BASE + 0x1000, BASE + 0x3000), Ok(0x2000));
    assert_eq!(map.len(), 2);
    assert_eq!(map.areas()[0].start, BASE);
    assert_eq!(map.areas()[0].end, BASE + 0x1000);
    assert_eq!(map.areas()[1].start, BASE + 0x3000);
    assert_eq!(map.areas()[1].end, BASE + 0x4000);
}

#[test]
fn remove_head_tail_and_whole_area() {
    let mut map = map_with(&[(BASE, BASE + 0x4000, READ_WRITE, MAP_PRIVATE)]);
    assert_eq!(map.remove_range(BASE, BASE + 0x1000), Ok(0x1000));
    assert_eq!(map.areas()[0].start, BASE + 0x1000);

    assert_eq!(map.remove_range(BASE + 0x3000, BASE + 0x4000), Ok(0x1000));
    assert_eq!(map.areas()[0].end, BASE + 0x3000);

    assert_eq!(map.remove_range(BASE, BASE + 0x4000), Ok(0x2000));
    assert!(map.is_empty());
}

#[test]
fn remove_ignores_unmapped_tails_and_clips_partial_overlap() {
    let mut map = map_with(&[(BASE + 0x1000, BASE + 0x3000, READ_WRITE, MAP_PRIVATE)]);
    assert_eq!(map.remove_range(BASE + 0x8000, BASE + 0x9000), Ok(0));
    assert_eq!(map.remove_range(BASE, BASE + 0x2000), Ok(0x1000));
    assert_eq!(map.len(), 1);
    assert_eq!(map.areas()[0].start, BASE + 0x2000);
    assert_eq!(map.areas()[0].end, BASE + 0x3000);
}

#[test]
fn remove_and_protect_validate_bounds() {
    let mut map = map_with(&[(BASE, BASE + 0x1000, READ_WRITE, MAP_PRIVATE)]);
    assert_eq!(map.remove_range(BASE, BASE), Err(VmError::InvalidRange));
    assert_eq!(
        map.remove_range(BASE + 1, BASE + 0x1000),
        Err(VmError::Misaligned)
    );
    assert_eq!(
        map.protect(BASE, BASE + 0x1000 + 1, PROT_READ),
        Err(VmError::Misaligned)
    );
    assert_eq!(map.protect(BASE, BASE, PROT_READ), Err(VmError::InvalidRange));
}

#[test]
fn protect_splits_boundaries_and_updates_only_the_middle() {
    let mut map = map_with(&[(BASE, BASE + 0x4000, READ_WRITE, MAP_PRIVATE)]);
    map.protect(BASE + 0x1000, BASE + 0x3000, PROT_READ).unwrap();

    assert_eq!(map.len(), 3);
    assert_eq!(map.areas()[0].prot, READ_WRITE);
    assert_eq!(map.areas()[1].prot, PROT_READ);
    assert_eq!(map.areas()[2].prot, READ_WRITE);
    assert_eq!(map.areas()[1].start, BASE + 0x1000);
    assert_eq!(map.areas()[1].end, BASE + 0x3000);

    // Restoring the old protection merges the three pieces again.
    map.protect(BASE + 0x1000, BASE + 0x3000, READ_WRITE).unwrap();
    assert_eq!(map.len(), 1);
    assert_eq!(map.areas()[0].prot, READ_WRITE);
}

#[test]
fn protect_requires_full_coverage_and_leaves_the_map_untouched() {
    let mut map = map_with(&[(BASE + 0x1000, BASE + 0x2000, READ_WRITE, MAP_PRIVATE)]);
    assert_eq!(
        map.protect(BASE, BASE + 0x2000, PROT_NONE),
        Err(VmError::Unmapped)
    );
    assert_eq!(map.len(), 1);
    assert_eq!(map.areas()[0].prot, READ_WRITE);
    assert!(map.covers(BASE + 0x1000, BASE + 0x2000));
    assert!(!map.covers(BASE + 0x1000, BASE + 0x2000 + PAGE_SIZE));
}

#[test]
fn find_free_gap_allocates_top_down() {
    let top = BASE + 0x100_0000;
    let bottom = BASE;
    let mut map = VmMap::new();

    assert_eq!(
        map.find_free_gap(PAGE_SIZE, PAGE_SIZE, top, bottom),
        Some(top - PAGE_SIZE)
    );

    map.insert_range(top - 0x2000, top, READ_WRITE, MAP_PRIVATE)
        .unwrap();
    assert_eq!(
        map.find_free_gap(PAGE_SIZE, PAGE_SIZE, top, bottom),
        Some(top - 0x3000)
    );
}

#[test]
fn find_free_gap_honours_alignment_and_skips_occupied_regions() {
    let top = BASE + 0x100_0000;
    let bottom = BASE;
    let map = map_with(&[(top - 0x2000, top, READ_WRITE, MAP_PRIVATE)]);

    assert_eq!(
        map.find_free_gap(0x2000, 0x2000, top, bottom),
        Some(top - 0x4000)
    );

    let hole = map_with(&[
        (BASE, BASE + 0x10000, READ_WRITE, MAP_PRIVATE),
        (BASE + 0x12000, BASE + 0x20000, READ_WRITE, MAP_PRIVATE),
    ]);
    assert_eq!(
        hole.find_free_gap(0x2000, PAGE_SIZE, BASE + 0x20000, BASE),
        Some(BASE + 0x10000)
    );
    assert_eq!(
        hole.find_free_gap(0x3000, PAGE_SIZE, BASE + 0x20000, BASE),
        None
    );
}

#[test]
fn find_free_gap_rejects_impossible_requests() {
    let top = BASE + 0x4000;
    let bottom = BASE;
    let map = map_with(&[(BASE, top, READ_WRITE, MAP_PRIVATE)]);

    assert_eq!(map.find_free_gap(PAGE_SIZE, PAGE_SIZE, top, bottom), None);
    assert_eq!(map.find_free_gap(0, PAGE_SIZE, top, bottom), None);
    assert_eq!(map.find_free_gap(PAGE_SIZE, 0, top, bottom), None);
    assert_eq!(map.find_free_gap(PAGE_SIZE + 1, PAGE_SIZE, top, bottom), None);
    assert_eq!(map.find_free_gap(PAGE_SIZE, PAGE_SIZE + 1, top, bottom), None);
    assert_eq!(
        map.find_free_gap(PAGE_SIZE, 3 * PAGE_SIZE, top, bottom),
        None
    );
    assert_eq!(map.find_free_gap(top, PAGE_SIZE, top, bottom), None);
    assert_eq!(map.find_free_gap(PAGE_SIZE, PAGE_SIZE, bottom, top), None);
}

const HEAP: usize = BASE + 0x10000;

fn program_map() -> VmMap {
    map_with(&[
        (BASE, HEAP, READ_WRITE, MAP_PRIVATE),
        (HEAP + 0x8000, HEAP + 0x9000, READ_EXEC, MAP_PRIVATE),
    ])
}

#[test]
fn heap_grows_page_by_page_and_commits_a_writable_area() {
    let mut map = program_map();
    let plan = map.plan_heap_resize(HEAP, HEAP, HEAP + 100).unwrap();
    assert_eq!(plan.grow(), Some((HEAP, HEAP + PAGE_SIZE)));
    assert_eq!(plan.shrink(), None);
    map.commit_heap_resize(&plan).unwrap();

    let area = map.find(HEAP).expect("heap VMA must exist");
    assert_eq!(area.prot, HEAP_PROT);
    assert_eq!(area.flags, HEAP_FLAGS);
    assert_eq!(area.end, HEAP + PAGE_SIZE);
    assert!(map.find(HEAP + PAGE_SIZE).is_none());

    // The second growth starts at the already mapped page boundary.
    let plan = map.plan_heap_resize(HEAP, HEAP + 100, HEAP + 100 + PAGE_SIZE).unwrap();
    assert_eq!(plan.grow(), Some((HEAP + PAGE_SIZE, HEAP + 2 * PAGE_SIZE)));
    map.commit_heap_resize(&plan).unwrap();
    assert_eq!(map.find(HEAP).unwrap().end, HEAP + 2 * PAGE_SIZE);
}

#[test]
fn heap_growth_collides_with_the_next_mapping() {
    let mut map = program_map();
    let obstacle = HEAP + 0x8000;
    let plan = map.plan_heap_resize(HEAP, HEAP, obstacle).unwrap();
    map.commit_heap_resize(&plan).unwrap();
    assert_eq!(map.find(HEAP).unwrap().end, obstacle);

    // Touching the obstacle is fine, entering it is not.
    assert_eq!(
        map.plan_heap_resize(HEAP, obstacle, obstacle + PAGE_SIZE),
        Err(VmError::Overlap)
    );
    assert_eq!(map.plan_heap_resize(HEAP, HEAP, obstacle + PAGE_SIZE), Err(VmError::Overlap));
    assert_eq!(map.find(HEAP).unwrap().end, obstacle);
}

#[test]
fn heap_shrinks_and_regrows_without_touching_other_areas() {
    let mut map = program_map();
    let plan = map.plan_heap_resize(HEAP, HEAP, HEAP + 0x2000).unwrap();
    map.commit_heap_resize(&plan).unwrap();

    let plan = map.plan_heap_resize(HEAP, HEAP + 0x2000, HEAP + PAGE_SIZE).unwrap();
    assert_eq!(plan.shrink(), Some((HEAP + PAGE_SIZE, HEAP + 0x2000)));
    assert_eq!(plan.grow(), None);
    map.commit_heap_resize(&plan).unwrap();
    assert_eq!(map.find(HEAP).unwrap().end, HEAP + PAGE_SIZE);

    let plan = map.plan_heap_resize(HEAP, HEAP + PAGE_SIZE, HEAP).unwrap();
    assert_eq!(plan.shrink(), Some((HEAP, HEAP + PAGE_SIZE)));
    map.commit_heap_resize(&plan).unwrap();
    assert!(map.find(HEAP).is_none());
    assert_eq!(map.len(), 2);
    assert_eq!(map.areas()[0].end, HEAP);
    assert_eq!(map.areas()[1].start, HEAP + 0x8000);
}

#[test]
fn heap_rejects_breaks_below_the_start_and_misaligned_starts() {
    let map = program_map();
    assert_eq!(
        map.plan_heap_resize(HEAP, HEAP, HEAP - PAGE_SIZE),
        Err(VmError::InvalidRange)
    );
    assert_eq!(
        map.plan_heap_resize(HEAP + 1, HEAP, HEAP + PAGE_SIZE),
        Err(VmError::Misaligned)
    );
    assert_eq!(
        map.plan_heap_resize(HEAP, HEAP, usize::MAX),
        Err(VmError::InvalidRange)
    );
    assert_eq!(
        map.plan_heap_resize(HEAP, HEAP - PAGE_SIZE, HEAP),
        Err(VmError::InvalidRange)
    );
}

#[test]
fn committed_resize_reports_no_change_for_same_page() {
    let mut map = program_map();
    let plan = map.plan_heap_resize(HEAP, HEAP, HEAP + 0x8000).unwrap();
    map.commit_heap_resize(&plan).unwrap();

    let plan = map.plan_heap_resize(HEAP, HEAP + 0x8000, HEAP + 0x8000 - 1).unwrap();
    assert_eq!(plan.grow(), None);
    assert_eq!(plan.shrink(), None);
    assert_eq!(
        plan,
        HeapResize {
            heap_start: HEAP,
            old_page_end: HEAP + 0x8000,
            new_page_end: HEAP + 0x8000,
        }
    );
    map.commit_heap_resize(&plan).unwrap();
    assert_eq!(map.find(HEAP).unwrap().end, HEAP + 0x8000);
}

#[test]
fn valid_prot_accepts_only_the_three_permission_bits() {
    assert!(valid_prot(PROT_NONE));
    assert!(valid_prot(PROT_READ));
    assert!(valid_prot(PROT_READ | PROT_WRITE));
    assert!(valid_prot(PROT_ALL));
    assert!(!valid_prot(0x8));
    assert!(!valid_prot(PROT_READ | 0x8000_0000));
}

#[test]
fn mmap_flag_set_excludes_kernel_and_unknown_bits() {
    assert_eq!(MAP_SUPPORTED, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED | MAP_POPULATE);
    assert_eq!(MAP_SUPPORTED & 0x4000_0000, 0);
    assert_eq!(MAP_FIXED, 0x10);
    assert_eq!(MAP_POPULATE, 0x8000);
}

#[test]
fn vma_access_follows_read_write_execute_rules() {
    let rw = VmArea::new(BASE, BASE + PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE).unwrap();
    let ro = VmArea::new(BASE, BASE + PAGE_SIZE, PROT_READ, MAP_PRIVATE).unwrap();
    let rx = VmArea::new(BASE, BASE + PAGE_SIZE, PROT_READ | PROT_EXEC, MAP_PRIVATE).unwrap();
    let none = VmArea::new(BASE, BASE + PAGE_SIZE, PROT_NONE, MAP_PRIVATE).unwrap();
    let wo = VmArea::new(BASE, BASE + PAGE_SIZE, PROT_WRITE, MAP_PRIVATE).unwrap();

    assert!(rw.allows(VmAccess::Read));
    assert!(rw.allows(VmAccess::Write));
    assert!(!rw.allows(VmAccess::Execute));

    assert!(ro.allows(VmAccess::Read));
    assert!(!ro.allows(VmAccess::Write));
    assert!(!ro.allows(VmAccess::Execute));

    assert!(rx.allows(VmAccess::Read));
    assert!(!rx.allows(VmAccess::Write));
    assert!(rx.allows(VmAccess::Execute));

    assert!(!none.allows(VmAccess::Read));
    assert!(!none.allows(VmAccess::Write));
    assert!(!none.allows(VmAccess::Execute));

    // x86-64 grants reads on writable PTEs.
    assert!(wo.allows(VmAccess::Read));
    assert!(wo.allows(VmAccess::Write));
    assert!(!wo.allows(VmAccess::Execute));
}

#[test]
fn fault_classification_distinguishes_missing_protection_and_demand() {
    let map = map_with(&[
        (BASE, BASE + PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE),
        (BASE + PAGE_SIZE, BASE + 2 * PAGE_SIZE, PROT_NONE, MAP_PRIVATE),
    ]);

    assert_eq!(
        map.fault_kind(BASE + 16, VmAccess::Read),
        FaultKind::Demand
    );
    assert_eq!(
        map.fault_kind(BASE + 16, VmAccess::Write),
        FaultKind::Demand
    );
    assert_eq!(
        map.fault_kind(BASE + 16, VmAccess::Execute),
        FaultKind::Protection
    );
    assert_eq!(
        map.fault_kind(BASE + PAGE_SIZE, VmAccess::Read),
        FaultKind::Protection,
        "PROT_NONE faults are protection violations, reported as SEGV_ACCERR"
    );
    assert_eq!(
        map.fault_kind(BASE + 2 * PAGE_SIZE, VmAccess::Read),
        FaultKind::Missing,
        "an unmapped hole is reported as SEGV_MAPERR"
    );
}

#[test]
fn access_classification_from_fault_bits() {
    assert_eq!(VmAccess::from_fault(false, false), VmAccess::Read);
    assert_eq!(VmAccess::from_fault(true, false), VmAccess::Write);
    assert_eq!(VmAccess::from_fault(false, true), VmAccess::Execute);
    assert_eq!(VmAccess::from_fault(true, true), VmAccess::Execute);
}

#[test]
fn map_allows_requires_every_byte_to_be_permitted() {
    let map = map_with(&[
        (BASE, BASE + PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE),
        (BASE + PAGE_SIZE, BASE + 2 * PAGE_SIZE, PROT_READ, MAP_PRIVATE),
    ]);
    assert!(map.allows(BASE, PAGE_SIZE, VmAccess::Write));
    assert!(!map.allows(BASE, 2 * PAGE_SIZE, VmAccess::Write));
    assert!(map.allows(BASE, 2 * PAGE_SIZE, VmAccess::Read));
    assert!(!map.allows(BASE, 3 * PAGE_SIZE, VmAccess::Read));
    assert!(map.allows(BASE + 0x10_0000, 0, VmAccess::Write));
    assert!(!map.allows(usize::MAX, 2, VmAccess::Read));
}

const ARENA_TOP: usize = BASE + 0x100_0000;
const ARENA_BOTTOM: usize = BASE + 0x10000;

#[test]
fn place_mapping_honours_a_free_aligned_hint() {
    let map = map_with(&[(ARENA_BOTTOM, ARENA_BOTTOM + PAGE_SIZE, PROT_READ, MAP_PRIVATE)]);
    let hint = ARENA_BOTTOM + 0x10_000;
    assert_eq!(
        map.place_mapping(hint, PAGE_SIZE, ARENA_TOP, ARENA_BOTTOM),
        Some(hint)
    );
}

#[test]
fn place_mapping_falls_back_to_top_down_when_the_hint_is_unusable() {
    let map = map_with(&[(ARENA_TOP - 0x2000, ARENA_TOP, PROT_READ, MAP_PRIVATE)]);

    // Occupied hint.
    assert_eq!(
        map.place_mapping(ARENA_TOP - PAGE_SIZE, PAGE_SIZE, ARENA_TOP, ARENA_BOTTOM),
        Some(ARENA_TOP - 0x3000)
    );
    // Misaligned hint.
    assert_eq!(
        map.place_mapping(ARENA_BOTTOM + 1, PAGE_SIZE, ARENA_TOP, ARENA_BOTTOM),
        Some(ARENA_TOP - 0x3000)
    );
    // Hint below the arena floor is ignored.
    assert_eq!(
        map.place_mapping(BASE, PAGE_SIZE, ARENA_TOP, ARENA_BOTTOM),
        Some(ARENA_TOP - 0x3000)
    );
    // No room at all.
    assert_eq!(
        map.place_mapping(0, ARENA_TOP - ARENA_BOTTOM, ARENA_TOP, ARENA_BOTTOM),
        None
    );
}

#[test]
fn place_mapping_rejects_misaligned_lengths() {
    let map = VmMap::new();
    assert_eq!(map.place_mapping(0, 0, ARENA_TOP, ARENA_BOTTOM), None);
    assert_eq!(
        map.place_mapping(0, PAGE_SIZE + 1, ARENA_TOP, ARENA_BOTTOM),
        None
    );
}

#[test]
fn replace_range_splits_and_replaces_the_middle() {
    let mut map = map_with(&[(BASE, BASE + 0x4000, PROT_READ | PROT_WRITE, MAP_PRIVATE)]);

    map.replace_range(
        BASE + 0x1000,
        BASE + 0x2000,
        PROT_READ | PROT_EXEC,
        MAP_PRIVATE | MAP_ANONYMOUS,
    )
    .unwrap();

    assert_eq!(map.len(), 3);
    assert_eq!(map.areas()[0].start, BASE);
    assert_eq!(map.areas()[0].end, BASE + 0x1000);
    assert_eq!(map.areas()[0].prot, PROT_READ | PROT_WRITE);
    assert_eq!(map.areas()[1].prot, PROT_READ | PROT_EXEC);
    assert_eq!(map.areas()[1].start, BASE + 0x1000);
    assert_eq!(map.areas()[1].end, BASE + 0x2000);
    assert_eq!(map.areas()[2].start, BASE + 0x2000);
    assert_eq!(map.areas()[2].end, BASE + 0x4000);
}

#[test]
fn replace_range_maps_previously_unmapped_space() {
    let mut map = VmMap::new();
    map.replace_range(BASE, BASE + PAGE_SIZE, PROT_READ, MAP_PRIVATE)
        .unwrap();
    assert_eq!(map.areas()[0].start, BASE);
    assert_eq!(map.areas()[0].end, BASE + PAGE_SIZE);
    assert_eq!(
        map.replace_range(BASE, BASE, PROT_READ, MAP_PRIVATE),
        Err(VmError::InvalidRange)
    );
}
