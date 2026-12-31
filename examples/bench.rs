// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! Echo and HTTP benchmark servers, written once against the scheduler capabilities, for comparing guests:
//!
//! - Our kernel: `NativeScheduler<KernelSelector>`, booted directly. The Hermit proof of concept ran here as `NativeScheduler<HermitSelector>`; see `context/hermit.md`.
//! - Linux: `NativeScheduler<IoUringSelector>`, as `/init` of a minimal initramfs, where as process 1 it mounts `/dev`, loads the virtio network driver and configures the interface itself, or as a program; or, given `--tokio`, `TokioScheduler` over a multi-threaded Tokio runtime of a worker a CPU, so that the same server measures Tokio too.
//!
//! Arguments: `[--tokio] echo|http|both PORT [ADDRESS/PREFIX]`; `both` serves echo on PORT and HTTP on the next. The address is used only by the Linux init; our kernel takes its address from the kernel parameter `ip=`.
//!
//! `echo` returns every byte it reads, for the `base-scheduler-benchmark-echo` client. `http` answers every HTTP/1.1 request on a kept-alive connection with a fixed "Hello, world!" response, which allocates nothing, but `GET /work?allocations=N`, which does what a handler that allocates does (see `work`) and answers with JSON, or, for 0, as any other request, or, beyond `MOST_ALLOCATIONS`, with 400; `GET /cpu`, which it answers with how long the CPUs have been idle, as JSON: `{"cpus": N, "now_ns": T, "idle_ns": I, "steal_ns": S}`, the idle time all told, the time now, by a monotonic clock, and, on Linux, the time the hypervisor took, so that a client that asks before and after a measurement knows how busy the CPUs were through it, on either kernel; and, on our kernel built with the `profiler` feature, `GET /profile/start?rate=N`, which begins sampling each CPU N times a second of the cycles it runs, and `GET /profile/stop`, which ends it and answers with what it found, as text: `rate`, `nanoseconds`, a `cpu INDEX SAMPLES DROPPED STRAY` line for each CPU, and then a `0xADDRESS[,0xCALLER...] COUNT` line for each stack sampled, the interrupted instruction and its callers' return addresses, as far as frame pointers give them, the most sampled first, for `bench/profile.py` to name with the program's ELF. On Linux, the same two requests run `perf`, as root, sampling every CPU, kernel and program alike, and the stop answers with `perf report`'s flat profile instead, already named, or 409 where perf is missing or not running. Without either profiler, they answer 404.

// The shared code serves the Linux guest and ours; on the host, this example builds to a message.
#![cfg_attr(
    not(any(target_os = "linux", target_os = "hermit")),
    allow(dead_code, unused_imports)
)]

use base_scheduler::{
    Cancellation, SocketAccept, SocketBind, SocketClose, SocketDomain, SocketListen, SocketOpen,
    SocketSetOption, SocketStreamReader, SocketStreamReading, SocketStreamWriter,
    SocketStreamWriting, SocketType, Spawn, TcpNoDelay,
};
use std::{
    fmt::Write,
    future::{Future, poll_fn},
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};

const BUFFER_SIZE: usize = 64 * 1024;
const RESPONSE: &[u8] =
    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 13\r\n\r\nHello, world!";

#[derive(Clone, Copy, Debug)]
enum Mode {
    Echo,
    Http,
}

struct Arguments {
    /// What to serve, and on which port: one mode, or, for `both`, echo and then HTTP on the next port.
    servers: Vec<(Mode, u16)>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    address: Option<String>,
    /// On Linux, Tokio's runtime in place of Native's, from `--tokio` before the mode.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    tokio: bool,
}

/// Parse the mode and the arguments that follow it, wherever the boot loader places the mode among the program's arguments, and `--tokio` before it.
fn arguments() -> io::Result<Arguments> {
    let arguments: Vec<String> = std::env::args().collect();
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidInput, message.to_owned());
    let start = arguments
        .iter()
        .position(|argument| matches!(argument.as_str(), "echo" | "http" | "both"))
        .ok_or_else(|| invalid("usage: echo|http|both PORT [ADDRESS/PREFIX]"))?;
    let port: u16 = arguments
        .get(start + 1)
        .and_then(|port| port.parse().ok())
        .ok_or_else(|| invalid("expected a port"))?;
    let servers = match arguments[start].as_str() {
        "echo" => vec![(Mode::Echo, port)],
        "http" => vec![(Mode::Http, port)],
        _ => vec![
            (Mode::Echo, port),
            (
                Mode::Http,
                port.checked_add(1)
                    .ok_or_else(|| invalid("expected a port below 65535"))?,
            ),
        ],
    };
    Ok(Arguments {
        servers,
        address: arguments.get(start + 2).cloned(),
        tokio: arguments[..start]
            .iter()
            .any(|argument| argument == "--tokio"),
    })
}

