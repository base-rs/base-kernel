// Released under the MIT License.
// Copyright, 2027, by Samuel Williams.

//! Kani's proofs that every size class is in range and has a valid layout that fits what it is the class of, as the cache's unchecked indexing and Talc's freeing by layout rely on, and that a cache of the classes modeled hands out and gives back each block once.
//!
//! The cache's proofs start from a state a cache of one class can be in, its list holding blocks it has room for, the caller others and the source the rest, take one step, `allocate`, `deallocate` or `release`, and check that the state is still one, each block had by one of the three: an induction over sequences of the steps proved. A sequence of symbolic steps from an empty cache, whose `Drop` walks all of its lists, could be checked only to a few steps in many minutes. `trim` and `clear`, and so `Drop`, are proved over every class in any state with `release` replaced by a spy, to ask each class for the count they should; `release` is proved for those counts only as below.
//!
//! Kani follows `release`'s loops far faster over a list whose length it knows than over one of any length, for which it unwinds the outer loop as far as the inner, though the outer turns once for a list of up to `MOST_MOVED` blocks and at most twice for the largest, of 256: so each proof of `release` takes known lengths, each a path of its own, and `deallocate` into a list with room, which never reaches `release`, takes any length, with a stub in `release`'s place that fails if it is reached. What is proved, by class:
//!
//! - 128 KiB, a batch of two blocks and a list of eight: `allocate` and `deallocate` from any state; `release` of everything, as `clear` asks, and of what is beyond a batch, as `trim` does, from each length; and of half a full list, as `deallocate` does.
//! - 10 KiB, a batch of three and a list of twelve: `allocate` and `deallocate` from any state, `release` only of half a full list, 6 of 12, as `deallocate` does, as each length of twelve takes Kani several seconds: not `trim`'s or `clear`'s counts.
//! - 16 bytes, a list of 256, as every class of under 1 KiB has, which `release` gives back in two rounds of up to `MOST_MOVED`: `release` of what is beyond a batch from a full list, and of everything from a list of 129, a block more than a round, with `List::pop` replaced by a counter, so that the rounds, their counts and the length left are proved, not the links.
//!
//! That any class's batch fits the buffers that move it and the list it fills is proved for every class apart.

use crate::{
    ALIGNMENT, BATCH_BLOCKS, BATCHES, CLASSES, Cache, FreeBlock, LARGEST, LARGEST_ALIGNED, Limit,
    List, MOST_MOVED, ORDINARY, Record, Resize, SizeClass, Source,
};
use core::alloc::Layout;
use core::cell::{Cell, RefCell};
use core::mem::{align_of, size_of};
use core::ptr::NonNull;

/// Any layout at all: any size, and any alignment that the size, rounded up to it, leaves within `isize::MAX`.
fn any_layout() -> Layout {
    let size: usize = kani::any();
    let shift: u32 = kani::any_where(|shift| *shift < usize::BITS);
    let layout = Layout::from_size_align(size, 1 << shift);
    kani::assume(layout.is_ok());
    layout.unwrap()
}

/// Any value at all, in range or not, for the class a stub of a function returns: so that the stub's class is in range only as its contract says, never by construction.
impl kani::Arbitrary for SizeClass {
    fn any() -> Self {
        Self(kani::any())
    }
}

/// Any class.
fn any_class() -> SizeClass {
    SizeClass(kani::any_where(|index| *index < CLASSES))
}

/// Whether `layout` has no class: too large, needing too much alignment, or of no size.
fn excluded(layout: Layout) -> bool {
    let (size, align) = (layout.size(), layout.align());
    size == 0 || size > LARGEST || align > ALIGNMENT && size.max(align) > LARGEST_ALIGNED
}

/// What [`SizeClass::of`] promises: no class exactly for the layouts `excluded` names, and for every other a class below `CLASSES`, whose layout fits it in size and alignment.
pub(crate) fn is_class_of(layout: Layout, class: Option<SizeClass>) -> bool {
    let (size, align) = (layout.size(), layout.align());
    let excluded = excluded(layout);
    class.is_none() == excluded
        && class.is_none_or(|class| {
            // In range first, as a stub's class may be any value, whose layout would overflow.
            class.0 < CLASSES && {
                let block = class.layout();
                block.size() >= size && block.align() >= align
            }
        })
}

