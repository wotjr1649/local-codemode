//! The allocator of one script's Runtime (long-parallel-runs spec S8), with the engine's own memory limit off. It wraps
//! rquickjs's `RustAllocator` and only counts: past the mark it records it, so that the next interrupt ends the script;
//! a request that would pass the ceiling, or that Windows refuses, never returns. So no NULL reaches the running engine,
//! whose open memory errors lie on that path.
#![allow(unsafe_code)] // Implementing `Allocator` and delegating its pointer calls is the whole of it.

use std::cell::Cell;
use std::rc::Rc;
use std::thread;

use rquickjs::allocator::{Allocator, RustAllocator};

/// What `RustAllocator` keeps in front of each block to remember its size.
const HEADER: usize = 8;

/// The most any script's heap held, for the S8 measurement.
#[cfg(test)]
pub static PEAK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The bytes one script holds, shared with its engine loop and interrupt handler.
#[derive(Default)]
pub struct Gauge {
    live: Cell<usize>,
    /// The bytes held when the mark was first passed.
    marked: Cell<Option<usize>>,
}

impl Gauge {
    pub fn marked(&self) -> Option<usize> {
        self.marked.get()
    }

    pub fn live(&self) -> usize {
        self.live.get()
    }
}

pub struct Heap {
    inner: RustAllocator,
    gauge: Rc<Gauge>,
    mark: usize,
    ceiling: usize,
    /// Told once the bytes held and asked when the script must end. The thread then stays here.
    over: Box<dyn Fn(usize)>,
}

/// What a block of `size` bytes takes.
fn cost(size: usize) -> usize {
    size.checked_next_multiple_of(HEADER)
        .and_then(|n| n.checked_add(HEADER))
        .unwrap_or(usize::MAX)
}

impl Heap {
    pub fn new(gauge: Rc<Gauge>, mark: usize, ceiling: usize, over: Box<dyn Fn(usize)>) -> Self {
        Self {
            inner: RustAllocator,
            gauge,
            mark,
            ceiling,
            over,
        }
    }

    /// Counts `more` bytes before they are asked for.
    fn grow(&self, more: usize) {
        let next = self.gauge.live.get().saturating_add(more);
        if next > self.ceiling {
            self.stop(next);
        }
        self.gauge.live.set(next);
        #[cfg(test)]
        PEAK.fetch_max(next, std::sync::atomic::Ordering::Relaxed);
        if next > self.mark && self.gauge.marked.get().is_none() {
            self.gauge.marked.set(Some(next));
        }
    }

    fn shrink(&self, less: usize) {
        self.gauge
            .live
            .set(self.gauge.live.get().saturating_sub(less));
    }

    fn stop(&self, asked: usize) -> ! {
        (self.over)(asked);
        // The thread stays until the process ends; returning would hand the engine a NULL.
        loop {
            thread::park();
        }
    }

    fn taken(&self, block: *mut u8) -> *mut u8 {
        if block.is_null() {
            // `grow` has counted the request already.
            self.stop(self.gauge.live());
        }
        block
    }
}

