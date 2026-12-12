//! Nonblocking child pipes shared by notebook cells and file transfers.
//! Callers supply their own retirement and timeout policy.

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;

pub(crate) trait PipeControl: Clone {
    fn check(&self) -> io::Result<()>;

    fn wrap<T: AsRawFd>(&self, inner: T) -> io::Result<ChildPipe<T, Self>> {
        let fd = inner.as_raw_fd();
        // SAFETY: inner owns the descriptor throughout both calls. Preserve
        // its other file status flags when enabling nonblocking I/O.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ChildPipe {
            inner,
            control: self.clone(),
        })
    }
}

pub(crate) struct ChildPipe<T, C> {
    // Notebook retirement drains a bounded tail directly from the descriptor.
    pub(crate) inner: T,
    pub(crate) control: C,
}

impl<T: AsRawFd, C: PipeControl> ChildPipe<T, C> {
    fn wait_ready(&self, events: libc::c_short) -> io::Result<()> {
        self.control.check()?;
        let mut poll = libc::pollfd {
            fd: self.inner.as_raw_fd(),
            events,
            revents: 0,
        };
        // SAFETY: poll points to a single live descriptor owned by inner.
        // A short poll lets an escaped child keep its pipe open without
        // preventing a worker from observing retirement.
        if unsafe { libc::poll(&mut poll, 1, 10) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        self.control.check()
    }

    fn retry_io(
        &mut self,
        events: libc::c_short,
        mut op: impl FnMut(&mut T) -> io::Result<usize>,
    ) -> io::Result<usize> {
        loop {
            self.control.check()?;
            match op(&mut self.inner) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.wait_ready(events)?
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

impl<T: Read + AsRawFd, C: PipeControl> Read for ChildPipe<T, C> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        self.retry_io(libc::POLLIN, |pipe| pipe.read(buffer))
    }
}

impl<T: Write + AsRawFd, C: PipeControl> Write for ChildPipe<T, C> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        self.retry_io(libc::POLLOUT, |pipe| pipe.write(buffer))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
