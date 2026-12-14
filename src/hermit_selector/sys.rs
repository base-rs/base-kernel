//! Thin wrappers over Hermit's C-style socket, poll and eventfd calls. Hermit returns a negative errno on failure.

use base_scheduler::SocketAddress;
use hermit_abi as abi;
use std::{
    ffi::c_void,
    io, mem,
    net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6},
};

pub(crate) use abi::{POLLIN, POLLOUT, pollfd};

/// Convert a negative-errno return into an error.
fn check(result: i32) -> io::Result<i32> {
    if result < 0 {
        Err(io::Error::from_raw_os_error(-result))
    } else {
        Ok(result)
    }
}

fn check_size(result: isize) -> io::Result<usize> {
    if result < 0 {
        Err(io::Error::from_raw_os_error(
            i32::try_from(-result).unwrap_or(i32::MAX),
        ))
    } else {
        Ok(result as usize)
    }
}

/// Socket addresses in Hermit's layout.
#[repr(C)]
union RawAddress {
    v4: abi::sockaddr_in,
    v6: abi::sockaddr_in6,
}

fn encode(address: SocketAddress) -> (RawAddress, abi::socklen_t) {
    match address {
        SocketAddress::V4(address) => {
            let raw = abi::sockaddr_in {
                sin_len: mem::size_of::<abi::sockaddr_in>() as u8,
                sin_family: abi::AF_INET as abi::sa_family_t,
                sin_port: address.port().to_be(),
                sin_addr: abi::in_addr {
                    s_addr: u32::from_ne_bytes(address.ip().octets()),
                },
                sin_zero: [0; 8],
            };
            (
                RawAddress { v4: raw },
                mem::size_of::<abi::sockaddr_in>() as abi::socklen_t,
            )
        }
        SocketAddress::V6(address) => {
            let raw = abi::sockaddr_in6 {
                sin6_len: mem::size_of::<abi::sockaddr_in6>() as u8,
                sin6_family: abi::AF_INET6 as abi::sa_family_t,
                sin6_port: address.port().to_be(),
                sin6_flowinfo: address.flowinfo(),
                sin6_addr: abi::in6_addr {
                    s6_addr: address.ip().octets(),
                },
                sin6_scope_id: address.scope_id(),
            };
            (
                RawAddress { v6: raw },
                mem::size_of::<abi::sockaddr_in6>() as abi::socklen_t,
            )
        }
    }
}

fn decode(raw: &RawAddress) -> io::Result<SocketAddress> {
    // SAFETY: Both variants begin with the length and family bytes, which identify the variant.
    let family = unsafe { raw.v4.sin_family };
    if family == abi::AF_INET as abi::sa_family_t {
        // SAFETY: The family identifies an IPv4 address.
        let raw = unsafe { raw.v4 };
        Ok(SocketAddress::V4(SocketAddrV4::new(
            Ipv4Addr::from(raw.sin_addr.s_addr.to_ne_bytes()),
            u16::from_be(raw.sin_port),
        )))
    } else if family == abi::AF_INET6 as abi::sa_family_t {
        // SAFETY: The family identifies an IPv6 address.
        let raw = unsafe { raw.v6 };
        Ok(SocketAddress::V6(SocketAddrV6::new(
            Ipv6Addr::from(raw.sin6_addr.s6_addr),
            u16::from_be(raw.sin6_port),
            raw.sin6_flowinfo,
            raw.sin6_scope_id,
        )))
    } else {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported socket address family",
        ))
    }
}

/// Open a nonblocking socket.
pub(crate) fn socket(domain: i32, kind: i32, protocol: i32) -> io::Result<i32> {
    // SAFETY: Plain integer arguments.
    check(unsafe { abi::socket(domain, kind | abi::SOCK_NONBLOCK, protocol) })
}

pub(crate) fn bind(fd: i32, address: SocketAddress) -> io::Result<()> {
    let (raw, length) = encode(address);
    // SAFETY: `raw` outlives the call and `length` is its initialized size.
    check(unsafe { abi::bind(fd, (&raw as *const RawAddress).cast(), length) }).map(drop)
}

pub(crate) fn listen(fd: i32, backlog: i32) -> io::Result<()> {
    // SAFETY: Plain integer arguments.
    check(unsafe { abi::listen(fd, backlog) }).map(drop)
}

