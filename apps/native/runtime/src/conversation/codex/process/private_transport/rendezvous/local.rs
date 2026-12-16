//! One local upgrade, bound to the PID returned by our own PTY.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use socket2::{Domain, SockAddr, Socket, Type};

pub(in crate::conversation::codex) struct Once(Socket, Endpoint);
impl Once {
    pub(in crate::conversation::codex) fn bind(service: &PrivateService) -> io::Result<Self> {
        let root = service
            .listener
            .endpoint
            .path
            .parent()
            .and_then(Path::parent)
            .ok_or(io::ErrorKind::InvalidInput)?;
        Self::create(root)
    }
    fn create(root: &Path) -> io::Result<Self> {
        let endpoint = Endpoint::new(root)?;
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
        socket.bind(&SockAddr::unix(&endpoint.path)?)?;
        socket.listen(1)?;
        socket.set_nonblocking(true)?;
        Ok(Self(socket, endpoint))
    }
    pub(in crate::conversation::codex) fn address(&self) -> &str {
        &self.1.address
    }
    pub(in crate::conversation::codex) fn accept(self, pid: u32, end: Instant) -> io::Result<Wire> {
        let (socket, _) = retry(end, || self.0.accept())?;
        drop(self);
        if pid == 0 || peer(&socket) != Some(pid) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        socket.set_nonblocking(true)?;
        Ok(Wire(socket, end))
    }
}