/// Every layout has a class exactly when it is neither too large, too aligned, nor of no size, and that class is in range, so that `index`'s `assert_unchecked` holds, and its block fits the layout, so that the cache hands out a block large and aligned enough.
#[kani::proof_for_contract(SizeClass::of)]
fn size_class_of_every_layout() {
    let _ = SizeClass::of(any_layout());
}

/// Every class's layout is one that the checked constructor makes, as `layout`'s `from_size_align_unchecked` requires, its size a multiple of its alignment, at most `LARGEST`, and large and aligned enough for a free block's link; and it is the class of its own layout, so that a block allocated as the class's is freed as the class's, as Talc frees by layout.
#[kani::proof]
fn every_class_has_a_valid_layout_of_its_own() {
    let class = any_class();
    let layout = class.layout();
    assert_eq!(
        Layout::from_size_align(layout.size(), layout.align()),
        Ok(layout)
    );
    assert_eq!(layout.size() % layout.align(), 0);
    assert!(layout.size() <= LARGEST);
    assert!(layout.size() >= size_of::<FreeBlock>() && layout.align() >= align_of::<FreeBlock>());
    assert_eq!(SizeClass::of(layout), Some(class));
}

/// Every class's batch fits the buffer that `refill` takes it into, a full list is at least one block, and half of one, which `deallocate` returns, fits the buffer `release` gives back at once, so that both slices are in bounds, a list that was empty has room for a batch, and a full one makes room.
#[kani::proof]
fn every_class_batches_within_bounds() {
    let class = any_class();
    let batch = class.batch();
    assert!(BATCH_BLOCKS.0 <= batch && batch <= BATCH_BLOCKS.1);
    assert_eq!(class.most(), BATCHES * batch);
    assert!(class.most() >= batch);
    assert!(0 < class.most() / 2 && class.most() / 2 <= MOST_MOVED);
}

/// Every class `all` lists is in range, once each, in order.
#[kani::proof]
#[kani::unwind(58)]
fn all_lists_every_class_once() {
    let mut next = 0;
    for class in SizeClass::all() {
        assert_eq!(class.0, next);
        let _ = class.index();
        next += 1;
    }
    assert_eq!(next, CLASSES);
}

/// A limit up to any size caches exactly the classes whose blocks are no larger, and has no bit for a class that does not exist.
#[kani::proof]
#[kani::unwind(58)]
fn limit_up_to_caches_the_classes_that_fit() {
    let largest: usize = kani::any();
    let limit = Limit::up_to(largest);
    assert_eq!(limit.classes >> CLASSES, 0);
    let class = any_class();
    assert_eq!(limit.caches(class), class.size() <= largest);
}

/// Parsing any value of up to six bytes neither panics nor overflows, and gives `off`, or a limit up to a size from 16 bytes to `LARGEST`, which caches the smallest class.
#[kani::proof]
#[kani::unwind(58)]
fn limit_parse_any_short_value() {
    let bytes: [u8; 6] = kani::any();
    let length = kani::any_where(|length| *length <= bytes.len());
    if let Ok(limit) = Limit::parse(&bytes[..length]) {
        assert_eq!(limit.classes >> CLASSES, 0);
        assert!(limit == Limit::OFF || limit.caches(SizeClass(0)));
    }
}

/// Any limit: any set of the classes.
fn any_limit() -> Limit {
    Limit {
        classes: kani::any::<u64>() & ((1 << CLASSES) - 1),
    }
}

/// Under any limit, every layout's class, if the limit caches it, is in range, as `caches` and so `index`'s `assert_unchecked` need, and its block fits the layout, and a layout without a class has none cached: from `SizeClass::of`'s contract alone, which a stub that returns any class it allows stands in for.
#[kani::proof]
#[kani::stub_verified(SizeClass::of)]
fn limit_class_of_every_layout() {
    let layout = any_layout();
    let class = any_limit().class(layout);
    if let Some(class) = class {
        assert!(class.0 < CLASSES);
        let block = class.layout();
        assert!(block.size() >= layout.size() && block.align() >= layout.align());
    }
    assert!(!excluded(layout) || class.is_none());
}