/// Accept a connection. Accepted sockets inherit the listener's nonblocking mode.
pub(crate) fn accept(fd: i32) -> io::Result<(i32, SocketAddress)> {
    // SAFETY: An all-zero address is a valid value of either variant.
    let mut raw: RawAddress = unsafe { mem::zeroed() };
    let mut length = mem::size_of::<RawAddress>() as abi::socklen_t;
    // SAFETY: `raw` and `length` outlive the call, and `length` is the storage size.
    let accepted =
        check(unsafe { abi::accept(fd, (&mut raw as *mut RawAddress).cast(), &mut length) })?;
    match decode(&raw) {
        Ok(address) => Ok((accepted, address)),
        Err(error) => {
            close(accepted).ok();
            Err(error)
        }
    }
}

pub(crate) fn local_address(fd: i32) -> io::Result<SocketAddress> {
    // SAFETY: An all-zero address is a valid value of either variant.
    let mut raw: RawAddress = unsafe { mem::zeroed() };
    let mut length = mem::size_of::<RawAddress>() as abi::socklen_t;
    // SAFETY: `raw` and `length` outlive the call, and `length` is the storage size.
    check(unsafe { abi::getsockname(fd, (&mut raw as *mut RawAddress).cast(), &mut length) })?;
    decode(&raw)
}

/// Connect a socket. Hermit completes the TCP handshake before returning, even on a nonblocking socket, and chooses its own ephemeral local port.
pub(crate) fn connect(fd: i32, address: SocketAddress) -> io::Result<()> {
    let (raw, length) = encode(address);
    // SAFETY: `raw` outlives the call and `length` is its initialized size.
    check(unsafe { abi::connect(fd, (&raw as *const RawAddress).cast(), length) }).map(drop)
}

pub(crate) fn peer_address(fd: i32) -> io::Result<SocketAddress> {
    // SAFETY: An all-zero address is a valid value of either variant.
    let mut raw: RawAddress = unsafe { mem::zeroed() };
    let mut length = mem::size_of::<RawAddress>() as abi::socklen_t;
    // SAFETY: `raw` and `length` outlive the call, and `length` is the storage size.
    check(unsafe { abi::getpeername(fd, (&mut raw as *mut RawAddress).cast(), &mut length) })?;
    decode(&raw)
}

pub(crate) fn shutdown(fd: i32, how: std::net::Shutdown) -> io::Result<()> {
    let how = match how {
        std::net::Shutdown::Read => abi::SHUT_RD,
        std::net::Shutdown::Write => abi::SHUT_WR,
        std::net::Shutdown::Both => abi::SHUT_RDWR,
    };
    // SAFETY: Plain integer arguments.
    check(unsafe { abi::shutdown(fd, how) }).map(drop)
}

/// Receive one datagram, returning its length within `buffer` and its source.
pub(crate) fn recv_from(
    fd: i32,
    buffer: &mut [u8],
    peek: bool,
) -> io::Result<(usize, Option<SocketAddress>)> {
    // Hermit's `recvfrom` ignores its flags, so a peek would silently consume the datagram.
    reject_peek(peek)?;
    let flags = 0;
    // SAFETY: An all-zero address is a valid value of either variant.
    let mut raw: RawAddress = unsafe { mem::zeroed() };
    let mut length = mem::size_of::<RawAddress>() as abi::socklen_t;
    // SAFETY: The buffer, `raw` and `length` outlive the call, and each length is its storage size.
    let count = check_size(unsafe {
        abi::recvfrom(
            fd,
            buffer.as_mut_ptr(),
            buffer.len(),
            flags,
            (&mut raw as *mut RawAddress).cast(),
            &mut length,
        )
    })?;
    Ok((count, decode(&raw).ok()))
}

/// Send one datagram to `address`.
pub(crate) fn send_to(fd: i32, buffer: &[u8], address: SocketAddress) -> io::Result<usize> {
    let (raw, length) = encode(address);
    // SAFETY: The buffer and `raw` outlive the call, and each length is its initialized size.
    check_size(unsafe {
        abi::sendto(
            fd,
            buffer.as_ptr().cast::<c_void>(),
            buffer.len(),
            0,
            (&raw as *const RawAddress).cast(),
            length,
        )
    })
}

