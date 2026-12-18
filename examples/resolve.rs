// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Look names up by DNS: each name given as an argument, once the interface has a global IPv6 address, through a scheduler resolving with `(Literals, Dns)`, printing its addresses, `resolve: NAME: ADDRESS ...`, or the kind of failure, `resolve: NAME: NameNotFound`, or `resolve: NAME: cancelled` for `~NAME`, which is cancelled half a second into its lookup; then `resolve: done`. A name that fails for now, as before a router has named a DNS server, is tried again each second, for up to a minute. `bench/dns.sh` boots it against a DNS server of its own.

#[cfg(target_os = "hermit")]
fn main() -> std::io::Result<()> {
    use base_kernel::{Dns, Literals};
    use base_scheduler::{
        AddressHints, AddressResolution, AddressResolveError, AddressResolveErrorKind,
        AddressService, Cancellation, Clock, OperationError, SocketType,
    };
    use std::time::Duration;

    let scheduler = base_kernel::scheduler_with_resolver(
        base_kernel::NativeExecutorOptions::default(),
        (Literals, Dns::default()),
    )?;
    let never = Cancellation::never();
    // One entry for each address.
    let hints = AddressHints {
        socket_type: Some(SocketType::Stream),
        ..AddressHints::default()
    };
    scheduler.block_on(async {
        // A global IPv6 address that has passed duplicate address detection, so that the order the addresses come in, IPv6's first, does not depend on how soon the lookups begin.
        while !base_kernel_system::network::ipv6()
            .addresses
            .iter()
            .any(|assigned| !assigned.address.is_unicast_link_local())
        {
            scheduler
                .sleep(Duration::from_millis(100), &never)
                .await
                .ok();
        }
        for argument in std::env::args().skip(1) {
            // `~NAME`: cancelled half a second in, by another thread.
            let (name, cancellation) = match argument.strip_prefix('~') {
                Some(name) => {
                    let cancellation = Cancellation::new();
                    let token = cancellation.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(500));
                        token.cancel();
                    });
                    (name.to_owned(), cancellation)
                }
                None => (argument, Cancellation::never()),
            };
            for attempt in 1..=60 {
                let resolved = scheduler
                    .address_resolve(Some(&name), AddressService::Port(0), hints, &cancellation)
                    .await;
                let kind = match resolved {
                    Ok(entries) => {
                        let addresses: Vec<String> = entries
                            .iter()
                            .map(|entry| entry.address.ip().to_string())
                            .collect();
                        println!("resolve: {name}: {}", addresses.join(" "));
                        break;
                    }
                    Err(OperationError::Io(error)) => error
                        .get_ref()
                        .and_then(|inner| inner.downcast_ref::<AddressResolveError>())
                        .map(|inner| inner.kind),
                    Err(OperationError::Cancelled(_)) => None,
                };
                if kind != Some(AddressResolveErrorKind::TemporaryFailure) || attempt == 60 {
                    let kind = kind.map_or(String::from("cancelled"), |kind| format!("{kind:?}"));
                    println!("resolve: {name}: {kind}");
                    break;
                }
                scheduler.sleep(Duration::from_secs(1), &never).await.ok();
            }
        }
        scheduler.shutdown().await;
    });
    println!("resolve: done");
    Ok(())
}

#[cfg(not(target_os = "hermit"))]
fn main() {}