/// Under any limit, a block kept in place is of a class cached for both layouts, so that it keeps its class's layout and fits the new one, and one resized in place is of neither, as the shared allocator's own, with a size.
#[kani::proof]
fn resize_keeps_each_block_in_its_class() {
    let (old, new, limit) = (any_layout(), any_layout(), any_limit());
    let (old_class, new_class) = (limit.class(old), limit.class(new));
    match Resize::of(old, new, limit) {
        Resize::Keep => {
            let class = old_class.unwrap();
            assert_eq!(new_class, Some(class));
            let block = class.layout();
            assert!(block.size() >= new.size() && block.align() >= new.align());
        }
        Resize::InPlace => {
            assert!(old_class.is_none() && new_class.is_none());
            assert!(old.size() != 0 && new.size() != 0);
        }
        Resize::Move => {
            assert!(
                old_class != new_class
                    || old_class.is_none() && (old.size() == 0 || new.size() == 0)
            );
        }
    }
}

/// The size of the proofs' blocks: a link, which is all of a free block the cache touches.
const SLOT: usize = size_of::<FreeBlock>();

/// The memory the proofs' blocks are slots of, which every block's pointer is derived from, so that none is invalidated by another's.
#[derive(Clone, Copy)]
struct Memory<const SLOTS: usize> {
    base: NonNull<u8>,
}

/// The slots themselves, as links rather than bytes, so that Kani reads and writes a link as a whole rather than byte by byte.
struct Slots<const SLOTS: usize>([FreeBlock; SLOTS]);

impl<const SLOTS: usize> Slots<SLOTS> {
    fn new() -> Self {
        Self([const { FreeBlock { next: None } }; SLOTS])
    }
}

impl<const SLOTS: usize> Memory<SLOTS> {
    fn of(slots: &mut Slots<SLOTS>) -> Self {
        Self {
            base: NonNull::from(slots).cast(),
        }
    }

    fn block(self, slot: usize) -> NonNull<u8> {
        assert!(slot < SLOTS);
        // SAFETY: The slot is within the memory.
        unsafe { self.base.add(slot * SLOT) }
    }

    fn slot(self, block: NonNull<u8>) -> usize {
        let offset = (block.as_ptr() as usize).wrapping_sub(self.base.as_ptr() as usize);
        // A shift and a mask, not a division and a remainder, which Kani reasons about far more slowly.
        assert!(
            offset & (SLOT - 1) == 0 && offset >> SLOT.ilog2() < SLOTS,
            "a block not of the memory"
        );
        offset >> SLOT.ilog2()
    }
}

/// A list pushes and pops blocks last in, first out, its room going down by one for each push and up by one for each pop, and an empty one pops nothing and keeps its room.
#[kani::proof]
#[kani::unwind(5)]
fn list_push_and_pop_count_room() {
    let mut slots = Slots::<3>::new();
    let memory = Memory::of(&mut slots);
    let room = kani::any_where(|room: &usize| *room >= 3);
    let mut list = List { first: None, room };
    let pushed = kani::any_where(|pushed| *pushed <= 3);
    for slot in 0..pushed {
        // SAFETY: Each slot is pushed once, and the list has room for three.
        unsafe { list.push(memory.block(slot)) };
        assert_eq!(list.room, room - slot - 1);
    }
    for slot in (0..pushed).rev() {
        assert_eq!(list.pop(), Some(memory.block(slot)));
        assert_eq!(list.room, room - slot);
    }
    assert_eq!(list.pop(), None);
    assert_eq!(list.room, room);
}

/// A source of `SLOTS` blocks of one class, which checks that a cache gives back only blocks it has out, each once, and of the class it took them as, and gives any number of blocks it has, so that it may run out.
struct Pool<const SLOTS: usize> {
    memory: Memory<SLOTS>,
    class: SizeClass,
    /// Set once the cache is made: a cache is made in a constant, so that Kani need not walk its lists to make it.
    state: *const State<SLOTS>,
}

