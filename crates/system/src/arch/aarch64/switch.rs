// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Switching between contexts: threads, and each CPU's idle loop.
//!
//! Every switch is a call: the switching context saves the registers the procedure call standard (AAPCS64) requires callees to preserve, `x19` to `x30` and the low halves of `v8` to `v15`, and its stack pointer, then resumes the next context where it last switched. Threads run with IRQs masked and switch only when they block, so nothing else needs saving.

core::arch::global_asm!(
    r#"
    .pushsection .text.switch, "ax"
    .global switch_context
switch_context:
    sub     sp, sp, #160
    stp     x19, x20, [sp, #0]
    stp     x21, x22, [sp, #16]
    stp     x23, x24, [sp, #32]
    stp     x25, x26, [sp, #48]
    stp     x27, x28, [sp, #64]
    stp     x29, x30, [sp, #80]
    stp     d8, d9, [sp, #96]
    stp     d10, d11, [sp, #112]
    stp     d12, d13, [sp, #128]
    stp     d14, d15, [sp, #144]
    mov     x2, sp
    str     x2, [x0]
    mov     sp, x1
    ldp     x19, x20, [sp, #0]
    ldp     x21, x22, [sp, #16]
    ldp     x23, x24, [sp, #32]
    ldp     x25, x26, [sp, #48]
    ldp     x27, x28, [sp, #64]
    ldp     x29, x30, [sp, #80]
    ldp     d8, d9, [sp, #96]
    ldp     d10, d11, [sp, #112]
    ldp     d12, d13, [sp, #128]
    ldp     d14, d15, [sp, #144]
    add     sp, sp, #160
    ret
    // A new context's first switch returns here, with the function in x19 and its argument in x20.
context_start:
    mov     x0, x20
    blr     x19
    brk     #1
    .popsection
    "#
);

unsafe extern "C" {
    /// Save the running context's stack pointer at `save`, and resume the context whose stack pointer is `next`.
    pub fn switch_context(save: *mut u64, next: u64);
    fn context_start();
}

/// Prepare a new context on the stack whose 16-byte aligned top is `top`: switching to the returned stack pointer calls `entry(argument)`.
///
/// # Safety
/// `top` must be the 16-byte aligned top of a writable stack with room for the initial frame.
pub unsafe fn initial_stack(top: u64, entry: extern "C" fn(usize) -> !, argument: usize) -> u64 {
    // The twenty registers `switch_context` restores, as it saved them: x19 to x28, the frame pointer (none), the link register, which it returns to, and d8 to d15.
    let stack = top - 160;
    let mut frame = [0u64; 20];
    frame[0] = entry as *const () as u64;
    frame[1] = argument as u64;
    frame[11] = context_start as *const () as u64;
    // SAFETY: Upheld by the caller.
    unsafe { core::ptr::copy_nonoverlapping(frame.as_ptr(), stack as *mut u64, frame.len()) };
    stack
}
