// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! What caches count, for tuning their [`Limit`]: for each class, the allocations, the cache's hits and misses, the bytes asked for, the batches taken and returned and their blocks; the allocations that bypassed the cache, by class or as larger; and the most memory a cache held at once.
//!
//! [`Statistics`] counts each CPU's own, through a shared reference, which records them (`impl Record for &Statistics`), with no atomic read-modify-write: each counter is written by its CPU alone, as a relaxed load and store, which are plain moves, so that another CPU can read them as they change. [`Totals`] sums CPUs' counts, and [`Report`] shows them, with a [`Suggestion`] of the largest block to cache.

use crate::{CLASSES, LARGEST, Limit, SizeClass};
use core::alloc::Layout;
use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

/// What a [`Cache`](crate::Cache) tells as it works. Every method does nothing unless implemented, as for `()`, which counts nothing, at no cost.
pub trait Record {
    /// A block of `class` allocated for `requested` bytes: from the cache's list (`hit`), or from a batch just taken from the source.
    #[inline]
    fn allocated(&mut self, class: SizeClass, requested: usize, hit: bool) {
        let _ = (class, requested, hit);
    }

    /// A block of `class` freed into the cache.
    #[inline]
    fn freed(&mut self, class: SizeClass) {
        let _ = class;
    }

    /// A batch of `blocks` of `class` taken from the source, under its lock.
    #[inline]
    fn took(&mut self, class: SizeClass, blocks: usize) {
        let _ = (class, blocks);
    }

    /// `blocks` of `class` returned to the source, under its lock.
    #[inline]
    fn returned(&mut self, class: SizeClass, blocks: usize) {
        let _ = (class, blocks);
    }

    /// An allocation of `layout`, which bypassed the cache.
    #[inline]
    fn bypassed(&mut self, layout: Layout) {
        let _ = layout;
    }
}

impl Record for () {}

/// A count that its own CPU alone writes, and any may read.
#[derive(Default)]
struct Counter(AtomicU64);

impl Counter {
    fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn set(&self, value: u64) {
        self.0.store(value, Ordering::Relaxed);
    }

    fn add(&self, amount: usize) {
        self.set(self.get() + amount as u64);
    }
}

/// One class's counts on one CPU.
#[derive(Default)]
struct ClassCounts {
    hits: Counter,
    misses: Counter,
    requested: Counter,
    refills: Counter,
    taken: Counter,
    releases: Counter,
    returned: Counter,
    bypassed: Counter,
}

/// One CPU's counts.
pub struct Statistics {
    classes: [ClassCounts; CLASSES],
    /// Allocations larger than any class, or more aligned.
    larger: Counter,
    /// The bytes the cache holds in free blocks, and the most it has held.
    held: Counter,
    most_held: Counter,
}

impl Default for Statistics {
    fn default() -> Self {
        Self::new()
    }
}

impl Statistics {
    /// Nothing counted yet.
    pub fn new() -> Self {
        Self {
            classes: core::array::from_fn(|_| ClassCounts::default()),
            larger: Counter::default(),
            held: Counter::default(),
            most_held: Counter::default(),
        }
    }

    fn hold(&self, class: SizeClass, blocks: usize) {
        let held = self.held.get() + (blocks * class.size()) as u64;
        self.held.set(held);
        if held > self.most_held.get() {
            self.most_held.set(held);
        }
    }

    fn give(&self, class: SizeClass, blocks: usize) {
        self.held
            .set(self.held.get() - (blocks * class.size()) as u64);
    }
}

impl Record for &Statistics {
    fn allocated(&mut self, class: SizeClass, requested: usize, hit: bool) {
        let counts = &self.classes[class.index()];
        if hit { &counts.hits } else { &counts.misses }.add(1);
        counts.requested.add(requested);
        self.give(class, 1);
    }

    fn freed(&mut self, class: SizeClass) {
        self.hold(class, 1);
    }

    fn took(&mut self, class: SizeClass, blocks: usize) {
        self.classes[class.index()].refills.add(1);
        self.classes[class.index()].taken.add(blocks);
        self.hold(class, blocks);
    }

    fn returned(&mut self, class: SizeClass, blocks: usize) {
        self.classes[class.index()].releases.add(1);
        self.classes[class.index()].returned.add(blocks);
        self.give(class, blocks);
    }