async fn echo<S>(scheduler: &S, socket: &S::Socket) -> io::Result<()>
where
    S: SocketStreamReading + SocketStreamWriting,
    S::Socket: 'static,
{
    let never = Cancellation::never();
    let mut reader = scheduler.socket_stream_reader(socket)?;
    let mut writer = scheduler.socket_stream_writer(socket)?;
    let mut buffer = vec![0; BUFFER_SIZE];
    loop {
        let count = reader.read_into(&mut buffer, &never).await?;
        if count == 0 {
            return Ok(());
        }
        let mut sent = 0;
        while sent < count {
            sent += writer.write(&buffer[sent..count], &never).await?;
        }
    }
}

/// A connection's HTTP future, an `async` block: an `async fn` copies its arguments into locals of its own, and would keep `scheduler` twice, since it is used after awaiting.
#[allow(
    clippy::manual_async_fn,
    reason = "an `async fn` would keep `scheduler` twice in every connection's future"
)]
fn http<'a, S>(scheduler: &'a S, socket: &'a S::Socket) -> impl Future<Output = io::Result<()>> + 'a
where
    S: SocketStreamReading + SocketStreamWriting + Spawn,
    S::Socket: 'static,
{
    async move {
        let never = Cancellation::never();
        let mut reader = scheduler.socket_stream_reader(socket)?;
        let mut writer = scheduler.socket_stream_writer(socket)?;
        let mut input = vec![0; BUFFER_SIZE];
        let mut filled = 0;
        let mut output = Vec::new();
        'connection: loop {
            if filled == input.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "request headers too large",
                ));
            }
            let count = reader.read_into(&mut input[filled..], &never).await?;
            if count == 0 {
                return Ok(());
            }
            filled += count;
            // Answer each complete request; requests without bodies end with an empty line.
            let mut consumed = 0;
            while let Some(end) = input[consumed..filled]
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
            {
                let request = &input[consumed..consumed + end];
                if request.starts_with(b"GET /cpu ") || request.starts_with(b"GET /profile/") {
                    answer(request, &mut output);
                } else if is_work(request) && allocations(request) != 0 {
                    input.copy_within(consumed..filled, 0);
                    filled -= consumed;
                    break 'connection;
                } else {
                    output.extend_from_slice(RESPONSE);
                }
                consumed += end + 4;
            }
            input.copy_within(consumed..filled, 0);
            filled -= consumed;
            let mut sent = 0;
            while sent < output.len() {
                sent += writer.write(&output[sent..], &never).await?;
            }
            output.clear();
        }
        // The rest of the connection, from its first `/work` request, in a future of its own, so that a connection that never asks for work holds none of its state. It borrows what it needs: moving it there would give this future flags for what it moved.
        working(
            scheduler,
            &mut reader,
            &mut writer,
            &mut input,
            filled,
            &mut output,
        )
        .await
    }
}

/// The most fields a `/work` request may ask for: far more than the benchmark's 16 and 64, and so few that the largest request, its fields up to 16 KiB each, holds 16 MiB at most until its log frees it.
const MOST_ALLOCATIONS: usize = 1024;

/// The start of a `/work` request's line.
const WORK: &[u8] = b"GET /work?";

/// Whether `request` begins as a `/work` request does. Every request the benchmark sends begins `GET /`, so the byte after it is tested first, and a request for `/` costs one comparison.
#[inline]
fn is_work(request: &[u8]) -> bool {
    request.get(5) == Some(&WORK[5]) && request.starts_with(WORK)
}

