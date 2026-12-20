//! The replay's network boundary on this Mac (no VM): the replay server's
//! port is held on every interface for as long as the run goes, so the one
//! TCP port a confined run may reach (Seatbelt's `localhost` matches loopback
//! and this Mac's own addresses alike) leads only to the replay server.
//!
//! On BSD sockets a port held on the wildcard address alone can still be
//! taken on a specific address by a socket with `SO_REUSEADDR` or
//! `SO_REUSEPORT` (measured on this Mac), so the hold binds the loopback
//! address, both wildcards and every address of every interface, each
//! without `SO_REUSEPORT`: an exact duplicate then needs `SO_REUSEPORT` on
//! both sockets and is refused. [`PortHold::prove`] tries every way to take
//! the port before a replay starts, and a watchdog holds addresses that
//! appear while the run goes (a VPN coming up) or marks the hold broken when
//! one cannot be held. Connections that reach a holder are dropped at once;
//! only loopback peers reach the replay.
//!
//! On Windows a dual-stack IPv6 wildcard occupies both families' wildcard
//! namespace. Making that one socket exclusive blocks every specific and
//! wildcard listener of either family, including interfaces added later; an
//! IPv6-only wildcard does not, because a dual-stack socket can still bind
//! beside it. [`PortHold::prove`] still tries the ordinary ways to take the
//! port before a replay starts.
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, TcpListener};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(unix)]
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::thread::JoinHandle;
#[cfg(unix)]
use std::time::{Duration, Instant};

/// How often the watchdog looks for new addresses.
#[cfg(unix)]
const RESCAN: Duration = Duration::from_millis(200);
/// How often holders drop connections that reached them.
#[cfg(unix)]
const DROP_EVERY: Duration = Duration::from_millis(20);

/// Every address of every interface of this machine, IPv6 link-local ones
/// with their scope.
#[cfg(unix)]
pub fn local_addresses() -> Vec<SocketAddr> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a list we free with freeifaddrs below.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return out;
    }
    let mut at = head;
    while !at.is_null() {
        // SAFETY: a node of the list getifaddrs returned.
        let ifa = unsafe { &*at };
        at = ifa.ifa_next;
        if ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: ifa_addr points at a sockaddr of the family it names.
        match unsafe { (*ifa.ifa_addr).sa_family } as libc::c_int {
            libc::AF_INET => {
                // SAFETY: AF_INET means sockaddr_in.
                let sa = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                let ip = Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr));
                out.push(SocketAddr::new(IpAddr::V4(ip), 0));
            }
            libc::AF_INET6 => {
                // SAFETY: AF_INET6 means sockaddr_in6.
                let sa = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                let mut b = sa.sin6_addr.s6_addr;
                let mut scope = sa.sin6_scope_id;
                // KAME: link-local addresses may carry their scope in bytes 2–3.
                if b[0] == 0xfe && (b[1] & 0xc0) == 0x80 && (b[2] != 0 || b[3] != 0) {
                    if scope == 0 {
                        scope = u32::from(u16::from_be_bytes([b[2], b[3]]));
                    }
                    b[2] = 0;
                    b[3] = 0;
                }
                out.push(SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::from(b),
                    0,
                    0,
                    scope,
                )));
            }
            _ => {}
        }
    }
    // SAFETY: the list from getifaddrs above.
    unsafe { libc::freeifaddrs(head) };
    out.sort();
    out.dedup();
    out
}

/// Every address of every adapter of this machine (`GetAdaptersAddresses`),
/// IPv6 link-local ones with their scope.
#[cfg(windows)]
pub fn local_addresses() -> Vec<SocketAddr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut out = Vec::new();
    // u64 storage keeps the adapter list aligned.
    let mut buf = vec![0u64; 2048];
    loop {
        let mut size = (buf.len() * 8) as u32;
        // SAFETY: a buffer of the stated size in bytes; the list it fills
        // is read only while the buffer lives.
        let rc = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC as u32,
                flags,
                std::ptr::null(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        match rc {
            0 => break,
            // ERROR_BUFFER_OVERFLOW: `size` is what it needs.
            111 => buf.resize((size as usize).div_ceil(8), 0),
            _ => return out,
        }
    }
    let mut adapter = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    // SAFETY: walking the linked lists GetAdaptersAddresses wrote into buf;
    // each sockaddr is of the family it names.
    unsafe {
        while !adapter.is_null() {
            let mut unicast = (*adapter).FirstUnicastAddress;
            while !unicast.is_null() {
                let sa = (*unicast).Address.lpSockaddr;
                if !sa.is_null() {
                    match (*sa).sa_family {
                        AF_INET => {
                            let sa = &*(sa as *const SOCKADDR_IN);
                            let ip = Ipv4Addr::from(u32::from_be(sa.sin_addr.S_un.S_addr));
                            out.push(SocketAddr::new(IpAddr::V4(ip), 0));
                        }
                        AF_INET6 => {
                            let sa = &*(sa as *const SOCKADDR_IN6);
                            out.push(SocketAddr::V6(SocketAddrV6::new(
                                Ipv6Addr::from(sa.sin6_addr.u.Byte),
                                0,
                                0,
                                sa.Anonymous.sin6_scope_id,
                            )));
                        }
                        _ => {}
                    }
                }
                unicast = (*unicast).Next;
            }
            adapter = (*adapter).Next;
        }
    }
    out.sort();
    out.dedup();
    out
}

