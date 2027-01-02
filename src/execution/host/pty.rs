//! Opt-in interactive supervision. Only use a PTY with three real terminal streams.
use super::*;
use nix::sys::termios::{self, SetArg, Termios};
use std::os::fd::AsFd;

pub(super) struct Restore(Termios);
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(io::stdin(), SetArg::TCSANOW, &self.0);
    }
}
pub(super) struct Bridge {
    master: File,
    original: Termios,
    size: (u16, u16),
    pending: Vec<u8>,
    alternate: bool,
    tail: Vec<u8>,
}

impl Bridge {
    pub fn prepare(command: &mut Command) -> io::Result<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() || !io::stderr().is_terminal()
        {
            return Err(io::Error::other(
                "--pty requires terminal stdin, stdout and stderr",
            ));
        }
        let original = termios::tcgetattr(io::stdin())?;
        let size = console::Term::stderr().size();
        let pair = nix::pty::openpty(Some(&winsize(size)), Some(&original))?;
        for fd in [&pair.master, &pair.slave] {
            // SAFETY: descriptors are owned here and remain open during fcntl.
            if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        command
            .stdin(pair.slave.try_clone()?)
            .stdout(pair.slave.try_clone()?)
            .stderr(pair.slave);
        // SAFETY: no allocations or locks after fork. fd 0 is now the slave.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self {
            master: reader(pair.master)?,
            original,
            size,
            pending: vec![],
            alternate: false,
            tail: vec![],
        })
    }

    pub fn raw(&self) -> io::Result<Restore> {
        let mut raw = self.original.clone();
        termios::cfmakeraw(&mut raw);
        // Keep the supervisor's own newlines working. The slave translates
        // the child's output, so avoid translating CRLF a second time.
        raw.output_flags = self.original.output_flags;
        termios::tcsetattr(io::stdin(), SetArg::TCSANOW, &raw)?;
        Ok(Restore(self.original.clone()))
    }

    pub fn input(&mut self) {
        let size = console::Term::stderr().size();
        if size != self.size {
            // SAFETY: synchronous ioctl reads one initialized winsize.
            unsafe {
                libc::ioctl(
                    self.master.as_raw_fd(),
                    libc::TIOCSWINSZ as _,
                    &winsize(size),
                );
            }
            self.size = size;
        }
        if self.pending.is_empty() {
            let mut poll = libc::pollfd {
                fd: io::stdin().as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let mut buf = [0u8; 4096];
            // SAFETY: one initialized pollfd. Read only from ready stdin
            // into this buffer, without buffering input past the next tick.
            unsafe {
                if libc::poll(&raw mut poll, 1, 0) > 0 && poll.revents & libc::POLLIN != 0 {
                    let n = libc::read(0, buf.as_mut_ptr().cast(), buf.len());
                    if n > 0 {
                        self.pending.extend_from_slice(&buf[..n as usize]);
                    }
                }
            }
        }
        if !self.pending.is_empty()
            && let Ok(n) = self.master.write(&self.pending)
        {
            self.pending.drain(..n);
        }
    }

    pub fn output(&mut self, display: &mut Display, finished: bool) {
        drain(&mut self.master, finished, |bytes| {
            display.output(&mut io::stdout(), bytes);
            self.tail.extend_from_slice(bytes);
            for part in self.tail.split(|&b| b == 27).skip(1) {
                for prefix in [b"[?1049".as_slice(), b"[?1047", b"[?47"] {
                    if let Some([flag, ..]) = part.strip_prefix(prefix)
                        && matches!(flag, b'h' | b'l')
                    {
                        self.alternate = *flag == b'h';
                    }
                }
            }
            self.tail.drain(..self.tail.len().saturating_sub(8));
            display.partial |= self.alternate;
        });
    }
}

fn winsize((ws_row, ws_col): (u16, u16)) -> libc::winsize {
    libc::winsize {
        ws_row,
        ws_col,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}
