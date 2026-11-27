//! The single module allowed to contain `unsafe`.
//!
//! Everything here is a narrow, safe wrapper: signals, the listener socket,
//! `statvfs`, V4L2 capability probes, and system entropy. Every `unsafe`
//! block carries a safety comment, and no wrapper can be misused from safe
//! code without going through a `Result`.

#![allow(unsafe_code)]

use std::net::{SocketAddr, TcpListener};
use std::os::fd::FromRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Receives SIGINT and SIGTERM; set by the handler, read by the main loop.
static SIGNAL_SHUTDOWN: AtomicBool = AtomicBool::new(false);

extern "C" fn on_terminate_signal(signal_number: libc::c_int) {
    // Async-signal-safe: a single atomic store. The signal number is only
    // checked against the two registered signals for post-mortem debugging.
    debug_assert!(
        signal_number == libc::SIGINT || signal_number == libc::SIGTERM,
        "handler is registered for SIGINT and SIGTERM only"
    );
    SIGNAL_SHUTDOWN.store(true, Ordering::Relaxed);
}

/// Returns `true` once SIGINT or SIGTERM has been delivered.
#[must_use]
pub fn signal_shutdown_requested() -> bool {
    SIGNAL_SHUTDOWN.load(Ordering::Relaxed)
}

/// Installs SIGINT/SIGTERM handlers that flip the shutdown flag.
///
/// Must be called once from the main thread before any loops start.
///
/// # Panics
///
/// Panics if the handler could not be installed; a receiver without working
/// termination handling is not shippable.
pub fn install_signal_handlers() {
    let handler = on_terminate_signal as extern "C" fn(libc::c_int);
    for signal_number in [libc::SIGINT, libc::SIGTERM] {
        // Safety: `sigaction` mutates process signal state. The handler is a
        // plain `extern "C" fn(c_int)` matching `sighandler_t`, it is
        // async-signal-safe (one atomic store), and no signal mask is set.
        let action = libc::sigaction {
            sa_sigaction: handler as usize,
            sa_flags: 0,
            sa_restorer: None,
            sa_mask: unsafe { std::mem::zeroed() },
        };
        let result = unsafe { libc::sigaction(signal_number, &action, std::ptr::null_mut()) };
        assert_eq!(result, 0, "sigaction for signal {signal_number} failed");
    }
}

fn close_descriptor(file_descriptor: libc::c_int) {
    // Safety: the caller proves ownership of this descriptor; `close` only
    // releases it.
    unsafe { libc::close(file_descriptor) };
}

