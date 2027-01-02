#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::cast_lossless,
    clippy::needless_range_loop,
    clippy::redundant_closure_for_method_calls,
    clippy::unnecessary_literal_bound,
    clippy::doc_markdown,
    clippy::manual_midpoint,
    clippy::redundant_closure
)]
//! TCP/UDP network IQ source module.
//!
//! Ports SDR++ `NetworkSourceModule`. Receives IQ samples over
//! TCP (client) or UDP connections with configurable sample format.
//!
//! Also hosts an `rtl_tcp`-protocol client (see [`rtl_tcp`]) that
//! connects to any `rtl_tcp`-compatible server (GQRX, SDR++,
//! [`sdr-server-rtltcp`]) and streams 8-bit I/Q with tuning command
//! support.

pub mod rtl_tcp;

pub use rtl_tcp::{
    ConnectionState, DEFAULT_CONNECT_TIMEOUT, DEFAULT_DATA_READ_TIMEOUT,
    DEFAULT_MAX_CONSECUTIVE_TIMEOUTS, RtlTcpConfig, RtlTcpSource, TunerInfo,
};

use sdr_pipeline::source_manager::{ReadOutcome, Source};
use sdr_types::{Complex, Protocol, SampleFormat, SourceError};
use std::io::Read;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

/// Bound on `TcpStream::connect` so a blackholed host cannot park the DSP
/// thread in `start()` (#744).
pub const DEFAULT_NETWORK_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default for standalone reads through `NetworkSource::read_samples_impl`.
/// The pipeline supplies its own per-read budget.
pub const DEFAULT_NETWORK_READ_TIMEOUT: Duration = Duration::from_secs(1);

/// Receive buffer for UDP datagrams. `recvfrom` silently truncates a
/// datagram larger than the buffer (no `MSG_TRUNC` check in std), so the
/// buffer is sized for the largest sender we expect rather than for the
/// caller's output slice; matches SDR++'s 4 MB (#744).
pub const UDP_RECV_BUFFER_BYTES: usize = 4 * 1024 * 1024;

/// TCP read chunk size per `read_samples` call.
const TCP_RECV_CHUNK_BYTES: usize = 64 * 1024;

/// Network IQ source for the pipeline.
///
/// Receives complex IQ samples over TCP or UDP with format conversion.
/// Carries incomplete sample bytes across calls to prevent stream misalignment.
pub struct NetworkSource {
    hostname: String,
    port: u16,
    protocol: Protocol,
    sample_format: SampleFormat,
    sample_rate: f64,
    frequency: f64,
    connection: Option<NetworkConnection>,
    connect_timeout: Duration,
    read_timeout: Duration,
    resolver: DeadlineResolver,
    // Pre-allocated receive buffer (reused across calls)
    recv_buf: Vec<u8>,
    /// Bytes received but not yet converted: a partial sample from a TCP
    /// read, or the tail of a UDP datagram larger than the caller's
    /// output slice. Drained in sample-size units on later calls.
    carry_buf: Vec<u8>,
}

enum NetworkConnection {
    Tcp(TcpStream),
    Udp(UdpSocket),
}

/// Hostname resolution bounded by a deadline, single-flight per source.
///
/// `to_socket_addrs` is a blocking DNS lookup with no timeout of its own;
/// on the DSP thread that would hold Stop / quit hostage (#744). The lookup
/// runs on a helper thread and the caller waits only until the deadline.
/// A lookup that outlives the deadline is NOT abandoned and re-spawned on
/// the next `start()`: it stays in flight and the next call for the same
/// target waits on it, so repeated starts against a slow resolver hold at
/// most one helper thread per source (CR round 2 on PR #793). A different
/// target drops the stale receiver; the old helper finishes on its own.
#[derive(Default)]
struct DeadlineResolver {
    in_flight: Option<(
        String,
        std::sync::mpsc::Receiver<std::io::Result<Vec<SocketAddr>>>,
    )>,
}