/// Hermit's `recv` rejects every flag, so there is no stream peek.
fn reject_peek(peek: bool) -> io::Result<()> {
    if peek {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Hermit cannot peek at received data",
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn recv(fd: i32, buffer: &mut [u8], peek: bool) -> io::Result<usize> {
    reject_peek(peek)?;
    let flags = 0;
    // SAFETY: The buffer is valid for writes of its length for the duration of the call.
    check_size(unsafe { abi::recv(fd, buffer.as_mut_ptr(), buffer.len(), flags) })
}

pub(crate) fn send(fd: i32, buffer: &[u8]) -> io::Result<usize> {
    // SAFETY: The buffer is valid for reads of its length for the duration of the call.
    check_size(unsafe { abi::send(fd, buffer.as_ptr().cast::<c_void>(), buffer.len(), 0) })
}

pub(crate) fn shutdown_write(fd: i32) -> io::Result<()> {
    // SAFETY: Plain integer arguments.
    check(unsafe { abi::shutdown(fd, abi::SHUT_WR) }).map(drop)
}

pub(crate) fn set_tcp_no_delay(fd: i32, enabled: bool) -> io::Result<()> {
    let value = i32::from(enabled);
    // SAFETY: `value` is valid for reads of its size for the duration of the call.
    check(unsafe {
        abi::setsockopt(
            fd,
            abi::IPPROTO_TCP,
            abi::TCP_NODELAY,
            (&value as *const i32).cast(),
            mem::size_of::<i32>() as abi::socklen_t,
        )
    })
    .map(drop)
}

pub(crate) fn close(fd: i32) -> io::Result<()> {
    // SAFETY: The caller owns `fd` and does not use it again.
    check(unsafe { abi::close(fd) }).map(drop)
}

/// Threads that close sockets for `close_in_background`.
const CLOSERS: usize = 4;

static CLOSER: std::sync::OnceLock<std::sync::mpsc::Sender<i32>> = std::sync::OnceLock::new();

/// Start the closing threads, one after another from the calling thread.
///
/// Hermit's page tables are not synchronized, so creating threads on several CPUs at once can lose a stack mapping and fault. The threads are therefore created once, before Native's workers run, rather than for each close.
pub(crate) fn start_closers() -> io::Result<()> {
    if CLOSER.get().is_some() {
        return Ok(());
    }
    let (sender, receiver) = std::sync::mpsc::channel::<i32>();
    let receiver = std::sync::Arc::new(std::sync::Mutex::new(receiver));
    for index in 0..CLOSERS {
        let receiver = receiver.clone();
        std::thread::Builder::new()
            .name(format!("hermit-close-{index}"))
            .spawn(move || {
                loop {
                    let fd = receiver.lock().unwrap().recv();
                    match fd {
                        Ok(fd) => drop(close(fd)),
                        Err(_) => return,
                    }
                }
            })?;
    }
    let _ = CLOSER.set(sender);
    Ok(())
}

/// Close a socket on one of the closing threads.
///
/// Hermit releases the descriptor at once, but then blocks until a TCP connection has finished closing, which needs the peer to close too; POSIX `close` returns and lets the connection finish in the background. A peer in the same image that closes after this socket would otherwise deadlock. A connection whose peer never closes holds its closing thread until it does.
pub(crate) fn close_in_background(fd: i32) {
    match CLOSER.get() {
        Some(closer) if closer.send(fd).is_ok() => {}
        _ => drop(close(fd)),
    }
}

/// Wait for readiness, with a timeout in milliseconds, or indefinitely if negative.
pub(crate) fn poll(fds: &mut [pollfd], timeout: i32) -> io::Result<usize> {
    // SAFETY: The slice is valid for reads and writes of its length for the duration of the call.
    check(unsafe { abi::poll(fds.as_mut_ptr(), fds.len(), timeout) }).map(|count| count as usize)
}

pub(crate) fn eventfd() -> io::Result<i32> {
    // SAFETY: Plain integer arguments.
    check(unsafe { abi::eventfd(0, abi::EFD_NONBLOCK) })
}

/// Add one to an eventfd counter, making it readable.
pub(crate) fn eventfd_signal(fd: i32) {
    let value = 1u64;
    // SAFETY: `value` is valid for reads of eight bytes for the duration of the call.
    // A full counter is still readable, so a failed signal loses no wakeup.
    unsafe { abi::write(fd, (&value as *const u64).cast(), mem::size_of::<u64>()) };
}

/// Reset an eventfd counter.
pub(crate) fn eventfd_drain(fd: i32) {
    let mut value = 0u64;
    // SAFETY: `value` is valid for writes of eight bytes for the duration of the call.
    // An empty counter returns `EAGAIN`, which leaves nothing to drain.
    unsafe { abi::read(fd, (&mut value as *mut u64).cast(), mem::size_of::<u64>()) };
}

pub(crate) const AF_INET: i32 = abi::AF_INET;
pub(crate) const AF_INET6: i32 = abi::AF_INET6;
pub(crate) const SOCK_STREAM: i32 = abi::SOCK_STREAM;
pub(crate) const SOCK_DGRAM: i32 = abi::SOCK_DGRAM;
pub(crate) const IPPROTO_TCP: i32 = abi::IPPROTO_TCP;
pub(crate) const IPPROTO_UDP: i32 = abi::IPPROTO_UDP;