struct State<const SLOTS: usize> {
    /// Which blocks are out of the pool.
    out: RefCell<[bool; SLOTS]>,
    /// How many times a cache took or gave back blocks.
    uses: Cell<usize>,
}

impl<const SLOTS: usize> State<SLOTS> {
    fn new() -> Self {
        Self {
            out: RefCell::new([false; SLOTS]),
            uses: Cell::new(0),
        }
    }
}

impl<const SLOTS: usize> Pool<SLOTS> {
    const UNSET: Self = Self {
        memory: Memory {
            base: NonNull::dangling(),
        },
        class: SizeClass(0),
        state: core::ptr::null(),
    };

    fn state(&self) -> &State<SLOTS> {
        // SAFETY: The model sets the state before the cache uses its source, and the state outlives the cache.
        unsafe { &*self.state }
    }
}

// SAFETY: Each block is a slot of the memory, out of the pool until it is given back; the cache writes only its link, which fits a slot.
unsafe impl<const SLOTS: usize> Source for Pool<SLOTS> {
    fn allocate(&self, class: SizeClass, blocks: &mut [NonNull<u8>]) -> usize {
        assert_eq!(class, self.class);
        let state = self.state();
        state.uses.set(state.uses.get() + 1);
        let wanted = kani::any_where(|wanted| *wanted <= blocks.len());
        let mut out = state.out.borrow_mut();
        let mut given = 0;
        for slot in 0..SLOTS {
            if given < wanted && !out[slot] {
                out[slot] = true;
                blocks[given] = self.memory.block(slot);
                given += 1;
            }
        }
        given
    }

    unsafe fn deallocate(&self, class: SizeClass, blocks: &[NonNull<u8>]) {
        assert_eq!(class, self.class);
        let state = self.state();
        state.uses.set(state.uses.get() + 1);
        let mut out = state.out.borrow_mut();
        for &block in blocks {
            let slot = self.memory.slot(block);
            assert!(out[slot], "a block given back that is not out");
            out[slot] = false;
        }
    }
}

/// Who has each block of the pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Pool,
    Cache,
    Caller,
}

/// A cache of one class's blocks, from a pool of `SLOTS`, with `cached` blocks in its list, which has room for them, the blocks for which `caller` is true of the others the caller's, and the rest the pool's. The cache's other lists are empty, as `Cache::new` made them.
struct Model<'a, const SLOTS: usize> {
    cache: Cache<Pool<SLOTS>>,
    class: SizeClass,
    memory: Memory<SLOTS>,
    state: &'a State<SLOTS>,
    /// The blocks the caller has, by slot.
    held: [bool; SLOTS],
}

impl<'a, const SLOTS: usize> Model<'a, SLOTS> {
    fn any(
        index: usize,
        cached: usize,
        caller: impl Fn(usize) -> bool,
        memory: Memory<SLOTS>,
        state: &'a State<SLOTS>,
    ) -> Self {
        let class = SizeClass(index);
        let mut cache = const { Cache::new(Pool::<SLOTS>::UNSET, ()) };
        cache.source = Pool {
            memory,
            class,
            state,
        };
        let mut held = [false; SLOTS];
        assert!(cached <= class.most() && cached <= SLOTS);
        let mut out = state.out.borrow_mut();
        // The order of the slots is immaterial: the cache compares no blocks' addresses.
        for slot in 0..SLOTS {
            if slot < cached {
                out[slot] = true;
                // SAFETY: The slot is out of the pool and nobody else's, and the list has room, `cached` being at most `most`.
                unsafe { cache.lists[index].push(memory.block(slot)) };
            } else if caller(slot) {
                out[slot] = true;
                held[slot] = true;
            }
        }
        drop(out);
        Self {
            cache,
            class,
            memory,
            state,
            held,
        }
    }

