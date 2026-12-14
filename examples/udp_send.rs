// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Send UDP from a thread outside the scheduler's workers, which never polls the network device: `udp_send DESTINATION COUNT ABSENT`.
//!
//! It sends `COUNT` datagrams to `DESTINATION`, numbered from zero, back to back: more than the device's transmit ring holds, faster than anything else would wake the device's owner, so every datagram leaves only if the sending thread reclaims transmitted buffers itself. Then, once the link has been quiet for a while, it sends to `ABSENT`, an address on the network with no host: the stack must give up on it after its ARP retries, which only the owner can keep, so the send must wake the owner to take on the new timer. (Other frames arriving meanwhile would wake the owner too, letting this pass without the send's wake-up, but they cannot make it fail.) `bench/udp_receive.py` counts the datagrams on the host.

#[cfg(target_os = "hermit")]
fn main() -> std::io::Result<()> {
    use base_scheduler::{
        Cancellation, SocketOpen, SocketPacketWriter, SocketPacketWriting, SocketType,
    };
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::time::Duration;

    let mut arguments = std::env::args().skip(1);
    let usage = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "usage: udp_send DESTINATION COUNT ABSENT",
        )
    };
    let destination: SocketAddr = arguments
        .next()
        .and_then(|text| text.parse().ok())
        .ok_or_else(usage)?;
    let count: u32 = arguments
        .next()
        .and_then(|text| text.parse().ok())
        .ok_or_else(usage)?;
    let absent: Ipv4Addr = arguments
        .next()
        .and_then(|text| text.parse().ok())
        .ok_or_else(usage)?;
    let scheduler = Arc::new(base_kernel::scheduler(
        base_kernel::NativeExecutorOptions::default(),
    )?);
    println!("udp_send: sending {count} datagrams to {destination}, and one to {absent}.");
    let sender = {
        let scheduler = scheduler.clone();
        std::thread::spawn(move || {
            scheduler.block_on(async {
                let never = Cancellation::never();
                let socket = scheduler
                    .socket_open(
                        base_scheduler::SocketDomain::Ipv4,
                        SocketType::Datagram,
                        None,
                        &never,
                    )
                    .await?;
                let mut writer = scheduler.socket_packet_writer(&socket)?;
                // Resolve the destination first, with a datagram the receiver does not count, so that the burst tests transmit buffers rather than the neighbor table's limit on packets held during resolution.
                writer.write(b"resolve", Some(destination), &never).await?;
                std::thread::sleep(Duration::from_millis(200));
                for sequence in 0..count {
                    writer
                        .write(&sequence.to_be_bytes(), Some(destination), &never)
                        .await?;
                }
                // Let the frames that follow the link coming up, such as the host's IPv6 announcements, pass, so that nothing but this send can wake the owner.
                std::thread::sleep(Duration::from_secs(5));
                writer
                    .write(b"probe", Some(SocketAddr::new(absent.into(), 9)), &never)
                    .await?;
                std::io::Result::Ok(())
            })
        })
    };
    sender.join().expect("the sending thread panicked")?;
    // The owner retries ARP each second, three times, then gives up; without the owner the address would be pending forever, so allow plenty of time.
    let absent_address = base_kernel_net::ipv4::Address(absent.octets());
    let known = || {
        base_kernel_system::network::lock(base_kernel_system::network::UDP)
            .stack_ref()
            .neighbors()
            .contains(absent_address)
    };
    for _ in 0..300 {
        if !known() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let forgotten = !known();
    let dropped = base_kernel_system::network::lock(base_kernel_system::network::UDP)
        .stack_ref()
        .dropped;
    println!(
        "udp_send: {count} datagrams sent, {dropped} dropped; {absent} forgotten: {}.",
        if forgotten { "yes" } else { "no" }
    );
    scheduler.block_on(scheduler.shutdown());
    if !forgotten {
        return Err(std::io::Error::other(format!(
            "the stack never gave up on {absent}"
        )));
    }
    Ok(())
}

#[cfg(not(target_os = "hermit"))]
fn main() {
    eprintln!("Build this example for x86_64-unknown-hermit; it runs on our kernel.");
}
