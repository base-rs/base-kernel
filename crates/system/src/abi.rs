// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The functions the standard library calls (`x86_64-unknown-hermit`, `hermit-abi` 0.5.2).
//!
//! Each is defined with the types `hermit-abi` declares, so that the standard library's calls match exactly and inline under LTO. Failures return negative errno values, which the standard library turns into `io::Error`.
//!

// Each function's safety contract is that of the C function or `hermit-abi` declaration it implements.
#![allow(clippy::missing_safety_doc)]

use crate::{console, cpu, exit, memory, thread, time};
use core::alloc::Layout;
use core::ffi::{c_char, c_void};
use hermit_abi::{
    CLOCK_MONOTONIC, CLOCK_REALTIME, FUTEX_RELATIVE_TIMEOUT, S_IFCHR, Tid, addrinfo, clockid_t,
    errno, iovec, sockaddr, socklen_t, stat, timespec,
};

// Memory.

#[unsafe(no_mangle)]
pub extern "C" fn sys_malloc(size: usize, align: usize) -> *mut u8 {
    match Layout::from_size_align(size, align) {
        Ok(layout) => memory::allocate(layout),
        Err(_) => core::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_realloc(
    pointer: *mut u8,
    size: usize,
    align: usize,
    new_size: usize,
) -> *mut u8 {
    match Layout::from_size_align(size, align) {
        // SAFETY: The standard library passes an allocation and the layout it was made with.
        Ok(layout) if new_size != 0 => unsafe { memory::reallocate(pointer, layout, new_size) },
        _ => core::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_free(pointer: *mut u8, size: usize, align: usize) {
    if let Ok(layout) = Layout::from_size_align(size, align) {
        // SAFETY: The standard library passes an allocation and the layout it was made with.
        unsafe { memory::deallocate(pointer, layout) };
    }
}

// The C library functions the compiler's generated code and the standard library call. They use string instructions directly: written as loops, the compiler could turn them back into calls to themselves.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcpy(
    destination: *mut c_void,
    source: *const c_void,
    count: usize,
) -> *mut c_void {
    // SAFETY: The caller provides valid, non-overlapping ranges of `count` bytes.
    unsafe {
        core::arch::asm!("rep movsb", inout("rcx") count => _, inout("rdi") destination => _, inout("rsi") source => _, options(nostack, preserves_flags));
    }
    destination
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memmove(
    destination: *mut c_void,
    source: *const c_void,
    count: usize,
) -> *mut c_void {
    if (destination as usize).wrapping_sub(source as usize) >= count {
        // The destination does not start inside the source, so a forward copy is safe.
        // SAFETY: The caller provides valid ranges of `count` bytes.
        unsafe { memcpy(destination, source, count) };
    } else {
        // SAFETY: As above; copying backwards from the last byte handles the overlap.
        unsafe {
            core::arch::asm!(
                "std",
                "rep movsb",
                "cld",
                inout("rcx") count => _,
                inout("rdi") destination.cast::<u8>().add(count - 1) => _,
                inout("rsi") source.cast::<u8>().add(count - 1) => _,
                options(nostack),
            );
        }
    }
    destination
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memset(destination: *mut c_void, value: i32, count: usize) -> *mut c_void {
    // SAFETY: The caller provides a valid range of `count` bytes.
    unsafe {
        core::arch::asm!("rep stosb", inout("rcx") count => _, inout("rdi") destination => _, in("al") value as u8, options(nostack, preserves_flags));
    }
    destination
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcmp(left: *const c_void, right: *const c_void, count: usize) -> i32 {
    let (left, right) = (left.cast::<u8>(), right.cast::<u8>());
    for index in 0..count {
        // SAFETY: The caller provides valid ranges of `count` bytes. Volatile reads keep this a loop.
        let (a, b) = unsafe {
            (
                core::ptr::read_volatile(left.add(index)),
                core::ptr::read_volatile(right.add(index)),
            )
        };
        if a != b {
            return i32::from(a) - i32::from(b);
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bcmp(left: *const c_void, right: *const c_void, count: usize) -> i32 {
    // SAFETY: As for `memcmp`.
    unsafe { memcmp(left, right, count) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strlen(string: *const c_char) -> usize {
    let mut length = 0;
    // SAFETY: The caller provides a NUL-terminated string. Volatile reads keep this a loop.
    while unsafe { core::ptr::read_volatile(string.add(length)) } != 0 {
        length += 1;
    }
    length
}

// Output and the process.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_write(fd: i32, buffer: *const u8, length: usize) -> isize {
    match fd {
        1 | 2 => {
            // SAFETY: The caller provides `length` readable bytes.
            console::write(unsafe { core::slice::from_raw_parts(buffer, length) });
            length as isize
        }
        _ => -(errno::EBADF as isize),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_writev(fd: i32, vectors: *const iovec, count: usize) -> isize {
    let mut total = 0;
    for index in 0..count {
        // SAFETY: The caller provides `count` vectors of readable bytes.
        let vector = unsafe { &*vectors.add(index) };
        let written = unsafe { sys_write(fd, vector.iov_base.cast(), vector.iov_len) };
        if written < 0 {
            return if total > 0 { total } else { written };
        }
        total += written;
    }
    total
}

#[unsafe(no_mangle)]
pub extern "C" fn sys_close(fd: i32) -> i32 {
    match fd {
        0..=2 => 0,
        _ => -errno::EBADF,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sys_exit(status: i32) -> ! {
    exit::exit(status)
}

#[unsafe(no_mangle)]
pub extern "C" fn sys_abort() -> ! {
    console::write(b"base-kernel: abort\n");
    exit::exit(exit::ABORT_STATUS)
}

// Files: there is no filesystem yet. Standard input is empty, and the standard descriptors are character devices.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_open(_name: *const c_char, _flags: i32, _mode: i32) -> i32 {
    -errno::ENOENT
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_stat(_name: *const c_char, _stat: *mut stat) -> i32 {
    -errno::ENOENT
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_fstat(fd: i32, status: *mut stat) -> i32 {
    match fd {
        0..=2 => {
            // SAFETY: The caller provides a writable `stat`; it is plain data, so zero is a valid value.
            unsafe {
                core::ptr::write_bytes(status, 0, 1);
                (*status).st_mode = S_IFCHR | 0o600;
            }
            0
        }
        _ => -errno::EBADF,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_read(fd: i32, _buffer: *mut u8, _length: usize) -> isize {
    match fd {
        0 => 0,
        _ => -(errno::EBADF as isize),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_readv(fd: i32, _vectors: *const iovec, _count: usize) -> isize {
    // SAFETY: Nothing is read.
    unsafe { sys_read(fd, core::ptr::null_mut(), 0) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sys_lseek(fd: i32, _offset: isize, _whence: i32) -> isize {
    match fd {
        0..=2 => -(errno::ESPIPE as isize),
        _ => -(errno::EBADF as isize),
    }
}

// Time and entropy.

fn to_timespec(nanoseconds: u64) -> timespec {
    timespec {
        tv_sec: (nanoseconds / 1_000_000_000) as _,
        tv_nsec: (nanoseconds % 1_000_000_000) as _,
    }
}

fn from_timespec(time: &timespec) -> u64 {
    (time.tv_sec as u64).saturating_mul(1_000_000_000) + time.tv_nsec as u64
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_clock_gettime(clock: clockid_t, time: *mut timespec) -> i32 {
    let nanoseconds = match clock {
        CLOCK_MONOTONIC => time::monotonic_nanoseconds(),
        CLOCK_REALTIME => time::realtime_nanoseconds(),
        _ => return -errno::EINVAL,
    };
    // SAFETY: The caller provides a writable `timespec`.
    unsafe { time.write(to_timespec(nanoseconds)) };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_read_entropy(buffer: *mut u8, length: usize, _flags: u32) -> isize {
    let mut filled = 0;
    while filled < length {
        let Some(value) = crate::arch::rdrand() else {
            return if filled > 0 {
                filled as isize
            } else {
                -(errno::EIO as isize)
            };
        };
        let bytes = value.to_ne_bytes();
        let count = bytes.len().min(length - filled);
        // SAFETY: The caller provides `length` writable bytes.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.add(filled), count) };
        filled += count;
    }
    length as isize
}

#[unsafe(no_mangle)]
pub extern "C" fn sys_usleep(microseconds: u64) {
    thread::sleep_until(
        time::monotonic_nanoseconds().saturating_add(microseconds.saturating_mul(1000)),
    );
}

// Threads.

#[unsafe(no_mangle)]
pub extern "C" fn sys_available_parallelism() -> usize {
    cpu::count()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_futex_wait(
    address: *mut u32,
    expected: u32,
    timeout: *const timespec,
    flags: u32,
) -> i32 {
    let deadline = (!timeout.is_null()).then(|| {
        // SAFETY: The caller provides a valid timeout.
        let timeout = from_timespec(unsafe { &*timeout });
        if flags & FUTEX_RELATIVE_TIMEOUT != 0 {
            time::monotonic_nanoseconds().saturating_add(timeout)
        } else {
            timeout
        }
    });
    // SAFETY: The caller provides a valid futex word.
    unsafe { thread::futex::wait(address, expected, deadline) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sys_futex_wake(address: *mut u32, count: i32) -> i32 {
    thread::futex::wake(address, usize::try_from(count).unwrap_or(0)) as i32
}

/// Returns the new thread's ID, or 0 if it could not be created, which the standard library reports as an error.
#[unsafe(no_mangle)]
pub extern "C" fn sys_spawn2(
    function: extern "C" fn(usize),
    argument: usize,
    _priority: u8,
    stack_size: usize,
    core: isize,
) -> Tid {
    thread::spawn(function, argument, stack_size, core).unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn sys_join(thread: Tid) -> i32 {
    if thread::join(thread) {
        0
    } else {
        -errno::ESRCH
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sys_yield() {
    thread::scheduler::yield_now();
}

// Networking through `std::net` is not provided: servers use the scheduler capabilities.

#[unsafe(no_mangle)]
pub extern "C" fn sys_socket(_domain: i32, _kind: i32, _protocol: i32) -> i32 {
    -errno::ENOSYS
}

#[unsafe(no_mangle)]
pub extern "C" fn sys_connect(_socket: i32, _name: *const sockaddr, _length: socklen_t) -> i32 {
    -errno::ENOSYS
}

#[unsafe(no_mangle)]
pub extern "C" fn sys_getaddrinfo(
    _node: *const c_char,
    _service: *const c_char,
    _hints: *const addrinfo,
    _result: *mut *mut addrinfo,
) -> i32 {
    -errno::ENOSYS
}

#[unsafe(no_mangle)]
pub extern "C" fn sys_freeaddrinfo(_info: *mut addrinfo) {}
