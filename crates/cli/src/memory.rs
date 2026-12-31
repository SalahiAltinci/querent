//! Keeps passwords and keys out of freed memory and out of core dumps.
//!
//! `Secret` wipes itself, but copies of its text also pass through buffers of other crates: `age`
//! while it decrypts, `toml` while it reads and writes, `rpassword`, the numbers of an RSA key. A
//! buffer that grows leaves its old block behind. So the allocator of the whole program wipes
//! every block that is given back. It doesn't reach the stack, memory that is still in use, or
//! what the system writes to the swap space.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    arch::asm,
    io,
};

use crate::Failure;

#[global_allocator]
static ALLOCATOR: Wiping<System> = Wiping(System);

struct Wiping<A>(A);

// SAFETY: hands everything to the inner allocator, with the same layout. `realloc` is the one of
// the trait: it takes a new block, copies, and gives the old one to `dealloc` below. The inner
// `realloc` could move the content and leave the old block as it was.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Wiping<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller keeps the promises of this function.
        unsafe { self.0.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller keeps the promises of this function.
        unsafe { self.0.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        // SAFETY: the block has this size and nobody uses it any more. The empty assembly counts
        // as a reader of the block. Without it the compiler could leave out the writing, because
        // the block is freed right after it.
        unsafe {
            block.write_bytes(0, layout.size());
            asm!("/* {0} */", in(reg) block, options(nostack, preserves_flags));
            self.0.dealloc(block, layout);
        }
    }
}

/// Has to happen before a password or a passphrase is in memory, but not before the engine has
/// looked at this program: on Linux with the option `hidepid` it can't after this.
pub fn protect() -> Result<(), Failure> {
    forbid_core_dumps().map_err(|error| format!("cannot turn off core dumps: {error}").into())
}

/// Keeps the system from writing the memory of this program to a file when it crashes. On Linux
/// other programs of the same user can't read the memory any more either.
fn forbid_core_dumps() -> io::Result<()> {
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the pointer comes from a reference, and the call only reads it.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &none) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // The limit doesn't count when the system hands dumps to a program, as systemd does.
    #[cfg(target_os = "linux")]
    // SAFETY: this option takes one number and no pointers.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0 as libc::c_ulong, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, mem::MaybeUninit, slice};

    use super::*;

    /// Counts the bytes that arrive here with something in them.
    struct Inspecting(Cell<usize>, Cell<usize>);

    // SAFETY: only looks at a block before the system gets it back.
    unsafe impl GlobalAlloc for Inspecting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the caller keeps the promises of this function.
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
            // SAFETY: the block comes from `alloc`, where all of it was set.
            let bytes = unsafe { slice::from_raw_parts(block, layout.size()) };
            let left = bytes.iter().filter(|byte| **byte != 0).count();
            self.0.set(self.0.get() + 1);
            self.1.set(self.1.get() + left);
            // SAFETY: the caller keeps the promises of this function.
            unsafe { System.dealloc(block, layout) }
        }
    }

    #[test]
    fn a_block_is_empty_when_it_is_freed_or_changes_its_size() {
        let allocator = Wiping(Inspecting(Cell::new(0), Cell::new(0)));
        for size in [1, 7, 64, 5000, 100_000] {
            let layout = Layout::from_size_align(size, 1).unwrap();
            // SAFETY: each block is used with the size it has, until it is given back.
            unsafe {
                let block = allocator.alloc(layout);
                block.write_bytes(b'x', size);
                let larger = allocator.realloc(block, layout, size * 2);
                assert_eq!(slice::from_raw_parts(larger, size), vec![b'x'; size]);
                let layout = Layout::from_size_align(size * 2, 1).unwrap();
                let smaller = allocator.realloc(larger, layout, 1);
                assert_eq!(*smaller, b'x');
                allocator.dealloc(smaller, Layout::from_size_align(1, 1).unwrap());
            }
        }
        assert_eq!(allocator.0.0.get(), 15);
        assert_eq!(allocator.0.1.get(), 0);
    }

    #[test]
    fn a_crash_leaves_no_core_dump() {
        forbid_core_dumps().unwrap();
        let mut limit = MaybeUninit::<libc::rlimit>::uninit();
        // SAFETY: the pointer is valid for writing, and is read only when the call has worked.
        let limit = unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_CORE, limit.as_mut_ptr()), 0);
            limit.assume_init()
        };
        assert_eq!((limit.rlim_cur, limit.rlim_max), (0, 0));
        #[cfg(target_os = "linux")]
        // SAFETY: this option takes no pointers.
        assert_eq!(unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) }, 0);
    }
}