    fn bypassed(&mut self, layout: Layout) {
        match SizeClass::of(layout) {
            Some(class) => self.classes[class.index()].bypassed.add(1),
            None => self.larger.add(1),
        }
    }
}

/// One class's counts, summed over CPUs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClassTotals {
    /// Allocations from the cache's list, and from a batch just taken.
    pub hits: u64,
    pub misses: u64,
    /// The bytes those allocations asked for.
    pub requested: u64,
    /// Batches taken from the shared allocator, and their blocks.
    pub refills: u64,
    pub taken: u64,
    /// Batches returned to it, and their blocks.
    pub releases: u64,
    pub returned: u64,
    /// Allocations of the class's layouts that bypassed the cache, which the limit does not cache.
    pub bypassed: u64,
}

impl ClassTotals {
    /// The allocations from the cache.
    pub fn cached(&self) -> u64 {
        self.hits + self.misses
    }

    /// The allocations of the class's layouts, cached or not.
    pub fn allocations(&self) -> u64 {
        self.cached() + self.bypassed
    }
}

/// Counts summed over CPUs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Totals {
    pub classes: [ClassTotals; CLASSES],
    /// Allocations larger than any class, or more aligned.
    pub larger: u64,
    /// The most memory any one CPU's cache held at once.
    pub most_held: u64,
    pub cpus: usize,
}

impl Totals {
    /// The counts of `cpus`, one [`Statistics`] each, summed.
    pub fn of<'a>(cpus: impl Iterator<Item = &'a Statistics>) -> Self {
        let mut totals = Self {
            classes: [ClassTotals::default(); CLASSES],
            larger: 0,
            most_held: 0,
            cpus: 0,
        };
        for cpu in cpus {
            for (total, counts) in totals.classes.iter_mut().zip(&cpu.classes) {
                total.hits += counts.hits.get();
                total.misses += counts.misses.get();
                total.requested += counts.requested.get();
                total.refills += counts.refills.get();
                total.taken += counts.taken.get();
                total.releases += counts.releases.get();
                total.returned += counts.returned.get();
                total.bypassed += counts.bypassed.get();
            }
            totals.larger += cpu.larger.get();
            totals.most_held = totals.most_held.max(cpu.most_held.get());
            totals.cpus += 1;
        }
        totals
    }

    /// Every allocation counted.
    fn allocations(&self) -> u64 {
        self.classes
            .iter()
            .map(ClassTotals::allocations)
            .sum::<u64>()
            + self.larger
    }

    /// The allocations of the classes `which` selects.
    fn allocations_of(&self, which: impl Fn(SizeClass) -> bool) -> u64 {
        SizeClass::all()
            .filter(|&class| which(class))
            .map(|class| self.classes[class.index()].allocations())
            .sum()
    }

    /// The largest block to cache for these allocations, compared with `limit`'s, or `None` if none was of a class.
    ///
    /// It starts from the smallest power of two, from 512 bytes, whose blocks hold 99% of the allocations that have a class, and suggests it in place of `limit`'s largest block only if the change is worth it: a smaller one only if it would take the lock more often by under 1% of the allocations counted, and a larger one only if it would take it less often by 1% of them or more, for the memory it would hold; otherwise, `limit`'s.
    pub fn suggest(&self, limit: Limit) -> Option<Suggestion> {
        let classed = self.allocations_of(|_| true);
        if classed == 0 {
            return None;
        }
        let holding = (9..=LARGEST.ilog2())
            .map(|power| 1 << power)
            .find(|&largest| {
                self.allocations_of(|class| class.size() <= largest) * 100 >= classed * 99
            })
            .unwrap_or(LARGEST);
        let held = Limit::up_to(holding);
        // Each allocation the cache does not take, and its release, takes the shared allocator's lock; with the cache, a batch's worth take it about once.
        let changed = |from: Limit, to: Limit| {
            2 * self.allocations_of(|class| !from.caches(class) && to.caches(class))
        };
        let (allocations, current) = (self.allocations(), limit.largest());
        let (avoided, added) = (changed(limit, held), changed(held, limit));
        let worth = match holding.cmp(&current) {
            core::cmp::Ordering::Less => added * WORTH_CHANGING < allocations,
            core::cmp::Ordering::Equal => true,
            core::cmp::Ordering::Greater => avoided * WORTH_CHANGING >= allocations,
        };
        Some(Suggestion {
            fitting: self.allocations_of(|class| class.size() <= holding),
            allocations,
            holding,
            largest: if worth { holding } else { current },
            current,
            bytes: held.most_bytes(),
            current_bytes: limit.most_bytes(),
            avoided,
            added,
        })
    }
}

