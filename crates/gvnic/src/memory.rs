// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.
// Copyright, 2027, by Elijah McPherson.

//! Memory the device reaches, shared with it: read and written volatile, within its bounds, its integers big-endian, as GQI's and the admin queue's are, or little-endian, as DQO's are.

use alloc::vec::Vec;

/// Memory the device reaches: where the driver reaches it, its address on the device's bus, and its size.
#[derive(Clone, Copy, Debug)]
pub struct Memory {
    pointer: *mut u8,
    address: u64,
    size: usize,
}

// SAFETY: The memory is never freed (see `Hardware::allocate`), and is reached through one queue pair, or the admin queue, which their owners serialize.
unsafe impl Send for Memory {}

impl Memory {
    /// # Safety
    ///
    /// `pointer` reaches `size` bytes, which the device reaches at `address`, and which stay allocated, and are reached otherwise only by the device, while any copy of this is used.
    pub unsafe fn new(pointer: *mut u8, address: u64, size: usize) -> Self {
        Self {
            pointer,
            address,
            size,
        }
    }

    /// Its address on the device's bus.
    pub fn address(&self) -> u64 {
        self.address
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// The `length` bytes at `offset`, which must be within it.
    pub(crate) fn part(&self, offset: usize, length: usize) -> Memory {
        self.check(offset, length);
        Self {
            // SAFETY: Within the memory, as checked.
            pointer: unsafe { self.pointer.add(offset) },
            address: self.address + offset as u64,
            size: length,
        }
    }

    /// Panic unless the `length` bytes at `offset` are within it, and aligned to `alignment`: an error in the driver's layouts, which size every memory they use, and place every integer at its own alignment.
    fn check_aligned(&self, offset: usize, length: usize, alignment: usize) {
        assert!(
            offset
                .checked_add(length)
                .is_some_and(|end| end <= self.size)
                && (self.pointer as usize + offset).is_multiple_of(alignment),
            "{length} bytes at {offset} are outside the device's memory of {}, or unaligned",
            self.size
        );
    }

    fn check(&self, offset: usize, length: usize) {
        self.check_aligned(offset, length, 1);
    }

    /// The integer at `offset`, read in one access, volatile, since the device writes it.
    fn load<T: Copy>(&self, offset: usize) -> T {
        self.check_aligned(offset, size_of::<T>(), align_of::<T>());
        // SAFETY: Within the memory, and aligned, as checked.
        unsafe { core::ptr::read_volatile(self.pointer.add(offset).cast::<T>()) }
    }

    /// Write the integer at `offset` in one access, volatile, since the device reads it.
    fn store<T: Copy>(&self, offset: usize, value: T) {
        self.check_aligned(offset, size_of::<T>(), align_of::<T>());
        // SAFETY: Within the memory, and aligned, as checked.
        unsafe { core::ptr::write_volatile(self.pointer.add(offset).cast::<T>(), value) }
    }

    pub(crate) fn read8(&self, offset: usize) -> u8 {
        self.load(offset)
    }

    pub(crate) fn read16_le(&self, offset: usize) -> u16 {
        u16::from_le(self.load(offset))
    }

    pub(crate) fn write16_le(&self, offset: usize, value: u16) {
        self.store(offset, value.to_le());
    }

    pub(crate) fn write64_le(&self, offset: usize, value: u64) {
        self.store(offset, value.to_le());
    }

    pub(crate) fn read16(&self, offset: usize) -> u16 {
        u16::from_be(self.load(offset))
    }

    pub(crate) fn read32(&self, offset: usize) -> u32 {
        u32::from_be(self.load(offset))
    }

    pub(crate) fn write8(&self, offset: usize, value: u8) {
        self.store(offset, value);
    }

    pub(crate) fn write16(&self, offset: usize, value: u16) {
        self.store(offset, value.to_be());
    }

    pub(crate) fn write32(&self, offset: usize, value: u32) {
        self.store(offset, value.to_be());
    }

    pub(crate) fn write64(&self, offset: usize, value: u64) {
        self.store(offset, value.to_be());
    }

    /// A copy of the `length` bytes at `offset`.
    pub(crate) fn read(&self, offset: usize, length: usize) -> Vec<u8> {
        let mut bytes = alloc::vec![0; length];
        self.copy_to(offset, &mut bytes);
        bytes
    }

    /// Copy the bytes at `offset` into `bytes`.
    pub(crate) fn copy_to(&self, offset: usize, bytes: &mut [u8]) {
        self.check(offset, bytes.len());
        // SAFETY: Within the memory, as checked, which the device does not write while the driver owns it, as it does a received buffer until it returns it.
        unsafe {
            core::ptr::copy_nonoverlapping(
                self.pointer.add(offset),
                bytes.as_mut_ptr(),
                bytes.len(),
            )
        }
    }

    /// Copy `bytes` in at `offset`.
    pub(crate) fn copy_from(&self, offset: usize, bytes: &[u8]) {
        self.check(offset, bytes.len());
        // SAFETY: Within the memory, as checked, which the device does not read while the driver owns it, as it does a transmit buffer until it posts it.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.pointer.add(offset), bytes.len())
        }
    }

    /// The `length` bytes at `offset`, to write in place.
    ///
    /// # Safety
    ///
    /// The device does not reach them while the slice lives, and nothing else does.
    #[allow(
        clippy::mut_from_ref,
        reason = "the memory is the device's and the driver's, not this handle's: the caller's contract makes the slice its alone"
    )]
    pub(crate) unsafe fn slice_mut(&self, offset: usize, length: usize) -> &mut [u8] {
        self.check(offset, length);
        // SAFETY: Within the memory, as checked, and the caller's to write alone.
        unsafe { core::slice::from_raw_parts_mut(self.pointer.add(offset), length) }
    }

    /// The `length` bytes at `offset`, to read in place.
    ///
    /// # Safety
    ///
    /// The device does not write them while the slice lives, and nothing else does.
    pub(crate) unsafe fn slice(&self, offset: usize, length: usize) -> &[u8] {
        self.check(offset, length);
        // SAFETY: Within the memory, as checked, and the caller's to read.
        unsafe { core::slice::from_raw_parts(self.pointer.add(offset), length) }
    }
}