impl DeadlineResolver {
    fn resolve<F>(
        &mut self,
        target: &str,
        resolve: F,
        deadline: Instant,
    ) -> std::io::Result<Vec<SocketAddr>>
    where
        F: FnOnce() -> std::io::Result<Vec<SocketAddr>> + Send + 'static,
    {
        if self
            .in_flight
            .as_ref()
            .is_none_or(|(pending, _)| pending != target)
        {
            let (tx, rx) = std::sync::mpsc::channel();
            // `Builder::spawn` reports thread-creation failure instead of
            // panicking like `thread::spawn` (library code: no panics).
            std::thread::Builder::new()
                .name("sdr-net-resolve".into())
                .spawn(move || {
                    let _ = tx.send(resolve());
                })
                .map_err(|e| {
                    std::io::Error::other(format!("could not start the resolver thread: {e}"))
                })?;
            self.in_flight = Some((target.to_string(), rx));
        }
        let Some((_, rx)) = self.in_flight.as_ref() else {
            return Err(std::io::Error::other("resolver state lost"));
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(result) => {
                self.in_flight = None;
                result
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "hostname resolution exceeded the connect timeout",
            )),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                self.in_flight = None;
                Err(std::io::Error::other(
                    "resolver thread ended without a result",
                ))
            }
        }
    }
}

/// Try each address in turn, giving every attempt only the time left
/// until `deadline`, so several unreachable addresses cannot stretch
/// `start()` past one `connect_timeout` in total.
fn connect_any_with_deadline(
    addrs: &[SocketAddr],
    deadline: Instant,
) -> std::io::Result<TcpStream> {
    let mut last_err =
        std::io::Error::new(std::io::ErrorKind::NotFound, "no address to connect to");
    for addr in addrs {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "connect timeout exhausted before every address was tried",
            ));
        }
        match TcpStream::connect_timeout(addr, remaining) {
            Ok(stream) => return Ok(stream),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// `now + timeout` as a `SourceError` instead of the overflow panic
/// `Instant + Duration` has for huge timeouts (`set_timeouts` accepts any
/// `Duration`).
fn startup_deadline(timeout: Duration) -> Result<Instant, SourceError> {
    Instant::now().checked_add(timeout).ok_or_else(|| {
        SourceError::InvalidParameter(format!("connect timeout {timeout:?} is too large"))
    })
}

impl NetworkSource {
    /// Create a new network source.
    pub fn new(hostname: &str, port: u16, protocol: Protocol) -> Self {
        Self {
            hostname: hostname.to_string(),
            port,
            protocol,
            sample_format: SampleFormat::Int16,
            sample_rate: 1_000_000.0,
            frequency: 0.0,
            connection: None,
            connect_timeout: DEFAULT_NETWORK_CONNECT_TIMEOUT,
            read_timeout: DEFAULT_NETWORK_READ_TIMEOUT,
            resolver: DeadlineResolver::default(),
            recv_buf: Vec::new(),
            carry_buf: Vec::new(),
        }
    }

    /// Set the sample format for incoming data. Drops any carried
    /// partial-sample bytes: they were framed for the previous format and
    /// would shift every later pair (a permanent I/Q swap) (#744).
    pub fn set_sample_format(&mut self, format: SampleFormat) {
        self.sample_format = format;
        self.carry_buf.clear();
    }

    /// Override the connect / read timeouts (see the `DEFAULT_NETWORK_*`
    /// constants). Applies to the next `start()`.
    pub fn set_timeouts(&mut self, connect: Duration, read: Duration) {
        self.connect_timeout = connect;
        self.read_timeout = read;
    }

    /// Local address of the open socket, if any.
    #[must_use]
    pub fn local_addr(&self) -> Option<SocketAddr> {
        match &self.connection {
            Some(NetworkConnection::Tcp(stream)) => stream.local_addr().ok(),
            Some(NetworkConnection::Udp(socket)) => socket.local_addr().ok(),
            None => None,
        }
    }

    /// `true` for the socket errors that mean "no data within the read
    /// timeout" rather than a broken connection.
    fn is_timeout(err: &std::io::Error) -> bool {
        matches!(
            err.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        )
    }

    /// Read samples from the network connection and convert to Complex.
    ///
    /// Returns the number of Complex samples written.
    /// Carries incomplete sample bytes across calls for TCP streams.
    pub fn read_samples_impl(&mut self, output: &mut [Complex]) -> Result<usize, SourceError> {
        self.read_for(output, self.read_timeout)
    }

    fn receive(&mut self, wait: Duration) -> std::io::Result<usize> {
        let conn = self
            .connection
            .as_ref()
            .ok_or(std::io::ErrorKind::NotConnected)?;
        let socket = match conn {
            NetworkConnection::Tcp(stream) => socket2::SockRef::from(stream),
            NetworkConnection::Udp(socket) => socket2::SockRef::from(socket),
        };
        // A zero socket timeout would disable the timeout on some hosts.
        if wait.is_zero() {
            socket.set_nonblocking(true)?;
        } else {
            socket.set_read_timeout(Some(wait))?;
        }
        let result = match conn {
            NetworkConnection::Tcp(stream) => {
                let mut stream = stream;
                self.recv_buf.resize(TCP_RECV_CHUNK_BYTES, 0);
                match stream.read(&mut self.recv_buf) {
                    Ok(0) => Err(std::io::ErrorKind::UnexpectedEof.into()),
                    result => result,
                }
            }
            NetworkConnection::Udp(socket) => {
                // Receive the whole datagram even for a short output slice.
                self.recv_buf.resize(UDP_RECV_BUFFER_BYTES, 0);
                socket.recv_from(&mut self.recv_buf).map(|(n, _)| n)
            }
        };
        if wait.is_zero() {
            socket.set_nonblocking(false)?;
        }
        result
    }

    fn read_for(
        &mut self,
        output: &mut [Complex],
        max_wait: Duration,
    ) -> Result<usize, SourceError> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.connection.is_none() {
            return Err(SourceError::NotRunning);
        }
        let sample_size = self.sample_format.complex_byte_size();
        let start = Instant::now();
        // Fragments share one deadline. Never wait on the socket when
        // there is already a complete pair in the carry buffer.
        while self.carry_buf.len() < sample_size {
            let remaining = max_wait.saturating_sub(start.elapsed());
            match self.receive(remaining) {
                Ok(n) => self.carry_buf.extend_from_slice(&self.recv_buf[..n]),
                Err(e) if Self::is_timeout(&e) || e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(SourceError::Io(e)),
            }
            if start.elapsed() >= max_wait {
                break;
            }
        }

        // Convert only complete samples, at most `output.len()`.
        let available = self.carry_buf.len() / sample_size;
        let count = available.min(output.len());
        let complete_bytes = count * sample_size;
        convert_samples(
            &self.carry_buf[..complete_bytes],
            output,
            self.sample_format,
            count,
        );
        self.carry_buf.drain(..complete_bytes);
        Ok(count)
    }
}