#[cfg(target_os = "macos")]
fn peer(socket: &Socket) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of_val(&pid) as libc::socklen_t;
    // SAFETY: pid and len are writable and live through getsockopt.
    let result = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut len,
        )
    };
    (result == 0 && len == 4).then_some(pid as u32)
}
#[cfg(target_os = "linux")]
fn peer(socket: &Socket) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
    // SAFETY: buffer size matches ucred.
    let result = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    (result == 0).then_some(cred.pid as u32)
}
#[cfg(windows)]
fn peer(socket: &Socket) -> Option<u32> {
    use std::os::windows::io::AsRawSocket;
    #[link(name = "Ws2_32")]
    unsafe extern "system" {
        fn WSAIoctl(
            s: usize,
            code: u32,
            input: *const (),
            ilen: u32,
            output: *mut u32,
            olen: u32,
            count: *mut u32,
            overlapped: *mut (),
            completion: *mut (),
        ) -> i32;
    }
    let (mut pid, mut count) = (0, 0);
    // afunix.h SIO_AF_UNIX_GETPEERPID = _WSAIOR(IOC_VENDOR, 256).
    // SAFETY: synchronous call, no input, one DWORD of output. No fallback.
    let result = unsafe {
        WSAIoctl(
            socket.as_raw_socket() as usize,
            0x58000100,
            std::ptr::null(),
            0,
            &mut pid,
            4,
            &mut count,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    // Windows can write the peer DWORD but report zero transferred bytes.
    // The zero-initialized value must still match the expected live child in accept().
    (result == 0 && matches!(count, 0 | 4) && pid != 0).then_some(pid)
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn peer(_: &Socket) -> Option<u32> {
    None
}

fn retry<T>(end: Instant, mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    while Instant::now() < end {
        match op() {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(3))
            }
            other => return other,
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}
pub(in crate::conversation::codex) struct Wire(Socket, Instant);
impl Read for Wire {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        retry(self.1, || (&self.0).read(b))
    }
}
impl Write for Wire {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        retry(self.1, || (&self.0).write(b))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Wire {
    pub(in crate::conversation::codex) fn renew(&mut self) {
        self.1 = Instant::now() + WRITE_TIMEOUT;
    }
    pub(in crate::conversation::codex) fn pending(&self) -> io::Result<bool> {
        let mut byte = [std::mem::MaybeUninit::uninit()];
        match self.0.peek(&mut byte) {
            Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub(in crate::conversation::codex) fn upgrade(self) -> io::Result<(BufReader<Wire>, Wire)> {
        let mut out = Wire(self.0.try_clone()?, self.1);
        let mut reader = BufReader::new(self);
        let mut headers = (&mut reader).take(16384);
        let mut line = String::new();
        headers.read_line(&mut line)?;
        let bad = io::ErrorKind::InvalidData;
        if !matches!(line.as_str(), "GET / HTTP/1.1\r\n" | "GET /rpc HTTP/1.1\r\n") {
            return Err(bad.into());
        }
        let mut key = None;
        let (mut upgrade, mut connection, mut version) = (false, false, false);
        loop {
            line.clear();
            headers.read_line(&mut line)?;
            let line = line.strip_suffix("\r\n").ok_or(bad)?;
            if line.is_empty() {
                break;
            }
            let (name, v) = line.split_once(':').ok_or(bad)?;
            let v = v.trim();
            match name.to_ascii_lowercase().as_str() {
                "sec-websocket-key"
                    if key.is_none() && STANDARD.decode(v).is_ok_and(|b| b.len() == 16) =>
                {
                    key = Some(v.to_owned())
                }
                "upgrade" if !upgrade && v.eq_ignore_ascii_case("websocket") => upgrade = true,
                "connection" if !connection && v.eq_ignore_ascii_case("upgrade") => {
                    connection = true
                }
                "sec-websocket-version" if !version && v == "13" => version = true,
                // The native TUI offers compression. Do not negotiate it; the
                // local transport accepts uncompressed text only.
                "host" | "user-agent" | "x-codex-app-server-compression" => (),
                _ => {
                    return Err(bad.into());
                }
            }
        }
        if !(connection && version && upgrade) {
            return Err(bad.into());
        }
        let digest = sha1_smol::Sha1::from(format!(
            "{}258EAFA5-E914-47DA-95CA-C5AB0DC85B11",
            key.ok_or(bad)?
        ))
        .digest();
        write!(
            out,
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            STANDARD.encode(digest.bytes())
        )?;
        Ok((reader, out))
    }
    pub(in crate::conversation::codex) fn send(&mut self, opcode: u8, data: &[u8]) -> io::Result<()> {
        if data.len() as u64 > MAX_FRAME_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.write_all(&[128 | opcode])?;
        match data.len() {
            n @ 0..=125 => self.write_all(&[n as u8])?,
            n @ 126..=65535 => {
                self.write_all(&[126])?;
                self.write_all(&(n as u16).to_be_bytes())?
            }
            n => {
                self.write_all(&[127])?;
                self.write_all(&(n as u64).to_be_bytes())?
            }
        }
        self.write_all(data)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[test]
#[cfg_attr(windows, ignore = "requires MATOU_TEST_CODEX_ROOT")]
fn single_use_peer_and_upgrade() -> io::Result<()> {
    #[cfg(unix)]
    let root = endpoint::default_root()?;
    #[cfg(windows)]
    let root = PathBuf::from(
        std::env::var_os("MATOU_TEST_CODEX_ROOT").ok_or(io::ErrorKind::InvalidInput)?,
    );
    for expected in [std::process::id().wrapping_add(1), std::process::id()] {
        let once = Once::create(&root)?;
        let path = once.1.path.clone();
        let client = Socket::new(Domain::UNIX, Type::STREAM, None)?;
        client.connect(&SockAddr::unix(&path)?)?;
        let end = Instant::now() + Duration::from_secs(2);
        let accepted = once.accept(expected, end);
        if expected != std::process::id() {
            assert!(matches!(accepted,Err(e) if e.kind()==io::ErrorKind::PermissionDenied));
            continue;
        }
        let wire = accepted?;
        client.set_nonblocking(true)?;
        let handle = thread::spawn(move || -> io::Result<()> {
            let mut input = BufReader::new(Wire(client.try_clone()?, end));
            let mut out = Wire(client, end);
            websocket::handshake(&mut out, &mut input)?;
            websocket::send(&mut out, 1, b"one")?;
            assert_eq!(websocket::message(&mut input, |_| Ok(()))?, "two");
            Ok(())
        });
        let (mut reader, mut writer) = wire.upgrade()?;
        assert_eq!(websocket::client_message(&mut reader, |_| Ok(()))?, "one");
        writer.send(1, b"two")?;
        handle.join().unwrap()?;
        assert!(!path.exists());
    }
    let once = Once::create(&root)?;
    let path = once.1.path.clone();
    assert!(
        matches!(once.accept(std::process::id(),Instant::now()+Duration::from_millis(15)),Err(e) if e.kind()==io::ErrorKind::TimedOut)
    );
    assert!(!path.exists());
    Ok(())
}