    /// Who has each block, checking that the list holds blocks only of the pool, out of it, not the caller's, each once, as many as it has room for fewer, and that every block out of the pool is the list's or the caller's.
    fn owners(&self) -> [Owner; SLOTS] {
        let out = self.state.out.borrow();
        let mut owners = [Owner::Pool; SLOTS];
        for slot in 0..SLOTS {
            if self.held[slot] {
                assert!(out[slot], "a block the caller has that is not out");
                owners[slot] = Owner::Caller;
            }
        }
        let list = &self.cache.lists[self.class.index()];
        let mut next = list.first;
        let mut cached = 0;
        // As many turns as there are blocks, each looking at the next if there is one, rather than a loop until there is none, whose every turn Kani would follow with the rest of the function.
        for _ in 0..SLOTS {
            if let Some(block) = next {
                let slot = self.memory.slot(block.cast());
                assert!(out[slot], "a cached block that is not out");
                assert!(
                    owners[slot] == Owner::Pool,
                    "a cached block that is also the caller's, or cached twice"
                );
                owners[slot] = Owner::Cache;
                cached += 1;
                // SAFETY: The list's blocks are the memory's, and each holds its link.
                next = unsafe { block.read() }.next;
            }
        }
        assert!(next.is_none(), "a list longer than the pool");
        assert_eq!(cached + list.room, self.class.most());
        for slot in 0..SLOTS {
            assert!(
                out[slot] == (owners[slot] != Owner::Pool),
                "a block out that nobody has"
            );
        }
        owners
    }

    fn cached(&self) -> usize {
        self.class.most() - self.cache.lists[self.class.index()].room
    }

    fn uses(&self) -> usize {
        self.state.uses.get()
    }

    /// Any block the caller has, if it has one.
    fn any_held(&self) -> Option<usize> {
        let slot = kani::any_where(|slot: &usize| *slot < SLOTS);
        self.held[slot].then_some(slot)
    }

    /// Lets the cache go without dropping it, which would walk every class's list: `clear` is proved apart.
    fn forget(self) {
        core::mem::forget(self.cache);
    }
}

/// Allocating from any state, the list holding any number of blocks, hands out a block nobody else has: the last cached, without the source, if the list holds any, and otherwise one of a batch the source gives, keeping the rest, or none if the source gives none.
fn allocate<const SLOTS: usize>(index: usize) {
    let mut slots = Slots::<SLOTS>::new();
    let (memory, state) = (Memory::of(&mut slots), State::new());
    let most = SizeClass(index).most();
    let cached = kani::any_where(|cached| *cached <= most);
    let mut model = Model::any(index, cached, |_| kani::any(), memory, &state);
    let before = model.owners();
    let first = model.cache.lists[index].first;
    match model.cache.allocate(model.class, model.class.size()) {
        Some(block) => {
            let slot = memory.slot(block);
            assert!(
                before[slot] != Owner::Caller,
                "a block handed out that the caller has"
            );
            // The block is the caller's now: `owners` checks that the list no longer holds it, and that it is out.
            model.held[slot] = true;
            if cached > 0 {
                assert_eq!(Some(block), first.map(NonNull::cast));
                assert_eq!(model.cached(), cached - 1);
                assert_eq!(model.uses(), 0);
            } else {
                assert_eq!(model.uses(), 1);
                assert!(model.cached() < model.class.batch());
            }
        }
        None => {
            assert_eq!((cached, model.cached(), model.uses()), (0, 0, 1));
        }
    }
    model.owners();
    model.forget();
}

/// Freeing any block the caller has, with `cached` blocks in the list, keeps it, after giving half of a full list back to the source.
fn deallocate<const SLOTS: usize>(index: usize, cached: usize) {
    let mut slots = Slots::<SLOTS>::new();
    let (memory, state) = (Memory::of(&mut slots), State::new());
    let mut model = Model::any(index, cached, |_| kani::any(), memory, &state);
    let Some(slot) = model.any_held() else {
        return model.forget();
    };
    model.held[slot] = false;
    let block = memory.block(slot);
    // SAFETY: The caller had the block, of the class, from the cache's source, and lets it go.
    unsafe { model.cache.deallocate(model.class, block) };
    assert_eq!(model.owners()[slot], Owner::Cache);
    assert_eq!(model.cache.lists[index].first, Some(block.cast()));
    if cached == model.class.most() {
        assert_eq!(model.uses(), 1);
        assert_eq!(model.cached(), cached - cached / 2 + 1);
    } else {
        assert_eq!(model.uses(), 0);
        assert_eq!(model.cached(), cached + 1);
    }
    model.forget();
}