/// Convert raw network bytes to Complex f32 samples.
fn convert_samples(raw: &[u8], output: &mut [Complex], format: SampleFormat, count: usize) {
    let count = count.min(output.len());
    match format {
        SampleFormat::Int8 => {
            for i in 0..count {
                let re = f32::from(raw[i * 2] as i8) / 128.0;
                let im = f32::from(raw[i * 2 + 1] as i8) / 128.0;
                output[i] = Complex::new(re, im);
            }
        }
        SampleFormat::Int16 => {
            for i in 0..count {
                let re = i16::from_le_bytes([raw[i * 4], raw[i * 4 + 1]]);
                let im = i16::from_le_bytes([raw[i * 4 + 2], raw[i * 4 + 3]]);
                output[i] = Complex::new(f32::from(re) / 32768.0, f32::from(im) / 32768.0);
            }
        }
        SampleFormat::Int32 => {
            for i in 0..count {
                let offset = i * 8;
                let re = i32::from_le_bytes([
                    raw[offset],
                    raw[offset + 1],
                    raw[offset + 2],
                    raw[offset + 3],
                ]);
                let im = i32::from_le_bytes([
                    raw[offset + 4],
                    raw[offset + 5],
                    raw[offset + 6],
                    raw[offset + 7],
                ]);
                output[i] = Complex::new(re as f32 / 2_147_483_648.0, im as f32 / 2_147_483_648.0);
            }
        }
        SampleFormat::Float32 => {
            for i in 0..count {
                let offset = i * 8;
                let re = f32::from_le_bytes([
                    raw[offset],
                    raw[offset + 1],
                    raw[offset + 2],
                    raw[offset + 3],
                ]);
                let im = f32::from_le_bytes([
                    raw[offset + 4],
                    raw[offset + 5],
                    raw[offset + 6],
                    raw[offset + 7],
                ]);
                output[i] = Complex::new(re, im);
            }
        }
    }
}

