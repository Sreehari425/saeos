#![cfg(kani)]

#[path = "../../../kernel/src/mm/buddy.rs"]
mod buddy;

use buddy::{BuddyLists, FrameStore, FreeNode, State, Zone};

const FRAMES: usize = 16;

struct Store {
    states: [State; FRAMES],
    nodes: [FreeNode; FRAMES],
}

impl FrameStore for Store {
    fn frame_count(&self) -> usize {
        FRAMES
    }

    fn state(&self, frame: usize) -> State {
        self.states[frame]
    }

    fn set_state(&mut self, frame: usize, state: State) {
        self.states[frame] = state;
    }

    fn node(&mut self, frame: usize) -> *mut FreeNode {
        &raw mut self.nodes[frame]
    }
}

fn block_mask(frame: usize, order: usize) -> u32 {
    ((1u32 << (1 << order)) - 1) << frame
}

fn checked_allocate(
    lists: &mut BuddyLists,
    store: &mut Store,
    allocated: &mut u32,
    order: usize,
) -> Option<usize> {
    let size = 1 << order;
    let available = (0..FRAMES)
        .step_by(size)
        .any(|frame| *allocated & block_mask(frame, order) == 0);
    let result = lists.allocate(store, order, &[Zone::Dma32]);
    assert_eq!(result.is_some(), available);
    if let Some(frame) = result {
        assert_eq!(frame % size, 0);
        assert!(frame + size <= FRAMES);
        let block = block_mask(frame, order);
        assert_eq!(*allocated & block, 0);
        *allocated |= block;
    }
    assert_ownership(lists, store, *allocated);
    result
}

fn assert_ownership(lists: &BuddyLists, store: &Store, allocated: u32) {
    for frame in 0..FRAMES {
        let expected = if allocated & (1 << frame) == 0 {
            State::Free
        } else {
            State::Allocated
        };
        assert_eq!(store.state(frame), expected);
    }
    let mut free_frames = 0;
    for order in 0..=FRAMES.ilog2() as usize {
        free_frames += lists.count(Zone::Dma32, order) << order;
    }
    assert_eq!(free_frames, FRAMES - allocated.count_ones() as usize);
}

fn fresh_buddy() -> (BuddyLists, Store) {
    let mut store = Store {
        states: [State::Free; FRAMES],
        nodes: [FreeNode {
            magic: 0,
            order: 0,
            _reserved: 0,
            prev: 0,
            next: 0,
        }; FRAMES],
    };
    let mut lists = BuddyLists::new();
    lists.build(&mut store);
    (lists, store)
}

#[kani::proof]
#[kani::unwind(21)]
fn allocation_matches_ownership_bitmap() {
    let (mut lists, mut store) = fresh_buddy();
    let order = kani::any::<u8>();
    kani::assume(order <= FRAMES.ilog2() as u8);
    let mut allocated = 0;
    checked_allocate(&mut lists, &mut store, &mut allocated, usize::from(order));
}

#[kani::proof]
#[kani::unwind(21)]
fn release_and_reallocate_match_ownership_bitmap() {
    let (mut lists, mut store) = fresh_buddy();
    let mut allocated = 0;
    let order = 3;
    let first = checked_allocate(&mut lists, &mut store, &mut allocated, order).unwrap();
    let second = checked_allocate(&mut lists, &mut store, &mut allocated, order).unwrap();
    let frame = if kani::any() { first } else { second };
    assert!(lists.release(&mut store, frame, order).is_ok());
    allocated &= !block_mask(frame, order);
    assert_ownership(&lists, &store, allocated);
    assert_eq!(
        checked_allocate(&mut lists, &mut store, &mut allocated, order),
        Some(frame)
    );
}

#[kani::proof]
#[kani::unwind(21)]
fn releasing_a_split_block_restores_the_full_order() {
    let (mut lists, mut store) = fresh_buddy();
    let mut allocated = 0;
    let order = 2;
    let frame = checked_allocate(&mut lists, &mut store, &mut allocated, order).unwrap();
    assert!(lists.release(&mut store, frame, order).is_ok());
    assert_ownership(&lists, &store, 0);
    assert_eq!(lists.count(Zone::Dma32, 4), 1);
    allocated = 0;
    assert_eq!(
        checked_allocate(&mut lists, &mut store, &mut allocated, 4),
        Some(0)
    );
}
