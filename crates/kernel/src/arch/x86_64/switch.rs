// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Switching between contexts: threads, and each CPU's idle loop.
//!
//! Every switch is a call: the switching context saves the registers the calling convention requires callees to preserve, and its stack pointer, then resumes the next context where it last switched. Threads run with interrupts disabled and switch only when they block, so nothing else needs saving: the vector registers are all caller-saved.

core::arch::global_asm!(
    r#"
    .pushsection .text.switch, "ax"
    .global switch_context
switch_context:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rdi], rsp
    mov rsp, rsi
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret

    # A new context's first switch returns here, with the function in r13 and its argument in r12, and the stack aligned for a call.
context_start:
    mov rdi, r12
    call r13
    ud2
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
    // The six registers `switch_context` restores (r15, r14, r13, r12, rbx, rbp), its return address, and padding, so that `context_start` calls with the stack 16-byte aligned.
    let stack = top - 9 * 8;
    let frame = [
        0,
        0,
        entry as *const () as u64,
        argument as u64,
        0,
        0,
        context_start as *const () as u64,
        0,
        0,
    ];
    // SAFETY: Upheld by the caller.
    unsafe { core::ptr::copy_nonoverlapping(frame.as_ptr(), stack as *mut u64, frame.len()) };
    stack
}