fn with_port(a: SocketAddr, port: u16) -> SocketAddr {
    let mut a = a;
    a.set_port(port);
    a
}

fn wildcards(port: u16) -> [SocketAddr; 2] {
    [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port),
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port),
    ]
}

/// Reserve both families' wildcard namespace, including interfaces added later.
#[cfg(windows)]
fn exclusive() -> std::io::Result<Socket> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        SO_EXCLUSIVEADDRUSE, SOCKET_ERROR, SOL_SOCKET, WSAGetLastError, setsockopt,
    };
    let s = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    s.set_only_v6(false)?;
    let on = 1i32;
    // SAFETY: a live socket and a BOOL valid for the duration of setsockopt.
    if unsafe {
        setsockopt(
            s.as_raw_socket() as _,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&on as *const i32).cast(),
            std::mem::size_of_val(&on) as i32,
        )
    } == SOCKET_ERROR
    {
        // SAFETY: read the last Winsock error on this thread.
        return Err(std::io::Error::from_raw_os_error(unsafe {
            WSAGetLastError()
        }));
    }
    s.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)).into())?;
    Ok(s)
}

/// A listening holder: `SO_REUSEADDR` (so specific addresses bind beside the
/// wildcard), never `SO_REUSEPORT`, IPv6 sockets IPv6-only.
#[cfg(unix)]
fn holder(addr: SocketAddr) -> std::io::Result<Socket> {
    let s = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    if addr.is_ipv6() {
        s.set_only_v6(true)?;
    }
    s.set_reuse_address(true)?;
    s.bind(&addr.into())?;
    s.listen(16)?;
    s.set_nonblocking(true)?;
    Ok(s)
}

fn unusable(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    return e.raw_os_error() == Some(libc::EADDRNOTAVAIL);
    #[cfg(windows)]
    return e.kind() == std::io::ErrorKind::AddrNotAvailable;
}

/// The address is taken (`EADDRINUSE`, Windows' `WSAEADDRINUSE` or the
/// `WSAEACCES` an exclusive wildcard answers with).
fn in_use(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    return e.raw_os_error() == Some(libc::EADDRINUSE);
    #[cfg(windows)]
    return e.kind() == std::io::ErrorKind::AddrInUse
        || e.raw_os_error() == Some(windows_sys::Win32::Networking::WinSock::WSAEACCES);
}

#[cfg(unix)]
struct Shared {
    stop: AtomicBool,
    broken: Mutex<Option<String>>,
    holders: Mutex<Vec<(SocketAddr, Socket)>>,
}

/// One TCP port held on every interface. Unix serves on its loopback
/// listener; Windows serves on the exclusive dual-stack wildcard and admits
/// only connections whose peer and local address are loopback.
pub struct PortHold {
    pub port: u16,
    listener: Option<TcpListener>,
    #[cfg(unix)]
    shared: Arc<Shared>,
    #[cfg(unix)]
    thread: Option<JoinHandle<()>>,
}

impl PortHold {
    /// Pick a free port and hold it everywhere (a few ports are tried when
    /// another listener already has the picked one somewhere).
    pub fn take() -> Result<Self, String> {
        let mut last = String::new();
        for _ in 0..16 {
            match Self::try_take() {
                Ok(h) => return Ok(h),
                Err(e) => last = e,
            }
        }
        Err(format!("could not hold a port on every interface: {last}"))
    }

    #[cfg(windows)]
    fn try_take() -> Result<Self, String> {
        let socket = exclusive().map_err(|e| e.to_string())?;
        let port = socket
            .local_addr()
            .map_err(|e| e.to_string())?
            .as_socket()
            .ok_or("no port")?
            .port();
        socket.listen(64).map_err(|e| e.to_string())?;
        Ok(Self {
            port,
            listener: Some(socket.into()),
        })
    }