/// How many fields a `/work` request, `request`, asks for: its `allocations`; 0 if it names none, and the most a `usize` holds for a number larger. Out of line, out of the connection's poll, which calls it only for a request that begins as `/work`'s do.
#[inline(never)]
fn allocations(request: &[u8]) -> usize {
    request
        .strip_prefix(b"GET /work?allocations=")
        .and_then(|rest| rest.split(|&byte| byte == b' ').next())
        .and_then(
            |count| match std::str::from_utf8(count).ok()?.parse::<usize>() {
                Ok(count) => Some(count),
                Err(error) if *error.kind() == std::num::IntErrorKind::PosOverflow => {
                    Some(usize::MAX)
                }
                Err(_) => None,
            },
        )
        .unwrap_or(0)
}

/// Answer a `/work` request for more than `MOST_ALLOCATIONS` fields, into `output`, with 400.
#[cold]
#[inline(never)]
fn too_many(output: &mut Vec<u8>) {
    let body = format!("at most {MOST_ALLOCATIONS} allocations a request\n");
    output.extend_from_slice(
        format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
}

/// Answer `request`, any but a `/work` request that allocates, into `output`: out of the connection's poll, which answers the requests other than `/cpu` and `/profile/` itself.
#[inline(never)]
fn answer(request: &[u8], output: &mut Vec<u8>) {
    if request.starts_with(b"GET /cpu ") {
        let body = cpu_times();
        output.extend_from_slice(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
    } else if request.starts_with(b"GET /profile/") {
        let (status, body) = profile(request);
        output.extend_from_slice(
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
    } else {
        output.extend_from_slice(RESPONSE);
    }
}

/// The rest of a connection that asked for work, from the first such request, at the start of `input`'s `filled` bytes, with `output` holding the answers not yet sent to the requests before it: boxed, out of the connection's own future, whose poll calls `Working`'s rather than holding its code.
#[inline(never)]
fn working<'a, S, R, W>(
    scheduler: &'a S,
    reader: &'a mut R,
    writer: &'a mut W,
    input: &'a mut [u8],
    filled: usize,
    output: &'a mut Vec<u8>,
) -> Working<impl Future<Output = io::Result<()>> + 'a>
where
    S: Spawn,
    R: SocketStreamReader,
    W: SocketStreamWriter,
{
    Working(Box::pin(serve_working(
        scheduler, reader, writer, input, filled, output,
    )))
}

/// A connection's future from its first `/work` request (`working`).
struct Working<F>(Pin<Box<F>>);

impl<F: Future> Future for Working<F> {
    type Output = F::Output;

    #[inline(never)]
    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<F::Output> {
        self.0.as_mut().poll(context)
    }
}

async fn serve_working<S, R, W>(
    scheduler: &S,
    reader: &mut R,
    writer: &mut W,
    input: &mut [u8],
    mut filled: usize,
    output: &mut Vec<u8>,
) -> io::Result<()>
where
    S: Spawn,
    R: SocketStreamReader,
    W: SocketStreamWriter,
{
    let never = Cancellation::never();
    // The connection's log and its task, begun here, and the state of its field sizes.
    let shared = Arc::new(Mutex::new(Log::default()));
    let task = scheduler
        .spawn(keep_log(shared.clone()))
        .map_err(io::Error::other)?;
    let log = LogTask {
        shared,
        _task: task,
    };
    let mut sizes = SIZES_SEED;
    loop {
        let mut consumed = 0;
        while let Some(end) = input[consumed..filled]
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
        {
            let request = &input[consumed..consumed + end];
            match allocations(request) {
                0 => answer(request, output),
                allocations @ 1..=MOST_ALLOCATIONS => {
                    work(request, allocations, &mut sizes, &log.shared, output)
                }
                _ => too_many(output),
            }
            consumed += end + 4;
        }
        input.copy_within(consumed..filled, 0);
        filled -= consumed;
        let mut sent = 0;
        while sent < output.len() {
            sent += writer.write(&output[sent..], &never).await?;
        }
        output.clear();
        if filled == input.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request headers too large",
            ));
        }
        let count = reader.read_into(&mut input[filled..], &never).await?;
        if count == 0 {
            return Ok(());
        }
        filled += count;
    }
}

/// The state from which each connection draws its `/work` fields' sizes, the same for every connection, so that every run makes the same sizes.
const SIZES_SEED: u64 = 0x9e37_79b9_7f4a_7c15;