/// How much a change of limit must change the lock's acquisitions by, as a share of the allocations counted, one in this many, for [`Totals::suggest`] to suggest it.
const WORTH_CHANGING: u64 = 100;

/// The largest block to cache, which [`Totals::suggest`] gives, and what caching up to `holding` would change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// How many allocations, of all of them, fit in blocks of up to `holding`.
    pub fitting: u64,
    pub allocations: u64,
    /// The smallest power of two whose blocks hold nearly every allocation that has a class.
    pub holding: usize,
    /// The largest block to cache: `holding`, if changing to it is worth it, or else the one cached now, `current` (0 for none).
    pub largest: usize,
    pub current: usize,
    /// The most memory a CPU's cache would hold caching up to `holding`, and holds now.
    pub bytes: usize,
    pub current_bytes: usize,
    /// About how many acquisitions of the lock caching up to `holding` would avoid, and add.
    pub avoided: u64,
    pub added: u64,
}

impl fmt::Display for Suggestion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (largest, bytes, current_bytes) = (
            Bytes(self.holding as u64),
            Bytes(self.bytes as u64),
            Bytes(self.current_bytes as u64),
        );
        let fitting = write!(
            formatter,
            "{} of allocations fit in blocks of up to {largest}",
            Share(self.fitting, self.allocations)
        );
        // The results of each write, joined, rather than returned early, here and below. First, the limit kept: `holding` is it, or changing to it is not worth it.
        if self.largest != self.holding || self.holding == self.current {
            let unchanged = match self.holding.cmp(&self.current) {
                core::cmp::Ordering::Equal => Ok(()),
                core::cmp::Ordering::Less => write!(
                    formatter,
                    ", but caching only up to {largest} would take the lock about {} more times, {} of allocations",
                    self.added,
                    Share(self.added, self.allocations)
                ),
                core::cmp::Ordering::Greater => write!(
                    formatter,
                    ", but caching up to {largest} would avoid only about {} lock acquisitions, {} of allocations, for at most {bytes} per CPU rather than {current_bytes}",
                    self.avoided,
                    Share(self.avoided, self.allocations)
                ),
            };
            return fitting.and(unchanged).and(match self.current {
                0 => write!(formatter, "; caching nothing, as now, suits them"),
                current => write!(
                    formatter,
                    "; caching up to {}, as now, suits them",
                    Bytes(current as u64)
                ),
            });
        }
        // A change worth it: to `holding`, larger or smaller than now.
        fitting.and(if self.largest > self.current {
            write!(
                formatter,
                "; caching up to {largest} (heap-cache={}) would avoid about {} lock acquisitions, for at most {bytes} per CPU rather than {current_bytes}",
                Value(self.largest),
                self.avoided
            )
        } else {
            write!(
                formatter,
                "; caching up to {largest} (heap-cache={}) would hold at most {bytes} per CPU rather than {current_bytes}, ",
                Value(self.largest)
            )
            .and(match self.added {
                0 => write!(formatter, "taking the lock no more often"),
                added => write!(formatter, "for about {added} more lock acquisitions"),
            })
        })
    }
}

/// The counts of [`Totals`] as a table, every line beginning `heap:`, with what the cache's limit, `limit`, holds and a [`Suggestion`].
pub struct Report<'a> {
    pub totals: &'a Totals,
    pub limit: Limit,
}