    #[cfg(unix)]
    fn try_take() -> Result<Self, String> {
        let lo = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))
            .and_then(|s| {
                s.bind(&SocketAddr::from((Ipv4Addr::LOCALHOST, 0)).into())?;
                s.listen(64)?;
                Ok(s)
            })
            .map_err(|e| e.to_string())?;
        let port = lo
            .local_addr()
            .ok()
            .and_then(|a| a.as_socket())
            .map(|a| a.port())
            .ok_or("no port")?;
        let mut holders = Vec::new();
        let mut want: Vec<SocketAddr> = wildcards(port).to_vec();
        want.extend(
            local_addresses()
                .into_iter()
                .map(|a| with_port(a, port))
                .filter(|a| a.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST)),
        );
        for a in want {
            match holder(a) {
                Ok(s) => holders.push((a, s)),
                Err(e) if unusable(&e) => {}
                Err(e) => return Err(format!("{a}: {e}")),
            }
        }
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            broken: Mutex::new(None),
            holders: Mutex::new(holders),
        });
        let s = shared.clone();
        let thread = std::thread::spawn(move || watchdog(&s, port));
        Ok(Self {
            port,
            listener: Some(lo.into()),
            shared,
            thread: Some(thread),
        })
    }

    /// The replay's listener (taken once): loopback on Unix, the exclusive
    /// dual-stack wildcard on Windows.
    pub fn listener(&mut self) -> Option<TcpListener> {
        self.listener.take()
    }

    /// Try every way another socket could take the port: on loopback, both
    /// wildcards (a dual-stack socket included) and every interface address,
    /// with no option, `SO_REUSEADDR`, `SO_REUSEPORT` and both. Each must be
    /// refused.
    pub fn prove(&self) -> Result<(), String> {
        if let Some(b) = self.broken() {
            return Err(b);
        }
        let port = self.port;
        let mut tries: Vec<(SocketAddr, bool)> =
            wildcards(port).iter().map(|a| (*a, true)).collect();
        tries.push((SocketAddr::from((Ipv4Addr::LOCALHOST, port)), true));
        tries.push((SocketAddr::from((Ipv6Addr::LOCALHOST, port)), true));
        tries.extend(
            local_addresses()
                .into_iter()
                .map(|a| (with_port(a, port), true)),
        );
        // A dual-stack IPv6 socket on the wildcard and on mapped loopback.
        tries.push((SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)), false));
        tries.push((
            SocketAddr::from((Ipv4Addr::LOCALHOST.to_ipv6_mapped(), port)),
            false,
        ));
        for (a, v6only) in tries {
            for (reuse_addr, reuse_port) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                match try_bind(a, v6only, reuse_addr, reuse_port) {
                    Ok(()) => {
                        return Err(format!(
                            "another socket could take port {port} on {a} (SO_REUSEADDR {reuse_addr}, SO_REUSEPORT {reuse_port})"
                        ));
                    }
                    Err(e) if in_use(&e) || unusable(&e) => {}
                    Err(e) => return Err(format!("{a}: {e}")),
                }
            }
        }
        Ok(())
    }

    /// Why the hold stopped covering every interface, if it did. Windows'
    /// static exclusive wildcards cover interfaces added later.
    #[cfg(unix)]
    pub fn broken(&self) -> Option<String> {
        self.shared.broken.lock().unwrap().clone()
    }

    /// See the Unix variant.
    #[cfg(windows)]
    pub fn broken(&self) -> Option<String> {
        None
    }

    /// The addresses held besides loopback (for reports and tests).
    #[cfg(unix)]
    pub fn held(&self) -> Vec<SocketAddr> {
        self.shared
            .holders
            .lock()
            .unwrap()
            .iter()
            .map(|(a, _)| *a)
            .collect()
    }

    /// The two wildcard namespaces Windows' dual-stack hold covers.
    #[cfg(windows)]
    pub fn held(&self) -> Vec<SocketAddr> {
        wildcards(self.port).to_vec()
    }
}

fn try_bind(
    a: SocketAddr,
    v6only: bool,
    reuse_addr: bool,
    reuse_port: bool,
) -> std::io::Result<()> {
    let s = Socket::new(Domain::for_address(a), Type::STREAM, Some(Protocol::TCP))?;
    if a.is_ipv6() {
        s.set_only_v6(v6only)?;
    }
    s.set_reuse_address(reuse_addr)?;
    #[cfg(unix)]
    s.set_reuse_port(reuse_port)?;
    // Windows has no SO_REUSEPORT: that way of taking the port does not
    // exist there, which is what a refusal proves.
    #[cfg(windows)]
    if reuse_port {
        return Err(std::io::ErrorKind::AddrInUse.into());
    }
    s.bind(&a.into())?;
    s.listen(1)
}

#[cfg(unix)]
fn watchdog(s: &Shared, port: u16) {
    let mut scanned = Instant::now();
    while !s.stop.load(Ordering::SeqCst) {
        {
            let holders = s.holders.lock().unwrap();
            for (_, h) in holders.iter() {
                // Whatever reached a holder is not a loopback replay client.
                while let Ok((c, _)) = h.accept() {
                    drop(c);
                }
            }
        }
        if scanned.elapsed() >= RESCAN {
            scanned = Instant::now();
            let mut holders = s.holders.lock().unwrap();
            for a in local_addresses() {
                let a = with_port(a, port);
                if a.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST) || holders.iter().any(|(h, _)| *h == a)
                {
                    continue;
                }
                match holder(a) {
                    Ok(h) => holders.push((a, h)),
                    Err(e) if unusable(&e) => {}
                    Err(e) => {
                        s.broken.lock().unwrap().get_or_insert(format!(
                            "{a} appeared while the run went and port {port} could not be held there: {e}"
                        ));
                    }
                }
            }
        }
        std::thread::sleep(DROP_EVERY);
    }
}

#[cfg(unix)]
impl Drop for PortHold {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