/// The size of the next field a `/work` request decodes, drawn from `state`, a xorshift generator: mostly small blocks, as a handler's strings and buffers are, half of them 16 to 64 bytes, five in sixteen up to 512, five in thirty-two up to 4 KiB, and one in thirty-two up to 16 KiB, each uniform within its range, about 800 bytes on average.
fn field_size(state: &mut u64) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    let (low, high) = match *state % 64 {
        0..32 => (16, 64),
        32..52 => (64, 512),
        52..62 => (512, 4096),
        _ => (4096, 16384),
    };
    low + (*state >> 8) as usize % (high - low + 1)
}

/// A request as a handler owns it: its method and target, and its headers, each name lowercased.
struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

impl Request {
    /// Parse `head`, a request's line and headers, without the empty line that ends them, into owned strings.
    fn parse(head: &[u8]) -> Self {
        let text = String::from_utf8_lossy(head);
        let mut lines = text.split("\r\n");
        let mut words = lines.next().unwrap_or("").split(' ');
        let method = words.next().unwrap_or("").to_owned();
        let target = words.next().unwrap_or("").to_owned();
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        Self {
            method,
            target,
            headers,
        }
    }
}

/// What a connection hands its log: each request it answered, and the fields decoded from it, which the log's task frees, on whichever worker runs it, as a handler's access log or a request's follow-up work would.
#[derive(Default)]
struct Log {
    entries: Vec<(Request, Vec<Vec<u8>>)>,
    waker: Option<Waker>,
    closed: bool,
}

/// A connection's log and the task that keeps it, closed and so ended when the connection ends.
struct LogTask<T> {
    shared: Arc<Mutex<Log>>,
    _task: T,
}