/// Creates a listening TCP socket with `SO_REUSEADDR` set before bind.
///
/// Sessions restart often, and a listener that cannot rebind while old
/// connections sit in `TIME_WAIT` would break reconnect testing.
///
/// # Errors
///
/// Returns the `io::Error` from socket creation, option setting, binding,
/// or listening.
pub fn bind_listener_reuseaddr(address: &SocketAddr) -> std::io::Result<TcpListener> {
    let (domain, address_bytes, address_size) = match address {
        SocketAddr::V4(ip_v4) => (
            libc::AF_INET,
            pack_v4(ip_v4),
            std::mem::size_of::<libc::sockaddr_in>(),
        ),
        SocketAddr::V6(ip_v6) => (
            libc::AF_INET6,
            pack_v6(ip_v6),
            std::mem::size_of::<libc::sockaddr_in6>(),
        ),
    };
    // Safety: plain socket creation; the descriptor is closed on error.
    let file_descriptor = unsafe { libc::socket(domain, libc::SOCK_STREAM, 0) };
    if file_descriptor < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let reuse_value: libc::c_int = 1;
    // Safety: the descriptor is valid and owned here, and setsockopt only
    // reads through the typed pointer we pass for its declared size.
    let reuse_result = unsafe {
        libc::setsockopt(
            file_descriptor,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            &reuse_value as *const libc::c_int as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if reuse_result != 0 {
        let error = std::io::Error::last_os_error();
        close_descriptor(file_descriptor);
        return Err(error);
    }
    if domain == libc::AF_INET6 {
        let v6only_value: libc::c_int = 1;
        // Safety: same conditions as the SO_REUSEADDR call above.
        let v6only_result = unsafe {
            libc::setsockopt(
                file_descriptor,
                libc::IPPROTO_IPV6,
                libc::IPV6_V6ONLY,
                &v6only_value as *const libc::c_int as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if v6only_result != 0 {
            let error = std::io::Error::last_os_error();
            close_descriptor(file_descriptor);
            return Err(error);
        }
    }
    // Safety: `address_bytes` is a valid, properly sized sockaddr for
    // `address_size` bytes, and `bind` does not retain the pointer.
    let bind_result = unsafe {
        libc::bind(
            file_descriptor,
            address_bytes.as_ptr() as *const libc::sockaddr,
            address_size as libc::socklen_t,
        )
    };
    if bind_result != 0 {
        let error = std::io::Error::last_os_error();
        close_descriptor(file_descriptor);
        return Err(error);
    }
    // Safety: same owned descriptor as above, before ownership transfer.
    let listen_result = unsafe { libc::listen(file_descriptor, 1) };
    if listen_result != 0 {
        let error = std::io::Error::last_os_error();
        close_descriptor(file_descriptor);
        return Err(error);
    }
    // Safety: `TcpListener::from_raw_fd` takes ownership of a descriptor
    // that is bound, listening, and owned nowhere else.
    Ok(unsafe { TcpListener::from_raw_fd(file_descriptor) })
}

/// Packs an IPv4 socket address into its platform representation.
fn pack_v4(address: &std::net::SocketAddrV4) -> Vec<u8> {
    let socket_address = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: address.port().to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes(address.ip().octets()),
        },
        sin_zero: [0; 8],
    };
    // Safety: sockaddr_in is a plain old data type; the byte copy below is
    // a reinterpretation of bytes we just initialized completely.
    unsafe { std::slice::from_raw_parts(
        (&socket_address as *const libc::sockaddr_in).cast::<u8>(),
        std::mem::size_of::<libc::sockaddr_in>(),
    ) }
    .to_vec()
}

/// Packs an IPv6 socket address into its platform representation.
fn pack_v6(address: &std::net::SocketAddrV6) -> Vec<u8> {
    let socket_address = libc::sockaddr_in6 {
        sin6_family: libc::AF_INET6 as libc::sa_family_t,
        sin6_port: address.port().to_be(),
        sin6_flowinfo: address.flowinfo(),
        sin6_addr: libc::in6_addr {
            s6_addr: address.ip().octets(),
        },
        sin6_scope_id: address.scope_id(),
    };
    // Safety: sockaddr_in6 is a plain old data type; the byte copy below is
    // a reinterpretation of bytes we just initialized completely.
    unsafe { std::slice::from_raw_parts(
        (&socket_address as *const libc::sockaddr_in6).cast::<u8>(),
        std::mem::size_of::<libc::sockaddr_in6>(),
    ) }
    .to_vec()
}

/// Returns free bytes available to unprivileged writes on `path`'s volume.
///
/// # Errors
///
/// Returns a [`FfiError::System`] with the `errno` text when `statvfs` fails,
/// for example for a nonexistent path.
pub fn statvfs_free_bytes(path: &Path) -> Result<u64, FfiError> {
    let mut statistics: libc::statvfs = unsafe { std::mem::zeroed() };
    let path_text = path_to_cstring(path)?;
    // Safety: `statvfs` writes only into the provided struct and reads the
    // C string we built; both live for the duration of the call.
    let result = unsafe { libc::statvfs(path_text.as_ptr(), &mut statistics) };
    if result != 0 {
        return Err(FfiError::System(std::io::Error::last_os_error().to_string()));
    }
    let free_bytes = u64::from(statistics.f_bavail) * u64::from(statistics.f_frsize);
    Ok(free_bytes)
}

fn path_to_cstring(path: &Path) -> Result<std::ffi::CString, FfiError> {
    std::ffi::CString::new(path.as_os_str().as_encoded_bytes().to_vec())
        .map_err(|_| FfiError::System("path contains a NUL byte".into()))
}

/// Failures reported by the FFI wrappers.
#[derive(Debug, PartialEq, Eq)]
pub enum FfiError {
    /// The system call failed; the text is the `errno` message.
    System(String),
    /// The V4L2 ioctl failed or the device rejected it.
    V4l2(String),
}

/// V4L2 capability bits used by the receiver.
pub mod v4l2_caps {
    /// The device can capture video.
    pub const VIDEO_CAPTURE: u32 = 0x0000_0001;
    /// The device can output video (a loopback sink side).
    pub const VIDEO_OUTPUT: u32 = 0x0000_0002;
    /// The device supports streaming I/O.
    pub const STREAMING: u32 = 0x0400_0000;
    /// `device_caps` is valid for this device.
    pub const DEVICE_CAPS: u32 = 0x8000_0000;
}

/// `VIDIOC_QUERYCAP`, computed from the 104-byte `v4l2_capability`.
const VIDIOC_QUERYCAP: libc::c_ulong = 0x8068_5600;

/// Fields of `struct v4l2_capability` the receiver cares about, decoded.
#[derive(Debug, Clone)]
pub struct V4l2Capability {
    /// Driver name, for example `v4l2 loopback`.
    pub driver: [u8; 16],
    /// Card name, for example `PhoneCam4K`.
    pub card: [u8; 32],
    /// `capabilities` field of the query.
    pub capabilities: u32,
    /// `device_caps` field of the query, valid when `DEVICE_CAPS` is set.
    pub device_caps: u32,
}

#[repr(C)]
struct RawV4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

const _: () = assert!(std::mem::size_of::<RawV4l2Capability>() == 104);

/// Queries a V4L2 device's capabilities with `VIDIOC_QUERYCAP`.
///
/// # Errors
///
/// Returns [`FfiError::V4l2`] when the device cannot be opened or does not
/// answer the ioctl; both mean "not usable as a sink".
pub fn v4l2_query_caps(device_path: &Path) -> Result<V4l2Capability, FfiError> {
    let path_text = path_to_cstring(device_path)?;
    // Safety: `open` returns a descriptor we either close here or hand to
    // the `File` wrapper; `O_RDWR | O_CLOEXEC` has no side effects.
    let file_descriptor = unsafe {
        libc::open(
            path_text.as_ptr(),
            libc::O_RDWR | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if file_descriptor < 0 {
        return Err(FfiError::V4l2(std::io::Error::last_os_error().to_string()));
    }
    let mut raw = RawV4l2Capability {
        driver: [0; 16],
        card: [0; 32],
        bus_info: [0; 32],
        version: 0,
        capabilities: 0,
        device_caps: 0,
        reserved: [0; 3],
    };
    // Safety: the descriptor is valid and owned for this call; the ioctl
    // writes only into `raw`, whose layout matches `v4l2_capability`.
    let result = unsafe {
        libc::ioctl(
            file_descriptor,
            VIDIOC_QUERYCAP,
            &mut raw as *mut RawV4l2Capability,
        )
    };
    // Safety: close our own descriptor before reporting the outcome.
    unsafe { libc::close(file_descriptor) };
    if result != 0 {
        return Err(FfiError::V4l2(std::io::Error::last_os_error().to_string()));
    }
    Ok(V4l2Capability {
        driver: raw.driver,
        card: raw.card,
        capabilities: raw.capabilities,
        device_caps: raw.device_caps,
    })
}

/// Fills `out` with random bytes from the operating system.
///
/// # Errors
///
/// Returns the `io::Error` from opening or reading `/dev/urandom`; callers
/// treat entropy failure as fatal at startup.
pub fn fill_random_bytes(out: &mut [u8]) -> std::io::Result<()> {
    use std::io::Read;
    let mut source = std::fs::File::open("/dev/urandom")?;
    source.read_exact(out)
}