/// Releasing `count` blocks from a list of `cached` gives back as many as the list holds, at most, the last cached first, each once, in one use of the source if any.
fn release<const SLOTS: usize>(index: usize, cached: usize, count: usize) {
    let mut slots = Slots::<SLOTS>::new();
    let (memory, state) = (Memory::of(&mut slots), State::new());
    // The caller's blocks are none of `release`'s business: it takes blocks from the list alone, which `owners` checks holds none of the caller's.
    let mut model = Model::any(index, cached, |_| false, memory, &state);
    model.cache.release(model.class, count);
    let given = cached.min(count);
    assert_eq!(model.cached(), cached - given);
    assert_eq!(model.uses(), usize::from(given > 0));
    model.owners();
    model.forget();
}

/// The largest ordinary class, of 128 KiB, whose batch is two blocks and list eight.
const LARGEST_CLASS: usize = ORDINARY - 1;
/// The class of 10 KiB, whose batch is three blocks, and list twelve.
const TEN_KIB_CLASS: usize = match SizeClass::of(Layout::new::<[u8; 10 << 10]>()) {
    Some(class) => class.0,
    None => unreachable!(),
};

/// In place of `Cache::release` where no state reaches it: so that Kani proves that, rather than following `release` over a list whose length is symbolic.
#[allow(
    dead_code,
    reason = "Kani calls it in place of `Cache::release`, as rustc cannot see."
)]
fn release_unreached<S: Source, R: Record>(
    _cache: &mut Cache<S, R>,
    _class: SizeClass,
    _count: usize,
) {
    unreachable!("a list with room released blocks");
}

/// Releasing `count(cached)` blocks, if it is some, from a list of the class `index` of each length `cached` it can hold, empty to full. Each length is a path of its own, which returns when it is done, so that Kani follows each from the state before the first, rather than from the state every earlier one left.
fn any_release<const SLOTS: usize>(index: usize, count: impl Fn(usize) -> Option<usize>) {
    let most = SizeClass(index).most();
    for cached in 0..most {
        if let Some(count) = count(cached)
            && kani::any()
        {
            return release::<SLOTS>(index, cached, count);
        }
    }
    if let Some(count) = count(most) {
        release::<SLOTS>(index, most, count);
    }
}

#[kani::proof]
#[kani::unwind(10)]
fn cache_allocates_from_a_batch_of_two() {
    allocate::<9>(LARGEST_CLASS);
}

#[kani::proof]
#[kani::unwind(10)]
#[kani::stub(Cache::release, release_unreached)]
fn cache_frees_into_a_list_of_eight_with_room() {
    let cached = kani::any_where(|cached| *cached < SizeClass(LARGEST_CLASS).most());
    deallocate::<9>(LARGEST_CLASS, cached);
}

#[kani::proof]
#[kani::unwind(10)]
fn cache_frees_into_a_full_list_of_eight() {
    deallocate::<9>(LARGEST_CLASS, SizeClass(LARGEST_CLASS).most());
}

/// `clear`'s release, of every block, from a list of each length; half of a full list, `deallocate`'s, is proved with it.
#[kani::proof]
#[kani::unwind(10)]
fn cache_releases_all_of_a_list_of_eight() {
    any_release::<9>(LARGEST_CLASS, |_| Some(usize::MAX));
}

/// `trim`'s release, of what is beyond a batch, from a list of each length that holds more.
#[kani::proof]
#[kani::unwind(10)]
fn cache_releases_beyond_a_batch_of_a_list_of_eight() {
    let batch = SizeClass(LARGEST_CLASS).batch();
    any_release::<9>(LARGEST_CLASS, |cached| {
        (cached > batch).then(|| cached - batch)
    });
}

