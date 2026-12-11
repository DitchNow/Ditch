// Do not use portable-pty's writer: its Drop sends newline/EOF, which must
// never happen merely because a request times out.
mod project_terminal_io {
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::fd::{AsRawFd, FromRawFd, RawFd};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    pub const MAX_WRITE: usize = 64 * 1024;
    pub const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

    pub struct Writer {
        fd: Mutex<File>,
        cancelled: AtomicBool,
        suspended: AtomicBool,
        generation: AtomicU64,
        pending: AtomicUsize,
    }

    impl Writer {
        pub fn new(fd: RawFd) -> io::Result<Self> {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                return Err(io::Error::last_os_error());
            }
            let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
            if copy < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                fd: Mutex::new(unsafe { File::from_raw_fd(copy) }),
                cancelled: AtomicBool::new(false),
                suspended: AtomicBool::new(false),
                generation: AtomicU64::new(0),
                pending: AtomicUsize::new(0),
            })
        }

        pub fn reader(&self) -> io::Result<File> {
            self.fd.lock().unwrap().try_clone()
        }

        pub fn suspended(&self) -> bool {
            self.suspended.load(Ordering::Acquire)
        }
        pub fn suspend(&self) {
            self.suspended.store(true, Ordering::Release);
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
        pub fn cancel(&self) {
            self.cancelled.store(true, Ordering::Release);
        }
        pub fn resume(&self) -> Result<(), &'static str> {
            let _guard = self.fd.try_lock().map_err(|_| "terminal_busy")?;
            if self.cancelled.load(Ordering::Acquire) {
                return Err("terminal_not_found");
            }
            self.generation.fetch_add(1, Ordering::AcqRel);
            self.suspended.store(false, Ordering::Release);
            Ok(())
        }

        pub fn write(&self, bytes: &[u8], deadline: Instant) -> Result<(), &'static str> {
            if bytes.len() > MAX_WRITE {
                return Err("terminal_input_overflow");
            }
            if self.pending.fetch_add(1, Ordering::AcqRel) >= 16 {
                self.pending.fetch_sub(1, Ordering::AcqRel);
                return Err("terminal_input_overflow");
            }
            struct Pending<'a>(&'a AtomicUsize);
            impl Drop for Pending<'_> {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let _pending = Pending(&self.pending);
            let generation = self.generation.load(Ordering::Acquire);
            let mut fd = loop {
                if Instant::now() >= deadline {
                    return Err("terminal_write_expired");
                }
                if self.cancelled.load(Ordering::Acquire) {
                    return Err("terminal_not_found");
                }
                match self.fd.try_lock() {
                    Ok(fd) => break fd,
                    Err(std::sync::TryLockError::Poisoned(_)) => {
                        return Err("terminal_write_failed");
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(2)),
                }
            };
            let mut written = 0;
            let result = loop {
                if self.cancelled.load(Ordering::Acquire)
                    || self.suspended()
                    || self.generation.load(Ordering::Acquire) != generation
                {
                    break Err("terminal_input_suspended");
                }
                if written == bytes.len() {
                    break Ok(());
                }
                if Instant::now() >= deadline {
                    break Err("terminal_write_expired");
                }
                match fd.write(&bytes[written..]) {
                    Ok(0) => break Err("terminal_write_failed"),
                    Ok(n) => written += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        let mut poll = libc::pollfd {
                            fd: fd.as_raw_fd(),
                            events: libc::POLLOUT,
                            revents: 0,
                        };
                        let millis = deadline
                            .saturating_duration_since(Instant::now())
                            .as_millis()
                            .min(20) as i32;
                        unsafe {
                            libc::poll(&mut poll, 1, millis);
                        }
                    }
                    Err(_) => break Err("terminal_write_failed"),
                }
            };
            if result.is_err() && written != 0 {
                self.suspended.store(true, Ordering::Release);
                self.generation.fetch_add(1, Ordering::AcqRel);
                return Err("terminal_delivery_unknown");
            }
            result
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::Read;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        #[test]
        fn stalled_write_expires_without_a_late_worker_and_other_writers_work() {
            let (left, mut right) = UnixStream::pair().unwrap();
            let size: libc::c_int = 1024;
            unsafe {
                libc::setsockopt(
                    left.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    (&size as *const libc::c_int).cast(),
                    std::mem::size_of_val(&size) as _,
                );
            }
            let writer = Writer::new(left.as_raw_fd()).unwrap();
            let before = Instant::now();
            assert_eq!(
                writer.write(&vec![b'x'; MAX_WRITE], before + Duration::from_millis(40)),
                Err("terminal_delivery_unknown")
            );
            assert!(before.elapsed() < Duration::from_secs(1));
            assert!(writer.suspended());
            right.set_nonblocking(true).unwrap();
            let mut received = Vec::new();
            let _ = right.read_to_end(&mut received);
            std::thread::sleep(Duration::from_millis(40));
            let mut byte = [0];
            assert_eq!(
                right.read(&mut byte).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            writer.resume().unwrap();
            assert!(writer.write(b"new", Instant::now() + WRITE_TIMEOUT).is_ok());
            assert!(right.read(&mut byte).is_ok());
            let (other, mut peer) = UnixStream::pair().unwrap();
            Writer::new(other.as_raw_fd())
                .unwrap()
                .write(b"ok", Instant::now() + WRITE_TIMEOUT)
                .unwrap();
            let mut bytes = [0; 2];
            peer.read_exact(&mut bytes).unwrap();
            assert_eq!(&bytes, b"ok");
        }

        #[test]
        fn cancellation_interrupts_an_active_write() {
            let (left, _right) = UnixStream::pair().unwrap();
            let writer = Arc::new(Writer::new(left.as_raw_fd()).unwrap());
            let cloned = writer.clone();
            let task = std::thread::spawn(move || {
                loop {
                    if let Err(error) =
                        cloned.write(&vec![0; MAX_WRITE], Instant::now() + WRITE_TIMEOUT)
                    {
                        return error;
                    }
                }
            });
            std::thread::sleep(Duration::from_millis(20));
            writer.cancel();
            assert!(matches!(
                task.join().unwrap(),
                "terminal_delivery_unknown" | "terminal_input_suspended" | "terminal_not_found"
            ));
        }
    }
}