impl fmt::Display for Report<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (totals, limit) = (self.totals, self.limit);
        let heading = if limit == Limit::OFF {
            writeln!(formatter, "heap: no cache, as `heap-cache=off` asks")
        } else {
            writeln!(
                formatter,
                "heap: cache of blocks up to {}, at most {} per CPU; the most one of {} CPUs held, {}",
                Bytes(limit.largest() as u64),
                Bytes(limit.most_bytes() as u64),
                totals.cpus,
                Bytes(totals.most_held)
            )
        };
        let mut written = heading.and(writeln!(
            formatter,
            "heap: {:>10} {:>12} {:>12} {:>10} {:>9} {:>9} {:>10} {:>10} {:>11}",
            "block",
            "allocations",
            "hits",
            "misses",
            "refills",
            "releases",
            "returned",
            "bypassed",
            "rounding"
        ));
        let mut locks = 2 * totals.larger;
        for class in SizeClass::all() {
            let counts = &totals.classes[class.index()];
            if counts.allocations() == 0 && counts.returned == 0 {
                continue;
            }
            let rounding = counts.cached() * class.size() as u64 - counts.requested;
            let aligned = if class.layout().align() > crate::ALIGNMENT {
                " aligned"
            } else {
                ""
            };
            written = written.and(writeln!(
                formatter,
                "heap: {:>10} {:>12} {:>12} {:>10} {:>9} {:>9} {:>10} {:>10} {:>11}{aligned}",
                Bytes(class.size() as u64),
                counts.allocations(),
                counts.hits,
                counts.misses,
                counts.refills,
                counts.releases,
                counts.returned,
                counts.bypassed,
                Bytes(rounding)
            ));
            locks += counts.refills + counts.releases + 2 * counts.bypassed;
        }
        written
            .and(writeln!(
                formatter,
                "heap: {:>10} {:>12} {:>12} {:>10} {:>9} {:>9} {:>10} {:>10}",
                "larger", totals.larger, "", "", "", "", "", totals.larger
            ))
            .and(writeln!(
                formatter,
                "heap: about {locks} acquisitions of the lock: each batch taken or returned, and each bypassing allocation and its release"
            ))
            .and(match totals.suggest(limit) {
                Some(suggestion) => writeln!(formatter, "heap: {suggestion}"),
                None => writeln!(
                    formatter,
                    "heap: no allocations of up to {} to suggest a size from",
                    Bytes(LARGEST as u64)
                ),
            })
    }
}

/// A number of bytes, in B, KiB or MiB, to two decimal places at most, padded to the formatter's width.
pub struct Bytes(pub u64);

impl Bytes {
    fn write(&self, output: &mut impl fmt::Write) -> fmt::Result {
        let (unit, name) = match self.0 {
            0..1024 => return write!(output, "{} B", self.0),
            1024..0x10_0000 => (1024, "KiB"),
            _ => (0x10_0000, "MiB"),
        };
        let hundredths = (self.0 * 100 + unit / 2) / unit;
        let (whole, fraction) = (hundredths / 100, hundredths % 100);
        match fraction {
            0 => write!(output, "{whole} {name}"),
            _ if fraction % 10 == 0 => write!(output, "{whole}.{} {name}", fraction / 10),
            _ => write!(output, "{whole}.{fraction:02} {name}"),
        }
    }
}

impl fmt::Display for Bytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Long enough for any `u64`'s, in MiB.
        let mut text = Text([0; 32], 0);
        self.write(&mut text)
            .and_then(|()| formatter.pad(text.as_str()))
    }
}

/// Text written into a buffer of its own, without allocating.
struct Text([u8; 32], usize);

impl Text {
    fn as_str(&self) -> &str {
        // Only `write_str` fills the buffer, with whole strings.
        core::str::from_utf8(&self.0[..self.1]).unwrap_or_default()
    }
}

impl fmt::Write for Text {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.1 + text.len();
        self.0[self.1..end].copy_from_slice(text.as_bytes());
        self.1 = end;
        Ok(())
    }
}

/// A size as `heap-cache=` takes it: in KiB, as `4K`, if it is a whole number of them.
struct Value(usize);

impl fmt::Display for Value {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 % 1024 {
            0 => write!(formatter, "{}K", self.0 / 1024),
            _ => write!(formatter, "{}", self.0),
        }
    }
}

/// A share, `part` of `whole`, as a percentage to a tenth.
struct Share(u64, u64);

impl fmt::Display for Share {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tenths = self.0 * 1000 / self.1;
        write!(formatter, "{}.{}%", tenths / 10, tenths % 10)
    }
}