/// As many blocks as the list holds, as a cache takes a batch only when its list is empty.
#[kani::proof]
#[kani::unwind(13)]
fn cache_allocates_from_a_batch_of_three() {
    allocate::<12>(TEN_KIB_CLASS);
}

#[kani::proof]
#[kani::unwind(14)]
#[kani::stub(Cache::release, release_unreached)]
fn cache_frees_into_a_list_of_twelve_with_room() {
    let cached = kani::any_where(|cached| *cached < SizeClass(TEN_KIB_CLASS).most());
    deallocate::<13>(TEN_KIB_CLASS, cached);
}

#[kani::proof]
#[kani::unwind(14)]
fn cache_frees_into_a_full_list_of_twelve() {
    deallocate::<13>(TEN_KIB_CLASS, SizeClass(TEN_KIB_CLASS).most());
}

/// How many blocks the list `counting_pop` pops holds.
static mut LENGTH: usize = 0;

/// In place of `List::pop`, so that a list of hundreds of blocks costs Kani no memory: pops one of `LENGTH` blocks, the list's first block none once it is empty, counting the list's room as `pop` does.
#[allow(
    dead_code,
    reason = "Kani calls it in place of `List::pop`, as rustc cannot see."
)]
fn counting_pop(list: &mut List) -> Option<NonNull<u8>> {
    // SAFETY: The proofs run on one thread, and nothing else refers to it.
    let length = unsafe { &mut *core::ptr::addr_of_mut!(LENGTH) };
    assert_eq!(list.first.is_some(), *length > 0);
    if *length == 0 {
        return None;
    }
    *length -= 1;
    if *length == 0 {
        list.first = None;
    }
    list.room += 1;
    Some(NonNull::dangling())
}

/// A source that counts the rounds in which a cache gives blocks back, and checks that each is of one block to `MOST_MOVED`, every one but the last of `MOST_MOVED`.
struct Rounds {
    rounds: Cell<usize>,
    given: Cell<usize>,
    last: Cell<usize>,
}

// SAFETY: It hands out no blocks, and touches none it is given.
unsafe impl Source for Rounds {
    fn allocate(&self, _class: SizeClass, _blocks: &mut [NonNull<u8>]) -> usize {
        unreachable!("a release took blocks")
    }

    unsafe fn deallocate(&self, _class: SizeClass, blocks: &[NonNull<u8>]) {
        assert!(0 < blocks.len() && blocks.len() <= MOST_MOVED);
        assert!(
            self.rounds.get() == 0 || self.last.get() == MOST_MOVED,
            "a round after one that was not full"
        );
        self.rounds.set(self.rounds.get() + 1);
        self.given.set(self.given.get() + blocks.len());
        self.last.set(blocks.len());
    }
}

/// Releasing `count` blocks from a list of `cached` of the smallest class, which holds 256, twice `MOST_MOVED`, gives back as many as the list holds, at most, in as few rounds as fit, and leaves the rest.
fn release_in_rounds(cached: usize, count: usize) {
    let class = SizeClass(0);
    let mut cache = const {
        Cache::new(
            Rounds {
                rounds: Cell::new(0),
                given: Cell::new(0),
                last: Cell::new(0),
            },
            (),
        )
    };
    let list = &mut cache.lists[0];
    list.room -= cached;
    list.first = (cached > 0).then(NonNull::dangling);
    // SAFETY: The proofs run on one thread, and nothing else refers to it.
    unsafe { *core::ptr::addr_of_mut!(LENGTH) = cached };
    cache.release(class, count);
    let given = cached.min(count);
    assert_eq!(cache.source.given.get(), given);
    assert_eq!(cache.source.rounds.get(), given.div_ceil(MOST_MOVED));
    // SAFETY: As above.
    assert_eq!(unsafe { *core::ptr::addr_of!(LENGTH) }, cached - given);
    assert_eq!(cache.held(class), cached - given);
    core::mem::forget(cache);
}

