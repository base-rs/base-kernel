// Released under the MIT License.
// Copyright, 2027, by Samuel Williams.

//! Check that a virtqueue hands on only the buffers its device holds (`drivers::virtio::queue`): this example writes the used ring as a device would, returning buffers posted, a buffer never posted, one beyond the queue's, one twice, and, in a queue whose headers have descriptors of their own, a chain's second descriptor; each that names no buffer the device held must be dropped and counted, and the rest handed on in order, and posted again. No device is involved: the queue is never published, so that nothing is notified. Panics, failing the boot, if a check fails.

#[cfg(all(target_os = "hermit", feature = "virtio-net"))]
fn main() {
    use base_kernel_system::drivers::virtio::queue::Queue;

    /// Return the descriptors `ids` through `queue`'s used ring, as its device would, each with a length of its own, 100 more than it (wrapping), after those returned before; `returned` counts them.
    fn device_returns(queue: &Queue, returned: &mut u16, ids: &[u32]) {
        let (_, _, used) = queue.addresses();
        let used = used as *mut u16;
        for &id in ids {
            let slot = usize::from(*returned % queue.size);
            // SAFETY: The used ring's entry `slot`, of 8 bytes after the ring's 4-byte header, which the queue reads only once the index below covers it.
            unsafe {
                let entry = used.add(2).cast::<u32>().add(slot * 2);
                entry.write_volatile(id);
                entry.add(1).write_volatile(id.wrapping_add(100));
            }
            *returned = returned.wrapping_add(1);
        }
        // SAFETY: The used ring's index field, written after its entries, as a device does.
        unsafe {
            core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
            used.add(1).write_volatile(*returned);
        }
    }

    /// The buffers `queue` hands on until it has none.
    fn taken(queue: &mut Queue) -> Vec<(u16, u32)> {
        std::iter::from_fn(|| queue.take_used())
            .map(|used| (used.index, used.length))
            .collect()
    }

    // Eight buffers the device writes, three of them posted.
    let mut queue = Queue::new(8, 64, true).expect("memory for a queue");
    let mut returned = 0;
    for index in 0..3 {
        queue.post(index, 0);
    }
    // Buffer 7, never posted; descriptor 1000, beyond any buffer; buffer 1; buffer 1 again; buffer 0; and the last descriptor a 32-bit index can name.
    device_returns(&queue, &mut returned, &[7, 1000, 1, 1, 0, u32::MAX]);
    assert_eq!(taken(&mut queue), [(1, 101), (0, 100)]);
    assert_eq!(
        queue.refused(),
        4,
        "each entry naming no buffer held refused"
    );
    assert!(!queue.has_used(), "every entry taken");
    // Buffer 1, posted again, is handed on again; buffer 2, which the device still holds, and buffer 0, which it does not, are each returned once.
    queue.post(1, 0);
    device_returns(&queue, &mut returned, &[1, 2, 0, 2]);
    assert_eq!(taken(&mut queue), [(1, 101), (2, 102)]);
    assert_eq!(queue.refused(), 6);
    // Around the ring many times, and its 16-bit index, which wraps, each buffer returned twice.
    for round in 0..40_000u32 {
        let index = (round % 3) as u16;
        queue.post(index, 0);
        device_returns(&queue, &mut returned, &[u32::from(index), u32::from(index)]);
        assert_eq!(taken(&mut queue), [(index, 100 + u32::from(index))]);
    }
    assert_eq!(queue.refused(), 6 + 40_000);
    println!(
        "virtqueue: buffers returned once each handed on, and {} entries naming none held dropped",
        queue.refused()
    );

    // A queue of 8 descriptors, each buffer's header in one of its own, chained to the rest's: 4 buffers, buffer `k` named by descriptor `2k`.
    let mut queue = Queue::new(8, 64, false).expect("memory for a queue");
    queue.split_header(12);
    assert_eq!(queue.buffered(), 4);
    let mut returned = 0;
    queue.post(0, 20);
    queue.post(1, 20);
    // Descriptor 3, buffer 1's second; descriptor 2, buffer 1's first; descriptor 0, buffer 0's; and descriptor 8, which would be a fifth buffer's.
    device_returns(&queue, &mut returned, &[3, 2, 0, 8]);
    assert_eq!(taken(&mut queue), [(1, 102), (0, 100)]);
    assert_eq!(queue.refused(), 2);
    println!(
        "virtqueue: in a queue of split headers, only a chain's first descriptor names its buffer"
    );
}

#[cfg(not(all(target_os = "hermit", feature = "virtio-net")))]
fn main() {
    eprintln!("Build this example for x86_64-unknown-hermit, with virtio-net.");
}
