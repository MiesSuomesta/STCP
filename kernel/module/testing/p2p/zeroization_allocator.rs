
// H2A F07: host-only AEAD zeroization observer.
use std::alloc::{GlobalAlloc, Layout, System};

unsafe extern "C" {
    fn stcp_test_aead_before_free(
        ptr: *mut u8,
        size: usize,
    );
}


// H2A F07: thread-local allocation failure injection.

use std::cell::Cell;
use std::marker::PhantomData;
use std::ptr::null_mut;

#[derive(Clone, Copy, Default)]
struct OomState {
    active: bool,
    fail_at: usize,
    calls: usize,
    hits: usize,
}

std::thread_local! {
    static H2A_OOM_STATE: Cell<OomState> =
        const { Cell::new(OomState {
            active: false,
            fail_at: 0,
            calls: 0,
            hits: 0,
        }) };
}

// No allocation, logging or panic in allocator callbacks.
fn h2a_should_fail_allocation() -> bool {
    H2A_OOM_STATE.try_with(|cell| {
        let mut state = cell.get();

        if !state.active {
            return false;
        }

        state.calls = state.calls.saturating_add(1);

        let fail = state.fail_at != 0
            && state.calls == state.fail_at;

        if fail {
            state.hits = state.hits.saturating_add(1);
            // One-shot injection: later allocations succeed.
            state.active = false;
        }

        cell.set(state);
        fail
    }).unwrap_or(false)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OomStats {
    pub(crate) calls: usize,
    pub(crate) hits: usize,
}

#[must_use]
pub(crate) struct OomFault {
    armed: bool,

    // The guard must not migrate to another thread.
    _thread_bound: PhantomData<*mut ()>,
}

impl OomFault {
    fn start(fail_at: usize) -> Self {
        H2A_OOM_STATE.with(|cell| {
            let state = cell.get();

            assert!(!state.active);
            assert_eq!(state.calls, 0);
            assert_eq!(state.hits, 0);

            cell.set(OomState {
                active: true,
                fail_at,
                calls: 0,
                hits: 0,
            });
        });

        Self {
            armed: true,
            _thread_bound: PhantomData,
        }
    }

    pub(crate) fn arm(fail_at: usize) -> Self {
        assert!(fail_at > 0);
        Self::start(fail_at)
    }

    pub(crate) fn count_only() -> Self {
        Self::start(0)
    }

    fn reset() -> OomStats {
        H2A_OOM_STATE.with(|cell| {
            let old = cell.replace(OomState::default());

            OomStats {
                calls: old.calls,
                hits: old.hits,
            }
        })
    }

    pub(crate) fn finish(mut self) -> OomStats {
        let stats = Self::reset();
        self.armed = false;
        stats
    }
}

impl Drop for OomFault {
    fn drop(&mut self) {
        if self.armed {
            let _ = Self::reset();
        }
    }
}

struct H2aAllocator;

unsafe impl GlobalAlloc for H2aAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if h2a_should_fail_allocation() {
            return null_mut();
        }

        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if h2a_should_fail_allocation() {
            return null_mut();
        }

        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe {
            stcp_test_aead_before_free(ptr, layout.size());
            System.dealloc(ptr, layout);
        }
    }

    unsafe fn realloc(
        &self,
        ptr: *mut u8,
        layout: Layout,
        new_size: usize,
    ) -> *mut u8 {
        if h2a_should_fail_allocation() {
            return null_mut();
        }

        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static H2A_ALLOCATOR: H2aAllocator = H2aAllocator;


#[cfg(test)]
mod h2a_oom_allocator_tests {
    use super::*;

    #[test]
    fn h2a_oom_allocator_alloc() {
        let layout = Layout::from_size_align(64, 8).unwrap();

        for fail_at in 1..=16 {
            let mut pointers = [null_mut(); 16];

            let fault = OomFault::arm(fail_at);

            for ptr in &mut pointers {
                *ptr = unsafe {
                    H2A_ALLOCATOR.alloc(layout)
                };
            }

            let stats = fault.finish();

            assert_eq!(stats.calls, fail_at);
            assert_eq!(stats.hits, 1);

            for (index, ptr) in pointers.into_iter().enumerate() {
                if index + 1 == fail_at {
                    assert!(ptr.is_null());
                } else {
                    assert!(!ptr.is_null());

                    unsafe {
                        H2A_ALLOCATOR.dealloc(ptr, layout);
                    }
                }
            }
        }
    }

    #[test]
    fn h2a_oom_allocator_zeroed() {
        let layout = Layout::from_size_align(128, 16).unwrap();

        for _ in 0..128 {
            let fault = OomFault::arm(1);

            let failed = unsafe {
                H2A_ALLOCATOR.alloc_zeroed(layout)
            };

            let stats = fault.finish();

            assert!(failed.is_null());
            assert_eq!(stats.calls, 1);
            assert_eq!(stats.hits, 1);

            let ptr = unsafe {
                H2A_ALLOCATOR.alloc_zeroed(layout)
            };

            assert!(!ptr.is_null());

            unsafe {
                for i in 0..layout.size() {
                    assert_eq!(ptr.add(i).read(), 0);
                }

                H2A_ALLOCATOR.dealloc(ptr, layout);
            }
        }
    }

    #[test]
    fn h2a_oom_allocator_realloc_preserves_input() {
        let layout = Layout::from_size_align(64, 8).unwrap();

        for _ in 0..128 {
            let ptr = unsafe {
                H2A_ALLOCATOR.alloc(layout)
            };

            assert!(!ptr.is_null());

            unsafe {
                ptr.write_bytes(0xA7, layout.size());
            }

            let fault = OomFault::arm(1);

            let failed = unsafe {
                H2A_ALLOCATOR.realloc(ptr, layout, 256)
            };

            let stats = fault.finish();

            assert!(failed.is_null());
            assert_eq!(stats.calls, 1);
            assert_eq!(stats.hits, 1);

            unsafe {
                for i in 0..layout.size() {
                    assert_eq!(ptr.add(i).read(), 0xA7);
                }

                H2A_ALLOCATOR.dealloc(ptr, layout);
            }
        }
    }

    #[test]
    fn h2a_oom_allocator_count_and_drop() {
        let layout = Layout::from_size_align(32, 8).unwrap();

        let mut pointers = [null_mut(); 32];

        let fault = OomFault::count_only();

        for ptr in &mut pointers {
            *ptr = unsafe {
                H2A_ALLOCATOR.alloc(layout)
            };
        }

        let stats = fault.finish();

        assert_eq!(stats.calls, 32);
        assert_eq!(stats.hits, 0);

        for ptr in pointers {
            assert!(!ptr.is_null());

            unsafe {
                H2A_ALLOCATOR.dealloc(ptr, layout);
            }
        }

        let fault = OomFault::arm(1);
        drop(fault);

        let ptr = unsafe {
            H2A_ALLOCATOR.alloc(layout)
        };

        assert!(!ptr.is_null());

        unsafe {
            H2A_ALLOCATOR.dealloc(ptr, layout);
        }
    }

    #[test]
    fn h2a_oom_allocator_thread_isolation() {
        let threads: Vec<_> = (0..16).map(|id| {
            std::thread::spawn(move || {
                let layout =
                    Layout::from_size_align(64, 8).unwrap();

                for _ in 0..128 {
                    let fail_at = id + 1;
                    let mut pointers = [null_mut(); 16];

                    let fault = OomFault::arm(fail_at);

                    for ptr in &mut pointers {
                        *ptr = unsafe {
                            H2A_ALLOCATOR.alloc(layout)
                        };
                    }

                    let stats = fault.finish();

                    assert_eq!(stats.calls, fail_at);
                    assert_eq!(stats.hits, 1);

                    for (index, ptr) in
                        pointers.into_iter().enumerate()
                    {
                        if index + 1 == fail_at {
                            assert!(ptr.is_null());
                        } else {
                            assert!(!ptr.is_null());

                            unsafe {
                                H2A_ALLOCATOR.dealloc(
                                    ptr, layout
                                );
                            }
                        }
                    }
                }
            })
        }).collect();

        for thread in threads {
            thread.join().unwrap();
        }
    }
}