/// `clear`'s release from the smallest class's list, of 256 blocks at most, twice `MOST_MOVED`, as every class of under 1 KiB has, holding a block more than a round: a full round, then one of the last block, which ends as the list does, the list's blocks counted by a stub of `List::pop` rather than linked. Each such proof follows every block through `release`, at about a fifth of a second a block, so that this takes one length, and the next, of a full list, one count.
#[kani::proof]
#[kani::unwind(130)]
#[kani::stub(List::pop, counting_pop)]
fn cache_releases_all_of_a_list_of_129_in_two_rounds() {
    release_in_rounds(MOST_MOVED + 1, usize::MAX);
}

/// `trim`'s release from the smallest class's full list of 256 blocks, of all but a batch of 64: a full round, then one of what is left to give, 64, leaving a batch.
#[kani::proof]
#[kani::unwind(130)]
#[kani::stub(List::pop, counting_pop)]
fn cache_releases_beyond_a_batch_of_a_full_list_of_256_in_two_rounds() {
    let (most, batch) = (SizeClass(0).most(), SizeClass(0).batch());
    assert_eq!((most, batch), (2 * MOST_MOVED, 64));
    release_in_rounds(most, most - batch);
}

/// A new cache's lists are empty, each with room for its class's most blocks.
#[kani::proof]
#[kani::unwind(57)]
fn new_cache_is_empty() {
    let cache = Cache::new(Pool::<1>::UNSET, ());
    for class in 0..CLASSES {
        assert!(cache.lists[class].first.is_none());
        assert_eq!(cache.lists[class].room, SizeClass(class).most());
    }
    core::mem::forget(cache);
}

/// What `release` was asked to give back of each class, by `release_spy`.
static mut ASKED: [Option<usize>; CLASSES] = [None; CLASSES];

/// In place of `Cache::release`, which is proved above for one class at a time: records what it is asked to give back of each class, once each.
#[allow(
    dead_code,
    reason = "Kani calls it in place of `Cache::release`, as rustc cannot see."
)]
fn release_spy<S: Source, R: Record>(_cache: &mut Cache<S, R>, class: SizeClass, count: usize) {
    // SAFETY: The proofs run on one thread, and nothing else refers to it.
    let asked = unsafe { &mut *core::ptr::addr_of_mut!(ASKED) };
    assert!(asked[class.index()].is_none(), "a class released twice");
    asked[class.index()] = Some(count);
}

/// A cache with any number of blocks of every class, each list within its room: no blocks need be there, as `release`, which would give them back, is a spy.
fn any_cache() -> Cache<Pool<1>> {
    let mut cache = const { Cache::new(Pool::<1>::UNSET, ()) };
    for class in 0..CLASSES {
        cache.lists[class].room = kani::any_where(|room| *room <= SizeClass(class).most());
    }
    cache
}

/// Trimming any cache asks each class to give back what it holds beyond one batch, and no other.
#[kani::proof]
#[kani::unwind(57)]
#[kani::stub(Cache::release, release_spy)]
fn cache_trims_every_class_to_a_batch() {
    let mut cache = any_cache();
    let mut held = [0; CLASSES];
    for class in 0..CLASSES {
        held[class] = cache.held(SizeClass(class));
    }
    cache.trim();
    // SAFETY: The proofs run on one thread, and the spy is done with it.
    let asked = unsafe { &*core::ptr::addr_of!(ASKED) };
    for class in 0..CLASSES {
        let surplus = held[class].saturating_sub(SizeClass(class).batch());
        assert_eq!(asked[class], (surplus > 0).then_some(surplus));
    }
    core::mem::forget(cache);
}

/// Dropping any cache asks every class to give back everything.
#[kani::proof]
#[kani::unwind(57)]
#[kani::stub(Cache::release, release_spy)]
fn dropping_a_cache_releases_every_class() {
    drop(any_cache());
    // SAFETY: The proofs run on one thread, and the spy is done with it.
    let asked = unsafe { &*core::ptr::addr_of!(ASKED) };
    for class in 0..CLASSES {
        assert_eq!(asked[class], Some(usize::MAX));
    }
}