impl<T> Drop for LogTask<T> {
    fn drop(&mut self) {
        let waker = {
            let mut log = self
                .shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            log.closed = true;
            log.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// Keep `log`: take what the connection hands it, count it, and free it, until the connection closes it.
async fn keep_log(log: Arc<Mutex<Log>>) {
    let mut bytes = 0usize;
    poll_fn(|context| {
        loop {
            let entries = {
                let mut log = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if log.entries.is_empty() {
                    if log.closed {
                        return Poll::Ready(());
                    }
                    if !log
                        .waker
                        .as_ref()
                        .is_some_and(|waker| waker.will_wake(context.waker()))
                    {
                        log.waker = Some(context.waker().clone());
                    }
                    return Poll::Pending;
                }
                std::mem::take(&mut log.entries)
            };
            for (request, fields) in &entries {
                bytes += request.target.len() + fields.iter().map(Vec::len).sum::<usize>();
            }
            drop(entries);
        }
    })
    .await;
    std::hint::black_box(bytes);
}

/// Answer `GET /work?allocations=N`, `head`, as a handler that allocates does, into `output`: parse the request into owned strings; decode `allocations` fields from it, each a buffer of its own, of the sizes `field_size` draws from `sizes`, filled with the request's bytes; sum them; write a JSON body that grows as it is written, naming each field's size, and a response head by `format!`; and hand the request and its fields to `log`, whose task frees them. Beyond the fields, the parse, the body's growth, the list of fields and the log's own growth make a few more allocations, the same for every request.
fn work(head: &[u8], allocations: usize, sizes: &mut u64, log: &Mutex<Log>, output: &mut Vec<u8>) {
    let request = Request::parse(head);
    let mut fields = Vec::with_capacity(allocations);
    for _ in 0..allocations {
        let size = field_size(sizes);
        let mut field = Vec::with_capacity(size);
        while field.len() < size {
            let take = head.len().min(size - field.len());
            field.extend_from_slice(&head[..take]);
        }
        fields.push(field);
    }
    let checksum = fields.iter().fold(0u64, |sum, field| {
        field[..field.len().min(64)].iter().fold(sum, |sum, &byte| {
            (sum ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
    });
    let mut body = String::new();
    let _ = write!(
        body,
        "{{\"method\": \"{}\", \"target\": \"{}\", \"headers\": {}, \"checksum\": {checksum}, \"fields\": [",
        request.method,
        request.target,
        request.headers.len()
    );
    for (index, field) in fields.iter().enumerate() {
        let _ = write!(
            body,
            "{}{}",
            if index == 0 { "" } else { ", " },
            field.len()
        );
    }
    body.push_str("]}");
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    output.extend_from_slice(head.as_bytes());
    output.extend_from_slice(body.as_bytes());
    let waker = {
        let mut log = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        log.entries.push((request, fields));
        log.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// Serve each of `servers`, each but the last in a task of its own, whose handle is kept while the last serves.
async fn serve_all<S>(scheduler: Arc<S>, servers: Vec<(Mode, u16)>) -> io::Result<()>
where
    S: SocketOpen
        + SocketBind
        + SocketListen
        + SocketAccept
        + SocketClose
        + SocketSetOption<TcpNoDelay>
        + SocketStreamReading
        + SocketStreamWriting
        + Spawn
        + Send
        + Sync
        + 'static,
    S::Socket: Send + Sync + 'static,
{
    let Some((&(mode, port), others)) = servers.split_last() else {
        return Ok(());
    };
    let mut tasks = Vec::new();
    for &(mode, port) in others {
        let task_scheduler = scheduler.clone();
        tasks.push(
            scheduler
                .spawn(async move {
                    // A benchmark that serves less than it was asked to fails at once, rather than measure half.
                    if let Err(error) = serve(task_scheduler, mode, port).await {
                        eprintln!("bench: serving {mode:?} on port {port} failed: {error}");
                        std::process::exit(1);
                    }
                })
                .map_err(io::Error::other)?,
        );
    }
    let result = serve(scheduler, mode, port).await;
    drop(tasks);
    result
}

/// Begin or end a profile, as `request`, a `GET /profile/start?rate=N` or `GET /profile/stop`, asks: the status, and the body.
#[cfg(all(target_os = "hermit", feature = "profiler"))]
fn profile(request: &[u8]) -> (&'static str, String) {
    use base_kernel_system::profile;
    let line = std::str::from_utf8(request)
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("");
    let path = line.split(' ').nth(1).unwrap_or("");
    let failed = |error: &str| ("409 Conflict", format!("{error}\n"));
    if let Some(query) = path.strip_prefix("/profile/start") {
        let rate = query
            .strip_prefix("?rate=")
            .and_then(|rate| rate.parse().ok())
            .unwrap_or(1000);
        return match profile::start(rate) {
            Ok(()) => ("200 OK", format!("started at {rate} samples a second\n")),
            Err(error) => failed(error),
        };
    }
    if path != "/profile/stop" {
        return ("404 Not Found", String::from("no such profile request\n"));
    }
    let report = match profile::stop() {
        Ok(report) => report,
        Err(error) => return failed(error),
    };
    let mut body = format!("rate {}\nnanoseconds {}\n", report.rate, report.nanoseconds);
    for (index, ((samples, dropped), stray)) in report
        .samples
        .iter()
        .zip(&report.dropped)
        .zip(&report.stray)
        .enumerate()
    {
        let _ = writeln!(body, "cpu {index} {samples} {dropped} {stray}");
    }
    let mut stacks: Vec<_> = report.stacks.into_iter().collect();
    stacks.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for (stack, count) in stacks {
        let addresses: Vec<String> = stack
            .iter()
            .map(|address| format!("{address:#x}"))
            .collect();
        let _ = writeln!(body, "{} {count}", addresses.join(","));
    }
    // With `heap-statistics`, the heap's caches' counts, which `bench/profile.py` shows as they are.
    body.push_str(report.heap.as_deref().unwrap_or_default());
    ("200 OK", body)
}

/// On Linux, Linux's own profiler, run as root: `GET /profile/start?rate=N` begins `perf record`, sampling every CPU, kernel and user, N times a second, and `GET /profile/stop` ends it and answers with `perf report`'s flat profile, each function's share of the samples, already named, kernel and program alike; 409 where perf is missing or not running.
#[cfg(target_os = "linux")]
fn profile(request: &[u8]) -> (&'static str, String) {
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;
    static RECORDING: Mutex<Option<Child>> = Mutex::new(None);
    const DATA: &str = "/tmp/bench-perf.data";
    let line = std::str::from_utf8(request)
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("");
    let path = line.split(' ').nth(1).unwrap_or("");
    let failed = |error: String| ("409 Conflict", format!("{error}\n"));
    let mut recording = RECORDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(query) = path.strip_prefix("/profile/start") {
        let rate: u32 = query
            .strip_prefix("?rate=")
            .and_then(|rate| rate.parse().ok())
            .unwrap_or(1000);
        if recording.is_some() {
            return failed(String::from("a profile is already running"));
        }
        let started = Command::new("perf")
            .args(["record", "--all-cpus", "--freq"])
            .arg(rate.to_string())
            .args(["--quiet", "--output", DATA])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        return match started {
            Ok(mut child) => {
                // perf opens its events after it starts: a moment, so that the measurement's first samples are taken; and one that has already ended, finding no counter to sample, say, has not started.
                std::thread::sleep(std::time::Duration::from_millis(500));
                if let Ok(Some(status)) = child.try_wait() {
                    return failed(format!("perf ended at once: {status}"));
                }
                *recording = Some(child);
                ("200 OK", format!("started at {rate} samples a second\n"))
            }
            Err(error) => failed(format!("perf could not start: {error}")),
        };
    }
    if path != "/profile/stop" {
        return ("404 Not Found", String::from("no such profile request\n"));
    }
    let Some(mut child) = recording.take() else {
        return failed(String::from("no profile is running"));
    };
    // SIGINT, on which perf writes what it recorded and exits, by a handler of its own, which it installs even where this program was started with SIGINT ignored, as a background job of a script is.
    // SAFETY: `kill` with a child's process ID, which `wait` has not yet reaped.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
    if let Err(error) = child.wait() {
        return failed(format!("perf did not end: {error}"));
    }
    let report = Command::new("perf")
        .args([
            "report",
            "--input",
            DATA,
            "--stdio",
            "--no-children",
            "--sort",
            "dso,sym",
            "--percent-limit",
            "0.05",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match report {
        // Without the columns' rules and padding, which run to the widest symbol's width.
        Ok(output) if output.status.success() => (
            "200 OK",
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter(|line| !line.starts_with("# ."))
                .map(|line| format!("{}\n", line.trim_end()))
                .collect(),
        ),
        Ok(output) => failed(format!("perf report failed: {}", output.status)),
        Err(error) => failed(format!("perf report could not start: {error}")),
    }
}

/// Without the profiler, there is none to begin or end.
#[cfg(not(any(target_os = "linux", all(target_os = "hermit", feature = "profiler"))))]
fn profile(_request: &[u8]) -> (&'static str, String) {
    (
        "404 Not Found",
        String::from("this server has no profiler\n"),
    )
}

/// The CPUs, the time now by a monotonic clock, how long they have been idle all told, and how long the hypervisor took from them, in nanoseconds, as JSON.
fn cpu_times() -> String {
    let (cpus, now, idle, steal) = idle_times();
    format!("{{\"cpus\": {cpus}, \"now_ns\": {now}, \"idle_ns\": {idle}, \"steal_ns\": {steal}}}")
}

/// On our kernel, the time the CPUs' idle loops have waited for work, polling or halted, which cannot see what the hypervisor takes.
#[cfg(target_os = "hermit")]
fn idle_times() -> (usize, u64, u64, u64) {
    (
        base_kernel_system::cpu::count(),
        base_kernel_system::time::monotonic_nanoseconds(),
        base_kernel_system::cpu::idle_nanoseconds(),
        0,
    )
}

/// On Linux, the idle and I/O-waiting time, and the stolen, of `/proc/stat`'s CPUs, in its clock ticks.
#[cfg(target_os = "linux")]
fn idle_times() -> (usize, u64, u64, u64) {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid timespec to write.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    let now = now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64;
    // SAFETY: No memory is passed.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let field = |line: &str, index: usize| {
        line.split_whitespace()
            .nth(index)
            .and_then(|field| field.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let cpus = stat
        .lines()
        .filter(|line| {
            line.starts_with("cpu") && line.as_bytes().get(3).is_some_and(u8::is_ascii_digit)
        })
        .count();
    let all = stat.lines().find(|line| line.starts_with("cpu "));
    let idle = all.map_or(0, |line| field(line, 4) + field(line, 5));
    let steal = all.map_or(0, |line| field(line, 8));
    let nanoseconds = 1_000_000_000 / ticks;
    (cpus, now, idle * nanoseconds, steal * nanoseconds)
}

#[cfg(not(any(target_os = "linux", target_os = "hermit")))]
fn idle_times() -> (usize, u64, u64, u64) {
    (0, 0, 0, 0)
}

async fn serve<S>(scheduler: Arc<S>, mode: Mode, port: u16) -> io::Result<()>
where
    S: SocketOpen
        + SocketBind
        + SocketListen
        + SocketAccept
        + SocketClose
        + SocketSetOption<TcpNoDelay>
        + SocketStreamReading
        + SocketStreamWriting
        + Spawn
        + Send
        + Sync
        + 'static,
    S::Socket: Send + Sync + 'static,
{
    let never = Cancellation::never();
    let listener = scheduler
        .socket_open(SocketDomain::Ipv4, SocketType::Stream, None, &never)
        .await?;
    scheduler
        .socket_bind(&listener, ([0, 0, 0, 0], port).into(), &never)
        .await?;
    // Room for every connection a measurement opens at once, up to 1024 of them, waiting to be accepted, so that none need wait for its SYN to be sent again. Our kernel also holds at most `HALF_OPEN_LIMIT`, 1024, being established at once, whatever the backlog.
    scheduler.socket_listen(&listener, 1024, &never).await?;
    println!("bench: serving {mode:?} on port {port}");

    // Dropping a task handle destroys its task, so connections are retained until they finish.
    let mut connections: Vec<Pin<Box<dyn Future<Output = _> + Send>>> = Vec::new();
    loop {
        let (socket, _) = scheduler.socket_accept(&listener, &never).await?;
        scheduler
            .socket_set_option(&socket, TcpNoDelay, true, &never)
            .await?;
        let task_scheduler = scheduler.clone();
        let task = scheduler
            .spawn(async move {
                let scheduler = &*task_scheduler;
                // Peers may reset their connections when a measurement ends.
                let _ = match mode {
                    Mode::Echo => echo(scheduler, &socket).await,
                    Mode::Http => http(scheduler, &socket).await,
                };
                scheduler.socket_close(socket).await.ok();
            })
            .map_err(io::Error::other)?;
        let mut context = Context::from_waker(Waker::noop());
        connections.retain_mut(|task| task.as_mut().poll(&mut context).is_pending());
        connections.push(Box::pin(task));
    }
}

#[cfg(target_os = "linux")]
fn main() -> io::Result<()> {
    use base_scheduler_iouring::{IoUringOptions, IoUringSelector};
    use base_scheduler_native::{NativeExecutorOptions, NativeScheduler};

    let arguments = arguments()?;
    if std::process::id() == 1 {
        let address = arguments.address.as_deref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the Linux init needs an address",
            )
        })?;
        linux_init::setup(address)?;
    }
    let workers = std::thread::available_parallelism().map_or(1, usize::from);
    if arguments.tokio {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .enable_all()
            .build()?;
        let scheduler = Arc::new(base_scheduler_tokio::TokioScheduler::new(
            runtime.handle().clone(),
        ));
        println!("bench: {workers} workers over Tokio");
        return runtime.block_on(serve_all(scheduler, arguments.servers));
    }
    let (selector, drivers) = IoUringSelector::with_workers(
        IoUringOptions {
            request_count_limit: 1024,
            ..Default::default()
        },
        workers,
    )?;
    let scheduler = Arc::new(NativeScheduler::with_drivers(
        selector,
        drivers,
        NativeExecutorOptions {
            worker_count: workers,
            ..Default::default()
        },
    )?);
    println!("bench: {workers} workers over io_uring");
    scheduler.block_on(serve_all(scheduler.clone(), arguments.servers))
}

#[cfg(target_os = "hermit")]
fn main() -> io::Result<()> {
    let arguments = arguments()?;
    let workers = std::thread::available_parallelism().map_or(1, usize::from);
    let scheduler = Arc::new(base_kernel::scheduler(
        base_kernel::NativeExecutorOptions {
            worker_count: workers,
            ..Default::default()
        },
    )?);
    println!("bench: {workers} workers over base-kernel");
    scheduler.block_on(serve_all(scheduler.clone(), arguments.servers))
}

#[cfg(not(any(target_os = "linux", target_os = "hermit")))]
fn main() {
    eprintln!("Build this example for Linux or for our kernel (x86_64-unknown-hermit).");
}

/// The work of an init system that the benchmark guest needs: device nodes, the virtio network driver and an address.
#[cfg(target_os = "linux")]
mod linux_init {
    use std::{ffi::CString, fs::File, io, mem, net::Ipv4Addr, os::fd::AsRawFd, time::Duration};

    /// Modules loaded in order from the initramfs: `virtio_net` needs `net_failover`, which needs `failover`.
    const MODULES: [&str; 3] = ["failover", "net_failover", "virtio_net"];
    const MODULE_INIT_COMPRESSED_FILE: libc::c_int = 4;

    fn check(result: libc::c_int) -> io::Result<()> {
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn mount(source: &str, target: &str, kind: &str) -> io::Result<()> {
        let source = CString::new(source)?;
        let target = CString::new(target)?;
        let kind = CString::new(kind)?;
        // SAFETY: The strings outlive the call; no mount data is passed.
        check(unsafe {
            libc::mount(
                source.as_ptr(),
                target.as_ptr(),
                kind.as_ptr(),
                0,
                std::ptr::null(),
            )
        })
    }

    fn load(module: &str) -> io::Result<()> {
        let file = File::open(format!("/modules/{module}.ko.zst"))?;
        // SAFETY: The descriptor and the empty parameter string outlive the call.
        let result = unsafe {
            libc::syscall(
                libc::SYS_finit_module,
                file.as_raw_fd(),
                c"".as_ptr(),
                MODULE_INIT_COMPRESSED_FILE,
            )
        };
        match result {
            0 => Ok(()),
            _ if io::Error::last_os_error().raw_os_error() == Some(libc::EEXIST) => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn request(name: &str) -> libc::ifreq {
        // SAFETY: An all-zero `ifreq` is a valid value.
        let mut request: libc::ifreq = unsafe { mem::zeroed() };
        for (target, byte) in request.ifr_name.iter_mut().zip(name.bytes()) {
            *target = byte as libc::c_char;
        }
        request
    }

    fn address(address: Ipv4Addr) -> libc::sockaddr {
        let address = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: 0,
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes(address.octets()),
            },
            sin_zero: [0; 8],
        };
        // SAFETY: `sockaddr_in` and `sockaddr` have the same size, and the family identifies the layout.
        unsafe { mem::transmute(address) }
    }

    /// Assign an IPv4 address and prefix to an interface and bring it up.
    fn configure(name: &str, ip: Ipv4Addr, prefix: u32) -> io::Result<()> {
        // SAFETY: Plain integer arguments.
        let socket = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
        check(socket)?;
        let netmask = Ipv4Addr::from(u32::MAX.checked_shl(32 - prefix).unwrap_or(0));
        let result = (|| {
            let mut ifreq = request(name);
            ifreq.ifr_ifru.ifru_addr = address(ip);
            // SAFETY: `ifreq` outlives each call and matches each request's layout.
            check(unsafe { libc::ioctl(socket, libc::SIOCSIFADDR, &ifreq) })?;
            ifreq.ifr_ifru.ifru_netmask = address(netmask);
            check(unsafe { libc::ioctl(socket, libc::SIOCSIFNETMASK, &ifreq) })?;
            check(unsafe { libc::ioctl(socket, libc::SIOCGIFFLAGS, &mut ifreq) })?;
            // SAFETY: `SIOCGIFFLAGS` initialized the flags.
            unsafe {
                ifreq.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
            }
            check(unsafe { libc::ioctl(socket, libc::SIOCSIFFLAGS, &ifreq) })
        })();
        // SAFETY: The socket is owned here and not used again.
        unsafe { libc::close(socket) };
        result
    }

    pub fn setup(address: &str) -> io::Result<()> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "expected ADDRESS/PREFIX");
        let (ip, prefix) = address.split_once('/').ok_or_else(invalid)?;
        let ip: Ipv4Addr = ip.parse().map_err(|_| invalid())?;
        let prefix: u32 = prefix.parse().map_err(|_| invalid())?;

        mount("devtmpfs", "/dev", "devtmpfs")?;
        mount("proc", "/proc", "proc")?;
        for module in MODULES {
            load(module)?;
        }
        configure("lo", Ipv4Addr::LOCALHOST, 8)?;
        // The driver registers the interface as it probes the device; allow it a moment.
        let mut attempts = 0;
        loop {
            match configure("eth0", ip, prefix) {
                Ok(()) => break,
                Err(error) if attempts < 50 => {
                    attempts += 1;
                    let _ = error;
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(error) => return Err(error),
            }
        }
        println!("bench: eth0 is {ip}/{prefix}");
        Ok(())
    }
}
