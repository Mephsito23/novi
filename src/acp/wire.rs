//! Blocking pipe I/O lives on dedicated threads. A bounded queue lets the
//! runtime process cancellation while waiting for a slow editor.
use super::*;
use std::{
    cell::RefCell,
    io::{BufRead, Read, Write},
    sync::mpsc as sync,
    time::Duration,
};
use tokio::sync::mpsc;

pub(super) const LIMIT: usize = 16 * 1024 * 1024;
pub(super) fn input() -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel(8);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut line = Vec::new();
            match input
                .by_ref()
                .take(LIMIT as u64 + 1)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => break,
                _ => {}
            }
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            let too_long = line.len() > LIMIT;
            if tx.blocking_send(line).is_err() || too_long {
                break;
            }
        }
    });
    rx
}

tokio::task_local! {
    static WRITER: mpsc::Sender<Value>;
    static BATCH: RefCell<Vec<Value>>;
}
pub(super) fn writer() -> mpsc::Sender<Value> {
    WRITER.with(Clone::clone)
}

// Model and tool callbacks are synchronous. Drain only the updates produced
// in one poll before letting the producer read another chunk.
pub(super) fn update(msg: Value) -> io::Result<()> {
    BATCH.with(|batch| {
        let mut batch = batch.borrow_mut();
        if batch.len() >= 4096 {
            return Err(io::Error::other("too many ACP updates in one batch"));
        }
        batch.push(msg);
        Ok(())
    })
}
pub(super) async fn buffered<T>(task: impl Future<Output = T>) -> io::Result<T> {
    use std::task::Poll;
    let tx = writer();
    BATCH
        .scope(RefCell::new(Vec::new()), async {
            tokio::pin!(task);
            loop {
                let result = std::future::poll_fn(|cx| {
                    let result = task.as_mut().poll(cx);
                    if result.is_pending() && BATCH.with(|b| b.borrow().is_empty()) {
                        Poll::Pending
                    } else {
                        Poll::Ready(result)
                    }
                })
                .await;
                for msg in BATCH.with(RefCell::take) {
                    tx.send(msg).await.map_err(|_| io::ErrorKind::BrokenPipe)?;
                }
                if let Poll::Ready(done) = result {
                    return Ok(done);
                }
            }
        })
        .await
}

pub(super) async fn run(task: impl Future<Output = Result<()>>) -> Result<()> {
    let (tx, mut queue) = mpsc::channel::<Value>(64);
    let (send, rx) = sync::channel::<(Value, oneshot::Sender<io::Result<()>>)>();
    // An independent handle avoids blocking stdout cleanup during process exit.
    #[cfg(unix)]
    let mut out = {
        use std::os::fd::AsFd;
        std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?)
    };
    #[cfg(windows)]
    let mut out = {
        use std::os::windows::io::AsHandle;
        std::fs::File::from(io::stdout().as_handle().try_clone_to_owned()?)
    };
    std::thread::spawn(move || {
        for (msg, ack) in rx {
            let result = out.write_all(format!("{msg}\n").as_bytes());
            if ack.send(result).is_err() {
                break;
            }
        }
    });
    let drain = async move {
        while let Some(msg) = queue.recv().await {
            let (ack, written) = oneshot::channel();
            if send.send((msg, ack)).is_err()
                || !matches!(
                    tokio::time::timeout(Duration::from_secs(5), written).await,
                    Ok(Ok(Ok(())))
                )
            {
                break;
            }
        }
    };
    let (result, ()) = tokio::join!(WRITER.scope(tx, task), drain);
    result
}