// SAFETY: every block comes from `RustAllocator`, which meets the contract, and NULL is never returned.
unsafe impl Allocator for Heap {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        self.grow(cost(size));
        let block = self.inner.alloc(size);
        self.taken(block)
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        let Some(total) = count.checked_mul(size) else {
            self.stop(usize::MAX);
        };
        // `RustAllocator` answers an empty `calloc` with NULL.
        if total == 0 {
            return self.alloc(0);
        }
        self.grow(cost(total));
        let block = self.inner.calloc(count, size);
        self.taken(block)
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8) {
        // SAFETY: `ptr` is a live block of this allocator, so of `RustAllocator`: its header holds its size.
        let held = unsafe { RustAllocator::usable_size(ptr) };
        // SAFETY: as above, and it is freed once.
        unsafe { self.inner.dealloc(ptr) };
        self.shrink(held + HEADER);
    }

    unsafe fn realloc(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        // `RustAllocator::realloc` reads the header behind `ptr`.
        if ptr.is_null() {
            return self.alloc(new_size);
        }
        // SAFETY: `ptr` is a live block of this allocator.
        let held = unsafe { RustAllocator::usable_size(ptr) };
        let (old, new) = (held + HEADER, cost(new_size));
        // Only the net growth is checked: the old and the new block may both be held for a moment.
        if new > old {
            self.grow(new - old);
        }
        // SAFETY: `ptr` is a live block of this allocator, and `new_size` passed the ceiling check.
        let block = unsafe { self.inner.realloc(ptr, new_size) };
        let block = self.taken(block);
        if new < old {
            self.shrink(old - new);
        }
        block
    }

    unsafe fn usable_size(ptr: *mut u8) -> usize {
        // SAFETY: the engine asks only about live blocks of this allocator.
        unsafe { RustAllocator::usable_size(ptr) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn heap(mark: usize, ceiling: usize) -> (Rc<Gauge>, Heap) {
        let gauge = Rc::new(Gauge::default());
        let over = Box::new(|asked| panic!("over at {asked}"));
        (gauge.clone(), Heap::new(gauge, mark, ceiling, over))
    }

    /// Runs `ask` on a thread of its own, which stays parked, and returns what `over` was told.
    fn stops(mark: usize, ceiling: usize, ask: fn(&mut Heap) -> *mut u8) -> usize {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let over = tx.clone();
            let gauge = Rc::new(Gauge::default());
            let report = move |asked| over.send(Some(asked)).unwrap();
            let mut heap = Heap::new(gauge, mark, ceiling, Box::new(report));
            let block = ask(&mut heap);
            // Only reached if the allocator returned, which it must not.
            let _ = (block, tx.send(None));
        });
        let told = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "returned"
        );
        told.expect("the allocator returned instead of ending the script")
    }

    #[test]
    fn counts_every_path_back_to_zero() {
        let (gauge, mut heap) = heap(usize::MAX, usize::MAX);
        let a = heap.alloc(1);
        assert_eq!(gauge.live(), 16);
        let b = heap.calloc(3, 5);
        assert_eq!(gauge.live(), 16 + 24);
        // SAFETY: each pointer below is a live block of this allocator, used once after it moved.
        unsafe {
            assert_eq!(Heap::usable_size(b), 16);
            assert!((0..15).all(|i| *b.add(i) == 0));
            let a = heap.realloc(a, 100);
            assert_eq!(gauge.live(), 112 + 24);
            let a = heap.realloc(a, 4);
            assert_eq!(gauge.live(), 16 + 24);
            let c = heap.realloc(std::ptr::null_mut(), 8);
            assert_eq!(gauge.live(), 16 + 24 + 16);
            heap.dealloc(a);
            heap.dealloc(b);
            heap.dealloc(c);
        }
        assert_eq!(gauge.live(), 0);
        for empty in [heap.alloc(0), heap.calloc(0, 8), heap.calloc(8, 0)] {
            assert!(!empty.is_null());
            // SAFETY: a live block of this allocator.
            unsafe { heap.dealloc(empty) };
        }
        assert_eq!((gauge.live(), gauge.marked()), (0, None));
    }

    #[test]
    fn passing_the_mark_records_it_once_and_still_allocates() {
        let (gauge, mut heap) = heap(1000, usize::MAX);
        let a = heap.alloc(800);
        assert_eq!(gauge.marked(), None);
        let b = heap.alloc(400);
        assert!(!b.is_null());
        assert_eq!(gauge.marked(), Some(808 + 408));
        // SAFETY: live blocks of this allocator.
        unsafe {
            heap.dealloc(a);
            heap.dealloc(b);
        }
        // The mark stays: the script is to end even if it frees the bytes before the next interrupt.
        assert_eq!(gauge.marked(), Some(808 + 408));
    }

    #[test]
    fn a_request_over_the_ceiling_or_refused_by_windows_never_returns() {
        const MIB: usize = 1 << 20;
        assert_eq!(stops(MIB, 2 * MIB, |h| h.alloc(3 * MIB)), 3 * MIB + 8);
        assert_eq!(stops(MIB, 2 * MIB, |h| h.calloc(3, MIB)), 3 * MIB + 8);
        assert_eq!(stops(MIB, 2 * MIB, |h| h.calloc(usize::MAX, 2)), usize::MAX);
        assert_eq!(stops(MIB, 2 * MIB, |h| h.alloc(usize::MAX)), usize::MAX);
        // By its net growth: 1.5 MiB grows to 2.5 MiB, one more than the ceiling allows.
        let grown = stops(MIB, 2 * MIB, |h| {
            let block = h.alloc(3 * MIB / 2);
            // SAFETY: a live block of this allocator.
            unsafe { h.realloc(block, 5 * MIB / 2) }
        });
        assert_eq!(grown, 5 * MIB / 2 + 8);
        // Windows cannot give this, and the ceiling is out of the way. The bytes held count beside the request.
        let refused = stops(MIB, usize::MAX, |h| {
            h.alloc(8);
            h.alloc(isize::MAX as usize - 64)
        });
        assert_eq!(refused, 16 + isize::MAX as usize - 64 + 9);
    }

    /// A measurement for the owner, not a check: the time to drop a Runtime with 64 MiB of live data, alone and with
    /// seven others doing the same. `cargo test --release -p codemode-worker drop_time -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement"]
    fn drop_time_of_a_full_runtime() {
        use codemode_protocol::limits::JS_HEAP;
        use rquickjs::{Context, Runtime};
        use std::time::Instant;

        fn once() -> (f64, usize) {
            let gauge = Rc::new(Gauge::default());
            let over = Box::new(|_| panic!("over the ceiling"));
            let heap = Heap::new(gauge.clone(), usize::MAX, usize::MAX, over);
            let rt = Runtime::new_with_alloc(heap).unwrap();
            let cx = Context::full(&rt).unwrap();
            cx.with(|ctx| {
                ctx.eval::<(), _>("globalThis.a = []").unwrap();
                while gauge.live() < JS_HEAP {
                    let more = "for (let i = 0; i < 1000; i++) a.push({i, s: 'x' + a.length})";
                    ctx.eval::<(), _>(more).unwrap();
                }
            });
            let live = gauge.live();
            let begun = Instant::now();
            drop(cx);
            drop(rt);
            (begun.elapsed().as_secs_f64() * 1000.0, live)
        }

        for together in [1, 8] {
            let threads: Vec<_> = (0..together)
                .map(|_| thread::spawn(|| (0..25).map(|_| once()).collect::<Vec<_>>()))
                .collect();
            let all: Vec<_> = threads
                .into_iter()
                .flat_map(|t| t.join().unwrap())
                .collect();
            let mut times: Vec<f64> = all.iter().map(|one| one.0).collect();
            times.sort_by(f64::total_cmp);
            println!(
                "drop with {} MiB live, {together} at a time: median {:.1} ms, p95 {:.1} ms, max {:.1} ms, n={}",
                all[0].1 >> 20,
                times[times.len() / 2],
                times[times.len() * 95 / 100],
                times[times.len() - 1],
                times.len()
            );
        }
    }
}