impl Source for NetworkSource {
    fn name(&self) -> &str {
        "Network"
    }

    fn start(&mut self) -> Result<(), SourceError> {
        // `(host, port).to_socket_addrs()` handles IPv6 literals (`::1`)
        // that `format!("{host}:{port}")` would mangle into `::1:1234`.
        let conn = match self.protocol {
            Protocol::TcpClient => {
                // One end-to-end deadline covers resolution AND every
                // connect attempt.
                let deadline = startup_deadline(self.connect_timeout)?;
                let target = format!("{}:{}", self.hostname, self.port);
                let host = self.hostname.clone();
                let port = self.port;
                let addrs = self.resolver.resolve(
                    &target,
                    move || Ok((host.as_str(), port).to_socket_addrs()?.collect()),
                    deadline,
                )?;
                if addrs.is_empty() {
                    return Err(SourceError::Io(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!("no address resolved for {}", self.hostname),
                    )));
                }
                let stream = connect_any_with_deadline(&addrs, deadline)?;
                stream.set_read_timeout(Some(self.read_timeout))?;
                NetworkConnection::Tcp(stream)
            }
            Protocol::Udp => {
                // The hostname is the LOCAL bind address (SDR++ semantics);
                // empty means every interface. A name (not a literal) is
                // resolved under the same deadline as the TCP path.
                let deadline = startup_deadline(self.connect_timeout)?;
                let bind_host = if self.hostname.is_empty() {
                    "0.0.0.0".to_string()
                } else {
                    self.hostname.clone()
                };
                let target = format!("{bind_host}:{}", self.port);
                let port = self.port;
                let addrs = self.resolver.resolve(
                    &target,
                    move || Ok((bind_host.as_str(), port).to_socket_addrs()?.collect()),
                    deadline,
                )?;
                if addrs.is_empty() {
                    return Err(SourceError::Io(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!("no address resolved for {}", self.hostname),
                    )));
                }
                // A slice of addresses binds the first one that works.
                let socket = UdpSocket::bind(addrs.as_slice())?;
                socket.set_read_timeout(Some(self.read_timeout))?;
                NetworkConnection::Udp(socket)
            }
        };
        // Size the buffers once here so steady-state reads never allocate
        // (the UDP buffer alone is 4 MiB of zero-fill).
        let recv_capacity = match conn {
            NetworkConnection::Tcp(_) => TCP_RECV_CHUNK_BYTES,
            NetworkConnection::Udp(_) => UDP_RECV_BUFFER_BYTES,
        };
        self.recv_buf.clear();
        self.recv_buf.resize(recv_capacity, 0);
        self.carry_buf.clear();
        self.carry_buf.reserve(recv_capacity);
        self.connection = Some(conn);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), SourceError> {
        self.connection = None;
        self.carry_buf.clear();
        Ok(())
    }

    fn tune(&mut self, frequency_hz: f64) -> Result<(), SourceError> {
        self.frequency = frequency_hz;
        Ok(())
    }

    /// No tuner, so there is no gain to set.
    fn set_gain_profile(&mut self, _manual: bool, _gain_tenths: i32) -> Result<(), SourceError> {
        Ok(())
    }

    fn tune_now(&mut self, _frequency_hz: f64) -> Result<(), SourceError> {
        Err(SourceError::TuneFailed(
            "A raw IQ stream cannot retune the receiver".into(),
        ))
    }

    fn sample_rates(&self) -> &[f64] {
        &[]
    }

    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn set_sample_rate(&mut self, rate: f64) -> Result<(), SourceError> {
        self.sample_rate = rate;
        Ok(())
    }

    fn read_samples(
        &mut self,
        output: &mut [Complex],
        max_wait: Duration,
    ) -> Result<ReadOutcome, SourceError> {
        self.read_for(output, max_wait).map(ReadOutcome::from_count)
    }
}

#[cfg(test)]
mod wait_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
