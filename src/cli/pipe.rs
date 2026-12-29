//! JSON callbacks are synchronous. Only this worker may block on stdout.
use std::{
    io::{self, Write},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

const MAX_PENDING: u64 = 16 * 1024 * 1024;
const STALL: Duration = Duration::from_secs(5);

pub(super) struct Pipe {
    tx: mpsc::Sender<Vec<u8>>,
    written: watch::Receiver<u64>,
    sent: u64,
    last: u64,
    progress: Instant,
}
impl Pipe {
    pub fn open() -> io::Result<Self> {
        let mut stdout = crate::platform::independent_stdout()?;
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(4096);
        let (ack, written) = watch::channel(0);
        std::thread::Builder::new()
            .name("novi-stdout".into())
            .spawn(move || {
                let mut bytes = 0;
                while let Some(line) = rx.blocking_recv() {
                    // A single blocking pipe write may wait for the entire buffer.
                    // Acknowledge small writes so slow consumers show real progress.
                    for part in line.chunks(4096) {
                        if stdout.write_all(part).is_err() {
                            return;
                        }
                        bytes += part.len() as u64;
                        if ack.send(bytes).is_err() {
                            return;
                        }
                    }
                }
            })?;
        Ok(Self {
            tx,
            written,
            sent: 0,
            last: 0,
            progress: Instant::now(),
        })
    }
    pub fn check(&mut self) -> io::Result<()> {
        if self.tx.is_closed() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let written = *self.written.borrow();
        if written != self.last || written == self.sent {
            self.progress = Instant::now();
            self.last = written;
        } else if self.progress.elapsed() >= STALL {
            return Err(blocked());
        }
        Ok(())
    }
    pub fn send(&mut self, line: Vec<u8>) -> io::Result<()> {
        self.check()?;
        let bytes = line.len() as u64;
        if self.sent != self.last && self.sent - self.last + bytes > MAX_PENDING {
            return Err(blocked());
        }
        self.tx.try_send(line).map_err(|e| match e {
            mpsc::error::TrySendError::Closed(_) => io::ErrorKind::BrokenPipe.into(),
            mpsc::error::TrySendError::Full(_) => blocked(),
        })?;
        self.sent += bytes;
        Ok(())
    }
    pub fn drain(&self) -> impl Future<Output = io::Result<()>> + use<> {
        let mut written = self.written.clone();
        let sent = self.sent;
        async move {
            while *written.borrow_and_update() < sent {
                tokio::time::timeout(STALL, written.changed())
                    .await
                    .map_err(|_| blocked())?
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
            }
            Ok(())
        }
    }
}
fn blocked() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "stdout blocked")
}
